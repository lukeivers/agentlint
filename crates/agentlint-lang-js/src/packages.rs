#![forbid(unsafe_code)]

use agentlint_core::ir::PackageManifest;
use agentlint_core::walk::{WalkedFile, rel_path_utf8};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// Discovers JS/TS `package.json` manifests strictly from the engine's unified walked file list
/// (respecting `.gitignore`, `workspace.exclude`, and no-symlink policy), and classifies sibling
/// workspace packages as internal even under npm/Yarn classic `"*"` or `"^1.0.0"` specifiers!
pub fn discover_js_packages(
    root: &Path,
    walked_files: &[WalkedFile],
) -> Result<Vec<PackageManifest>, String> {
    let pkg_files: Vec<&WalkedFile> = walked_files
        .iter()
        .filter(|wf| wf.file_name == "package.json")
        .collect();

    // Pass 1: parse all package.json docs and collect every workspace package name.
    let mut parsed: Vec<(&WalkedFile, String, serde_json::Value)> = Vec::new();
    let mut workspace_pkg_names: HashSet<String> = HashSet::new();

    for wf in pkg_files {
        let raw = fs::read_to_string(&wf.abs_path)
            .map_err(|e| format!("failed to read `{}`: {e}", wf.rel_path))?;
        let Ok(doc) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let name = doc
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        if let Some(ref n) = name {
            workspace_pkg_names.insert(n.clone());
        }
        parsed.push((wf, name.unwrap_or_else(|| "root".to_string()), doc));
    }

    // Pass 2: classify internal vs external deps across all 4 npm dependency sections.
    let mut manifests = Vec::new();
    for (wf, name, doc) in parsed {
        let mut internal_deps = Vec::new();
        let mut external_deps = Vec::new();

        for section in [
            "dependencies",
            "devDependencies",
            "peerDependencies",
            "optionalDependencies",
        ] {
            if let Some(obj) = doc.get(section).and_then(serde_json::Value::as_object) {
                for (dep, ver) in obj {
                    let ver_s = ver.as_str().unwrap_or("");
                    let is_internal = ver_s.starts_with("workspace:")
                        || ver_s.starts_with("file:")
                        || ver_s.starts_with("link:")
                        || workspace_pkg_names.contains(dep);
                    if is_internal {
                        if !internal_deps.contains(dep) {
                            internal_deps.push(dep.clone());
                        }
                    } else if !external_deps.contains(dep) {
                        external_deps.push(dep.clone());
                    }
                }
            }
        }
        internal_deps.sort();
        external_deps.sort();

        let entry_file = extract_package_entry(&doc);
        let exported_entries = extract_all_exported_entries(&doc);
        let root_dir = wf
            .abs_path
            .parent()
            .and_then(|p| rel_path_utf8(root, p).ok())
            .unwrap_or_default();

        manifests.push(PackageManifest {
            name,
            manifest_path: wf.rel_path.clone(),
            root_dir,
            language: "js".into(),
            entry_file,
            exported_entries,
            internal_deps,
            external_deps,
        });
    }

    Ok(manifests)
}

fn collect_json_strings(val: &serde_json::Value, out: &mut Vec<String>) {
    match val {
        serde_json::Value::String(s) => {
            if !s.is_empty() && !out.contains(s) {
                out.push(s.clone());
            }
        }
        serde_json::Value::Array(arr) => {
            for v in arr {
                collect_json_strings(v, out);
            }
        }
        serde_json::Value::Object(map) => {
            for v in map.values() {
                collect_json_strings(v, out);
            }
        }
        _ => {}
    }
}

fn extract_all_exported_entries(doc: &serde_json::Value) -> Vec<String> {
    let mut raw = Vec::new();
    for key in ["exports", "bin", "module", "main", "types"] {
        if let Some(v) = doc.get(key) {
            collect_json_strings(v, &mut raw);
        }
    }
    raw
}

fn extract_package_entry(doc: &serde_json::Value) -> Option<String> {
    if let Some(exports) = doc.get("exports") {
        if let Some(s) = exports.as_str() {
            return Some(s.to_string());
        }
        if let Some(root_exp) = exports.get(".") {
            if let Some(s) = root_exp.as_str() {
                return Some(s.to_string());
            }
            for key in ["types", "import", "default", "require"] {
                if let Some(s) = root_exp.get(key).and_then(serde_json::Value::as_str) {
                    return Some(s.to_string());
                }
            }
        }
    }
    for key in ["module", "main"] {
        if let Some(s) = doc.get(key).and_then(serde_json::Value::as_str) {
            return Some(s.to_string());
        }
    }
    None
}
