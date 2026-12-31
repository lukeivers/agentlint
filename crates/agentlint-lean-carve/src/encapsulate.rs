#![forbid(unsafe_code)]

use crate::debarrel::{
    merge_mathlib_imports, parse_lean_build_diagnostics, suggest_imports_from_errors,
};
use crate::mathlib_index::MathlibIndex;
use crate::repo_graph::RepoLeanGraph;
use crate::{
    locate_mathlib_root, module_to_rel_path, safe_join_relative, update_lean_block_comment_depth,
    validate_module_name, write_atomic_no_symlink,
};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Serialize)]
pub struct ModulizeReport {
    pub target_module: String,
    pub cone_files: usize,
    pub already_modules: usize,
    pub converted_files: Vec<String>,
    pub repaired_files: Vec<String>,
    pub verify_rounds: usize,
    pub applied: bool,
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct EncapsulateReport {
    pub source_module: String,
    pub facade_module: String,
    pub facade_rel_path: String,
    pub public_imports: Vec<String>,
    pub private_import: String,
    pub exported_theorems: Vec<String>,
    pub source_cone_requires_modulize: usize,
    pub applied: bool,
    pub verified: bool,
}

/// Converts every classical (non-`module`) local Lean file in `target_module`'s transitive
/// build cone into a Lean 4.22+/4.34 `module` file (`module` header, `public import` for
/// existing imports, and `@[expose] public section` after the import block).
///
/// Bottom-up migration is required by Lean 4's module system (`cannot import non-module from module`)
/// before placing private-import firewalls at theorem hubs. When `verify` is true, if converting
/// a classical file into a `module` exposes a hidden transitive dependency on a Mathlib module's
/// private import, the verifier automatically repairs missing direct Mathlib imports up to
/// `max_rounds` rounds.
#[allow(clippy::too_many_arguments)]
pub fn modulize_cone(
    repo: &RepoLeanGraph,
    target_module: &str,
    apply: bool,
    verify: bool,
    lake_target: Option<&str>,
    mathlib_override: Option<&Path>,
    threads: usize,
    max_rounds: usize,
) -> Result<ModulizeReport, String> {
    if verify && !apply {
        return Err("`--verify` requires `--apply`".into());
    }
    let cone = repo.cone_of(target_module, false)?;
    let mut already_modules = 0usize;
    let mut converted_files = Vec::new();

    for &id in &cone {
        let node = &repo.nodes[id];
        if node.is_module {
            already_modules += 1;
            continue;
        }
        let src = fs::read_to_string(&node.abs_path)
            .map_err(|e| format!("failed to read `{}`: {e}", node.rel_path))?;
        let migrated = convert_classical_source_to_module(&src);
        if migrated != src {
            if apply {
                write_atomic_no_symlink(&node.abs_path, &migrated)?;
            }
            converted_files.push(node.rel_path.clone());
        }
    }

    let mut verified = false;
    let mut verify_rounds = 0usize;
    let mut repaired_files: Vec<String> = Vec::new();
    if verify {
        let target = lake_target.unwrap_or(target_module);
        let rounds = max_rounds.max(1);
        let mut lazy_ml: Option<MathlibIndex> = None;

        for round in 1..=rounds {
            verify_rounds = round;
            eprintln!("[modulize] round {round}/{rounds}: running `lake build {target}`...");
            let output = Command::new("lake")
                .args(["build", "--no-ansi", target])
                .current_dir(&repo.root)
                .env("LEAN_NUM_THREADS", threads.max(1).to_string())
                .output()
                .map_err(|e| format!("failed to run `lake build {target}`: {e}"))?;

            if output.status.success() {
                verified = true;
                break;
            }

            let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
            if !output.stderr.is_empty() {
                combined.push('\n');
                combined.push_str(&String::from_utf8_lossy(&output.stderr));
            }
            let diags = parse_lean_build_diagnostics(&combined);
            let mut errs_by_file: BTreeMap<String, Vec<_>> = BTreeMap::new();
            for d in diags {
                if !d.is_warning {
                    errs_by_file.entry(d.rel_path.clone()).or_default().push(d);
                }
            }
            if errs_by_file.is_empty() || round == rounds {
                return Err(format!(
                    "`lake build {target}` failed after modulizing cone (round {round}):\n{combined}"
                ));
            }

            // Lazily index Mathlib only when module isolation uncovers hidden private-import deps.
            if lazy_ml.is_none()
                && let Ok(ml_root) = locate_mathlib_root(&repo.root, mathlib_override)
            {
                lazy_ml = MathlibIndex::build(&ml_root).ok();
            }
            let Some(ref ml) = lazy_ml else {
                return Err(format!(
                    "`lake build {target}` failed after modulizing cone (Mathlib index unavailable for auto-repair):\n{combined}"
                ));
            };

            let mut repaired_this_round = 0usize;
            for (rel_path, items) in errs_by_file {
                let abs = safe_join_relative(&repo.root, &rel_path)?;
                let src = fs::read_to_string(&abs)
                    .map_err(|e| format!("failed to read `{rel_path}`: {e}"))?;
                let extra_ids = suggest_imports_from_errors(&src, &items, ml);
                let (changed, rewritten, _) = merge_mathlib_imports(&src, &extra_ids, ml);
                if changed {
                    write_atomic_no_symlink(&abs, &rewritten)?;
                    repaired_this_round += 1;
                    if !repaired_files.contains(&rel_path) {
                        repaired_files.push(rel_path);
                    }
                }
            }
            if repaired_this_round == 0 {
                return Err(format!(
                    "`lake build {target}` failed after modulizing cone (no further automatic import repairs):\n{combined}"
                ));
            }
        }
    }

    Ok(ModulizeReport {
        target_module: target_module.to_string(),
        cone_files: cone.len(),
        already_modules,
        converted_files,
        repaired_files,
        verify_rounds,
        applied: apply,
        verified,
    })
}

/// Mechanically converts a classical Lean 4 source file into a Lean 4.22+/4.34 `module` file
/// preserving full backward compatibility for downstream importers via `public import` and
/// `@[expose] public section`.
pub fn convert_classical_source_to_module(source: &str) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let mut leading_comments: Vec<&str> = Vec::new();
    let mut imports: Vec<String> = Vec::new();
    let mut pending_between: Vec<&str> = Vec::new();
    let mut body_start = 0usize;
    let mut saw_import = false;
    let mut block_depth = 0usize;

    for (idx, &raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        if block_depth > 0 {
            update_lean_block_comment_depth(trimmed, &mut block_depth);
            if !saw_import {
                leading_comments.push(raw);
                body_start = idx + 1;
            } else {
                pending_between.push(raw);
            }
            continue;
        }
        if trimmed.starts_with("/-!") {
            // Lean 4 module docstrings are commands and must stay after imports + `section`.
            break;
        }
        if trimmed.starts_with("/-") {
            update_lean_block_comment_depth(trimmed, &mut block_depth);
            if !saw_import {
                leading_comments.push(raw);
                body_start = idx + 1;
            } else {
                pending_between.push(raw);
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("--") {
            if !saw_import {
                leading_comments.push(raw);
                body_start = idx + 1;
            } else {
                pending_between.push(raw);
            }
            continue;
        }
        if trimmed == "module" && !saw_import {
            // Already a module file — return unchanged.
            return source.to_string();
        }
        if trimmed == "prelude" && !saw_import {
            leading_comments.push(raw);
            body_start = idx + 1;
            continue;
        }
        if trimmed.starts_with("import ")
            || trimmed.starts_with("public import ")
            || trimmed.starts_with("meta import ")
            || trimmed.starts_with("public meta import ")
        {
            saw_import = true;
            for p in pending_between.drain(..) {
                imports.push(p.to_string());
            }
            body_start = idx + 1;
            if trimmed.starts_with("public ") {
                imports.push(raw.to_string());
            } else {
                imports.push(format!("public {trimmed}"));
            }
            continue;
        }
        break;
    }

    let mut out = String::with_capacity(source.len() + imports.len() * 8 + 40);
    for l in &leading_comments {
        out.push_str(l);
        out.push('\n');
    }
    out.push_str("module\n");
    if !imports.is_empty() {
        out.push('\n');
        for imp in &imports {
            out.push_str(imp);
            out.push('\n');
        }
    }
    out.push_str("\n@[expose] public section\n");
    if let Some(&first_body) = lines.get(body_start)
        && !first_body.trim().is_empty()
    {
        out.push('\n');
    }
    for l in &lines[body_start..] {
        out.push_str(l);
        out.push('\n');
    }
    if !source.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    out
}

/// Converts proof-only `public import` lines inside an existing Lean 4 `module` file into
/// bare private `import` lines, keeping only `keep_public` modules as `public import`.
pub fn privatize_module_imports(source: &str, keep_public: &HashSet<String>) -> Result<String, String> {
    let mut is_module = false;
    let mut in_header = true;
    let mut block_depth = 0usize;
    let mut out = String::with_capacity(source.len());

    for raw in source.lines() {
        let trimmed = raw.trim();
        if block_depth > 0 {
            update_lean_block_comment_depth(trimmed, &mut block_depth);
            out.push_str(raw);
            out.push('\n');
            continue;
        }
        if trimmed.starts_with("/-") {
            update_lean_block_comment_depth(trimmed, &mut block_depth);
            out.push_str(raw);
            out.push('\n');
            continue;
        }
        if !in_header || trimmed.is_empty() || trimmed.starts_with("--") || trimmed == "prelude" {
            out.push_str(raw);
            out.push('\n');
            continue;
        }
        if trimmed == "module" {
            is_module = true;
            out.push_str(raw);
            out.push('\n');
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("public import ") {
            let mod_name = rest.split_whitespace().next().unwrap_or("");
            if keep_public.contains(mod_name) {
                out.push_str(raw);
            } else {
                out.push_str("import ");
                out.push_str(rest);
            }
            out.push('\n');
            continue;
        }
        if trimmed.starts_with("import ") || trimmed.starts_with("meta import ") || trimmed.starts_with("public meta import ") {
            out.push_str(raw);
            out.push('\n');
            continue;
        }
        in_header = false;
        out.push_str(raw);
        out.push('\n');
    }

    if !is_module {
        return Err("target file is not a Lean 4 `module` file (run `modulize` first)".into());
    }
    if !source.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    Ok(out)
}

/// Specification of a single theorem re-exported through a Lean 4 `module` firewall facade.
#[derive(Debug, Clone)]
pub struct TheoremExportSpec {
    pub public_name: String,
    pub source_expr: String,
    pub type_signature: String,
}

/// Generates a thin Lean 4.22+/4.34 `module` facade file that publicly imports ONLY the
/// statement type dependencies (`public_imports`) and privately imports the heavy proof hub
/// (`source_module`) using Lean 4's bare private `import`, isolating downstream `.olean` RAM.
pub fn generate_module_facade(
    repo: &RepoLeanGraph,
    source_module: &str,
    facade_module: &str,
    public_imports: &[String],
    exports: &[TheoremExportSpec],
    apply: bool,
    verify: bool,
    threads: usize,
) -> Result<EncapsulateReport, String> {
    if verify && !apply {
        return Err("`--verify` requires `--apply`".into());
    }
    validate_module_name(source_module)?;
    validate_module_name(facade_module)?;
    for imp in public_imports {
        validate_module_name(imp)?;
    }
    if exports.is_empty() {
        return Err("at least one `--export` theorem specification is required".into());
    }

    let cone = repo.cone_of(source_module, false)?;
    let non_mod_count = cone.iter().filter(|&&id| !repo.nodes[id].is_module).count();
    let facade_rel = module_to_rel_path(facade_module)?;
    let facade_abs = safe_join_relative(&repo.root, &facade_rel)?;

    let mut content = String::new();
    content.push_str("module\n\n");
    for imp in public_imports {
        content.push_str(&format!("public import {imp}\n"));
    }
    // Lean 4.22+/4.34 private-by-default import keeps the entire proof cone in `.olean.private`.
    content.push_str(&format!("import {source_module}\n\n"));

    let mut exported_names = Vec::with_capacity(exports.len());
    for spec in exports {
        content.push_str(&format!(
            "public theorem {} : {} :=\n  {}\n\n",
            spec.public_name, spec.type_signature, spec.source_expr
        ));
        exported_names.push(spec.public_name.clone());
    }

    if apply {
        write_atomic_no_symlink(&facade_abs, &content)?;
    }

    let mut verified = false;
    if verify {
        if non_mod_count > 0 {
            return Err(format!(
                "`{source_module}` still has {non_mod_count} non-`module` file(s) in its cone; run `agentlint-lean-carve modulize` first (Lean 4 forbids importing a non-`module` from a `module`)"
            ));
        }
        let status = Command::new("lake")
            .args(["build", "--no-ansi", facade_module])
            .current_dir(&repo.root)
            .env("LEAN_NUM_THREADS", threads.max(1).to_string())
            .status()
            .map_err(|e| format!("failed to run `lake build {facade_module}`: {e}"))?;
        if !status.success() {
            return Err(format!("`lake build {facade_module}` failed"));
        }
        verified = true;
    }

    Ok(EncapsulateReport {
        source_module: source_module.to_string(),
        facade_module: facade_module.to_string(),
        facade_rel_path: facade_rel,
        public_imports: public_imports.to_vec(),
        private_import: source_module.to_string(),
        exported_theorems: exported_names,
        source_cone_requires_modulize: non_mod_count,
        applied: apply,
        verified,
    })
}
