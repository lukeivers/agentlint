#![forbid(unsafe_code)]

use crate::mathlib_index::{MathlibIndex, extract_upper_idents};
use crate::repo_graph::RepoLeanGraph;
use crate::{safe_join_relative, update_lean_block_comment_depth, write_atomic_no_symlink};
use agentlint_lang_lean::lexer::lex_lean;
use agentlint_lang_lean::parser::parse_lean;
use rayon::prelude::*;
use regex::Regex;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::process::Command;
use std::sync::LazyLock;

/// Configuration for Mathlib de-barreling and optional compiler-guided repair.
#[derive(Debug, Clone)]
pub struct DebarrelOptions {
    pub target_module: Option<String>,
    pub lake_target: Option<String>,
    pub apply: bool,
    pub verify: bool,
    pub fix_deprecations: bool,
    pub threads: usize,
    pub max_rounds: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileDebarrelChange {
    pub rel_path: String,
    pub module: String,
    pub was_bare_mathlib: bool,
    pub mathlib_imports_after: usize,
    pub transitive_mathlib_after: usize,
    pub imports: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StuckFileReport {
    pub rel_path: String,
    pub error_count: usize,
    pub first_error: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DebarrelReport {
    pub scope_files: usize,
    pub bare_mathlib_before: usize,
    pub bare_mathlib_after: usize,
    pub files_modified: usize,
    pub applied: bool,
    pub verified: bool,
    pub verify_rounds: usize,
    pub total_mathlib_modules: usize,
    pub transitive_mathlib_after: usize,
    pub changes: Vec<FileDebarrelChange>,
    pub stuck_files: Vec<StuckFileReport>,
}

/// Structured diagnostic parsed from `lake build --no-ansi` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeanBuildDiagnostic {
    pub rel_path: String,
    pub line: usize,
    pub col: usize,
    pub is_warning: bool,
    pub message: String,
}

/// Runs static de-barreling (and optionally the compiler-guided repair loop) on a target
/// module's transitive local cone (or all workspace files when `target_module` is `None`).
pub fn run_debarrel(
    repo: &RepoLeanGraph,
    mathlib: &MathlibIndex,
    opts: &DebarrelOptions,
) -> Result<DebarrelReport, String> {
    if opts.verify && !opts.apply {
        return Err("`--verify` requires `--apply` because `lake build` compiles the rewritten files on disk".into());
    }

    let scope_ids: Vec<usize> = match &opts.target_module {
        Some(mod_name) => repo.cone_of(mod_name, false)?,
        None => (0..repo.nodes.len()).collect(),
    };

    let bare_ids: Vec<usize> = scope_ids
        .iter()
        .copied()
        .filter(|&id| repo.nodes[id].has_bare_mathlib)
        .collect();
    let bare_before = bare_ids.len();

    // Pass 1: parallel static symbol + tactic + namespace resolution for all bare `import Mathlib` files.
    let static_plans: Vec<(usize, String, Vec<String>, usize)> = bare_ids
        .par_iter()
        .filter_map(|&id| {
            let node = &repo.nodes[id];
            let src = fs::read_to_string(&node.abs_path).ok()?;
            let suggested = infer_mathlib_imports_static(&src, mathlib);
            let minimized = mathlib.minimize_antichain(suggested);
            let mod_names: Vec<String> = minimized
                .iter()
                .map(|&mid| mathlib.modules[mid].clone())
                .collect();
            let cone = mathlib.union_cone_size(mod_names.iter().map(String::as_str));
            let rewritten = rewrite_file_imports(&src, &mod_names, true);
            Some((id, rewritten, mod_names, cone))
        })
        .collect();

    let mut modified_map: BTreeMap<String, FileDebarrelChange> = BTreeMap::new();
    for (id, rewritten, mod_names, cone) in static_plans {
        let node = &repo.nodes[id];
        if opts.apply {
            write_atomic_no_symlink(&node.abs_path, &rewritten)?;
        }
        modified_map.insert(
            node.rel_path.clone(),
            FileDebarrelChange {
                rel_path: node.rel_path.clone(),
                module: node.mod_name.clone(),
                was_bare_mathlib: true,
                mathlib_imports_after: mod_names.len(),
                transitive_mathlib_after: cone,
                imports: mod_names,
            },
        );
    }

    // Optional Pass 1b: rewrite any already-deprecated direct Mathlib imports across the scope.
    if opts.fix_deprecations {
        for &id in &scope_ids {
            let node = &repo.nodes[id];
            if node.has_bare_mathlib {
                continue;
            }
            let has_depr = node.direct_mathlib_imports.iter().any(|m| {
                mathlib
                    .mod_to_id
                    .get(m)
                    .is_some_and(|mid| mathlib.deprecated_replacements.contains_key(mid))
            });
            if !has_depr {
                continue;
            }
            let src = fs::read_to_string(&node.abs_path)
                .map_err(|e| format!("failed to read `{}`: {e}", node.rel_path))?;
            let existing_ids: Vec<usize> = node
                .direct_mathlib_imports
                .iter()
                .filter_map(|m| mathlib.mod_to_id.get(m).copied())
                .collect();
            let minimized = mathlib.minimize_antichain(existing_ids);
            let mod_names: Vec<String> = minimized
                .iter()
                .map(|&mid| mathlib.modules[mid].clone())
                .collect();
            let rewritten = rewrite_file_imports(&src, &mod_names, true);
            if rewritten != src {
                if opts.apply {
                    write_atomic_no_symlink(&node.abs_path, &rewritten)?;
                }
                let cone = mathlib.union_cone_size(mod_names.iter().map(String::as_str));
                modified_map.insert(
                    node.rel_path.clone(),
                    FileDebarrelChange {
                        rel_path: node.rel_path.clone(),
                        module: node.mod_name.clone(),
                        was_bare_mathlib: false,
                        mathlib_imports_after: mod_names.len(),
                        transitive_mathlib_after: cone,
                        imports: mod_names,
                    },
                );
            }
        }
    }

    // Pass 2: compiler-guided repair loop (`--verify`).
    let mut verified = false;
    let mut verify_rounds = 0usize;
    let mut stuck_files = Vec::new();

    if opts.verify {
        let lake_target = opts
            .lake_target
            .as_deref()
            .or(opts.target_module.as_deref())
            .ok_or_else(|| "specify `--lake-target <Target>` or `--target <Module>` with `--verify`".to_string())?;

        let max_rounds = opts.max_rounds.max(1);
        for round in 1..=max_rounds {
            verify_rounds = round;
            eprintln!("[debarrel] round {round}/{max_rounds}: running `lake build {lake_target}`...");
            let output = Command::new("lake")
                .args(["build", "--no-ansi", lake_target])
                .current_dir(&repo.root)
                .env("LEAN_NUM_THREADS", opts.threads.max(1).to_string())
                .output()
                .map_err(|e| format!("failed to invoke `lake build`: {e}"))?;

            let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
            if !output.stderr.is_empty() {
                combined.push('\n');
                combined.push_str(&String::from_utf8_lossy(&output.stderr));
            }

            let diags = parse_lean_build_diagnostics(&combined);
            let mut errs_by_file: BTreeMap<String, Vec<LeanBuildDiagnostic>> = BTreeMap::new();
            let mut depr_by_file: BTreeMap<String, Vec<(String, Vec<String>)>> = BTreeMap::new();

            for d in diags {
                if d.is_warning {
                    if opts.fix_deprecations
                        && let Some((old_mod, new_mods)) = parse_deprecated_import_warning(&d.message)
                    {
                        depr_by_file
                            .entry(d.rel_path)
                            .or_default()
                            .push((old_mod, new_mods));
                    }
                } else {
                    errs_by_file.entry(d.rel_path.clone()).or_default().push(d);
                }
            }

            // Apply deprecation warning rewrites even on success so a subsequent round can confirm 0 warnings.
            let mut depr_changed = 0usize;
            for (rel_path, repls) in depr_by_file {
                if let Ok(abs) = safe_join_relative(&repo.root, &rel_path)
                    && let Ok(src) = fs::read_to_string(&abs)
                {
                    let (changed, rewritten, final_mods) =
                        apply_deprecation_replacements(&src, &repls, mathlib);
                    if changed {
                        write_atomic_no_symlink(&abs, &rewritten)?;
                        depr_changed += 1;
                        let cone = mathlib.union_cone_size(final_mods.iter().map(String::as_str));
                        let mod_name = rel_path
                            .strip_suffix(".lean")
                            .unwrap_or(&rel_path)
                            .replace('/', ".");
                        modified_map.insert(
                            rel_path.clone(),
                            FileDebarrelChange {
                                rel_path,
                                module: mod_name,
                                was_bare_mathlib: false,
                                mathlib_imports_after: final_mods.len(),
                                transitive_mathlib_after: cone,
                                imports: final_mods,
                            },
                        );
                    }
                }
            }

            if output.status.success() {
                if depr_changed > 0 && round < opts.max_rounds {
                    continue;
                }
                verified = true;
                stuck_files.clear();
                break;
            }

            if errs_by_file.is_empty() {
                return Err(format!(
                    "`lake build {lake_target}` failed without file-scoped Lean errors:\n{}",
                    tail_chars(&combined, 1500)
                ));
            }

            let mut changed_this_round = depr_changed;
            let mut round_stuck = Vec::new();
            for (rel_path, items) in errs_by_file {
                let abs = safe_join_relative(&repo.root, &rel_path)?;
                let src = fs::read_to_string(&abs)
                    .map_err(|e| format!("failed to read `{rel_path}`: {e}"))?;
                let extra_ids = suggest_imports_from_errors(&src, &items, mathlib);
                let (changed, rewritten, final_mods) =
                    merge_mathlib_imports(&src, &extra_ids, mathlib);
                if changed {
                    write_atomic_no_symlink(&abs, &rewritten)?;
                    changed_this_round += 1;
                    let cone = mathlib.union_cone_size(final_mods.iter().map(String::as_str));
                    let mod_name = rel_path
                        .strip_suffix(".lean")
                        .unwrap_or(&rel_path)
                        .replace('/', ".");
                    let was_bare = modified_map
                        .get(&rel_path)
                        .is_some_and(|prev| prev.was_bare_mathlib);
                    modified_map.insert(
                        rel_path.clone(),
                        FileDebarrelChange {
                            rel_path,
                            module: mod_name,
                            was_bare_mathlib: was_bare,
                            mathlib_imports_after: final_mods.len(),
                            transitive_mathlib_after: cone,
                            imports: final_mods,
                        },
                    );
                } else {
                    let first = items
                        .first()
                        .map(|d| d.message.lines().next().unwrap_or("").to_string())
                        .unwrap_or_default();
                    round_stuck.push(StuckFileReport {
                        rel_path,
                        error_count: items.len(),
                        first_error: first,
                    });
                }
            }

            stuck_files = round_stuck;
            if changed_this_round == 0 {
                break;
            }
        }
    }

    // Recompute final scope metrics.
    let mut final_ml_seeds: HashSet<String> = HashSet::new();
    let mut bare_after = 0usize;
    for &id in &scope_ids {
        let node = &repo.nodes[id];
        if let Some(chg) = modified_map.get(&node.rel_path) {
            for m in &chg.imports {
                final_ml_seeds.insert(m.clone());
            }
        } else {
            if node.has_bare_mathlib {
                bare_after += 1;
            }
            for m in &node.direct_mathlib_imports {
                final_ml_seeds.insert(m.clone());
            }
        }
    }
    let transitive_after = if bare_after > 0 {
        mathlib.modules.len()
    } else {
        mathlib.union_cone_size(final_ml_seeds.iter().map(String::as_str))
    };

    Ok(DebarrelReport {
        scope_files: scope_ids.len(),
        bare_mathlib_before: bare_before,
        bare_mathlib_after: bare_after,
        files_modified: modified_map.len(),
        applied: opts.apply,
        verified,
        verify_rounds,
        total_mathlib_modules: mathlib.modules.len(),
        transitive_mathlib_after: transitive_after,
        changes: modified_map.into_values().collect(),
        stuck_files,
    })
}

/// Statically infers candidate Mathlib imports for a Lean file by inspecting its opened
/// namespaces, qualified/unqualified symbol references, typeclass bounds, and tactic tokens.
pub fn infer_mathlib_imports_static(source: &str, mathlib: &MathlibIndex) -> Vec<usize> {
    let lexed = lex_lean(source);
    let parsed = parse_lean(source, &lexed.tokens);

    let mut open_ns: Vec<String> = Vec::new();
    for op in &parsed.opens {
        for t in &op.targets {
            if !open_ns.contains(t) {
                open_ns.push(t.clone());
            }
        }
    }

    let mut found: BTreeSet<usize> = BTreeSet::new();

    // 1. Opened namespaces -> defining Mathlib modules.
    for ns in &open_ns {
        if let Some(mods) = mathlib.by_namespace.get(ns) {
            for &id in mods.iter().take(2) {
                found.insert(id);
            }
        }
    }

    // 2. Qualified and unambiguous short symbol references.
    for sref in &parsed.symbol_refs {
        if sref.full_path.contains('.') {
            for id in mathlib.resolve_symbol(&sref.full_path, &open_ns, 2) {
                found.insert(id);
            }
        } else if sref.name.len() >= 4 {
            if let Some(mods) = mathlib.by_short_decl.get(&sref.name)
                && mods.len() <= 2
            {
                for &id in mods {
                    found.insert(id);
                }
            }
            for ns in &open_ns {
                let full = format!("{ns}.{}", sref.name);
                if let Some(mods) = mathlib.by_full_decl.get(&full) {
                    for &id in mods.iter().take(2) {
                        found.insert(id);
                    }
                }
            }
        }
    }

    // 3. Typeclass bounds (`[NormedSpace ...]`, `[MeasureSpace ...]`, etc.).
    for tr in &parsed.trait_uses {
        for id in mathlib.resolve_symbol(tr, &open_ns, 1) {
            found.insert(id);
        }
    }

    // 4. Tactic tokens appearing inside the file.
    for tok in &lexed.tokens {
        let txt = tok.text(source);
        if let Some(mods) = mathlib.tactics.get(txt)
            && let Some(&first) = mods.first()
        {
            found.insert(first);
        }
    }

    // 5. Common mathematical notation triggers (`ℝ`, `ℂ`, `ℝ≥0`, `ℝ≥0∞`, `∑`, `∏`, `∫`, `𝓝`, `∀ᶠ`).
    const NOTATION_SEEDS: &[(&str, &[&str])] = &[
        ("ℝ", &["Mathlib.Basic.Real.Basic", "Mathlib.Data.Real.Basic"]),
        ("ℂ", &["Mathlib.Basic.Complex.Basic", "Mathlib.Data.Complex.Basic"]),
        ("ℝ≥0∞", &["Mathlib.Data.ENNReal.Basic"]),
        ("ℝ≥0", &["Mathlib.Data.NNReal.Basic"]),
        ("∑", &["Mathlib.Algebra.BigOperators.Group.Finset.Basic"]),
        ("∏", &["Mathlib.Algebra.BigOperators.Group.Finset.Basic"]),
        ("∫", &["Mathlib.MeasureTheory.Integral.Bochner.Basic"]),
        ("𝓝", &["Mathlib.Topology.Basic"]),
        ("∀ᶠ", &["Mathlib.Order.Filter.Basic"]),
        ("→L[", &["Mathlib.Analysis.Normed.Operator.Basic"]),
        ("→ₗ[", &["Mathlib.Algebra.Module.LinearMap.Defs"]),
        ("≃ₗ[", &["Mathlib.Algebra.Module.Equiv.Defs"]),
        ("𝓞", &["Mathlib.NumberTheory.NumberField.Basic"]),
    ];
    for &(sym, mod_candidates) in NOTATION_SEEDS {
        if source.contains(sym) {
            for &mod_name in mod_candidates {
                if let Some(&id) = mathlib.mod_to_id.get(mod_name) {
                    found.insert(id);
                    break;
                }
            }
        }
    }

    found.into_iter().collect()
}

/// Parses Lean 4 compiler error and warning blocks from `lake build --no-ansi` output.
pub fn parse_lean_build_diagnostics(log: &str) -> Vec<LeanBuildDiagnostic> {
    static HDR_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(error|warning):\s+([^\s:]+\.lean):(\d+):(\d+):\s*(.*)$").expect("valid regex")
    });

    let mut out = Vec::new();
    let mut cur: Option<LeanBuildDiagnostic> = None;

    for line in log.lines() {
        if let Some(caps) = HDR_RE.captures(line) {
            if let Some(prev) = cur.take() {
                out.push(prev);
            }
            let is_warning = &caps[1] == "warning";
            let rel_path = caps[2].to_string();
            let line_no = caps[3].parse::<usize>().unwrap_or(1);
            let col_no = caps[4].parse::<usize>().unwrap_or(1);
            let msg = caps[5].to_string();
            cur = Some(LeanBuildDiagnostic {
                rel_path,
                line: line_no,
                col: col_no,
                is_warning,
                message: msg,
            });
        } else if let Some(ref mut d) = cur {
            if line.starts_with(' ')
                || line.starts_with('\t')
                || line.is_empty()
                || line.starts_with("import ")
                || line.starts_with('\'')
                || line.starts_with("Hint:")
                || line.starts_with("Note:")
            {
                d.message.push('\n');
                d.message.push_str(line);
            } else if let Some(prev) = cur.take() {
                out.push(prev);
            }
        }
    }
    if let Some(prev) = cur.take() {
        out.push(prev);
    }
    out
}

/// Extracts `(deprecated_module, replacement_modules)` from Lean's deprecation warning message.
pub fn parse_deprecated_import_warning(msg: &str) -> Option<(String, Vec<String>)> {
    static OLD_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"'([A-Za-z0-9_.]+)' has been deprecated: please replace this import by")
            .expect("valid regex")
    });
    let caps = OLD_RE.captures(msg)?;
    let old_mod = caps[1].to_string();
    let mut repls = Vec::new();
    for line in msg.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("import ") {
            if let Some(m) = rest.split_whitespace().next()
                && !m.is_empty()
            {
                repls.push(m.to_string());
            }
        }
    }
    if repls.is_empty() {
        None
    } else {
        Some((old_mod, repls))
    }
}

/// Suggests missing Mathlib module IDs for a failing file using compiler error diagnostics
/// plus the live Mathlib declaration, namespace, `(Class, HeadType)` instance, and tactic indices.
pub fn suggest_imports_from_errors(
    source: &str,
    errors: &[LeanBuildDiagnostic],
    mathlib: &MathlibIndex,
) -> Vec<usize> {
    static UNKNOWN_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?:Unknown identifier|Unknown constant|Unknown namespace|The environment does not contain)\s+`([^`]+)`|(?:unknown identifier|unknown constant|unknown namespace)\s+'([^']+)'|Invalid field `([^`]+)`",
        )
        .expect("valid regex")
    });
    static QUALIFIED_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b[A-Z][A-Za-z0-9_]*(?:\.[A-Za-z0-9_'₀-₉]+)+\b").expect("valid regex")
    });
    static IDENT_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b[a-zA-Z_][a-zA-Z0-9_'₀-₉]*\b").expect("valid regex"));

    let src_lines: Vec<&str> = source.lines().collect();
    let open_ns = collect_open_namespaces(source);
    let mut added: BTreeSet<usize> = BTreeSet::new();

    for err in errors {
        let src_line = err
            .line
            .checked_sub(1)
            .and_then(|i| src_lines.get(i))
            .copied()
            .unwrap_or("");

        // 1. Unknown identifier / constant / namespace / field from compiler message.
        for caps in UNKNOWN_RE.captures_iter(&err.message) {
            let sym = caps
                .get(1)
                .or_else(|| caps.get(2))
                .or_else(|| caps.get(3))
                .map(|m| m.as_str())
                .unwrap_or("");
            if !sym.is_empty() {
                for id in mathlib.resolve_symbol(sym, &open_ns, 2) {
                    added.insert(id);
                }
            }
        }

        // 2. Failed typeclass synthesis -> query live `(Class, HeadType)` Mathlib instance index!
        if err.message.contains("failed to synthesize") {
            let goal_lines: String = err
                .message
                .lines()
                .skip(1)
                .take_while(|l| !l.trim_start().starts_with("Hint:"))
                .collect::<Vec<_>>()
                .join(" ");
            let mut heads = extract_upper_idents(&goal_lines);
            if goal_lines.contains('×') && !heads.iter().any(|h| h == "Prod") {
                heads.push("Prod".into());
            }
            if goal_lines.contains('↪') && !heads.iter().any(|h| h == "Embedding") {
                heads.push("Embedding".into());
            }
            if goal_lines.contains('→') && !heads.iter().any(|h| h == "Pi") {
                heads.push("Pi".into());
            }
            if let Some(first_cls) = heads.first() {
                let rest = &heads[1..];
                for id in mathlib.resolve_instance(first_cls, rest, 3) {
                    added.insert(id);
                }
            }
            for cls in &heads {
                for id in mathlib.resolve_symbol(cls, &open_ns, 1) {
                    added.insert(id);
                }
            }
        }

        // 3. Unknown tactic or tactic failure -> check tactic index on the failing source line.
        if err.message.contains("unknown tactic")
            || err.message.contains("unexpected token")
            || err.message.contains("Tactic")
            || err.message.contains("unsolved goals")
        {
            for m in IDENT_RE.find_iter(src_line) {
                if let Some(mods) = mathlib.tactics.get(m.as_str())
                    && let Some(&first) = mods.first()
                {
                    added.insert(first);
                }
            }
        }

        // 4. Dotted identifiers and distinctive long identifiers right on the failing source line.
        for m in QUALIFIED_RE.find_iter(src_line) {
            for id in mathlib.resolve_symbol(m.as_str(), &open_ns, 2) {
                added.insert(id);
            }
        }
        for m in IDENT_RE.find_iter(src_line) {
            let tok = m.as_str();
            if tok.len() >= 6
                && let Some(mods) = mathlib.by_short_decl.get(tok)
                && mods.len() <= 2
            {
                for &id in mods {
                    added.insert(id);
                }
            }
        }
    }

    added.into_iter().collect()
}

fn collect_open_namespaces(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("open ") {
            let rest = rest.strip_prefix("scoped ").unwrap_or(rest);
            for tok in rest.split_whitespace() {
                if matches!(tok, "in" | "hiding" | "renaming") {
                    break;
                }
                if !tok.is_empty() && !out.contains(&tok.to_string()) {
                    out.push(tok.to_string());
                }
            }
        }
    }
    out
}

/// Rewrites the import header of a Lean file, replacing bare `import Mathlib` (and optionally all
/// direct Mathlib imports) with the specified sorted Mathlib modules while preserving `module`,
/// `prelude`, leading comments, and all local imports with their original visibility modifiers.
pub fn rewrite_file_imports(
    source: &str,
    new_mathlib_mods: &[String],
    replace_existing_mathlib: bool,
) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let mut is_module = false;
    let mut prelude_lines: Vec<String> = Vec::new();
    let mut kept_imports: Vec<String> = Vec::new();
    let mut pending_between: Vec<&str> = Vec::new();
    let mut saw_mathlib_import = false;
    let mut mathlib_was_public = false;
    let mut body_start = 0usize;
    let mut saw_any_import = false;
    let mut block_depth = 0usize;

    for (idx, &raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        if block_depth > 0 {
            update_lean_block_comment_depth(trimmed, &mut block_depth);
            if !saw_any_import {
                prelude_lines.push(raw.to_string());
                body_start = idx + 1;
            } else {
                pending_between.push(raw);
            }
            continue;
        }
        if trimmed.starts_with("/-!") {
            break;
        }
        if trimmed.starts_with("/-") {
            update_lean_block_comment_depth(trimmed, &mut block_depth);
            if !saw_any_import {
                prelude_lines.push(raw.to_string());
                body_start = idx + 1;
            } else {
                pending_between.push(raw);
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("--") {
            if !saw_any_import {
                prelude_lines.push(raw.to_string());
                body_start = idx + 1;
            } else {
                pending_between.push(raw);
            }
            continue;
        }
        if trimmed == "module" && !saw_any_import {
            is_module = true;
            prelude_lines.push(raw.to_string());
            body_start = idx + 1;
            continue;
        }
        if trimmed == "prelude" && !saw_any_import {
            prelude_lines.push(raw.to_string());
            body_start = idx + 1;
            continue;
        }
        if let Some((target, is_pub)) = split_import_statement(trimmed) {
            saw_any_import = true;
            body_start = idx + 1;
            let is_ml = target == "Mathlib" || target.starts_with("Mathlib.");
            if is_ml {
                saw_mathlib_import = true;
                if is_pub {
                    mathlib_was_public = true;
                }
                if !replace_existing_mathlib && target != "Mathlib" {
                    for p in pending_between.drain(..) {
                        kept_imports.push(p.to_string());
                    }
                    kept_imports.push(raw.to_string());
                } else {
                    pending_between.clear();
                }
            } else {
                for p in pending_between.drain(..) {
                    kept_imports.push(p.to_string());
                }
                kept_imports.push(raw.to_string());
            }
            continue;
        }
        break;
    }

    // Inside Lean 4 `module` files, preserve private bare `import` when all replaced Mathlib
    // imports were private; use `public import` when any was public or none existed yet.
    let ml_prefix = if is_module && (mathlib_was_public || !saw_mathlib_import) {
        "public import"
    } else {
        "import"
    };

    let mut out = String::with_capacity(source.len() + new_mathlib_mods.len() * 48);
    for l in &prelude_lines {
        out.push_str(l);
        out.push('\n');
    }
    for l in &kept_imports {
        out.push_str(l);
        out.push('\n');
    }
    let mut seen_ml: HashSet<&str> = HashSet::new();
    for m in new_mathlib_mods {
        if m != "Mathlib" && seen_ml.insert(m.as_str()) {
            out.push_str(ml_prefix);
            out.push(' ');
            out.push_str(m);
            out.push('\n');
        }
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

pub fn merge_mathlib_imports(
    source: &str,
    extra_ids: &[usize],
    mathlib: &MathlibIndex,
) -> (bool, String, Vec<String>) {
    let mut ids: Vec<usize> = extract_existing_mathlib_imports(source)
        .into_iter()
        .filter_map(|m| mathlib.mod_to_id.get(&m).copied())
        .collect();
    ids.extend_from_slice(extra_ids);
    let min_ids = mathlib.minimize_antichain(ids);
    let min_mods: Vec<String> = min_ids
        .iter()
        .map(|&id| mathlib.modules[id].clone())
        .collect();
    let rewritten = rewrite_file_imports(source, &min_mods, true);
    let changed = rewritten != source;
    (changed, rewritten, min_mods)
}

fn apply_deprecation_replacements(
    source: &str,
    repls: &[(String, Vec<String>)],
    mathlib: &MathlibIndex,
) -> (bool, String, Vec<String>) {
    let repl_map: HashMap<&str, &[String]> = repls
        .iter()
        .map(|(old, news)| (old.as_str(), news.as_slice()))
        .collect();
    let mut ids = Vec::new();
    for existing in extract_existing_mathlib_imports(source) {
        if let Some(news) = repl_map.get(existing.as_str()) {
            for n in *news {
                if let Some(&id) = mathlib.mod_to_id.get(n) {
                    ids.push(id);
                }
            }
        } else if let Some(&id) = mathlib.mod_to_id.get(&existing) {
            ids.push(id);
        }
    }
    let min_ids = mathlib.minimize_antichain(ids);
    let min_mods: Vec<String> = min_ids
        .iter()
        .map(|&id| mathlib.modules[id].clone())
        .collect();
    let rewritten = rewrite_file_imports(source, &min_mods, true);
    let changed = rewritten != source;
    (changed, rewritten, min_mods)
}

fn extract_existing_mathlib_imports(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut block_depth = 0usize;
    for raw in source.lines() {
        let trimmed = raw.trim();
        if block_depth > 0 {
            update_lean_block_comment_depth(trimmed, &mut block_depth);
            continue;
        }
        if trimmed.starts_with("/-!") {
            break;
        }
        if trimmed.starts_with("/-") {
            update_lean_block_comment_depth(trimmed, &mut block_depth);
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("--") || trimmed == "module" || trimmed == "prelude" {
            continue;
        }
        if let Some((target, _)) = split_import_statement(trimmed) {
            if target.starts_with("Mathlib.") {
                out.push(target.to_string());
            }
            continue;
        }
        break;
    }
    out
}

fn split_import_statement(trimmed: &str) -> Option<(&str, bool)> {
    let mut parts = trimmed.split_whitespace();
    let mut is_pub = false;
    let mut saw_import = false;
    while let Some(tok) = parts.next() {
        match tok {
            "public" if !saw_import => is_pub = true,
            "private" | "meta" if !saw_import => {}
            "import" if !saw_import => saw_import = true,
            "all" if saw_import => {}
            other if saw_import => return Some((other, is_pub)),
            _ => return None,
        }
    }
    None
}

fn tail_chars(s: &str, max_chars: usize) -> &str {
    if s.len() <= max_chars {
        return s;
    }
    let mut idx = s.len() - max_chars;
    while !s.is_char_boundary(idx) && idx < s.len() {
        idx += 1;
    }
    &s[idx..]
}
