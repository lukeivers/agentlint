#![forbid(unsafe_code)]

use crate::graph::normalize_pkg_ident;
use crate::graph_resolve::{
    is_relative_js_specifier, resolve_js_package_import, resolve_lean_import,
    resolve_relative_import, resolve_rust_import_target_with_rest,
};
use crate::ir::{FileFacts, ImportFact, PackageManifest, ReexportFact};
use std::collections::{HashMap, HashSet};

/// Per-file re-export and local-dependency metadata enabling sound symbol-level
/// selective resolution through explicit named barrel files.
#[derive(Debug, Clone, Default)]
pub(crate) struct BarrelInfo {
    /// True if the file contains any wildcard re-export (`export * from`, `pub use ...::*`).
    pub has_wildcard_reexport: bool,
    /// Map of `exported_name -> Vec<(target_file_idx, original_name_in_target)>`.
    pub explicit_reexports: HashMap<String, Vec<(usize, String)>>,
    /// All resolved target files referenced by wildcard re-exports.
    pub wildcard_targets: Vec<usize>,
    /// All resolved target files referenced by explicit named re-exports.
    pub explicit_targets: Vec<usize>,
    /// Non-reexport runtime/type imports of this file (always preserved for soundness).
    pub local_deps: Vec<usize>,
    /// True when the file is a pure explicit named re-export manifest:
    /// no wildcard re-exports, at least one explicit re-export, no local runtime deps,
    /// and no local function/impl bodies.
    pub is_pure_explicit_barrel: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedImport {
    pub target_idx: usize,
    pub imported_symbols: Vec<String>,
    pub is_wildcard: bool,
    pub is_reexport: bool,
    pub is_private_import: bool,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_import_fact(
    file: &FileFacts,
    imp: &ImportFact,
    src_pkg: Option<&str>,
    packages: &[PackageManifest],
    file_by_path: &HashMap<String, usize>,
    module_index: &HashMap<(String, String, Vec<String>), usize>,
    lean_module_index: &HashMap<Vec<String>, Vec<usize>>,
    pkg_root_file: &HashMap<(String, String), usize>,
    files: &[FileFacts],
) -> Option<ResolvedImport> {
    if is_relative_js_specifier(&imp.raw_path) {
        let target_idx = resolve_relative_import(&file.rel_path, &imp.raw_path, file_by_path)?;
        return Some(ResolvedImport {
            target_idx,
            imported_symbols: imp.imported_symbols.clone(),
            is_wildcard: imp.is_wildcard,
            is_reexport: imp.is_reexport,
            is_private_import: imp.is_private_import,
        });
    }
    if file.language == "js" {
        let target_idx = resolve_js_package_import(
            imp.target_package.as_deref(),
            &imp.raw_path,
            packages,
            file_by_path,
            pkg_root_file,
        )?;
        return Some(ResolvedImport {
            target_idx,
            imported_symbols: imp.imported_symbols.clone(),
            is_wildcard: imp.is_wildcard,
            is_reexport: imp.is_reexport,
            is_private_import: imp.is_private_import,
        });
    }
    if file.language == "lean" {
        let target_idx = resolve_lean_import(
            file.package.as_deref(),
            &imp.target_segments,
            lean_module_index,
            packages,
            files,
        )?;
        return Some(ResolvedImport {
            target_idx,
            imported_symbols: imp.imported_symbols.clone(),
            is_wildcard: imp.is_wildcard,
            is_reexport: imp.is_reexport,
            is_private_import: imp.is_private_import,
        });
    }

    let (target_idx, trailing) = resolve_rust_import_target_with_rest(
        &file.language,
        src_pkg,
        &file.module_segments,
        imp.target_package.as_deref(),
        &imp.target_segments,
        module_index,
        pkg_root_file,
        files,
    )?;
    // For Rust `use crate::foo::Bar`, if `foo` matched `src/foo/mod.rs` and `Bar` was the
    // trailing symbol segment (not consumed by a submodule file), treat `Bar` as the selective symbol!
    let imported_symbols = if !imp.imported_symbols.is_empty() {
        imp.imported_symbols.clone()
    } else if !imp.is_wildcard && trailing.len() == 1 {
        trailing
    } else {
        Vec::new()
    };
    Some(ResolvedImport {
        target_idx,
        imported_symbols,
        is_wildcard: imp.is_wildcard,
        is_reexport: imp.is_reexport,
        is_private_import: imp.is_private_import,
    })
}

#[allow(clippy::too_many_arguments)]
fn resolve_reexport_target(
    file: &FileFacts,
    re: &ReexportFact,
    src_pkg: Option<&str>,
    packages: &[PackageManifest],
    file_by_path: &HashMap<String, usize>,
    module_index: &HashMap<(String, String, Vec<String>), usize>,
    lean_module_index: &HashMap<Vec<String>, Vec<usize>>,
    pkg_root_file: &HashMap<(String, String), usize>,
    files: &[FileFacts],
) -> Option<(usize, Vec<String>)> {
    if is_relative_js_specifier(&re.source_path) {
        let idx = resolve_relative_import(&file.rel_path, &re.source_path, file_by_path)?;
        return Some((idx, Vec::new()));
    }
    if file.language == "js" {
        let idx = resolve_js_package_import(
            re.target_package.as_deref(),
            &re.source_path,
            packages,
            file_by_path,
            pkg_root_file,
        )?;
        return Some((idx, Vec::new()));
    }
    if file.language == "lean" {
        let idx = resolve_lean_import(
            file.package.as_deref(),
            &re.target_segments,
            lean_module_index,
            packages,
            files,
        )?;
        return Some((idx, Vec::new()));
    }
    resolve_rust_import_target_with_rest(
        &file.language,
        src_pkg,
        &file.module_segments,
        re.target_package.as_deref(),
        &re.target_segments,
        module_index,
        pkg_root_file,
        files,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_barrel_table(
    files: &[FileFacts],
    packages: &[PackageManifest],
    file_by_path: &HashMap<String, usize>,
    module_index: &HashMap<(String, String, Vec<String>), usize>,
    lean_module_index: &HashMap<Vec<String>, Vec<usize>>,
    pkg_root_file: &HashMap<(String, String), usize>,
) -> (Vec<BarrelInfo>, Vec<Vec<ResolvedImport>>) {
    let n = files.len();
    let mut barrels = vec![BarrelInfo::default(); n];
    let mut resolved_imports = vec![Vec::new(); n];

    for (src_idx, file) in files.iter().enumerate() {
        if file.is_test_file {
            continue;
        }
        let src_pkg = file.package.as_deref().map(normalize_pkg_ident);
        let mut local_seen: HashSet<usize> = HashSet::new();
        let mut wc_seen: HashSet<usize> = HashSet::new();
        let mut exp_seen: HashSet<usize> = HashSet::new();

        for imp in &file.imports {
            if imp.in_test {
                continue;
            }
            if let Some(res) = resolve_import_fact(
                file,
                imp,
                src_pkg.as_deref(),
                packages,
                file_by_path,
                module_index,
                lean_module_index,
                pkg_root_file,
                files,
            ) && res.target_idx != src_idx
                && !files[res.target_idx].is_test_file
            {
                if !res.is_reexport && local_seen.insert(res.target_idx) {
                    barrels[src_idx].local_deps.push(res.target_idx);
                }
                resolved_imports[src_idx].push(res);
            }
        }

        for re in &file.reexports {
            if re.is_wildcard {
                barrels[src_idx].has_wildcard_reexport = true;
            }
            let Some((target_idx, trailing)) = resolve_reexport_target(
                file,
                re,
                src_pkg.as_deref(),
                packages,
                file_by_path,
                module_index,
                lean_module_index,
                pkg_root_file,
                files,
            ) else {
                continue;
            };
            if target_idx == src_idx || files[target_idx].is_test_file {
                continue;
            }
            if re.is_wildcard {
                if wc_seen.insert(target_idx) {
                    barrels[src_idx].wildcard_targets.push(target_idx);
                }
            } else {
                if exp_seen.insert(target_idx) {
                    barrels[src_idx].explicit_targets.push(target_idx);
                }
                if !re.exported_symbols.is_empty() {
                    for (exp_name, orig_name) in &re.exported_symbols {
                        barrels[src_idx]
                            .explicit_reexports
                            .entry(exp_name.clone())
                            .or_default()
                            .push((target_idx, orig_name.clone()));
                    }
                } else if trailing.len() == 1 {
                    let sym = trailing[0].clone();
                    barrels[src_idx]
                        .explicit_reexports
                        .entry(sym.clone())
                        .or_default()
                        .push((target_idx, sym));
                }
            }
        }

        let b = &mut barrels[src_idx];
        let has_local_logic = file.functions.iter().any(|f| !f.in_test)
            || file.impls.iter().any(|i| !i.in_test)
            || file.enums.iter().any(|e| !e.in_test)
            || file.structs.iter().any(|s| !s.in_test);
        b.is_pure_explicit_barrel = !b.has_wildcard_reexport
            && !b.explicit_reexports.is_empty()
            && b.local_deps.is_empty()
            && !has_local_logic;
    }

    (barrels, resolved_imports)
}

/// Resolves a selective named import `(barrel_idx, symbol_name)` across chained
/// explicit barrels into the exact defining target file(s) plus any local runtime
/// dependencies (and conservative wildcard fallback targets if any barrel in the
/// chain uses `export *` and doesn't explicitly list the symbol).
pub(crate) fn resolve_selective_symbol(
    start_barrel: usize,
    symbol: &str,
    barrels: &[BarrelInfo],
    out_targets: &mut Vec<usize>,
) {
    let mut stack: Vec<(usize, String)> = vec![(start_barrel, symbol.to_string())];
    let mut visited: HashSet<(usize, String)> = HashSet::new();

    while let Some((cur, sym)) = stack.pop() {
        if !visited.insert((cur, sym.clone())) || visited.len() > 64 {
            continue;
        }
        let info = &barrels[cur];
        // Always include local non-reexport runtime deps of any barrel hop for soundness.
        for &ld in &info.local_deps {
            out_targets.push(ld);
        }

        if let Some(entries) = info.explicit_reexports.get(&sym) {
            for (next_idx, orig_name) in entries {
                if !barrels[*next_idx].explicit_reexports.is_empty() {
                    stack.push((*next_idx, orig_name.clone()));
                } else {
                    out_targets.push(*next_idx);
                }
            }
        } else if info.has_wildcard_reexport {
            // Unmapped symbol on a barrel that has `export *` -> conservatively traverse all wildcards!
            for &wt in &info.wildcard_targets {
                out_targets.push(wt);
            }
        } else {
            // Symbol is defined directly in `cur` itself (and `cur` has no wildcard re-exports).
            // Since `adj[cur]` excludes explicit named re-export forwarding edges, adding `cur`
            // counts `cur`'s own tokens and local runtime deps without dragging unrelated re-exports.
            out_targets.push(cur);
        }
    }
}

/// Expands a non-selective (wildcard / namespace / whole-module) import of `target`
/// by including `target` itself AND transitively all files it re-exports.
pub(crate) fn expand_full_barrel_targets(
    start: usize,
    barrels: &[BarrelInfo],
    out_targets: &mut Vec<usize>,
) {
    let mut stack = vec![start];
    let mut visited: HashSet<usize> = HashSet::new();
    while let Some(cur) = stack.pop() {
        if !visited.insert(cur) {
            continue;
        }
        out_targets.push(cur);
        let info = &barrels[cur];
        for &t in &info.wildcard_targets {
            if !visited.contains(&t) {
                stack.push(t);
            }
        }
        for &t in &info.explicit_targets {
            if !visited.contains(&t) {
                stack.push(t);
            }
        }
    }
}
