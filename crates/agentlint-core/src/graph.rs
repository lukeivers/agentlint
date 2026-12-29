#![forbid(unsafe_code)]

use crate::config::AgentLintConfig;
pub use crate::graph_resolve::{is_relative_js_specifier, resolve_relative_import};
use crate::graph_resolve::{
    compute_context_cone_idx, resolve_js_package_entry, resolve_js_package_import,
    resolve_rust_import_target,
};
use crate::ir::{EnumFact, FileFacts, PackageManifest};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

#[derive(Debug, Clone)]
pub struct EnumLocation {
    pub file: String,
    pub language: String,
    pub package: Option<String>,
    pub fact: EnumFact,
}

#[derive(Debug, Clone)]
pub struct TraitImplLocation {
    pub file: String,
    pub language: String,
    pub target_type: String,
    pub line: usize,
    pub in_test: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ContextCone {
    pub reachable_files: usize,
    pub total_prod_tokens: usize,
    pub max_depth: usize,
    pub sample_chain: Vec<String>,
    /// Upstream hub that independently exceeds the cone budget and carries >= 80% of this file's cone.
    pub inherited_from: Option<String>,
    /// Number of downstream files inheriting cone bloat directly or transitively through this hub.
    pub downstream_inheritors: usize,
}

#[derive(Debug, Clone)]
pub struct CloneMember {
    pub file: String,
    pub package: Option<String>,
    pub fn_name: String,
    pub line: usize,
    pub ast_nodes: usize,
}

#[derive(Debug, Clone)]
pub struct CloneCluster {
    pub body_hash: u64,
    pub members: Vec<CloneMember>,
}

/// Generic method names that commonly return non-Result types in `std`/third-party types
/// and therefore must never match unqualified against `workspace_result_fns`.
const AMBIGUOUS_UNQUALIFIED_METHODS: &[&str] = &[
    "new", "default", "clone", "pop", "push", "get", "set", "insert", "remove", "next", "read",
    "write", "print", "log", "fmt", "send", "recv", "handle", "close", "flush", "drop", "len",
    "clear", "take", "replace", "swap", "parse", "from", "into", "try_into", "check", "run",
    "exec", "eval", "step", "call", "apply", "emit", "load", "save", "open", "create",
];

/// Cross-file, cross-language workspace graph and language-scoped symbol index built after Pass 1.
pub struct WorkspaceGraph {
    pub packages: Vec<PackageManifest>,
    pub files: Vec<FileFacts>,
    pub file_by_path: HashMap<String, usize>,
    /// Keyed by `(language, enum_name)` so TS enums never contaminate Rust enum resolution.
    pub workspace_enums: HashMap<(String, String), Vec<EnumLocation>>,
    /// Keyed by `(language, variant_name)` -> list of enum names in that language.
    pub variant_to_enums: HashMap<(String, String), Vec<String>>,
    /// Keyed by `(language, fn_name)` where 100% of definitions in that language return `Result`.
    pub workspace_result_fns: HashSet<(String, String)>,
    /// Keyed by `(language, trait_name)`.
    pub trait_impls: HashMap<(String, String), Vec<TraitImplLocation>>,
    /// Keyed by `(language, trait_name)`.
    pub trait_poly_uses: HashMap<(String, String), usize>,
    /// Workspace-defined nominal types (structs + enums) keyed by `(language, type_name)`.
    pub workspace_nominal_types: HashSet<(String, String)>,
    /// Production call/ref counts scoped by `(language, package, symbol_name)`.
    pub call_sites_prod_scoped: HashMap<(String, Option<String>, String), usize>,
    /// Test call/ref counts scoped by `(language, package, symbol_name)`.
    pub call_sites_test_scoped: HashMap<(String, Option<String>, String), usize>,
    pub import_edges: BTreeMap<String, BTreeSet<String>>,
    pub fan_in: HashMap<String, usize>,
    pub context_cones: HashMap<String, ContextCone>,
    pub clone_clusters: Vec<CloneCluster>,
}

pub struct WorkspaceContext<'a> {
    pub config: &'a AgentLintConfig,
    pub graph: &'a WorkspaceGraph,
}

impl WorkspaceGraph {
    pub fn build(
        packages: Vec<PackageManifest>,
        files: Vec<FileFacts>,
        min_clone_ast_nodes: usize,
        max_context_cone_files: usize,
        max_context_cone_tokens: usize,
    ) -> Self {
        let mut file_by_path = HashMap::with_capacity(files.len());
        let mut workspace_enums: HashMap<(String, String), Vec<EnumLocation>> = HashMap::new();
        let mut variant_to_enums: HashMap<(String, String), Vec<String>> = HashMap::new();
        let mut fn_result_counts: HashMap<(String, String), (usize, usize)> = HashMap::new();
        let mut trait_impls: HashMap<(String, String), Vec<TraitImplLocation>> = HashMap::new();
        let mut trait_poly_uses: HashMap<(String, String), usize> = HashMap::new();
        let mut workspace_nominal_types: HashSet<(String, String)> = HashSet::new();
        let mut call_sites_prod_scoped: HashMap<(String, Option<String>, String), usize> =
            HashMap::new();
        let mut call_sites_test_scoped: HashMap<(String, Option<String>, String), usize> =
            HashMap::new();

        // Keyed by `(language, norm_pkg, module_segments)`.
        let mut module_index: HashMap<(String, String, Vec<String>), usize> = HashMap::new();
        // Keyed by `(language, norm_pkg)` -> preferred library root (never overwritten by main.rs!).
        let mut pkg_root_file: HashMap<(String, String), usize> = HashMap::new();
        let mut clone_buckets: HashMap<(String, u64), Vec<CloneMember>> = HashMap::new();

        for (idx, file) in files.iter().enumerate() {
            file_by_path.insert(file.rel_path.clone(), idx);

            if let Some(pkg) = &file.package {
                let norm_pkg = normalize_pkg_ident(pkg);
                let mod_key = (
                    file.language.clone(),
                    norm_pkg.clone(),
                    file.module_segments.clone(),
                );
                if file.is_lib_root {
                    module_index.insert(mod_key, idx);
                    pkg_root_file.insert((file.language.clone(), norm_pkg), idx);
                } else {
                    module_index.entry(mod_key).or_insert(idx);
                    if file.is_entrypoint && file.module_segments.is_empty() {
                        pkg_root_file
                            .entry((file.language.clone(), norm_pkg))
                            .or_insert(idx);
                    }
                }
            }

            for en in &file.enums {
                if !en.in_test && !file.is_test_file {
                    workspace_nominal_types.insert((file.language.clone(), en.name.clone()));
                    workspace_enums
                        .entry((file.language.clone(), en.name.clone()))
                        .or_default()
                        .push(EnumLocation {
                            file: file.rel_path.clone(),
                            language: file.language.clone(),
                            package: file.package.clone(),
                            fact: en.clone(),
                        });
                    for variant in &en.variants {
                        let list = variant_to_enums
                            .entry((file.language.clone(), variant.clone()))
                            .or_default();
                        if !list.contains(&en.name) {
                            list.push(en.name.clone());
                        }
                    }
                }
            }

            for st in &file.structs {
                if !st.in_test && !file.is_test_file {
                    workspace_nominal_types.insert((file.language.clone(), st.name.clone()));
                }
            }

            for func in &file.functions {
                if !func.in_test && !file.is_test_file {
                    let e = fn_result_counts
                        .entry((file.language.clone(), func.name.clone()))
                        .or_insert((0, 0));
                    if func.returns_result {
                        e.0 += 1;
                    } else {
                        e.1 += 1;
                    }
                    if func.ast_nodes >= min_clone_ast_nodes
                        && let Some(h) = func.body_hash
                    {
                        clone_buckets
                            .entry((file.language.clone(), h))
                            .or_default()
                            .push(CloneMember {
                                file: file.rel_path.clone(),
                                package: file.package.clone(),
                                fn_name: func.qualified_name.clone(),
                                line: func.line,
                                ast_nodes: func.ast_nodes,
                            });
                    }
                }
            }

            for imp in &file.impls {
                if let Some(tr) = &imp.trait_name {
                    trait_impls
                        .entry((file.language.clone(), tr.clone()))
                        .or_default()
                        .push(TraitImplLocation {
                            file: file.rel_path.clone(),
                            language: file.language.clone(),
                            target_type: imp.target_type.clone(),
                            line: imp.line,
                            in_test: imp.in_test || file.is_test_file,
                        });
                }
            }

            for tu in &file.trait_uses {
                if !tu.in_test && !file.is_test_file {
                    *trait_poly_uses
                        .entry((file.language.clone(), tu.trait_name.clone()))
                        .or_insert(0) += 1;
                }
            }

            for call in &file.calls {
                let is_test = call.in_test || file.is_test_file;
                let map = if is_test {
                    &mut call_sites_test_scoped
                } else {
                    &mut call_sites_prod_scoped
                };
                *map.entry((
                    file.language.clone(),
                    file.package.clone(),
                    call.callee_name.clone(),
                ))
                .or_insert(0) += 1;
                if call.full_path != call.callee_name {
                    *map.entry((
                        file.language.clone(),
                        file.package.clone(),
                        call.full_path.clone(),
                    ))
                    .or_insert(0) += 1;
                }
            }

            // Function-as-value and symbol references count as uses for dead-helper analysis!
            for sref in &file.symbol_refs {
                let is_test = sref.in_test || file.is_test_file;
                let map = if is_test {
                    &mut call_sites_test_scoped
                } else {
                    &mut call_sites_prod_scoped
                };
                *map.entry((
                    file.language.clone(),
                    file.package.clone(),
                    sref.name.clone(),
                ))
                .or_insert(0) += 1;
                if sref.full_path != sref.name {
                    *map.entry((
                        file.language.clone(),
                        file.package.clone(),
                        sref.full_path.clone(),
                    ))
                    .or_insert(0) += 1;
                }
            }
        }

        // Index JS workspace packages (e.g. `@acme/core`) to their entry files!
        for pkg in &packages {
            if pkg.language != "js" {
                continue;
            }
            if let Some(entry_rel) = resolve_js_package_entry(pkg, &file_by_path) {
                pkg_root_file
                    .entry(("js".to_string(), pkg.name.clone()))
                    .or_insert(entry_rel);
                pkg_root_file
                    .entry(("js".to_string(), normalize_pkg_ident(&pkg.name)))
                    .or_insert(entry_rel);
            }
        }

        // Only treat an unqualified workspace function name as Result-returning if EVERY
        // workspace definition with that name in the SAME language returns Result.
        let workspace_result_fns: HashSet<(String, String)> = fn_result_counts
            .into_iter()
            .filter_map(|((lang, name), (res_n, non_res_n))| {
                if res_n > 0
                    && non_res_n == 0
                    && !AMBIGUOUS_UNQUALIFIED_METHODS.contains(&name.as_str())
                {
                    Some((lang, name))
                } else {
                    None
                }
            })
            .collect();

        // Integer-indexed adjacency list for production-to-production graph edges.
        let n_files = files.len();
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n_files];
        let mut fan_in_idx: Vec<usize> = vec![0; n_files];
        let mut import_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for (src_idx, file) in files.iter().enumerate() {
            if file.is_test_file {
                continue;
            }
            let src_pkg = file.package.as_deref().map(normalize_pkg_ident);
            let mut seen_targets: HashSet<usize> = HashSet::new();
            let edges_set = import_edges.entry(file.rel_path.clone()).or_default();

            for imp in &file.imports {
                if imp.in_test {
                    continue;
                }
                let target_idx = if is_relative_js_specifier(&imp.raw_path) {
                    resolve_relative_import(&file.rel_path, &imp.raw_path, &file_by_path)
                } else if file.language == "js" {
                    resolve_js_package_import(
                        imp.target_package.as_deref(),
                        &imp.raw_path,
                        &packages,
                        &file_by_path,
                        &pkg_root_file,
                    )
                } else {
                    resolve_rust_import_target(
                        &file.language,
                        src_pkg.as_deref(),
                        &file.module_segments,
                        imp.target_package.as_deref(),
                        &imp.target_segments,
                        &module_index,
                        &pkg_root_file,
                    )
                };
                // Never include self-loops or test-file targets in production context cones!
                if let Some(target_idx) = target_idx
                    && target_idx != src_idx
                    && !files[target_idx].is_test_file
                    && seen_targets.insert(target_idx)
                {
                    adj[src_idx].push(target_idx);
                    fan_in_idx[target_idx] += 1;
                    edges_set.insert(files[target_idx].rel_path.clone());
                }
            }
            adj[src_idx].sort_unstable();
        }

        let mut fan_in: HashMap<String, usize> = HashMap::with_capacity(n_files);
        for (i, &cnt) in fan_in_idx.iter().enumerate() {
            if cnt > 0 {
                fan_in.insert(files[i].rel_path.clone(), cnt);
            }
        }

        // Parallel BFS reusing per-worker generation buffers (zero O(V^2) repeated allocations!)
        // and constructing `sample_chain` only when the cone exceeds budget.
        let raw_cones: Vec<Option<ContextCone>> = (0..n_files)
            .into_par_iter()
            .map_init(
                || (vec![0u32; n_files], vec![usize::MAX; n_files], 0u32, VecDeque::new()),
                |(seen_gen, parent, epoch, queue), idx| {
                    if files[idx].is_test_file {
                        return None;
                    }
                    *epoch = match epoch.checked_add(1) {
                        Some(next) => next,
                        None => {
                            seen_gen.fill(0);
                            1
                        }
                    };
                    Some(compute_context_cone_idx(
                        idx,
                        &adj,
                        &files,
                        seen_gen,
                        parent,
                        *epoch,
                        queue,
                        max_context_cone_files,
                        max_context_cone_tokens,
                    ))
                },
            )
            .collect();

        // Identify inherited cone bloat ONLY when the upstream hub ITSELF exceeds budget,
        // using a strict total order on equal cones so cycles can NEVER mutually suppress!
        let exceeds_budget = |c: &ContextCone| -> bool {
            c.reachable_files > max_context_cone_files
                || c.total_prod_tokens > max_context_cone_tokens
        };

        let mut inherited_by: Vec<Option<usize>> = vec![None; n_files];
        for src_idx in 0..n_files {
            let Some(ref my_cone) = raw_cones[src_idx] else {
                continue;
            };
            if !exceeds_budget(my_cone) || my_cone.reachable_files < 4 {
                continue;
            }
            let best_upstream = adj[src_idx]
                .iter()
                .copied()
                .filter_map(|nbr| {
                    let nc = raw_cones[nbr].as_ref()?;
                    // Hub MUST independently exceed the budget, otherwise we would drop the warning!
                    if !exceeds_budget(nc) {
                        return None;
                    }
                    if nc.reachable_files * 5 >= my_cone.reachable_files * 4
                        && nc.total_prod_tokens * 5 >= my_cone.total_prod_tokens * 4
                        && (nc.reachable_files < my_cone.reachable_files
                            || (nc.reachable_files == my_cone.reachable_files
                                && (fan_in_idx[nbr], nbr) > (fan_in_idx[src_idx], src_idx)))
                    {
                        Some((nbr, fan_in_idx[nbr], nc.reachable_files))
                    } else {
                        None
                    }
                })
                .max_by_key(|&(nbr, f, r)| (f, r, nbr));

            if let Some((hub_idx, _, _)) = best_upstream {
                inherited_by[src_idx] = Some(hub_idx);
            }
        }

        // Count transitive downstream inheritors by walking each file's inheritance chain to its root hub.
        let mut inheritor_counts: Vec<usize> = vec![0; n_files];
        for src_idx in 0..n_files {
            let mut cur = inherited_by[src_idx];
            let mut steps = 0usize;
            while let Some(hub) = cur {
                inheritor_counts[hub] += 1;
                cur = inherited_by[hub];
                steps += 1;
                if steps > n_files {
                    break;
                }
            }
        }

        let mut context_cones: HashMap<String, ContextCone> = HashMap::with_capacity(n_files);
        for (idx, opt_cone) in raw_cones.into_iter().enumerate() {
            if let Some(mut cone) = opt_cone {
                cone.inherited_from = inherited_by[idx].map(|h| files[h].rel_path.clone());
                cone.downstream_inheritors = inheritor_counts[idx];
                context_cones.insert(files[idx].rel_path.clone(), cone);
            }
        }

        // Keep clone clusters spanning at least 2 distinct files within the same language.
        let mut clone_clusters = Vec::new();
        for ((_, body_hash), mut members) in clone_buckets {
            members.sort_by(|a, b| a.file.cmp(&b.file).then(a.line.cmp(&b.line)));
            let distinct_files: HashSet<&str> = members.iter().map(|m| m.file.as_str()).collect();
            if distinct_files.len() >= 2 {
                clone_clusters.push(CloneCluster { body_hash, members });
            }
        }
        clone_clusters.sort_by(|a, b| {
            b.members
                .len()
                .cmp(&a.members.len())
                .then(a.body_hash.cmp(&b.body_hash))
        });

        Self {
            packages,
            files,
            file_by_path,
            workspace_enums,
            variant_to_enums,
            workspace_result_fns,
            trait_impls,
            trait_poly_uses,
            workspace_nominal_types,
            call_sites_prod_scoped,
            call_sites_test_scoped,
            import_edges,
            fan_in,
            context_cones,
            clone_clusters,
        }
    }

    pub fn is_workspace_enum_in_lang(&self, lang: &str, name: &str) -> bool {
        self.workspace_enums
            .contains_key(&(lang.to_string(), name.to_string()))
    }

    pub fn is_workspace_enum_non_exhaustive_in_lang(
        &self,
        lang: &str,
        package: Option<&str>,
        name: &str,
    ) -> bool {
        let Some(locs) = self
            .workspace_enums
            .get(&(lang.to_string(), name.to_string()))
        else {
            return false;
        };
        // Prefer same-package definition when present so an unrelated package's `#[non_exhaustive]`
        // enum with the same name never suppresses a wildcard match here!
        if let Some(pkg) = package {
            let same_pkg: Vec<_> = locs
                .iter()
                .filter(|l| l.package.as_deref() == Some(pkg))
                .collect();
            if !same_pkg.is_empty() {
                return same_pkg.iter().any(|l| l.fact.is_non_exhaustive);
            }
        }
        locs.iter().any(|l| l.fact.is_non_exhaustive)
    }

    pub fn is_workspace_nominal_type(&self, lang: &str, type_name: &str) -> bool {
        self.workspace_nominal_types
            .contains(&(lang.to_string(), type_name.to_string()))
    }

    pub fn is_workspace_result_fn(&self, lang: &str, name: &str) -> bool {
        self.workspace_result_fns
            .contains(&(lang.to_string(), name.to_string()))
    }

    pub fn scoped_call_count(
        &self,
        lang: &str,
        package: Option<&str>,
        name: &str,
        qualified_name: &str,
        in_test: bool,
    ) -> usize {
        let map = if in_test {
            &self.call_sites_test_scoped
        } else {
            &self.call_sites_prod_scoped
        };
        let key1 = (lang.to_string(), package.map(str::to_string), name.to_string());
        let base = map.get(&key1).copied().unwrap_or(0);
        if qualified_name != name {
            let key2 = (
                lang.to_string(),
                package.map(str::to_string),
                qualified_name.to_string(),
            );
            base + map.get(&key2).copied().unwrap_or(0)
        } else {
            base
        }
    }
}

pub fn normalize_pkg_ident(name: &str) -> String {
    name.replace('-', "_")
}
