#![forbid(unsafe_code)]

use crate::config::ForbiddenPatternRule;
use crate::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use crate::graph::{WorkspaceContext, normalize_pkg_ident};
use crate::graph_resolve::{
    is_relative_js_specifier, resolve_lean_import, resolve_relative_import,
};
use crate::invariants_match::{
    find_home_path_leak, matches_symbol_path, pattern_matches_line, strip_comments_by_line,
};
use crate::ir::FileFacts;
use crate::walk::compile_strict_glob;
use globset::GlobMatcher;
use regex::Regex;

pub const RULE_HOME_PATH_LEAK: &str = "invariant/home-path-leak";
pub const RULE_EXTERNAL_DEP_FORBIDDEN: &str = "invariant/external-dep-forbidden";
pub const RULE_REQUIRED_HEADER: &str = "invariant/required-header";
pub const RULE_DEPENDENCY_BOUNDARY: &str = "invariant/dependency-boundary";
pub const RULE_SINGLE_OWNER_AUTHORITY: &str = "invariant/single-owner-authority";
pub const RULE_MANDATORY_PAIR: &str = "invariant/mandatory-pair";
pub const RULE_FORBIDDEN_PATTERN: &str = "invariant/forbidden-pattern";

pub fn invariant_rule_metas() -> Vec<RuleMeta> {
    vec![
        RuleMeta {
            id: RULE_HOME_PATH_LEAK.into(),
            language: "core".into(),
            pillar: Pillar::DeclaredInvariant,
            default_severity: Severity::Error,
            summary: "Absolute user home-directory path leaked into source file.".into(),
            why_agents_care: "Agents frequently hardcode machine-local paths from shell output into code or fixtures, breaking portability and leaking PII.".into(),
        },
        RuleMeta {
            id: RULE_EXTERNAL_DEP_FORBIDDEN.into(),
            language: "core".into(),
            pillar: Pillar::DeclaredInvariant,
            default_severity: Severity::Error,
            summary: "External third-party dependency declared in zero-dependency workspace.".into(),
            why_agents_care: "Agents reach for popular crates/packages by reflex even when a repository enforces a strict zero-dependency boundary.".into(),
        },
        RuleMeta {
            id: RULE_REQUIRED_HEADER.into(),
            language: "core".into(),
            pillar: Pillar::DeclaredInvariant,
            default_severity: Severity::Error,
            summary: "Required file header directive missing on configured line.".into(),
            why_agents_care: "Mechanical header checks enforce repo-wide safety directives like `#![forbid(unsafe_code)]` deterministically on every new agent file.".into(),
        },
        RuleMeta {
            id: RULE_DEPENDENCY_BOUNDARY.into(),
            language: "core".into(),
            pillar: Pillar::DeclaredInvariant,
            default_severity: Severity::Error,
            summary: "Declared crate/module architectural boundary violated.".into(),
            why_agents_care: "Agents lack global architectural memory and happily import across legacy/domain boundaries unless blocked deterministically.".into(),
        },
        RuleMeta {
            id: RULE_SINGLE_OWNER_AUTHORITY.into(),
            language: "core".into(),
            pillar: Pillar::DeclaredInvariant,
            default_severity: Severity::Error,
            summary: "Protected symbol accessed outside its single declared authority module.".into(),
            why_agents_care: "Restricting who can mint trust tokens, mutate canonical ledgers, or call privileged APIs makes whole classes of agent bypasses impossible.".into(),
        },
        RuleMeta {
            id: RULE_MANDATORY_PAIR.into(),
            language: "core".into(),
            pillar: Pillar::DeclaredInvariant,
            default_severity: Severity::Error,
            summary: "Triggered operation lacks its mandatory companion call in the same file.".into(),
            why_agents_care: "Prevents split-lifecycle bugs like loading a serialized model without calling its post-load cache rehydration hook.".into(),
        },
        RuleMeta {
            id: RULE_FORBIDDEN_PATTERN.into(),
            language: "core".into(),
            pillar: Pillar::DeclaredInvariant,
            default_severity: Severity::Error,
            summary: "Declared forbidden code pattern (literal or regex) detected.".into(),
            why_agents_care: "Turns recurring prose corrections from `AGENTS.md` into deterministic, self-healing lint failures.".into(),
        },
    ]
}

fn compile_glob(pattern: &str) -> Option<GlobMatcher> {
    compile_strict_glob(pattern).ok()
}

fn matches_any(matchers: &[GlobMatcher], path: &str) -> bool {
    matchers.iter().any(|m| m.is_match(path))
}

fn line_in_test_range(file: &FileFacts, line: usize) -> bool {
    file.test_line_ranges
        .iter()
        .any(|&(s, e)| line >= s && line <= e)
}

pub fn run_declared_invariants(ctx: &WorkspaceContext<'_>) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let inv = &ctx.config.invariants;

    // 1. Forbid home paths (boundary-aware, catches Windows escaped paths too)
    if inv.forbid_home_paths {
        for file in &ctx.graph.files {
            for (idx, line) in file.raw_source.lines().enumerate() {
                if let Some(prefix) = find_home_path_leak(line) {
                    out.push(Diagnostic {
                        rule_id: RULE_HOME_PATH_LEAK.into(),
                        language: file.language.clone(),
                        pillar: Pillar::DeclaredInvariant,
                        severity: Severity::Error,
                        file: file.rel_path.clone(),
                        line: idx + 1,
                        symbol: None,
                        message: format!(
                            "Absolute home-directory prefix `{prefix}` found in source."
                        ),
                        why_agents_care: "Machine-local paths break reproducibility and leak personal directory names.".into(),
                        remediation: "Replace absolute home paths with workspace-relative paths, env vars, or `CARGO_MANIFEST_DIR`.".into(),
                        evidence: Some(line.trim().chars().take(120).collect()),
                    });
                }
            }
        }
    }

    // 2. Forbid external deps
    if inv.forbid_external_deps {
        for pkg in &ctx.graph.packages {
            for dep in &pkg.external_deps {
                out.push(Diagnostic {
                    rule_id: RULE_EXTERNAL_DEP_FORBIDDEN.into(),
                    language: pkg.language.clone(),
                    pillar: Pillar::DeclaredInvariant,
                    severity: Severity::Error,
                    file: pkg.manifest_path.clone(),
                    line: 1,
                    symbol: Some(dep.clone()),
                    message: format!(
                        "Package `{}` declares forbidden external dependency `{}`.",
                        pkg.name, dep
                    ),
                    why_agents_care: "Violates workspace zero-external-dependency invariant.".into(),
                    remediation: format!(
                        "Remove `{dep}` from `{}` and implement with standard library primitives.",
                        pkg.manifest_path
                    ),
                    evidence: Some(format!("package={}, dep={dep}", pkg.name)),
                });
            }
        }
    }

    // 3. Required header lines
    for rule in &inv.required_header {
        let Some(matcher) = compile_glob(&rule.glob) else {
            continue;
        };
        for file in &ctx.graph.files {
            if (rule.exclude_tests && file.is_test_file) || !matcher.is_match(&file.rel_path) {
                continue;
            }
            let target_line = file
                .raw_source
                .lines()
                .nth(rule.line.saturating_sub(1))
                .unwrap_or("");
            if !target_line.contains(&rule.contains) {
                out.push(Diagnostic {
                    rule_id: RULE_REQUIRED_HEADER.into(),
                    language: file.language.clone(),
                    pillar: Pillar::DeclaredInvariant,
                    severity: Severity::Error,
                    file: file.rel_path.clone(),
                    line: rule.line,
                    symbol: None,
                    message: format!(
                        "Line {} must contain `{}` ({}).",
                        rule.line, rule.contains, rule.reason
                    ),
                    why_agents_care: "Enforces mandatory file-level safety invariants deterministically across all agent-created files.".into(),
                    remediation: format!("Add `{}` on line {} of `{}`.", rule.contains, rule.line, file.rel_path),
                    evidence: Some(format!("actual_line={:?}", target_line.trim())),
                });
            }
        }
    }

    // 4. Dependency boundaries (package manifests — BOTH internal & external — plus source imports)
    for rule in &inv.boundary {
        let from_matchers: Vec<_> = rule.from.iter().filter_map(|g| compile_glob(g)).collect();
        let forbid_pkgs_norm: Vec<String> = rule
            .forbid_packages
            .iter()
            .map(|p| normalize_pkg_ident(p))
            .collect();

        for pkg in &ctx.graph.packages {
            let mut probes = vec![
                pkg.manifest_path.clone(),
                format!("{}/lib.rs", pkg.root_dir),
                format!("{}/src/lib.rs", pkg.root_dir),
                format!("{}/src/main.rs", pkg.root_dir),
                format!("{}/src/index.ts", pkg.root_dir),
                format!("{}/src/index.js", pkg.root_dir),
            ];
            if let Some(entry) = &pkg.entry_file {
                let clean = entry.trim_start_matches("./");
                if pkg.root_dir.is_empty() {
                    probes.push(clean.to_string());
                } else {
                    probes.push(format!("{}/{clean}", pkg.root_dir));
                }
            }
            let pkg_matches = probes.iter().any(|p| matches_any(&from_matchers, p.trim_start_matches('/')));
            if pkg_matches {
                for dep in pkg.internal_deps.iter().chain(pkg.external_deps.iter()) {
                    if forbid_pkgs_norm.contains(&normalize_pkg_ident(dep)) {
                        out.push(Diagnostic {
                            rule_id: RULE_DEPENDENCY_BOUNDARY.into(),
                            language: pkg.language.clone(),
                            pillar: Pillar::DeclaredInvariant,
                            severity: Severity::Error,
                            file: pkg.manifest_path.clone(),
                            line: 1,
                            symbol: Some(dep.clone()),
                            message: format!(
                                "Boundary `{}` violated: `{}` depends on forbidden package `{}` ({}).",
                                rule.name, pkg.name, dep, rule.reason
                            ),
                            why_agents_care: "Cross-boundary dependencies collapse layered architecture and pull legacy/unrelated code into agent context.".into(),
                            remediation: format!(
                                "Remove `{dep}` from `{}` and depend only on allowed contract packages.",
                                pkg.manifest_path
                            ),
                            evidence: Some(format!("boundary={}", rule.name)),
                        });
                    }
                }
            }
        }

        for file in &ctx.graph.files {
            if !matches_any(&from_matchers, &file.rel_path) {
                continue;
            }
            for imp in &file.imports {
                let mut pkg_hit = imp
                    .target_package
                    .as_deref()
                    .map(normalize_pkg_ident)
                    .map(|p| forbid_pkgs_norm.contains(&p))
                    .unwrap_or(false);
                // Also enforce boundaries across relative JS imports that cross into a forbidden package!
                if !pkg_hit
                    && is_relative_js_specifier(&imp.raw_path)
                    && let Some(target_idx) =
                        resolve_relative_import(&file.rel_path, &imp.raw_path, &ctx.graph.file_by_path)
                    && let Some(target_pkg) = &ctx.graph.files[target_idx].package
                    && forbid_pkgs_norm.contains(&normalize_pkg_ident(target_pkg))
                {
                    pkg_hit = true;
                }
                // Enforce boundaries across Lean dot-separated module imports into a forbidden package!
                if !pkg_hit
                    && file.language == "lean"
                    && let Some(target_idx) = resolve_lean_import(
                        file.package.as_deref(),
                        &imp.target_segments,
                        &ctx.graph.lean_module_index,
                        &ctx.graph.packages,
                        &ctx.graph.files,
                    )
                    && let Some(target_pkg) = &ctx.graph.files[target_idx].package
                    && forbid_pkgs_norm.contains(&normalize_pkg_ident(target_pkg))
                {
                    pkg_hit = true;
                }
                let prefix_hit = rule
                    .forbid_import_prefixes
                    .iter()
                    .any(|p| imp.raw_path.starts_with(p));
                if pkg_hit || prefix_hit {
                    out.push(Diagnostic {
                        rule_id: RULE_DEPENDENCY_BOUNDARY.into(),
                        language: file.language.clone(),
                        pillar: Pillar::DeclaredInvariant,
                        severity: Severity::Error,
                        file: file.rel_path.clone(),
                        line: imp.line,
                        symbol: Some(imp.raw_path.clone()),
                        message: format!(
                            "Boundary `{}` violated: import `{}` is forbidden here ({}).",
                            rule.name, imp.raw_path, rule.reason
                        ),
                        why_agents_care: "Prevents agents from shortcutting architectural boundaries during multi-file edits.".into(),
                        remediation: format!(
                            "Remove import `{}` and route through the authorized layer interface.",
                            imp.raw_path
                        ),
                        evidence: Some(format!("boundary={}", rule.name)),
                    });
                }
            }
        }
    }

    // 5. Single-owner authority (checks calls, symbol_refs including struct literals/types, AND imports!)
    for rule in &inv.authority {
        let allow_matchers: Vec<_> = rule
            .allow_in
            .iter()
            .filter_map(|g| compile_glob(g))
            .collect();
        for file in &ctx.graph.files {
            if (rule.exclude_tests && file.is_test_file)
                || matches_any(&allow_matchers, &file.rel_path)
            {
                continue;
            }
            let mut reported_lines = Vec::new();
            for call in &file.calls {
                if rule.exclude_tests && call.in_test {
                    continue;
                }
                if call.callee_name == rule.symbol
                    || matches_symbol_path(&call.full_path, &rule.symbol)
                {
                    if !reported_lines.contains(&call.line) {
                        reported_lines.push(call.line);
                        out.push(make_authority_diag(rule, file, call.line, &call.full_path, "referenced"));
                    }
                }
            }
            // Struct literals, type paths, and function values (closes the VerifiedCommit { .. } bypass!)
            for sref in &file.symbol_refs {
                if rule.exclude_tests && sref.in_test {
                    continue;
                }
                if sref.name == rule.symbol || matches_symbol_path(&sref.full_path, &rule.symbol) {
                    if !reported_lines.contains(&sref.line) {
                        reported_lines.push(sref.line);
                        out.push(make_authority_diag(rule, file, sref.line, &sref.full_path, "referenced"));
                    }
                }
            }
            for imp in &file.imports {
                if rule.exclude_tests && imp.in_test {
                    continue;
                }
                if matches_symbol_path(&imp.raw_path, &rule.symbol)
                    && !reported_lines.contains(&imp.line)
                {
                    reported_lines.push(imp.line);
                    out.push(make_authority_diag(rule, file, imp.line, &imp.raw_path, "imported"));
                }
            }
        }
    }

    // 6. Mandatory call-site pairing (exact segment matching + MUST be a DISTINCT call site!)
    for rule in &inv.mandatory_pair {
        let scope_matchers: Vec<_> = rule.scope.iter().filter_map(|g| compile_glob(g)).collect();
        for file in &ctx.graph.files {
            if rule.exclude_tests && file.is_test_file {
                continue;
            }
            if !scope_matchers.is_empty() && !matches_any(&scope_matchers, &file.rel_path) {
                continue;
            }
            let trigger_call = file.calls.iter().enumerate().find(|(_, c)| {
                !(rule.exclude_tests && c.in_test)
                    && (c.callee_name == rule.trigger
                        || matches_symbol_path(&c.full_path, &rule.trigger))
            });
            let Some((trig_idx, trig)) = trigger_call else {
                continue;
            };
            let has_companion = file.calls.iter().enumerate().any(|(idx, c)| {
                idx != trig_idx
                    && !(rule.exclude_tests && c.in_test)
                    && rule.require_in_file.iter().any(|req| {
                        c.callee_name == *req || matches_symbol_path(&c.full_path, req)
                    })
            });
            if !has_companion {
                out.push(Diagnostic {
                    rule_id: RULE_MANDATORY_PAIR.into(),
                    language: file.language.clone(),
                    pillar: Pillar::DeclaredInvariant,
                    severity: Severity::Error,
                    file: file.rel_path.clone(),
                    line: trig.line,
                    symbol: Some(trig.full_path.clone()),
                    message: format!(
                        "Mandatory pair `{}` violated: `{}` called without companion ({}) ({}).",
                        rule.name,
                        rule.trigger,
                        rule.require_in_file.join(" | "),
                        rule.reason
                    ),
                    why_agents_care: "Prevents incomplete lifecycle restore/init paths across secondary consumers (e.g. evaluators or resume hooks).".into(),
                    remediation: format!(
                        "Call one of [{}] after `{}` or replace with a single sealed helper.",
                        rule.require_in_file.join(", "),
                        rule.trigger
                    ),
                    evidence: Some(format!("trigger={}", trig.full_path)),
                });
            }
        }
    }

    // 7. Forbidden literal / regex custom patterns (language-aware comments + inline #[cfg(test)] ranges!)
    for rule in &inv.forbidden_pattern {
        let Some(matcher) = compile_glob(&rule.glob) else {
            continue;
        };
        let compiled_regex = rule.regex.as_deref().and_then(|r| Regex::new(r).ok());
        let match_comments = rule.literal.as_deref().is_some_and(|lit| {
            lit.starts_with("//")
                || lit.starts_with("/*")
                || lit.starts_with("--")
                || lit.starts_with("/-")
        });
        let sev = match rule.severity {
            Some(ov) => match ov.into_severity() {
                Some(s) => s,
                None => continue,
            },
            None => Severity::Error,
        };

        for file in &ctx.graph.files {
            if (rule.exclude_tests && file.is_test_file) || !matcher.is_match(&file.rel_path) {
                continue;
            }
            if !rule.languages.is_empty() && !rule.languages.iter().any(|l| l == &file.language) {
                continue;
            }

            if match_comments {
                for (idx, line) in file.raw_source.lines().enumerate() {
                    let line_no = idx + 1;
                    if rule.exclude_tests && line_in_test_range(file, line_no) {
                        continue;
                    }
                    if pattern_matches_line(rule.literal.as_deref(), compiled_regex.as_ref(), line) {
                        out.push(make_forbidden_pattern_diag(
                            rule,
                            sev,
                            file,
                            line_no,
                            line.trim(),
                        ));
                    }
                }
            } else {
                for (line_no, code_line) in strip_comments_by_line(&file.raw_source, &file.language)
                {
                    if rule.exclude_tests && line_in_test_range(file, line_no) {
                        continue;
                    }
                    if pattern_matches_line(
                        rule.literal.as_deref(),
                        compiled_regex.as_ref(),
                        &code_line,
                    ) {
                        out.push(make_forbidden_pattern_diag(
                            rule,
                            sev,
                            file,
                            line_no,
                            code_line.trim(),
                        ));
                    }
                }
            }
        }
    }

    out
}

fn make_authority_diag(
    rule: &crate::config::AuthorityRule,
    file: &FileFacts,
    line: usize,
    evidence: &str,
    verb: &str,
) -> Diagnostic {
    Diagnostic {
        rule_id: RULE_SINGLE_OWNER_AUTHORITY.into(),
        language: file.language.clone(),
        pillar: Pillar::DeclaredInvariant,
        severity: Severity::Error,
        file: file.rel_path.clone(),
        line,
        symbol: Some(rule.symbol.clone()),
        message: format!(
            "Authority `{}` violated: `{}` {verb} outside allowed owners ({}).",
            rule.name, rule.symbol, rule.reason
        ),
        why_agents_care: "Guarantees a single canonical authority owns sensitive mutations, trust tokens, or external boundaries.".into(),
        remediation: format!(
            "Delegate through the authorized module(s): {}.",
            rule.allow_in.join(", ")
        ),
        evidence: Some(evidence.to_string()),
    }
}

fn make_forbidden_pattern_diag(
    rule: &ForbiddenPatternRule,
    severity: Severity,
    file: &FileFacts,
    line: usize,
    snippet: &str,
) -> Diagnostic {
    let rule_id = rule
        .id
        .clone()
        .unwrap_or_else(|| RULE_FORBIDDEN_PATTERN.to_string());
    let pat_desc = rule
        .literal
        .as_deref()
        .or(rule.regex.as_deref())
        .unwrap_or("");
    let remediation = rule
        .remediation
        .clone()
        .unwrap_or_else(|| rule.reason.clone());
    Diagnostic {
        rule_id,
        language: file.language.clone(),
        pillar: Pillar::DeclaredInvariant,
        severity,
        file: file.rel_path.clone(),
        line,
        symbol: Some(rule.name.clone()),
        message: format!(
            "Forbidden pattern `{}` matched (`{pat_desc}`): {}.",
            rule.name, rule.reason
        ),
        why_agents_care: "Deterministically blocks recurring anti-patterns instead of relying on probabilistic prose instructions.".into(),
        remediation,
        evidence: Some(snippet.chars().take(120).collect()),
    }
}
