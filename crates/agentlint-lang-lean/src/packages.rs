#![forbid(unsafe_code)]

use crate::lakefile_lean::parse_lakefile_lean;
use agentlint_core::ir::PackageManifest;
use agentlint_core::walk::{WalkedFile, rel_path_utf8};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct LakeOptionsSummary {
    /// Explicit `autoImplicit` setting if configured (`Some(false)` = safe, `Some(true)` = unsafe).
    pub auto_implicit: Option<bool>,
    /// True if `linter.all = false` is set.
    pub linter_all_disabled: bool,
    /// Explicit `maxHeartbeats` value if set (`0` means unlimited).
    pub max_heartbeats: Option<u64>,
    /// Explicit `synthInstance.maxHeartbeats` value if set (`0` means unlimited).
    pub synth_max_heartbeats: Option<u64>,
    /// Any `-j<N>` thread-count flags in `weakLeanArgs` / `moreLeanArgs` that oversubscribe Lake `-j`.
    pub nested_thread_args: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct LakeLibSpec {
    pub name: String,
    pub src_dir: Option<String>,
    pub roots: Vec<String>,
    pub auto_implicit_disabled: bool,
    pub options: LakeOptionsSummary,
}

#[derive(Debug, Clone)]
pub struct LakeExeSpec {
    pub name: String,
    pub src_dir: Option<String>,
    pub root: String,
}

#[derive(Debug, Clone)]
pub struct LakePackageInfo {
    pub name: String,
    pub manifest_path: String,
    pub root_dir: String,
    pub src_dir: Option<String>,
    pub libs: Vec<LakeLibSpec>,
    pub exes: Vec<LakeExeSpec>,
    pub internal_deps: Vec<String>,
    pub external_deps: Vec<String>,
    pub auto_implicit_disabled: bool,
    pub options: LakeOptionsSummary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolchainStatus {
    Missing,
    Pinned(String),
    Unpinned(String),
}

/// Discovers Lake projects (`lakefile.toml` and `lakefile.lean`) strictly from the engine's
/// unified walked file list, returning both full `LakePackageInfo` metadata and core `PackageManifest`s.
pub fn discover_lake_packages(
    root: &Path,
    walked_files: &[WalkedFile],
) -> Result<(Vec<LakePackageInfo>, Vec<PackageManifest>), String> {
    let toml_dirs: HashSet<String> = walked_files
        .iter()
        .filter(|wf| wf.file_name == "lakefile.toml")
        .map(|wf| dir_of(&wf.rel_path).to_string())
        .collect();

    let mut raw_pkgs: Vec<LakePackageInfo> = Vec::new();
    let mut workspace_names: HashSet<String> = HashSet::new();

    for wf in walked_files {
        let is_toml = wf.file_name == "lakefile.toml";
        let is_lean = wf.file_name == "lakefile.lean";
        if !is_toml && !is_lean {
            continue;
        }
        let dir = dir_of(&wf.rel_path);
        if is_lean && toml_dirs.contains(dir) {
            continue;
        }

        let raw = fs::read_to_string(&wf.abs_path)
            .map_err(|e| format!("failed to read `{}`: {e}", wf.rel_path))?;
        let root_dir = wf
            .abs_path
            .parent()
            .and_then(|p| rel_path_utf8(root, p).ok())
            .unwrap_or_default();
        let fallback_name = wf
            .abs_path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("root")
            .to_string();

        let info = if is_toml {
            parse_lakefile_toml(&raw, &wf.rel_path, &root_dir, &fallback_name)
        } else {
            parse_lakefile_lean(&raw, &wf.rel_path, &root_dir, &fallback_name)
        };
        workspace_names.insert(info.name.clone());
        raw_pkgs.push(info);
    }

    // Pass 2: promote any dep whose name matches a sibling workspace Lake package to `internal_deps`.
    for pkg in &mut raw_pkgs {
        let mut promoted = Vec::new();
        pkg.external_deps.retain(|d| {
            if workspace_names.contains(d) {
                promoted.push(d.clone());
                false
            } else {
                true
            }
        });
        for p in promoted {
            if !pkg.internal_deps.contains(&p) {
                pkg.internal_deps.push(p);
            }
        }
        pkg.internal_deps.sort();
        pkg.external_deps.sort();
    }

    raw_pkgs.sort_by(|a, b| {
        b.root_dir
            .len()
            .cmp(&a.root_dir.len())
            .then(a.name.cmp(&b.name))
    });

    let manifests = raw_pkgs
        .iter()
        .map(|p| PackageManifest {
            name: p.name.clone(),
            manifest_path: p.manifest_path.clone(),
            root_dir: p.root_dir.clone(),
            language: "lean".into(),
            entry_file: derive_package_entry(p),
            exported_entries: Vec::new(),
            internal_deps: p.internal_deps.clone(),
            external_deps: p.external_deps.clone(),
        })
        .collect();

    Ok((raw_pkgs, manifests))
}

fn dir_of(rel_path: &str) -> &str {
    rel_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

pub(crate) fn normalize_src_dir(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches("./").trim_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn derive_package_entry(pkg: &LakePackageInfo) -> Option<String> {
    if let Some(lib) = pkg.libs.first() {
        let root_mod = lib.roots.first().unwrap_or(&lib.name);
        let rel = format!("{}.lean", root_mod.replace('.', "/"));
        let src = lib.src_dir.as_deref().or(pkg.src_dir.as_deref());
        return Some(match src {
            Some(s) => format!("{s}/{rel}"),
            None => rel,
        });
    }
    if let Some(exe) = pkg.exes.first() {
        let rel = format!("{}.lean", exe.root.replace('.', "/"));
        let src = exe.src_dir.as_deref().or(pkg.src_dir.as_deref());
        return Some(match src {
            Some(s) => format!("{s}/{rel}"),
            None => rel,
        });
    }
    None
}

/// Computes `(module_segments, is_lib_root, is_entrypoint)` for a Lean file using discovered
/// Lake package `srcDir` / `lean_lib` / `lean_exe` configuration.
pub fn resolve_lean_file_layout(
    rel_path: &str,
    pkgs: &[LakePackageInfo],
) -> (Vec<String>, bool, bool) {
    if rel_path == "lakefile.lean" || rel_path.ends_with("/lakefile.lean") {
        return (Vec::new(), false, false);
    }

    let owning = pkgs.iter().find(|p| {
        if p.root_dir.is_empty() {
            true
        } else {
            rel_path.starts_with(&format!("{}/", p.root_dir))
        }
    });

    let sub_rel = match owning {
        Some(pkg) if !pkg.root_dir.is_empty() => rel_path
            .strip_prefix(&format!("{}/", pkg.root_dir))
            .unwrap_or(rel_path),
        _ => rel_path,
    };

    let Some(no_ext) = sub_rel.strip_suffix(".lean") else {
        return (Vec::new(), false, false);
    };

    let stripped = match owning {
        Some(pkg) => strip_lake_src_dir(no_ext, pkg),
        None => no_ext,
    };

    let segs: Vec<String> = stripped
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let dotted = segs.join(".");

    let mut is_lib_root = false;
    let mut is_entrypoint = false;
    if let Some(pkg) = owning {
        if pkg
            .libs
            .iter()
            .any(|l| l.roots.iter().any(|r| r == &dotted) || l.name == dotted)
        {
            is_lib_root = true;
        }
        if pkg.exes.iter().any(|e| e.root == dotted) {
            is_entrypoint = true;
        }
    }

    (segs, is_lib_root, is_entrypoint)
}

fn strip_lake_src_dir<'a>(no_ext: &'a str, pkg: &LakePackageInfo) -> &'a str {
    for lib in &pkg.libs {
        if let Some(ref sd) = lib.src_dir
            && let Some(rest) = no_ext.strip_prefix(&format!("{sd}/"))
        {
            return rest;
        }
    }
    for exe in &pkg.exes {
        if let Some(ref sd) = exe.src_dir
            && let Some(rest) = no_ext.strip_prefix(&format!("{sd}/"))
        {
            return rest;
        }
    }
    if let Some(ref sd) = pkg.src_dir
        && let Some(rest) = no_ext.strip_prefix(&format!("{sd}/"))
    {
        return rest;
    }
    no_ext
}

/// Inspects a package's sibling `lean-toolchain` file to verify whether the Lean toolchain is pinned.
pub fn inspect_lean_toolchain(pkg_root_abs: &Path) -> ToolchainStatus {
    let tc_path = pkg_root_abs.join("lean-toolchain");
    let Ok(raw) = fs::read_to_string(&tc_path) else {
        return ToolchainStatus::Missing;
    };
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if line.is_empty() {
        return ToolchainStatus::Unpinned("(empty)".into());
    }
    let channel = line.rsplit_once(':').map(|(_, c)| c).unwrap_or(line).trim();
    let lower = channel.to_ascii_lowercase();
    let is_unpinned = matches!(
        lower.as_str(),
        "stable" | "nightly" | "master" | "main" | "latest" | "beta" | "rc" | "head"
    ) || lower.ends_with("/stable")
        || lower.ends_with("/nightly")
        || lower.ends_with("/master")
        || lower.ends_with("/main");

    if is_unpinned {
        ToolchainStatus::Unpinned(line.to_string())
    } else {
        ToolchainStatus::Pinned(line.to_string())
    }
}

fn parse_lakefile_toml(
    raw: &str,
    manifest_path: &str,
    root_dir: &str,
    fallback_name: &str,
) -> LakePackageInfo {
    let Ok(doc) = raw.parse::<toml::Value>() else {
        return LakePackageInfo {
            name: fallback_name.to_string(),
            manifest_path: manifest_path.to_string(),
            root_dir: root_dir.to_string(),
            src_dir: None,
            libs: Vec::new(),
            exes: Vec::new(),
            internal_deps: Vec::new(),
            external_deps: Vec::new(),
            auto_implicit_disabled: false,
            options: LakeOptionsSummary::default(),
        };
    };

    let name = doc
        .get("name")
        .and_then(toml::Value::as_str)
        .unwrap_or(fallback_name)
        .to_string();
    let src_dir = doc
        .get("srcDir")
        .and_then(toml::Value::as_str)
        .and_then(normalize_src_dir);

    let pkg_options = parse_toml_lake_options(&doc);
    let mut auto_implicit_disabled = pkg_options.auto_implicit == Some(false);

    let mut libs = Vec::new();
    if let Some(arr) = doc.get("lean_lib").and_then(toml::Value::as_array) {
        for entry in arr {
            if let Some(lib_name) = entry.get("name").and_then(toml::Value::as_str) {
                let lib_src = entry
                    .get("srcDir")
                    .and_then(toml::Value::as_str)
                    .and_then(normalize_src_dir);
                let mut roots: Vec<String> = entry
                    .get("roots")
                    .and_then(toml::Value::as_array)
                    .map(|r| {
                        r.iter()
                            .filter_map(toml::Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if roots.is_empty() {
                    roots.push(lib_name.to_string());
                }
                let lib_opts = parse_toml_lake_options(entry);
                let lib_auto_off = lib_opts.auto_implicit == Some(false);
                libs.push(LakeLibSpec {
                    name: lib_name.to_string(),
                    src_dir: lib_src,
                    roots,
                    auto_implicit_disabled: lib_auto_off,
                    options: lib_opts,
                });
            }
        }
    }

    if !auto_implicit_disabled && !libs.is_empty() && libs.iter().all(|l| l.auto_implicit_disabled)
    {
        auto_implicit_disabled = true;
    }

    let mut exes = Vec::new();
    if let Some(arr) = doc.get("lean_exe").and_then(toml::Value::as_array) {
        for entry in arr {
            if let Some(exe_name) = entry.get("name").and_then(toml::Value::as_str) {
                let exe_src = entry
                    .get("srcDir")
                    .and_then(toml::Value::as_str)
                    .and_then(normalize_src_dir);
                let exe_root = entry
                    .get("root")
                    .and_then(toml::Value::as_str)
                    .unwrap_or(exe_name)
                    .to_string();
                exes.push(LakeExeSpec {
                    name: exe_name.to_string(),
                    src_dir: exe_src,
                    root: exe_root,
                });
            }
        }
    }

    let mut internal_deps = Vec::new();
    let mut external_deps = Vec::new();
    if let Some(arr) = doc.get("require").and_then(toml::Value::as_array) {
        for entry in arr {
            if let Some(dep_name) = entry.get("name").and_then(toml::Value::as_str) {
                let is_local_path = entry.get("path").and_then(toml::Value::as_str).is_some();
                if is_local_path {
                    if !internal_deps.contains(&dep_name.to_string()) {
                        internal_deps.push(dep_name.to_string());
                    }
                } else if !external_deps.contains(&dep_name.to_string()) {
                    external_deps.push(dep_name.to_string());
                }
            }
        }
    }

    LakePackageInfo {
        name,
        manifest_path: manifest_path.to_string(),
        root_dir: root_dir.to_string(),
        src_dir,
        libs,
        exes,
        internal_deps,
        external_deps,
        auto_implicit_disabled,
        options: pkg_options,
    }
}

/// Parses Lake `leanOptions` (supporting BOTH `[leanOptions]` TOML table syntax AND
/// `leanOptions = [{name = "...", value = ...}]` array-of-tables syntax), plus `moreLeanArgs`
/// and `weakLeanArgs`.
fn parse_toml_lake_options(table: &toml::Value) -> LakeOptionsSummary {
    let mut out = LakeOptionsSummary::default();

    let mut record_kv = |name: &str, val: &toml::Value| match name {
        "autoImplicit" => {
            if let Some(b) = val.as_bool() {
                out.auto_implicit = Some(b);
            }
        }
        "linter.all" => {
            if val.as_bool() == Some(false) {
                out.linter_all_disabled = true;
            }
        }
        "maxHeartbeats" => {
            if let Some(n) = val.as_integer().and_then(|v| u64::try_from(v).ok()) {
                out.max_heartbeats = Some(n);
            }
        }
        "synthInstance.maxHeartbeats" => {
            if let Some(n) = val.as_integer().and_then(|v| u64::try_from(v).ok()) {
                out.synth_max_heartbeats = Some(n);
            }
        }
        _ => {}
    };

    if let Some(opts) = table.get("leanOptions") {
        if let Some(map) = opts.as_table() {
            for (k, v) in map {
                // Handle nested dotted tables like `[leanOptions.linter]\nall = false`
                if let Some(sub) = v.as_table() {
                    for (sk, sv) in sub {
                        record_kv(&format!("{k}.{sk}"), sv);
                    }
                } else {
                    record_kv(k, v);
                }
            }
        } else if let Some(arr) = opts.as_array() {
            for item in arr {
                if let Some(name) = item.get("name").and_then(toml::Value::as_str)
                    && let Some(val) = item.get("value")
                {
                    record_kv(name, val);
                }
            }
        }
    }

    for field in ["moreLeanArgs", "weakLeanArgs"] {
        if let Some(args) = table.get(field).and_then(toml::Value::as_array) {
            let strs: Vec<&str> = args.iter().filter_map(toml::Value::as_str).collect();
            apply_lean_cli_args(&strs, &mut out);
        }
    }

    out
}

pub(crate) fn apply_lean_cli_args(args: &[&str], out: &mut LakeOptionsSummary) {
    let mut idx = 0usize;
    while idx < args.len() {
        let trimmed = args[idx].trim();
        let d_opt = if let Some(rest) = trimmed.strip_prefix("-D") {
            if !rest.is_empty() {
                Some(rest)
            } else {
                idx += 1;
                args.get(idx).map(|s| s.trim())
            }
        } else {
            None
        };
        if let Some(kv) = d_opt {
            if let Some((k, v)) = kv.split_once('=') {
                match k.trim() {
                    "autoImplicit" => match v.trim() {
                        "false" => out.auto_implicit = Some(false),
                        "true" => out.auto_implicit = Some(true),
                        _ => {}
                    },
                    "linter.all" if v.trim() == "false" => out.linter_all_disabled = true,
                    "maxHeartbeats" => {
                        if let Ok(n) = v.trim().parse::<u64>() {
                            out.max_heartbeats = Some(n);
                        }
                    }
                    "synthInstance.maxHeartbeats" => {
                        if let Ok(n) = v.trim().parse::<u64>() {
                            out.synth_max_heartbeats = Some(n);
                        }
                    }
                    _ => {}
                }
            }
        } else if is_nested_thread_flag(trimmed) {
            out.nested_thread_args.push(trimmed.to_string());
        } else if (trimmed == "-j" || trimmed == "--threads")
            && let Some(nxt) = args.get(idx + 1)
            && nxt.trim().chars().all(|c| c.is_ascii_digit())
        {
            out.nested_thread_args
                .push(format!("{trimmed} {}", nxt.trim()));
            idx += 1;
        }
        idx += 1;
    }
}

fn is_nested_thread_flag(arg: &str) -> bool {
    if let Some(rest) = arg.strip_prefix("-j") {
        return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
    }
    if let Some(rest) = arg.strip_prefix("--threads=") {
        return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
    }
    false
}
