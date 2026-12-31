#![forbid(unsafe_code)]

use crate::config::{RuleLevelOverride, WorkspaceConfig};
use crate::diagnostic::Diagnostic;
use crate::ir::{FileFacts, PackageManifest};
use crate::report::sanitize_terminal;
use crate::suppress::rule_pattern_matches;
use crate::walk::rel_path_utf8;
use globset::GlobMatcher;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn validate_rule_keys<'a>(
    source_label: &str,
    keys: impl IntoIterator<Item = &'a str>,
    known_rules: &HashSet<String>,
) -> Result<(), String> {
    for k in keys {
        if k.contains('*') {
            if !known_rules.iter().any(|r| rule_pattern_matches(k, r)) {
                return Err(format!(
                    "rule pattern `{k}` in {source_label} matches no registered rules"
                ));
            }
        } else if !known_rules.contains(k) {
            return Err(format!(
                "unknown rule `{k}` in {source_label} (run `agentlint rules` to inspect valid rule IDs)"
            ));
        }
    }
    Ok(())
}

pub(crate) fn apply_rule_config(
    mut d: Diagnostic,
    global_rules: &BTreeMap<String, RuleLevelOverride>,
    overrides: &[(Vec<GlobMatcher>, &BTreeMap<String, RuleLevelOverride>)],
    select_rules: &[String],
    ignore_rules: &[String],
) -> Option<Diagnostic> {
    if let Some(ov) = lookup_rule_override(global_rules, &d.rule_id) {
        d.severity = ov.into_severity()?;
    }

    for (matchers, rule_map) in overrides {
        if matchers.iter().any(|m| m.is_match(&d.file))
            && let Some(ov) = lookup_rule_override(rule_map, &d.rule_id)
        {
            d.severity = ov.into_severity()?;
        }
    }

    if !select_rules.is_empty()
        && !select_rules
            .iter()
            .any(|pat| rule_pattern_matches(pat, &d.rule_id))
    {
        return None;
    }

    if ignore_rules
        .iter()
        .any(|pat| rule_pattern_matches(pat, &d.rule_id))
    {
        return None;
    }

    Some(d)
}

fn lookup_rule_override(
    map: &BTreeMap<String, RuleLevelOverride>,
    rule_id: &str,
) -> Option<RuleLevelOverride> {
    if let Some(&exact) = map.get(rule_id) {
        return Some(exact);
    }
    map.iter()
        .filter(|(k, _)| k.contains('*') && rule_pattern_matches(k, rule_id))
        .max_by_key(|(k, _)| k.len())
        .map(|(_, &v)| v)
}

pub(crate) fn normalize_only_selectors(
    canonical_root: &Path,
    raw_selectors: &[String],
) -> Result<Option<Vec<String>>, String> {
    if raw_selectors.is_empty() {
        return Ok(None);
    }
    let mut normalized = Vec::with_capacity(raw_selectors.len());
    for raw in raw_selectors {
        let p = Path::new(raw);
        let candidate = if p.is_absolute() {
            p.to_path_buf()
        } else {
            canonical_root.join(p)
        };
        let canonical = candidate.canonicalize().map_err(|e| {
            format!(
                "`--only` path `{raw}` cannot be resolved under `{}`: {e}",
                canonical_root.display()
            )
        })?;
        if !canonical.starts_with(canonical_root) {
            return Err(format!(
                "`--only` path `{raw}` resolves outside workspace root `{}`",
                canonical_root.display()
            ));
        }
        let rel = rel_path_utf8(canonical_root, &canonical)?;
        if rel.is_empty() {
            return Ok(None);
        }
        normalized.push(rel);
    }
    Ok(Some(normalized))
}

pub(crate) fn detect_workspace_root(file_path: &Path) -> PathBuf {
    let mut cur = file_path.parent().unwrap_or(file_path);
    let mut best_fallback: Option<PathBuf> = None;
    loop {
        if cur.join("agentlint.toml").is_file() || cur.join(".git").exists() {
            return cur.to_path_buf();
        }
        if cur.join("Cargo.toml").is_file() {
            if let Ok(raw) = fs::read_to_string(cur.join("Cargo.toml"))
                && raw.contains("[workspace]")
            {
                return cur.to_path_buf();
            }
            if best_fallback.is_none() {
                best_fallback = Some(cur.to_path_buf());
            }
        }
        if (cur.join("package.json").is_file()
            || cur.join("lakefile.toml").is_file()
            || cur.join("lakefile.lean").is_file())
            && best_fallback.is_none()
        {
            best_fallback = Some(cur.to_path_buf());
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent;
    }
    best_fallback.unwrap_or_else(|| file_path.parent().unwrap_or(file_path).to_path_buf())
}

pub(crate) fn make_error_file_facts(
    rel_path: &str,
    lang: &str,
    package: Option<&str>,
    is_test_file: bool,
    err: String,
) -> FileFacts {
    FileFacts {
        rel_path: rel_path.to_string(),
        package: package.map(str::to_string),
        module_segments: Vec::new(),
        language: lang.to_string(),
        is_test_file,
        is_generated: false,
        is_entrypoint: false,
        is_lib_root: false,
        is_lean_module: false,
        total_lines: 0,
        prod_lines: 0,
        total_tokens: 0,
        prod_tokens: 0,
        test_tokens: 0,
        first_line: String::new(),
        inline_suppressions: Vec::new(),
        test_line_ranges: Vec::new(),
        enums: Vec::new(),
        structs: Vec::new(),
        traits: Vec::new(),
        impls: Vec::new(),
        trait_uses: Vec::new(),
        functions: Vec::new(),
        imports: Vec::new(),
        reexports: Vec::new(),
        calls: Vec::new(),
        symbol_refs: Vec::new(),
        wildcard_matches: Vec::new(),
        swallowed_calls: Vec::new(),
        custom_facts: Vec::new(),
        pending_diagnostics: Vec::new(),
        parse_error: Some(err),
    }
}

pub(crate) fn find_owning_package<'a>(
    rel_path: &str,
    lang: &str,
    packages: &'a [PackageManifest],
) -> Option<&'a str> {
    for pkg in packages {
        if pkg.language != lang {
            continue;
        }
        let sub_rel = if pkg.root_dir.is_empty() {
            Some(rel_path)
        } else if rel_path == pkg.root_dir {
            Some("")
        } else {
            rel_path.strip_prefix(&format!("{}/", pkg.root_dir))
        };
        if let Some(sub) = sub_rel {
            // For Rust packages, only files inside real Cargo target trees belong to the crate
            // (prevents standalone doc/demo `.rs` snippets under `etc/` or `docs/` from polluting
            // the crate's module graph or attaching phantom edges to `src/main.rs`).
            if lang == "rust" && !is_rust_cargo_target_path(sub, pkg.entry_file.as_deref()) {
                continue;
            }
            return Some(pkg.name.as_str());
        }
    }
    None
}

fn is_rust_cargo_target_path(sub_rel: &str, entry_file: Option<&str>) -> bool {
    if let Some(entry) = entry_file {
        let clean = entry.trim_start_matches("./");
        if sub_rel == clean {
            return true;
        }
        // If Cargo.toml sets `[lib].path` / `[[bin]].path` outside `src/` (e.g. `main.rs` at crate root
        // in `ripgrep/crates/core`), treat that entry's parent directory as a valid Cargo source root.
        if let Some((parent, _)) = clean.rsplit_once('/') {
            if sub_rel.starts_with(&format!("{parent}/")) {
                return true;
            }
        } else {
            // Entry sits directly at crate root (e.g. `main.rs` or `lib.rs`): accept crate-local files.
            return true;
        }
    }
    sub_rel == "build.rs"
        || sub_rel.starts_with("src/")
        || sub_rel.starts_with("tests/")
        || sub_rel.starts_with("benches/")
        || sub_rel.starts_with("examples/")
}

pub(crate) fn format_starter_config(defaults: &WorkspaceConfig, pkgs: &[PackageManifest]) -> String {
    let has_rust = pkgs.iter().any(|p| p.language == "rust");
    let zero_ext = !pkgs.is_empty() && pkgs.iter().all(|p| p.external_deps.is_empty());

    let exclude_toml: Vec<String> = defaults
        .exclude
        .iter()
        .map(|e| format!("\"{}\"", e.replace('\\', "\\\\").replace('"', "\\\"")))
        .collect();

    let mut out = String::new();
    out.push_str("# agentlint.toml — Agent-native invariants & context budgets\n\n");
    out.push_str("[workspace]\n");
    out.push_str(&format!("exclude = [{}]\n\n", exclude_toml.join(", ")));
    out.push_str("[thresholds]\n");
    out.push_str("min_prod_tokens = 900\n");
    out.push_str("warn_prod_tokens = 14000\n");
    out.push_str("max_prod_tokens = 20000\n");
    out.push_str("max_prod_lines = 2000\n");
    out.push_str("max_context_cone_files = 32\n");
    out.push_str("max_context_cone_tokens = 80000\n");
    out.push_str("max_fan_in = 16\n");
    out.push_str("min_clone_ast_nodes = 40\n\n");
    out.push_str("[rules]\n");
    out.push_str("# Override any built-in rule (or wildcard prefix like \"js/*\"): \"off\" | \"info\" | \"warning\" | \"error\"\n\n");
    out.push_str("# Example per-path override:\n");
    out.push_str("# [[overrides]]\n");
    out.push_str("# files = [\"src/pages/**/*.tsx\"]\n");
    out.push_str("# rules = { \"js/default-export-grep-hostility\" = \"off\" }\n\n");
    out.push_str("[invariants]\n");
    out.push_str("forbid_home_paths = true\n");
    out.push_str(&format!("forbid_external_deps = {zero_ext}\n"));
    out.push_str("allow_inline_ignore = false\n");

    if has_rust {
        out.push_str("\n# Uncomment if every Rust source file must forbid unsafe on line 1:\n");
        out.push_str("# [[invariants.required_header]]\n");
        out.push_str("# glob = \"crates/**/*.rs\"\n");
        out.push_str("# line = 1\n");
        out.push_str("# contains = \"#![forbid(unsafe_code)]\"\n");
        out.push_str("# reason = \"Every Rust module must forbid unsafe code on line 1.\"\n");
    }

    if pkgs.len() >= 2 {
        out.push_str("\n# Detected workspace packages:\n");
        for p in pkgs {
            let safe_name = sanitize_terminal(&p.name);
            let safe_lang = sanitize_terminal(&p.language);
            let safe_dir = sanitize_terminal(&p.root_dir);
            out.push_str(&format!("# - {safe_name} ({safe_lang}, {safe_dir})\n"));
        }
        out.push_str("\n# Example architectural boundary:\n");
        out.push_str("# [[invariants.boundary]]\n");
        out.push_str("# name = \"core-layer-isolation\"\n");
        out.push_str("# from = [\"crates/my-core/**\"]\n");
        out.push_str("# forbid_packages = [\"my-legacy-crate\"]\n");
        out.push_str("# reason = \"Core layer must not depend on legacy crates.\"\n");
    }

    out
}
