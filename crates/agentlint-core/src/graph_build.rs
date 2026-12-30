#![forbid(unsafe_code)]

use crate::graph::{
    AMBIGUOUS_UNQUALIFIED_METHODS, CloneCluster, CloneMember, ContextCone, EnumLocation,
    TraitImplLocation, WorkspaceGraph, normalize_pkg_ident,
};
use crate::graph_barrels::{build_barrel_table, expand_full_barrel_targets, resolve_selective_symbol};
use crate::graph_resolve::{
    compute_context_cone_idx, cone_exceeds_budget, resolve_js_package_entry,
};
use crate::ir::{FileFacts, PackageManifest};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

pub(crate) fn build_workspace_graph(
    packages: Vec<PackageManifest>,
    files: Vec<FileFacts>,
    min_clone_ast_nodes: usize,
    max_context_cone_files: usize,
    max_context_cone_tokens: usize,
) -> WorkspaceGraph {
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
    // Exact Lean 4 full dot-separated module path -> matching Lean file indices.
    let mut lean_module_index: HashMap<Vec<String>, Vec<usize>> = HashMap::new();
    // Keyed by `(language, norm_pkg)` -> preferred library root (never overwritten by main.rs!).
    let mut pkg_root_file: HashMap<(String, String), usize> = HashMap::new();
    let mut clone_buckets: HashMap<(String, u64), Vec<CloneMember>> = HashMap::new();

    for (idx, file) in files.iter().enumerate() {
        file_by_path.insert(file.rel_path.clone(), idx);

        if file.language == "lean" && !file.module_segments.is_empty() {
            lean_module_index
                .entry(file.module_segments.clone())
                .or_default()
                .push(idx);
        }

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

    // Build per-file barrel & re-export table for sound symbol-level selective resolution.
    let (barrels, resolved_imports) = build_barrel_table(
        &files,
        &packages,
        &file_by_path,
        &module_index,
        &lean_module_index,
        &pkg_root_file,
    );

    let pure_explicit_barrels: HashSet<String> = barrels
        .iter()
        .enumerate()
        .filter_map(|(idx, b)| {
            if b.is_pure_explicit_barrel {
                Some(files[idx].rel_path.clone())
            } else {
                None
            }
        })
        .collect();

    // Integer-indexed adjacency list for production-to-production graph edges.
    let n_files = files.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n_files];
    let mut fan_in_idx: Vec<usize> = vec![0; n_files];
    let mut domain_fan_in_idx: Vec<usize> = vec![0; n_files];
    let mut import_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut expanded_targets: Vec<usize> = Vec::new();

    for (src_idx, file) in files.iter().enumerate() {
        if file.is_test_file {
            continue;
        }
        let src_is_bin_entrypoint = file.is_entrypoint && !file.is_lib_root;
        let mut seen_targets: HashSet<usize> = HashSet::new();
        let edges_set = import_edges.entry(file.rel_path.clone()).or_default();

        for res in &resolved_imports[src_idx] {
            let target_idx = res.target_idx;
            edges_set.insert(files[target_idx].rel_path.clone());

            if res.is_reexport && !res.is_wildcard {
                continue;
            }

            expanded_targets.clear();
            let target_is_barrel = !barrels[target_idx].explicit_reexports.is_empty()
                || barrels[target_idx].has_wildcard_reexport;

            if !res.is_wildcard && !res.imported_symbols.is_empty() && target_is_barrel {
                for sym in &res.imported_symbols {
                    resolve_selective_symbol(target_idx, sym, &barrels, &mut expanded_targets);
                }
            } else if target_is_barrel {
                expand_full_barrel_targets(target_idx, &barrels, &mut expanded_targets);
            } else {
                expanded_targets.push(target_idx);
            }

            for &resolved_t in &expanded_targets {
                if resolved_t != src_idx
                    && !files[resolved_t].is_test_file
                    && seen_targets.insert(resolved_t)
                {
                    adj[src_idx].push(resolved_t);
                    fan_in_idx[resolved_t] += 1;
                    if !src_is_bin_entrypoint {
                        domain_fan_in_idx[resolved_t] += 1;
                    }
                    edges_set.insert(files[resolved_t].rel_path.clone());
                }
            }
        }
        adj[src_idx].sort_unstable();
    }

    let mut fan_in: HashMap<String, usize> = HashMap::with_capacity(n_files);
    let mut domain_fan_in: HashMap<String, usize> = HashMap::with_capacity(n_files);
    let mut importers_idx: Vec<Vec<usize>> = vec![Vec::new(); n_files];
    for (src_idx, targets) in adj.iter().enumerate() {
        for &t in targets {
            importers_idx[t].push(src_idx);
        }
    }
    let mut importers: HashMap<String, Vec<String>> = HashMap::with_capacity(n_files);
    for (i, &cnt) in fan_in_idx.iter().enumerate() {
        if cnt > 0 {
            fan_in.insert(files[i].rel_path.clone(), cnt);
        }
        if domain_fan_in_idx[i] > 0 {
            domain_fan_in.insert(files[i].rel_path.clone(), domain_fan_in_idx[i]);
        }
        if !importers_idx[i].is_empty() {
            let mut list: Vec<String> = importers_idx[i]
                .iter()
                .map(|&s| files[s].rel_path.clone())
                .collect();
            list.sort();
            list.dedup();
            importers.insert(files[i].rel_path.clone(), list);
        }
    }

    // Resolve manifest-declared public package/subpath entries (e.g. package.json `exports`/`bin`)
    // back to workspace source files so public subpath entrypoints are never flagged as micro-modules.
    let mut package_exported_files: HashSet<String> = HashSet::new();
    for pkg in &packages {
        let prefix = if pkg.root_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", pkg.root_dir)
        };
        for raw_entry in pkg.entry_file.iter().chain(pkg.exported_entries.iter()) {
            let clean = raw_entry.trim_start_matches("./");
            if clean.contains('*') || clean.is_empty() {
                continue;
            }
            // Strip common build output prefixes (`dist/`, `build/`, `lib/`) and optional format
            // subdirs (`esm/`, `cjs/`, `types/`, `browser/`, `node/`, `umd/`) to map to `src/`.
            let stripped_out = clean
                .strip_prefix("dist/")
                .or_else(|| clean.strip_prefix("build/"))
                .or_else(|| clean.strip_prefix("lib/"))
                .unwrap_or(clean);
            let stripped_fmt = stripped_out
                .strip_prefix("esm/")
                .or_else(|| stripped_out.strip_prefix("cjs/"))
                .or_else(|| stripped_out.strip_prefix("types/"))
                .or_else(|| stripped_out.strip_prefix("browser/"))
                .or_else(|| stripped_out.strip_prefix("node/"))
                .or_else(|| stripped_out.strip_prefix("umd/"))
                .unwrap_or(stripped_out);
            let stem = stripped_fmt
                .strip_suffix(".d.ts")
                .or_else(|| stripped_fmt.strip_suffix(".d.mts"))
                .or_else(|| stripped_fmt.strip_suffix(".d.cts"))
                .or_else(|| stripped_fmt.strip_suffix(".js"))
                .or_else(|| stripped_fmt.strip_suffix(".mjs"))
                .or_else(|| stripped_fmt.strip_suffix(".cjs"))
                .or_else(|| stripped_fmt.strip_suffix(".ts"))
                .or_else(|| stripped_fmt.strip_suffix(".tsx"))
                .or_else(|| stripped_fmt.strip_suffix(".mts"))
                .or_else(|| stripped_fmt.strip_suffix(".cts"))
                .unwrap_or(stripped_fmt);

            let direct = format!("{prefix}{clean}");
            if file_by_path.contains_key(&direct) {
                package_exported_files.insert(direct);
            }
            for base_dir in ["src/", ""] {
                for ext in [".ts", ".tsx", ".mts", ".cts", ".js", ".mjs", ".cjs"] {
                    let cand = format!("{prefix}{base_dir}{stem}{ext}");
                    if file_by_path.contains_key(&cand) {
                        package_exported_files.insert(cand);
                    }
                }
            }
        }
    }

    let raw_cones: Vec<Option<ContextCone>> = (0..n_files)
        .into_par_iter()
        .map_init(
            || {
                (
                    vec![0u32; n_files],
                    vec![usize::MAX; n_files],
                    0u32,
                    VecDeque::new(),
                )
            },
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

    let exceeds_budget = |c: &ContextCone| -> bool {
        cone_exceeds_budget(c, max_context_cone_files, max_context_cone_tokens)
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

    WorkspaceGraph {
        packages,
        files,
        file_by_path,
        lean_module_index,
        workspace_enums,
        variant_to_enums,
        workspace_result_fns,
        trait_impls,
        trait_poly_uses,
        workspace_nominal_types,
        call_sites_prod_scoped,
        call_sites_test_scoped,
        import_edges,
        importers,
        fan_in,
        domain_fan_in,
        pure_explicit_barrels,
        package_exported_files,
        context_cones,
        clone_clusters,
    }
}
