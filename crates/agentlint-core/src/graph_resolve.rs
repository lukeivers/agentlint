#![forbid(unsafe_code)]

use crate::graph::{ContextCone, normalize_pkg_ident};
use crate::ir::{FileFacts, PackageManifest};
use std::collections::{HashMap, VecDeque};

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

pub(crate) fn resolve_rust_import_target(
    lang: &str,
    src_pkg: Option<&str>,
    src_mod: &[String],
    target_pkg: Option<&str>,
    target_segments: &[String],
    module_index: &HashMap<(String, String, Vec<String>), usize>,
    pkg_root_file: &HashMap<(String, String), usize>,
) -> Option<usize> {
    match target_pkg {
        Some("crate") => {
            longest_prefix_module(lang, src_pkg?, target_segments, module_index, pkg_root_file)
        }
        Some("self") => {
            let mut full = src_mod.to_vec();
            full.extend(target_segments.iter().cloned());
            longest_prefix_module(lang, src_pkg?, &full, module_index, pkg_root_file)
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
            longest_prefix_module(lang, src_pkg?, &full, module_index, pkg_root_file)
        }
        Some(first) => {
            if let Some(pkg) = src_pkg {
                let mut rel_segs = src_mod.to_vec();
                rel_segs.push(first.to_string());
                rel_segs.extend(target_segments.iter().cloned());
                if let Some(idx) = longest_nonempty_module(lang, pkg, &rel_segs, module_index) {
                    return Some(idx);
                }
                if !src_mod.is_empty() {
                    let mut root_segs = vec![first.to_string()];
                    root_segs.extend(target_segments.iter().cloned());
                    if let Some(idx) = longest_nonempty_module(lang, pkg, &root_segs, module_index) {
                        return Some(idx);
                    }
                }
            }
            let norm = normalize_pkg_ident(first);
            longest_prefix_module(lang, &norm, target_segments, module_index, pkg_root_file)
        }
        None => longest_prefix_module(lang, src_pkg?, target_segments, module_index, pkg_root_file),
    }
}

fn longest_nonempty_module(
    lang: &str,
    pkg: &str,
    segments: &[String],
    module_index: &HashMap<(String, String, Vec<String>), usize>,
) -> Option<usize> {
    let mut len = segments.len();
    while len > 0 {
        let key = (lang.to_string(), pkg.to_string(), segments[..len].to_vec());
        if let Some(&found) = module_index.get(&key) {
            return Some(found);
        }
        len -= 1;
    }
    None
}

fn longest_prefix_module(
    lang: &str,
    pkg: &str,
    segments: &[String],
    module_index: &HashMap<(String, String, Vec<String>), usize>,
    pkg_root_file: &HashMap<(String, String), usize>,
) -> Option<usize> {
    let mut len = segments.len();
    loop {
        let key = (lang.to_string(), pkg.to_string(), segments[..len].to_vec());
        if let Some(&found) = module_index.get(&key) {
            return Some(found);
        }
        if len == 0 {
            break;
        }
        len -= 1;
    }
    pkg_root_file
        .get(&(lang.to_string(), pkg.to_string()))
        .copied()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_context_cone_idx(
    start: usize,
    adj: &[Vec<usize>],
    files: &[FileFacts],
    seen_gen: &mut [u32],
    parent: &mut [usize],
    epoch: u32,
    queue: &mut VecDeque<(usize, usize)>,
    max_files: usize,
    max_tokens: usize,
) -> ContextCone {
    queue.clear();
    seen_gen[start] = epoch;
    parent[start] = usize::MAX;
    queue.push_back((start, 0));

    let mut visited_count = 0usize;
    let mut total_tokens = 0usize;
    let mut max_depth = 0usize;
    let mut deepest = start;

    while let Some((node, depth)) = queue.pop_front() {
        visited_count += 1;
        total_tokens = total_tokens.saturating_add(files[node].prod_tokens);
        if depth > max_depth {
            max_depth = depth;
            deepest = node;
        }
        for &next in &adj[node] {
            if seen_gen[next] != epoch {
                seen_gen[next] = epoch;
                parent[next] = node;
                queue.push_back((next, depth + 1));
            }
        }
    }

    let reachable_files = visited_count.saturating_sub(1);
    let sample_chain = if reachable_files > max_files || total_tokens > max_tokens {
        let mut chain_idxs = Vec::new();
        let mut cur = deepest;
        chain_idxs.push(cur);
        while parent[cur] != usize::MAX {
            cur = parent[cur];
            chain_idxs.push(cur);
        }
        chain_idxs.reverse();
        chain_idxs
            .into_iter()
            .map(|i| files[i].rel_path.clone())
            .collect()
    } else {
        Vec::new()
    };

    ContextCone {
        reachable_files,
        total_prod_tokens: total_tokens,
        max_depth,
        sample_chain,
        inherited_from: None,
        downstream_inheritors: 0,
    }
}
