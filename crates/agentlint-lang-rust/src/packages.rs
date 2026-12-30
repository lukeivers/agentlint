#![forbid(unsafe_code)]

use agentlint_core::ir::PackageManifest;
use agentlint_core::walk::{WalkedFile, rel_path_utf8};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
struct WorkspaceDepInfo {
    real_package: String,
    is_internal: bool,
}

/// Discovers Cargo crates strictly from the engine's unified walked file list
/// (preserving identical `.gitignore`, `workspace.exclude`, and no-symlink guarantees).
pub fn discover_rust_packages(
    root: &Path,
    walked_files: &[WalkedFile],
) -> Result<Vec<PackageManifest>, String> {
    let cargo_files: Vec<&WalkedFile> = walked_files
        .iter()
        .filter(|wf| wf.file_name == "Cargo.toml")
        .collect();

    // Parse all `[workspace.dependencies]` tables by workspace directory so nested workspaces
    // resolve against their nearest enclosing workspace manifest!
    let mut workspace_deps_by_dir: HashMap<PathBuf, HashMap<String, WorkspaceDepInfo>> =
        HashMap::new();
    let mut parsed_docs: Vec<(&WalkedFile, toml::Value)> = Vec::new();

    for wf in &cargo_files {
        let raw = fs::read_to_string(&wf.abs_path)
            .map_err(|e| format!("failed to read `{}`: {e}", wf.rel_path))?;
        let Ok(doc) = raw.parse::<toml::Value>() else {
            continue;
        };
        if let Some(ws_deps) = doc
            .get("workspace")
            .and_then(|w| w.get("dependencies"))
            .and_then(toml::Value::as_table)
            && let Some(dir) = wf.abs_path.parent()
        {
            let mut map = HashMap::new();
            for (alias, val) in ws_deps {
                let real_package = val
                    .as_table()
                    .and_then(|t| t.get("package"))
                    .and_then(toml::Value::as_str)
                    .unwrap_or(alias)
                    .to_string();
                let is_internal = val.as_table().is_some_and(|tbl| {
                    tbl.contains_key("path")
                        && !tbl.contains_key("registry")
                        && !tbl.contains_key("git")
                });
                map.insert(
                    alias.clone(),
                    WorkspaceDepInfo {
                        real_package,
                        is_internal,
                    },
                );
            }
            workspace_deps_by_dir.insert(dir.to_path_buf(), map);
        }
        parsed_docs.push((wf, doc));
    }

    let mut manifests = Vec::new();
    for (wf, doc) in parsed_docs {
        let Some(pkg_tbl) = doc.get("package").and_then(toml::Value::as_table) else {
            continue;
        };
        let Some(name) = pkg_tbl.get("name").and_then(toml::Value::as_str) else {
            continue;
        };

        let nearest_ws = find_nearest_workspace_deps(wf.abs_path.parent(), root, &workspace_deps_by_dir);

        let mut internal_deps = Vec::new();
        let mut external_deps = Vec::new();

        // Collect all dependency tables: top-level AND `[target.<cfg>.*-dependencies]`!
        let mut dep_tables: Vec<&toml::map::Map<String, toml::Value>> = Vec::new();
        for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if let Some(deps) = doc.get(section).and_then(toml::Value::as_table) {
                dep_tables.push(deps);
            }
        }
        if let Some(target_tbl) = doc.get("target").and_then(toml::Value::as_table) {
            for cfg_val in target_tbl.values() {
                if let Some(cfg_tbl) = cfg_val.as_table() {
                    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                        if let Some(deps) = cfg_tbl.get(section).and_then(toml::Value::as_table) {
                            dep_tables.push(deps);
                        }
                    }
                }
            }
        }

        for deps in dep_tables {
            for (dep_key, val) in deps {
                let (real_name, is_internal) = classify_dep(dep_key, val, nearest_ws);
                if is_internal {
                    if !internal_deps.contains(&real_name) {
                        internal_deps.push(real_name);
                    }
                } else if !external_deps.contains(&real_name) {
                    external_deps.push(real_name);
                }
            }
        }
        internal_deps.sort();
        external_deps.sort();

        let root_dir = wf
            .abs_path
            .parent()
            .and_then(|p| rel_path_utf8(root, p).ok())
            .unwrap_or_default();

        // Capture explicit `[lib].path` or first `[[bin]].path` from Cargo.toml so crates with
        // custom source roots (e.g. `path = "main.rs"` at crate root) map cleanly.
        let entry_file = doc
            .get("lib")
            .and_then(toml::Value::as_table)
            .and_then(|t| t.get("path"))
            .and_then(toml::Value::as_str)
            .or_else(|| {
                doc.get("bin")
                    .and_then(toml::Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(toml::Value::as_table)
                    .and_then(|t| t.get("path"))
                    .and_then(toml::Value::as_str)
            })
            .map(str::to_string);

        manifests.push(PackageManifest {
            name: name.to_string(),
            manifest_path: wf.rel_path.clone(),
            root_dir,
            language: "rust".into(),
            entry_file,
            exported_entries: Vec::new(),
            internal_deps,
            external_deps,
        });
    }

    Ok(manifests)
}

fn find_nearest_workspace_deps<'a>(
    start_dir: Option<&Path>,
    root: &Path,
    map: &'a HashMap<PathBuf, HashMap<String, WorkspaceDepInfo>>,
) -> Option<&'a HashMap<String, WorkspaceDepInfo>> {
    let mut cur = start_dir?;
    loop {
        if let Some(ws) = map.get(cur) {
            return Some(ws);
        }
        if cur == root {
            break;
        }
        cur = cur.parent()?;
    }
    None
}

fn classify_dep(
    dep_key: &str,
    val: &toml::Value,
    nearest_ws: Option<&HashMap<String, WorkspaceDepInfo>>,
) -> (String, bool) {
    match val {
        toml::Value::Table(t) => {
            let explicit_pkg = t.get("package").and_then(toml::Value::as_str);
            if t.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
                let lookup_key = explicit_pkg.unwrap_or(dep_key);
                if let Some(info) = nearest_ws.and_then(|m| m.get(lookup_key)) {
                    return (
                        explicit_pkg
                            .map(str::to_string)
                            .unwrap_or_else(|| info.real_package.clone()),
                        info.is_internal,
                    );
                }
                return (lookup_key.to_string(), false);
            }
            let real_name = explicit_pkg.unwrap_or(dep_key).to_string();
            let is_internal = t.contains_key("path")
                && !t.contains_key("registry")
                && !t.contains_key("git");
            (real_name, is_internal)
        }
        _ => (dep_key.to_string(), false),
    }
}
