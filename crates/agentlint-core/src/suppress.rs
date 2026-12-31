#![forbid(unsafe_code)]

use crate::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use crate::invariants_match::{is_preceded_by_lean_ident, lean_char_lit_len};
use crate::ir::{FileFacts, InlineSuppression};
use std::collections::{HashMap, HashSet};

pub const RULE_UNJUSTIFIED_SUPPRESSION: &str = "core/unjustified-suppression";
pub const RULE_UNUSED_SUPPRESSION: &str = "core/unused-suppression";

pub fn suppression_rule_metas() -> Vec<RuleMeta> {
    vec![
        RuleMeta {
            id: RULE_UNJUSTIFIED_SUPPRESSION.into(),
            language: "core".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Error,
            summary: "Inline `agentlint-ignore` directive lacks a justification reason or attempts to silence a protected invariant.".into(),
            why_agents_care: "Agents routinely try to silence lint errors with bare ignore comments instead of fixing root causes; requiring explicit reasons and locking declared invariants prevents silent bypasses.".into(),
        },
        RuleMeta {
            id: RULE_UNUSED_SUPPRESSION.into(),
            language: "core".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Warning,
            summary: "Inline `agentlint-ignore` directive did not suppress any active diagnostic.".into(),
            why_agents_care: "Stale ignore directives mislead future agent sessions and mask newly introduced regressions on the same line.".into(),
        },
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SuppressionScope {
    /// Suppresses diagnostics on the same line OR the next non-blank line.
    LineOrNext { comment_line: usize, target_line: usize },
    /// Suppresses diagnostics across the entire file.
    File,
}

#[derive(Debug, Clone)]
struct ParsedDirective {
    file: String,
    language: String,
    line: usize,
    scope: SuppressionScope,
    rules: Vec<String>,
    reason: String,
    used: bool,
}

/// Parses inline suppression directives from actual non-doc comments across a file.
/// Properly tracks multi-line Rust raw strings (`r#"..."#`), JS template literals (`` `...` ``),
/// SQL single-quoted strings, and `/* ... */` block comments so string fixtures are NEVER mistaken
/// for suppression directives.
pub fn parse_inline_suppressions(source: &str, language: &str) -> Vec<InlineSuppression> {
    // Fast skip: almost all files contain no `agentlint-ignore` comment at all.
    if !source.contains("agentlint-ignore") {
        return Vec::new();
    }
    let lines: Vec<&str> = source.lines().collect();
    let comment_spans = extract_real_comments(source, language);
    let mut out = Vec::new();

    for (line_no, comment_text) in comment_spans {
        let trimmed_comment = comment_text.trim_start();
        let (is_file_scope, rest) =
            if let Some(r) = trimmed_comment.strip_prefix("agentlint-ignore-file[") {
                (true, r)
            } else if let Some(r) = trimmed_comment.strip_prefix("agentlint-ignore[") {
                (false, r)
            } else {
                continue;
            };
        let Some(close_bracket) = rest.find(']') else {
            continue;
        };
        let rules_raw = &rest[..close_bracket];
        let after_bracket = rest[close_bracket + 1..].trim();
        let after_bracket = after_bracket
            .strip_suffix("*/")
            .or_else(|| after_bracket.strip_suffix("-/"))
            .unwrap_or(after_bracket)
            .trim();

        let reason = after_bracket
            .strip_prefix(':')
            .map(str::trim)
            .unwrap_or("")
            .to_string();

        let rules: Vec<String> = rules_raw
            .split(',')
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(str::to_string)
            .collect();

        if rules.is_empty() {
            continue;
        }

        let target_line = if is_file_scope {
            line_no
        } else {
            let mut next_line = line_no + 1;
            while next_line <= lines.len() && lines[next_line - 1].trim().is_empty() {
                next_line += 1;
            }
            next_line
        };

        out.push(InlineSuppression {
            line: line_no,
            is_file_scope,
            target_line,
            rules,
            reason,
        });
    }

    out
}

fn parsed_directives_from_file(file: &FileFacts) -> Vec<ParsedDirective> {
    file.inline_suppressions
        .iter()
        .map(|sup| {
            let scope = if sup.is_file_scope {
                SuppressionScope::File
            } else {
                SuppressionScope::LineOrNext {
                    comment_line: sup.line,
                    target_line: sup.target_line,
                }
            };
            ParsedDirective {
                file: file.rel_path.clone(),
                language: file.language.clone(),
                line: sup.line,
                scope,
                rules: sup.rules.clone(),
                reason: sup.reason.clone(),
                used: false,
            }
        })
        .collect()
}

/// Whole-file lexical comment extractor (skips Rust `///`/`//!` and Lean `/--`/`/-!` doc comments,
/// Rust/Lean raw strings `r#"..."#`, double-quoted & Lean interpolated strings, Lean char literals
/// without mis-lexing identifier primes `x'`, Lean guillemet identifiers `«...»`, JS template
/// literals `` `...` ``, SQL strings, and nested block comments accurately across newlines).
fn extract_real_comments<'a>(source: &'a str, language: &str) -> Vec<(usize, &'a str)> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let is_rust = language == "rust";
    let is_js = language == "js";
    let is_sql = language == "sql";
    let is_lean = language == "lean";

    let mut out = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;

    while i < len {
        let b = bytes[i];

        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }

        // Rust raw string literal (`r"..."`, `r#"..."#`, `br#"..."#`, `cr#"..."#`)
        // or Lean 4 raw string literal (`r#"..."#`, requires >= 1 `#`)
        if (is_rust || is_lean) && b == b'r' {
            let prev_ident = if is_lean {
                is_preceded_by_lean_ident(source, i)
            } else {
                i > 0
                    && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_')
                    && !(bytes[i - 1] == b'b' || bytes[i - 1] == b'c')
            };
            if !prev_ident {
                let mut hashes = 0usize;
                let mut j = i + 1;
                while j < len && bytes[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                let min_hashes = if is_lean { 1 } else { 0 };
                if hashes >= min_hashes && j < len && bytes[j] == b'"' {
                    i = j + 1;
                    while i < len {
                        if bytes[i] == b'\n' {
                            line += 1;
                            i += 1;
                            continue;
                        }
                        if bytes[i] == b'"' {
                            let mut h = 0usize;
                            while h < hashes && i + 1 + h < len && bytes[i + 1 + h] == b'#' {
                                h += 1;
                            }
                            if h == hashes {
                                i += 1 + hashes;
                                break;
                            }
                        }
                        i += 1;
                    }
                    continue;
                }
            }
        }

        // Lean 4 French guillemet identifier `«...»`
        if is_lean && b == 0xC2 && i + 1 < len && bytes[i + 1] == 0xAB {
            i += 2;
            while i < len {
                if bytes[i] == b'\n' {
                    line += 1;
                    i += 1;
                } else if bytes[i] == 0xC2 && i + 1 < len && bytes[i + 1] == 0xBB {
                    i += 2;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }

        // Lean 4 char literal `'a'`, `'\n'`, `'"'` (never mis-lexing identifier primes `x'`, `h''`)
        if is_lean
            && b == b'\''
            && !is_preceded_by_lean_ident(source, i)
            && let Some(clen) = lean_char_lit_len(&source[i..])
        {
            i += clen;
            continue;
        }

        // Lean 4 interpolated string literal `s!"..."`, `m!"..."`, `f!"..."`
        if is_lean
            && matches!(b, b's' | b'm' | b'f')
            && i + 2 < len
            && bytes[i + 1] == b'!'
            && bytes[i + 2] == b'"'
            && !is_preceded_by_lean_ident(source, i)
        {
            i = skip_lean_interpolated_string(source, i + 3, &mut line);
            continue;
        }

        // Double-quoted string literal (Rust, JS, SQL, Lean)
        if b == b'"' {
            i += 1;
            while i < len {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                if !is_sql && bytes[i] == b'\\' && i + 1 < len {
                    if bytes[i + 1] == b'\n' {
                        line += 1;
                    }
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }

        // Single-quoted string (JS/SQL) or JS template literal
        if ((is_js || is_sql) && b == b'\'') || (is_js && b == b'`') {
            let quote = b;
            i += 1;
            while i < len {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                if !is_sql && bytes[i] == b'\\' && i + 1 < len {
                    if bytes[i + 1] == b'\n' {
                        line += 1;
                    }
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    if is_sql && i + 1 < len && bytes[i + 1] == quote {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }

        // Line comment: `//` (Rust/JS) or `--` (SQL/Lean; Lean has no `---` doc line comments)
        if !is_sql && !is_lean && b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            let is_rust_doc = is_rust
                && i + 2 < len
                && (bytes[i + 2] == b'/' || bytes[i + 2] == b'!');
            let comment_line = line;
            let content_start = i + 2;
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            if !is_rust_doc {
                out.push((comment_line, &source[content_start..i]));
            }
            continue;
        }

        if (is_sql || is_lean) && b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            let comment_line = line;
            let content_start = i + 2;
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            out.push((comment_line, &source[content_start..i]));
            continue;
        }

        // Lean 4 nested block comment `/- ... -/` (skip `/-- ... -/` and `/-! ... -/` doc comments;
        // note `/--/` is an empty regular comment, not a doc comment).
        if is_lean && b == b'/' && i + 1 < len && bytes[i + 1] == b'-' {
            let is_empty_block = i + 3 < len && bytes[i + 2] == b'-' && bytes[i + 3] == b'/';
            let is_lean_doc = !is_empty_block
                && i + 2 < len
                && (bytes[i + 2] == b'-' || bytes[i + 2] == b'!');
            let comment_line = line;
            let content_start = i + 2;
            let mut depth = 1usize;
            i += 2;
            let mut content_end = i;
            while i < len && depth > 0 {
                if bytes[i] == b'\n' {
                    line += 1;
                    i += 1;
                } else if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'-' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'-' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    if depth == 0 {
                        content_end = i;
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if !is_lean_doc && content_start <= content_end {
                out.push((comment_line, &source[content_start..content_end]));
            }
            continue;
        }

        // Block comment `/* ... */` (nested for Rust & SQL; never Lean)
        if !is_lean && b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let is_rust_doc = is_rust
                && i + 2 < len
                && (bytes[i + 2] == b'*' || bytes[i + 2] == b'!');
            let comment_line = line;
            let content_start = i + 2;
            let mut depth = 1usize;
            i += 2;
            let mut content_end = i;
            while i < len && depth > 0 {
                if bytes[i] == b'\n' {
                    line += 1;
                    i += 1;
                } else if (is_rust || is_sql)
                    && bytes[i] == b'/'
                    && i + 1 < len
                    && bytes[i + 1] == b'*'
                {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    if depth == 0 {
                        content_end = i;
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if !is_rust_doc && content_start <= content_end {
                out.push((comment_line, &source[content_start..content_end]));
            }
            continue;
        }

        i += 1;
    }

    out
}

/// Skips past the closing `"` of a Lean 4 interpolated string (`s!"..."`, `m!"..."`, `f!"..."`),
/// tracking `{ ... }` interpolation expressions including nested strings and comments.
fn skip_lean_interpolated_string(source: &str, mut i: usize, line: &mut usize) -> usize {
    let bytes = source.as_bytes();
    let len = bytes.len();
    while i < len {
        let b = bytes[i];
        if b == b'\n' {
            *line += 1;
            i += 1;
        } else if b == b'\\' && i + 1 < len {
            if bytes[i + 1] == b'\n' {
                *line += 1;
            }
            i += 2;
        } else if b == b'"' {
            return i + 1;
        } else if b == b'{' {
            let mut depth = 1usize;
            i += 1;
            while i < len && depth > 0 {
                let c = bytes[i];
                if c == b'\n' {
                    *line += 1;
                    i += 1;
                } else if c == b'{' {
                    depth += 1;
                    i += 1;
                } else if c == b'}' {
                    depth -= 1;
                    i += 1;
                } else if c == b'"' {
                    i += 1;
                    while i < len {
                        if bytes[i] == b'\n' {
                            *line += 1;
                        }
                        if bytes[i] == b'\\' && i + 1 < len {
                            if bytes[i + 1] == b'\n' {
                                *line += 1;
                            }
                            i += 2;
                            continue;
                        }
                        if bytes[i] == b'"' {
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                } else if c == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
                    i += 2;
                    while i < len && bytes[i] != b'\n' {
                        i += 1;
                    }
                } else if c == b'/' && i + 1 < len && bytes[i + 1] == b'-' {
                    let mut cd = 1usize;
                    i += 2;
                    while i < len && cd > 0 {
                        if bytes[i] == b'\n' {
                            *line += 1;
                            i += 1;
                        } else if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'-' {
                            cd += 1;
                            i += 2;
                        } else if bytes[i] == b'-' && i + 1 < len && bytes[i + 1] == b'/' {
                            cd -= 1;
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                } else {
                    i += 1;
                }
            }
        } else {
            i += 1;
        }
    }
    i
}

pub struct SuppressionResult {
    pub kept: Vec<Diagnostic>,
    pub suppressed_count: usize,
    pub suppression_diagnostics: Vec<Diagnostic>,
}

/// Applies justified inline suppressions across all diagnostics, enforcing:
/// 1. Every directive MUST include a non-empty justification reason after `:`.
/// 2. Declared invariants (`Pillar::DeclaredInvariant`) cannot be suppressed inline unless
///    `allow_inline_ignore_invariants` is explicitly enabled in `agentlint.toml`.
/// 3. Unused suppressions emit `core/unused-suppression`.
pub fn apply_inline_suppressions(
    files: &[FileFacts],
    diagnostics: Vec<Diagnostic>,
    allow_inline_ignore_invariants: bool,
    known_rules: &HashSet<String>,
) -> SuppressionResult {
    let mut directives_by_file: HashMap<String, Vec<ParsedDirective>> = HashMap::new();
    let mut suppression_diagnostics = Vec::new();

    for f in files {
        if f.inline_suppressions.is_empty() {
            continue;
        }
        let parsed = parsed_directives_from_file(f);
        let mut valid = Vec::new();
        for dir in parsed {
            if dir.reason.is_empty() {
                suppression_diagnostics.push(Diagnostic {
                    rule_id: RULE_UNJUSTIFIED_SUPPRESSION.into(),
                    language: dir.language.clone(),
                    pillar: Pillar::Invariant,
                    severity: Severity::Error,
                    file: dir.file.clone(),
                    line: dir.line,
                    symbol: Some(dir.rules.join(",")),
                    message: format!(
                        "Inline suppression `agentlint-ignore[{}]` is missing a justification reason.",
                        dir.rules.join(", ")
                    ),
                    why_agents_care: "Bare inline ignores allow agents to bypass checks without documenting why the invariant exception is safe.".into(),
                    remediation: "Either fix the underlying finding or append `: <specific technical reason>` after the closing bracket.".into(),
                    evidence: None,
                });
                continue;
            }
            for r in &dir.rules {
                if !r.contains('*') && !known_rules.contains(r) {
                    suppression_diagnostics.push(Diagnostic {
                        rule_id: RULE_UNJUSTIFIED_SUPPRESSION.into(),
                        language: dir.language.clone(),
                        pillar: Pillar::Invariant,
                        severity: Severity::Error,
                        file: dir.file.clone(),
                        line: dir.line,
                        symbol: Some(r.clone()),
                        message: format!(
                            "Inline suppression references unknown rule `{r}`."
                        ),
                        why_agents_care: "Misspelled rule IDs in inline suppressions indicate stale or hallucinated directives.".into(),
                        remediation: "Run `agentlint rules` to inspect valid rule IDs and fix or remove this directive.".into(),
                        evidence: None,
                    });
                }
            }
            valid.push(dir);
        }
        if !valid.is_empty() {
            directives_by_file.insert(f.rel_path.clone(), valid);
        }
    }

    let mut kept = Vec::with_capacity(diagnostics.len());
    let mut suppressed_count = 0usize;
    let mut blocked_invariant_lines: HashSet<(String, usize, String)> = HashSet::new();

    for diag in diagnostics {
        if matches!(
            diag.rule_id.as_str(),
            RULE_UNJUSTIFIED_SUPPRESSION | RULE_UNUSED_SUPPRESSION
        ) {
            kept.push(diag);
            continue;
        }

        let mut suppressed = false;
        if let Some(dirs) = directives_by_file.get_mut(&diag.file) {
            for dir in dirs.iter_mut() {
                let line_matches = match dir.scope {
                    SuppressionScope::File => true,
                    SuppressionScope::LineOrNext {
                        comment_line,
                        target_line,
                    } => diag.line == comment_line || diag.line == target_line,
                };
                if !line_matches {
                    continue;
                }
                let rule_matches = dir.rules.iter().any(|pat| rule_pattern_matches(pat, &diag.rule_id));
                if !rule_matches {
                    continue;
                }

                if diag.pillar == Pillar::DeclaredInvariant && !allow_inline_ignore_invariants {
                    dir.used = true;
                    if blocked_invariant_lines.insert((
                        dir.file.clone(),
                        dir.line,
                        diag.rule_id.clone(),
                    )) {
                        suppression_diagnostics.push(Diagnostic {
                            rule_id: RULE_UNJUSTIFIED_SUPPRESSION.into(),
                            language: dir.language.clone(),
                            pillar: Pillar::Invariant,
                            severity: Severity::Error,
                            file: dir.file.clone(),
                            line: dir.line,
                            symbol: Some(diag.rule_id.clone()),
                            message: format!(
                                "Declared invariant `{}` cannot be suppressed via inline comment unless `invariants.allow_inline_ignore = true` is set in `agentlint.toml`.",
                                diag.rule_id
                            ),
                            why_agents_care: "Repo-declared invariants are hard guardrails that agents must not silently bypass in source comments.".into(),
                            remediation: "Satisfy the declared invariant or update the allow-list in `agentlint.toml`.".into(),
                            evidence: None,
                        });
                    }
                    continue;
                }

                dir.used = true;
                suppressed = true;
                suppressed_count += 1;
                break;
            }
        }

        if !suppressed {
            kept.push(diag);
        }
    }

    for dirs in directives_by_file.values() {
        for dir in dirs {
            if !dir.used {
                suppression_diagnostics.push(Diagnostic {
                    rule_id: RULE_UNUSED_SUPPRESSION.into(),
                    language: dir.language.clone(),
                    pillar: Pillar::Cognition,
                    severity: Severity::Warning,
                    file: dir.file.clone(),
                    line: dir.line,
                    symbol: Some(dir.rules.join(",")),
                    message: format!(
                        "Unused inline suppression `agentlint-ignore[{}]` (no matching finding on target line).",
                        dir.rules.join(", ")
                    ),
                    why_agents_care: "Unused suppressions linger after refactors and can hide future regressions silently.".into(),
                    remediation: "Remove this stale `agentlint-ignore` comment.".into(),
                    evidence: None,
                });
            }
        }
    }

    SuppressionResult {
        kept,
        suppressed_count,
        suppression_diagnostics,
    }
}

/// Matches an exact rule ID or wildcard pattern (e.g. `rust/*`, `js/*`, `*`).
pub fn rule_pattern_matches(pattern: &str, rule_id: &str) -> bool {
    if pattern == "*" || pattern == rule_id {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return rule_id.starts_with(prefix);
    }
    false
}
