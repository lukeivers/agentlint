#![forbid(unsafe_code)]

use crate::graph::{ContextCone, normalize_pkg_ident};
use crate::ir::{FileFacts, PackageManifest};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};

pub fn is_relative_js_specifier(spec: &str) -> bool {
    spec == "." || spec == ".." || spec.starts_with("./") || spec.starts_with("../")
}

/// Resolves relative file imports (`.`, `..`, `./foo.js`, `../db/schema`, TS ESM `.js` -> `.ts`)
/// against workspace files.
pub fn resolve_relative_import(
    src_rel: &str,
    raw_specifier: &str,
    file_by_path: &HashMap<String, usize>,
) -> Option<usize> {
    let mut parts: Vec<&str> = src_rel.split('/').collect();
    parts.pop();
    for seg in raw_specifier.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let base = parts.join("/");
    if !base.is_empty()
        && let Some(&idx) = file_by_path.get(&base)
    {
        return Some(idx);
    }
    for (js_ext, ts_alts) in [
        (".js", &[".ts", ".tsx"][..]),
        (".mjs", &[".mts", ".ts"][..]),
        (".cjs", &[".cts", ".ts"][..]),
        (".jsx", &[".tsx"][..]),
    ] {
        if let Some(stem) = base.strip_suffix(js_ext) {
            for ts_ext in ts_alts {
                let candidate = format!("{stem}{ts_ext}");
                if let Some(&idx) = file_by_path.get(&candidate) {
                    return Some(idx);
                }
            }
        }
    }
    const EXTS: &[&str] = &[
        ".ts", ".tsx", ".mts", ".cts", ".js", ".mjs", ".cjs", ".jsx",
    ];
    if !base.is_empty() {
        for ext in EXTS {
            let candidate = format!("{base}{ext}");
            if let Some(&idx) = file_by_path.get(&candidate) {
                return Some(idx);
            }
        }
    }
    const INDEX_FILES: &[&str] = &[
        "index.ts",
        "index.tsx",
        "index.mts",
        "index.js",
        "index.mjs",
        "index.cjs",
    ];
    for idx_name in INDEX_FILES {
        let candidate = if base.is_empty() {
            (*idx_name).to_string()
        } else {
            format!("{base}/{idx_name}")
        };
        if let Some(&idx) = file_by_path.get(&candidate) {
            return Some(idx);
        }
    }
    None
}

pub(crate) fn resolve_js_package_entry(
    pkg: &PackageManifest,
    file_by_path: &HashMap<String, usize>,
) -> Option<usize> {
    let prefix = if pkg.root_dir.is_empty() {
        String::new()
    } else {
        format!("{}/", pkg.root_dir)
    };
    if let Some(entry) = &pkg.entry_file {
        let clean = entry.trim_start_matches("./");
        let full = format!("{prefix}{clean}");
        if let Some(&idx) = file_by_path.get(&full) {
            return Some(idx);
        }
        if let Some(idx) = resolve_relative_import(
            &format!("{prefix}package.json"),
            &format!("./{clean}"),
            file_by_path,
        ) {
            return Some(idx);
        }
    }
    for cand in [
        "src/index.ts",
        "src/index.tsx",
        "src/index.mts",
        "src/index.js",
        "src/index.mjs",
        "index.ts",
        "index.tsx",
        "index.js",
        "index.mjs",
    ] {
        let full = format!("{prefix}{cand}");
        if let Some(&idx) = file_by_path.get(&full) {
            return Some(idx);
        }
    }
    None
}

pub(crate) fn resolve_js_package_import(
    target_pkg: Option<&str>,
    raw_specifier: &str,
    packages: &[PackageManifest],
    file_by_path: &HashMap<String, usize>,
    pkg_root_file: &HashMap<(String, String), usize>,
) -> Option<usize> {
    let pkg_name = target_pkg?;
    if let Some(subpath) = raw_specifier
        .strip_prefix(pkg_name)
        .and_then(|s| s.strip_prefix('/'))
        && !subpath.is_empty()
        && let Some(pkg) = packages
            .iter()
            .find(|p| p.language == "js" && p.name == pkg_name)
    {
        let base_anchor = if pkg.root_dir.is_empty() {
            "package.json".to_string()
        } else {
            format!("{}/package.json", pkg.root_dir)
        };
        if let Some(idx) =
            resolve_relative_import(&base_anchor, &format!("./src/{subpath}"), file_by_path)
                .or_else(|| {
                    resolve_relative_import(&base_anchor, &format!("./{subpath}"), file_by_path)
                })
        {
            return Some(idx);
        }
    }
    pkg_root_file
        .get(&("js".to_string(), pkg_name.to_string()))
        .copied()
}

/// Resolves a Lean 4 import strictly by exact full dot-separated module path across all Lean
/// files in the workspace (both same-package and cross-package), with zero fuzzy fallback.
pub(crate) fn resolve_lean_import(
    src_pkg: Option<&str>,
    target_segments: &[String],
    lean_module_index: &HashMap<Vec<String>, Vec<usize>>,
    packages: &[PackageManifest],
    files: &[FileFacts],
) -> Option<usize> {
    if target_segments.is_empty() {
        return None;
    }
    let candidates = lean_module_index.get(target_segments)?;
    if candidates.len() == 1 {
        return Some(candidates[0]);
    }
    if let Some(pkg_name) = src_pkg {
        let norm_src = normalize_pkg_ident(pkg_name);
        if let Some(&same_pkg) = candidates.iter().find(|&&idx| {
            files[idx]
                .package
                .as_deref()
                .is_some_and(|p| normalize_pkg_ident(p) == norm_src)
        }) {
            return Some(same_pkg);
        }
        if let Some(manifest) = packages
            .iter()
            .find(|p| p.language == "lean" && normalize_pkg_ident(&p.name) == norm_src)
            && let Some(&dep_match) = candidates.iter().find(|&&idx| {
                files[idx].package.as_deref().is_some_and(|cand_pkg| {
                    let norm_cand = normalize_pkg_ident(cand_pkg);
                    manifest
                        .internal_deps
                        .iter()
                        .any(|d| normalize_pkg_ident(d) == norm_cand)
                })
            })
        {
            return Some(dep_match);
        }
    }
    None
}

pub(crate) fn resolve_rust_import_target_with_rest(
    lang: &str,
    src_pkg: Option<&str>,
    src_mod: &[String],
    target_pkg: Option<&str>,
    target_segments: &[String],
    module_index: &HashMap<(String, String, Vec<String>), usize>,
    pkg_root_file: &HashMap<(String, String), usize>,
    files: &[FileFacts],
) -> Option<(usize, Vec<String>)> {
    match target_pkg {
        Some("crate") => longest_prefix_module_with_rest(
            lang,
            src_pkg?,
            target_segments,
            module_index,
            pkg_root_file,
            files,
        ),
        Some("self") => {
            let mut full = src_mod.to_vec();
            full.extend(target_segments.iter().cloned());
            longest_prefix_module_with_rest(
                lang,
                src_pkg?,
                &full,
                module_index,
                pkg_root_file,
                files,
            )
        }
        Some("super") => {
            let mut full = src_mod.to_vec();
            full.pop();
            let mut rest = target_segments;
            while rest.first().map(String::as_str) == Some("super") {
                full.pop();
                rest = &rest[1..];
            }
            full.extend(rest.iter().cloned());
            longest_prefix_module_with_rest(
                lang,
                src_pkg?,
                &full,
                module_index,
                pkg_root_file,
                files,
            )
        }
        Some(first) => {
            if let Some(pkg) = src_pkg {
                let mut rel_segs = src_mod.to_vec();
                rel_segs.push(first.to_string());
                rel_segs.extend(target_segments.iter().cloned());
                if let Some(found) = longest_nonempty_module_with_rest(lang, pkg, &rel_segs, module_index) {
                    return Some(found);
                }
                if !src_mod.is_empty() {
                    let mut root_segs = vec![first.to_string()];
                    root_segs.extend(target_segments.iter().cloned());
                    if let Some(found) = longest_nonempty_module_with_rest(lang, pkg, &root_segs, module_index) {
                        return Some(found);
                    }
                }
            }
            let norm = normalize_pkg_ident(first);
            longest_prefix_module_with_rest(
                lang,
                &norm,
                target_segments,
                module_index,
                pkg_root_file,
                files,
            )
        }
        None => longest_prefix_module_with_rest(
            lang,
            src_pkg?,
            target_segments,
            module_index,
            pkg_root_file,
            files,
        ),
    }
}

fn longest_nonempty_module_with_rest(
    lang: &str,
    pkg: &str,
    segments: &[String],
    module_index: &HashMap<(String, String, Vec<String>), usize>,
) -> Option<(usize, Vec<String>)> {
    let mut len = segments.len();
    while len > 0 {
        let key = (lang.to_string(), pkg.to_string(), segments[..len].to_vec());
        if let Some(&found) = module_index.get(&key) {
            return Some((found, segments[len..].to_vec()));
        }
        len -= 1;
    }
    None
}

fn longest_prefix_module_with_rest(
    lang: &str,
    pkg: &str,
    segments: &[String],
    module_index: &HashMap<(String, String, Vec<String>), usize>,
    pkg_root_file: &HashMap<(String, String), usize>,
    files: &[FileFacts],
) -> Option<(usize, Vec<String>)> {
    if let Some(found) = longest_nonempty_module_with_rest(lang, pkg, segments, module_index) {
        return Some(found);
    }
    // Only fall back to crate root (`src/lib.rs` or `src/main.rs`) when either:
    // - `segments.len() <= 1` (referencing a crate-root item like `crate::fatal` or `my_crate::Foo`), OR
    // - the root is a library root (`src/lib.rs`, which commonly re-exports nested modules/paths).
    // Never blindly map unresolved deep `crate::missing_mod::Item` paths onto a binary `src/main.rs`!
    let root_idx = module_index
        .get(&(lang.to_string(), pkg.to_string(), Vec::new()))
        .copied()
        .or_else(|| pkg_root_file.get(&(lang.to_string(), pkg.to_string())).copied())?;
    if segments.len() <= 1 || files[root_idx].is_lib_root {
        Some((root_idx, segments.to_vec()))
    } else {
        None
    }
}

/// Canonical context-cone budget check (single source of truth for hub-inheritance
/// deduplication, chain reconstruction, and `core/context-cone-bloat` diagnostics).
pub fn cone_exceeds_budget(cone: &ContextCone, max_files: usize, max_tokens: usize) -> bool {
    cone.reachable_files > max_files || cone.total_prod_tokens > max_tokens
}

pub(crate) struct ConeComputation {
    pub cones: Vec<Option<ContextCone>>,
    /// Per-file deepest next hop in `public_adj` / `private_adj` for O(depth) chain reconstruction.
    pub deepest_next: Vec<usize>,
}

/// Computes exact `reachable_files`, `total_prod_tokens`, and `max_depth` for every non-test file
/// using iterative Tarjan SCC condensation + parallel striped bitset DP over the condensed DAG.
///
/// Semantics:
/// - `public_adj[u]` contains transitive dependencies visible to downstream importers of `u`.
/// - `private_adj[u]` contains encapsulated imports (e.g. Lean 4.22+ `private import` inside a
///   `module`) that contribute to `u`'s own context cone but do NOT propagate past `u`.
/// - Exact on both acyclic and cyclic graphs, runs in O((V + E) * V / 64) with ~150 MB peak RAM
///   even on 130,000+ file repositories.
pub(crate) fn compute_all_context_cones(
    public_adj: &[Vec<usize>],
    private_adj: &[Vec<usize>],
    files: &[FileFacts],
) -> ConeComputation {
    let n = files.len();
    if n == 0 {
        return ConeComputation {
            cones: Vec::new(),
            deepest_next: Vec::new(),
        };
    }

    // 1. Iterative Tarjan SCC on `public_adj` (non-test nodes only).
    // Tarjan naturally emits SCCs in reverse topological order: every cross-SCC edge `s -> t`
    // satisfies `t < s`, so `0..num_sccs` is already a valid bottom-up DP order.
    let mut index = vec![u32::MAX; n];
    let mut lowlink = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut tarjan_stack: Vec<usize> = Vec::new();
    let mut call_stack: Vec<(usize, usize)> = Vec::new();
    let mut scc_id = vec![usize::MAX; n];
    let mut scc_nodes: Vec<Vec<usize>> = Vec::new();
    let mut cur_index = 0u32;

    for start in 0..n {
        if files[start].is_test_file || index[start] != u32::MAX {
            continue;
        }
        index[start] = cur_index;
        lowlink[start] = cur_index;
        cur_index += 1;
        tarjan_stack.push(start);
        on_stack[start] = true;
        call_stack.push((start, 0));

        while let Some((u_ref, edge_pos)) = call_stack.last_mut() {
            let u = *u_ref;
            if *edge_pos < public_adj[u].len() {
                let v = public_adj[u][*edge_pos];
                *edge_pos += 1;
                if files[v].is_test_file {
                    continue;
                }
                if index[v] == u32::MAX {
                    index[v] = cur_index;
                    lowlink[v] = cur_index;
                    cur_index += 1;
                    tarjan_stack.push(v);
                    on_stack[v] = true;
                    call_stack.push((v, 0));
                } else if on_stack[v] {
                    lowlink[u] = lowlink[u].min(index[v]);
                }
            } else {
                call_stack.pop();
                if let Some(&(parent, _)) = call_stack.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[u]);
                }
                if lowlink[u] == index[u] {
                    let sid = scc_nodes.len();
                    let mut members = Vec::new();
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack[w] = false;
                        scc_id[w] = sid;
                        members.push(w);
                        if w == u {
                            break;
                        }
                    }
                    scc_nodes.push(members);
                }
            }
        }
    }

    let num_sccs = scc_nodes.len();
    let mut scc_count = vec![0usize; num_sccs];
    let mut scc_tokens = vec![0usize; num_sccs];
    let mut scc_adj: Vec<Vec<usize>> = vec![Vec::new(); num_sccs];

    for (sid, members) in scc_nodes.iter().enumerate() {
        scc_count[sid] = members.len();
        let mut toks = 0usize;
        for &u in members {
            toks = toks.saturating_add(files[u].prod_tokens);
            for &v in &public_adj[u] {
                if !files[v].is_test_file {
                    let tv = scc_id[v];
                    if tv != sid {
                        scc_adj[sid].push(tv);
                    }
                }
            }
        }
        scc_tokens[sid] = toks;
        scc_adj[sid].sort_unstable();
        scc_adj[sid].dedup();
    }

    // 2. Exact reachability counts & token totals via parallel striped bitset DP.
    // Triangular lower bound (`s >= lo`): because every DAG edge satisfies `t < s`, no SCC `s < lo`
    // can ever reach any target inside `[lo..hi)`.
    const STRIPE_WORDS: usize = 16;
    const STRIPE_BITS: usize = STRIPE_WORDS * 64;
    let num_stripes = num_sccs.div_ceil(STRIPE_BITS);

    let priv_files: Vec<usize> = (0..n)
        .filter(|&u| !files[u].is_test_file && !private_adj[u].is_empty())
        .collect();

    let stripe_results: Vec<(usize, Vec<(usize, usize)>, Vec<(usize, usize)>)> = (0..num_stripes)
        .into_par_iter()
        .map(|stripe_idx| {
            let lo = stripe_idx * STRIPE_BITS;
            let hi = (lo + STRIPE_BITS).min(num_sccs);
            let span = num_sccs - lo;
            let mut bits: Vec<[u64; STRIPE_WORDS]> = vec![[0u64; STRIPE_WORDS]; span];

            for s in lo..num_sccs {
                let row = s - lo;
                if s < hi {
                    let bit = s - lo;
                    bits[row][bit / 64] |= 1u64 << (bit % 64);
                }
                for &t in &scc_adj[s] {
                    if t >= lo {
                        let src = bits[t - lo];
                        let dst = &mut bits[row];
                        for w in 0..STRIPE_WORDS {
                            dst[w] |= src[w];
                        }
                    }
                }
            }

            let mut scc_totals = vec![(0usize, 0usize); span];
            for row in 0..span {
                let mut cnt = 0usize;
                let mut tok = 0usize;
                for w in 0..STRIPE_WORDS {
                    let mut word = bits[row][w];
                    while word != 0 {
                        let tz = word.trailing_zeros() as usize;
                        let target_scc = lo + w * 64 + tz;
                        cnt += scc_count[target_scc];
                        tok = tok.saturating_add(scc_tokens[target_scc]);
                        word &= word - 1;
                    }
                }
                scc_totals[row] = (cnt, tok);
            }

            let mut priv_totals = vec![(0usize, 0usize); priv_files.len()];
            for (pidx, &u) in priv_files.iter().enumerate() {
                let su = scc_id[u];
                let mut combined = if su >= lo {
                    bits[su - lo]
                } else {
                    [0u64; STRIPE_WORDS]
                };
                let mut any_hit = su >= lo;
                for &v in &private_adj[u] {
                    if !files[v].is_test_file {
                        let sv = scc_id[v];
                        if sv >= lo {
                            any_hit = true;
                            let src = bits[sv - lo];
                            for w in 0..STRIPE_WORDS {
                                combined[w] |= src[w];
                            }
                        }
                    }
                }
                if any_hit {
                    let mut cnt = 0usize;
                    let mut tok = 0usize;
                    for w in 0..STRIPE_WORDS {
                        let mut word = combined[w];
                        while word != 0 {
                            let tz = word.trailing_zeros() as usize;
                            let target_scc = lo + w * 64 + tz;
                            cnt += scc_count[target_scc];
                            tok = tok.saturating_add(scc_tokens[target_scc]);
                            word &= word - 1;
                        }
                    }
                    priv_totals[pidx] = (cnt, tok);
                }
            }

            (lo, scc_totals, priv_totals)
        })
        .collect();

    let mut scc_reach_files = vec![0usize; num_sccs];
    let mut scc_reach_tokens = vec![0usize; num_sccs];
    let mut priv_reach_files = vec![0usize; priv_files.len()];
    let mut priv_reach_tokens = vec![0usize; priv_files.len()];

    for (lo, scc_totals, priv_totals) in stripe_results {
        for (offset, (cnt, tok)) in scc_totals.into_iter().enumerate() {
            scc_reach_files[lo + offset] += cnt;
            scc_reach_tokens[lo + offset] = scc_reach_tokens[lo + offset].saturating_add(tok);
        }
        for (pidx, (cnt, tok)) in priv_totals.into_iter().enumerate() {
            priv_reach_files[pidx] += cnt;
            priv_reach_tokens[pidx] = priv_reach_tokens[pidx].saturating_add(tok);
        }
    }

    // 3. Exact max dependency depth & per-file deepest next hop for O(depth) chain reconstruction.
    let mut scc_depth = vec![0usize; num_sccs];
    for s in 0..num_sccs {
        let mut best = 0usize;
        for &t in &scc_adj[s] {
            let cand = scc_depth[t] + 1;
            if cand > best {
                best = cand;
            }
        }
        if best == 0 && scc_count[s] > 1 {
            best = 1;
        }
        scc_depth[s] = best;
    }

    let mut priv_lookup: HashMap<usize, usize> = HashMap::with_capacity(priv_files.len());
    for (pidx, &u) in priv_files.iter().enumerate() {
        priv_lookup.insert(u, pidx);
    }

    let mut cones: Vec<Option<ContextCone>> = vec![None; n];
    let mut deepest_next: Vec<usize> = vec![usize::MAX; n];

    for u in 0..n {
        if files[u].is_test_file {
            continue;
        }
        let su = scc_id[u];
        let (total_visited, total_tokens) = if let Some(&pidx) = priv_lookup.get(&u) {
            (priv_reach_files[pidx], priv_reach_tokens[pidx])
        } else {
            (scc_reach_files[su], scc_reach_tokens[su])
        };

        let mut best_d = 0usize;
        let mut best_next = usize::MAX;
        for &v in public_adj[u].iter().chain(private_adj[u].iter()) {
            if files[v].is_test_file {
                continue;
            }
            let sv = scc_id[v];
            let cand = if sv == su {
                1
            } else {
                scc_depth[sv].saturating_add(1)
            };
            if cand > best_d {
                best_d = cand;
                best_next = v;
            }
        }
        deepest_next[u] = best_next;

        cones[u] = Some(ContextCone {
            reachable_files: total_visited.saturating_sub(1),
            total_prod_tokens: total_tokens,
            max_depth: best_d,
            sample_chain: Vec::new(),
            inherited_from: None,
            downstream_inheritors: 0,
        });
    }

    ConeComputation {
        cones,
        deepest_next,
    }
}

/// Reconstructs one concrete deepest dependency chain starting at `start` in O(depth),
/// invoked lazily only for root-cause hub diagnostics that exceed the context-cone budget.
pub(crate) fn reconstruct_deepest_chain(
    start: usize,
    deepest_next: &[usize],
    files: &[FileFacts],
) -> Vec<String> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = start;
    while cur != usize::MAX && seen.insert(cur) && chain.len() < 64 {
        chain.push(files[cur].rel_path.clone());
        cur = deepest_next[cur];
    }
    chain
}
