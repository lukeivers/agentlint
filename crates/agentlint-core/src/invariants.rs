#![forbid(unsafe_code)]

use crate::config::{ForbiddenPatternRule, InvariantsConfig, RequiredHeaderRule};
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

struct CompiledRequiredHeader<'a> {
    rule: &'a RequiredHeaderRule,
    matcher: GlobMatcher,
}

struct CompiledForbiddenPattern<'a> {
    rule: &'a ForbiddenPatternRule,
    matcher: GlobMatcher,
    compiled_regex: Option<Regex>,
    match_comments: bool,
    severity: Severity,
}

/// Precompiled per-file text invariant scanner executed during Pass 1 while file source text is
/// already loaded, avoiding retaining raw source strings in memory across large workspaces.
pub struct PerFileInvariantScanner<'a> {
    forbid_home_paths: bool,
    required_headers: Vec<CompiledRequiredHeader<'a>>,
    forbidden_patterns: Vec<CompiledForbiddenPattern<'a>>,
}

impl<'a> PerFileInvariantScanner<'a> {
    pub fn compile(inv: &'a InvariantsConfig) -> Self {
        let required_headers = inv
            .required_header
            .iter()
            .filter_map(|rule| {
                Some(CompiledRequiredHeader {
                    rule,
                    matcher: compile_glob(&rule.glob)?,
                })
            })
            .collect();

        let forbidden_patterns = inv
            .forbidden_pattern
            .iter()
            .filter_map(|rule| {
                let matcher = compile_glob(&rule.glob)?;
                let severity = match rule.severity {
                    Some(ov) => ov.into_severity()?,
                    None => Severity::Error,
                };
                let compiled_regex = rule.regex.as_deref().and_then(|r| Regex::new(r).ok());
                let match_comments = rule.literal.as_deref().is_some_and(|lit| {
                    lit.starts_with("//")
                        || lit.starts_with("/*")
                        || lit.starts_with("--")
                        || lit.starts_with("/-")
                });
                Some(CompiledForbiddenPattern {
                    rule,
                    matcher,
                    compiled_regex,
                    match_comments,
                    severity,
                })
            })
            .collect();

        Self {
            forbid_home_paths: inv.forbid_home_paths,
            required_headers,
            forbidden_patterns,
        }
    }

    pub fn is_empty(&self) -> bool {
        !self.forbid_home_paths
            && self.required_headers.is_empty()
            && self.forbidden_patterns.is_empty()
    }

    pub fn scan_file(&self, file: &FileFacts, source: &str, out: &mut Vec<Diagnostic>) {
        if self.is_empty() {
            return;
        }

        if self.forbid_home_paths {
            for (idx, line) in source.lines().enumerate() {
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

        for req in &self.required_headers {
            if (req.rule.exclude_tests && file.is_test_file)
                || !req.matcher.is_match(&file.rel_path)
            {
                continue;
            }
            let target_line = source
                .lines()
                .nth(req.rule.line.saturating_sub(1))
                .unwrap_or("");
            if !target_line.contains(&req.rule.contains) {
                out.push(Diagnostic {
                    rule_id: RULE_REQUIRED_HEADER.into(),
                    language: file.language.clone(),
                    pillar: Pillar::DeclaredInvariant,
                    severity: Severity::Error,
                    file: file.rel_path.clone(),
                    line: req.rule.line,
                    symbol: None,
                    message: format!(
                        "Line {} must contain `{}` ({}).",
                        req.rule.line, req.rule.contains, req.rule.reason
                    ),
                    why_agents_care: "Enforces mandatory file-level safety invariants deterministically across all agent-created files.".into(),
                    remediation: format!(
                        "Add `{}` on line {} of `{}`.",
                        req.rule.contains, req.rule.line, file.rel_path
                    ),
                    evidence: Some(format!("actual_line={:?}", target_line.trim())),
                });
            }
        }

        let mut stripped_cache: Option<Vec<(usize, String)>> = None;
        for pat in &self.forbidden_patterns {
            if (pat.rule.exclude_tests && file.is_test_file)
                || !pat.matcher.is_match(&file.rel_path)
            {
                continue;
            }
            if !pat.rule.languages.is_empty()
                && !pat.rule.languages.iter().any(|l| l == &file.language)
            {
                continue;
            }

            if pat.match_comments {
                for (idx, line) in source.lines().enumerate() {
                    let line_no = idx + 1;
                    if pat.rule.exclude_tests && line_in_test_range(file, line_no) {
                        continue;
                    }
                    if pattern_matches_line(
                        pat.rule.literal.as_deref(),
                        pat.compiled_regex.as_ref(),
                        line,
                    ) {
                        out.push(make_forbidden_pattern_diag(
                            pat.rule,
                            pat.severity,
                            file,
                            line_no,
                            line.trim(),
                        ));
                    }
                }
            } else {
                let code_lines = stripped_cache
                    .get_or_insert_with(|| strip_comments_by_line(source, &file.language));
                for (line_no, code_line) in code_lines.iter() {
                    if pat.rule.exclude_tests && line_in_test_range(file, *line_no) {
                        continue;
                    }
                    if pattern_matches_line(
                        pat.rule.literal.as_deref(),
                        pat.compiled_regex.as_ref(),
                        code_line,
                    ) {
                        out.push(make_forbidden_pattern_diag(
                            pat.rule,
                            pat.severity,
                            file,
                            *line_no,
                            code_line.trim(),
                        ));
                    }
                }
            }
        }
    }
}

pub fn run_declared_invariants(ctx: &WorkspaceContext<'_>) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let inv = &ctx.config.invariants;

    // 1. Forbid external deps (source-text invariants run in Pass 1 via `PerFileInvariantScanner`).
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

    // 2. Dependency boundaries (package manifests — BOTH internal & external — plus source imports)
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
            let trigger_site = if !file.calls.is_empty() {
                file.calls
                    .iter()
                    .enumerate()
                    .find(|(_, c)| {
                        !(rule.exclude_tests && c.in_test)
                            && (c.callee_name == rule.trigger
                                || matches_symbol_path(&c.full_path, &rule.trigger))
                    })
                    .map(|(idx, c)| (false, idx, c.line, c.full_path.as_str()))
            } else {
                file.symbol_refs
                    .iter()
                    .enumerate()
                    .find(|(_, r)| {
                        !(rule.exclude_tests && r.in_test)
                            && (r.name == rule.trigger
                                || matches_symbol_path(&r.full_path, &rule.trigger))
                    })
                    .map(|(idx, r)| (true, idx, r.line, r.full_path.as_str()))
            };
            let Some((from_srefs, trig_idx, trig_line, trig_path)) = trigger_site else {
                continue;
            };
            let has_companion = if !from_srefs {
                file.calls.iter().enumerate().any(|(idx, c)| {
                    idx != trig_idx
                        && !(rule.exclude_tests && c.in_test)
                        && rule.require_in_file.iter().any(|req| {
                            c.callee_name == *req || matches_symbol_path(&c.full_path, req)
                        })
                })
            } else {
                file.symbol_refs.iter().enumerate().any(|(idx, r)| {
                    idx != trig_idx
                        && !(rule.exclude_tests && r.in_test)
                        && rule
                            .require_in_file
                            .iter()
                            .any(|req| r.name == *req || matches_symbol_path(&r.full_path, req))
                })
            };
            if !has_companion {
                out.push(Diagnostic {
                    rule_id: RULE_MANDATORY_PAIR.into(),
                    language: file.language.clone(),
                    pillar: Pillar::DeclaredInvariant,
                    severity: Severity::Error,
                    file: file.rel_path.clone(),
                    line: trig_line,
                    symbol: Some(trig_path.to_string()),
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
                    evidence: Some(format!("trigger={trig_path}")),
                });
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
