#![forbid(unsafe_code)]

use crate::lexer::{Token, TokenKind};
use crate::syntax::{NonTerminalSimpInfo, TacticBlockInfo};
use agentlint_core::ir::estimate_tokens;

/// Finds and analyzes all `by` tactic blocks within `tokens[range_start..range_end]`,
/// accurately tracking Lean 4 indentation layout, balanced delimiters, focus bullets (`·`, `{}`),
/// match/induction arms (`| pat =>`), `case`/`next` branches, `;` / `<;>` sequencing, and nested
/// `by` blocks.
pub fn analyze_tactic_blocks(
    source: &str,
    tokens: &[Token],
    range_start: usize,
    range_end: usize,
    enclosing_decl: Option<&str>,
) -> Vec<TacticBlockInfo> {
    let mut out = Vec::new();
    scan_range_for_by(
        source,
        tokens,
        range_start,
        range_end,
        0,
        false,
        enclosing_decl,
        &mut out,
    );
    out
}

#[allow(clippy::too_many_arguments)]
fn scan_range_for_by(
    source: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
    mut delim_depth: usize,
    is_nested: bool,
    enclosing_decl: Option<&str>,
    out: &mut Vec<TacticBlockInfo>,
) {
    let mut i = start;
    while i < end {
        let tok = &tokens[i];
        if is_by_keyword(source, tokens, i) {
            let body_start = i + 1;
            let body_end = find_by_block_end(source, tokens, i, end, delim_depth);
            let mut admit_lines = Vec::new();
            let mut non_terminal_simps = Vec::new();

            if body_start < body_end {
                let block_col = tokens[body_start].col;
                analyze_tactic_seq(
                    source,
                    tokens,
                    body_start,
                    body_end,
                    block_col,
                    enclosing_decl,
                    &mut admit_lines,
                    &mut non_terminal_simps,
                    out,
                );
            }

            let start_line = tok.line;
            let (end_line, token_count) = if body_start < body_end {
                let last = &tokens[body_end - 1];
                let slice = &source[tok.start..last.end];
                (last.line, estimate_tokens(slice))
            } else {
                (start_line, 1)
            };
            let line_span = end_line.saturating_sub(start_line) + 1;

            out.push(TacticBlockInfo {
                start_line,
                end_line,
                line_span,
                token_count,
                is_nested,
                enclosing_decl: enclosing_decl.map(str::to_string),
                admit_lines,
                non_terminal_simps,
            });
            i = body_end;
            continue;
        }

        update_delim_depth(tok.text(source), &mut delim_depth);
        i += 1;
    }
}

pub fn is_by_keyword(source: &str, tokens: &[Token], idx: usize) -> bool {
    let tok = &tokens[idx];
    if tok.kind != TokenKind::Ident || tok.text(source) != "by" {
        return false;
    }
    if idx > 0 {
        let prev = &tokens[idx - 1];
        if prev.end == tok.start
            && (prev.kind == TokenKind::Backtick
                || (prev.kind == TokenKind::Symbol && prev.text(source) == "."))
        {
            return false;
        }
    }
    true
}

/// Determines the exclusive end token index of a `by` tactic block starting at `by_idx`.
fn find_by_block_end(
    source: &str,
    tokens: &[Token],
    by_idx: usize,
    limit: usize,
    outer_delim_depth: usize,
) -> usize {
    let body_start = by_idx + 1;
    if body_start >= limit {
        return body_start;
    }
    let first = &tokens[body_start];
    let first_txt = first.text(source);
    if is_closing_delim(first_txt) || (outer_delim_depth > 0 && first_txt == ",") {
        return body_start;
    }

    let block_col = first.col;
    let mut rel_depth = 0usize;
    let mut prev_line = tokens[by_idx].line;
    let mut i = body_start;

    while i < limit {
        let tok = &tokens[i];
        let txt = tok.text(source);
        let new_line = tok.line > prev_line;

        if rel_depth == 0 {
            if is_closing_delim(txt) {
                return i;
            }
            if outer_delim_depth > 0 && txt == "," {
                return i;
            }
            if outer_delim_depth > 0 && tok.kind == TokenKind::Ident && txt == "else" {
                return i;
            }
            if new_line && tok.col < block_col {
                return i;
            }
            if new_line && tok.col == 1 && is_top_level_command_head(source, tok) {
                return i;
            }
        }

        if is_opening_delim(txt) {
            rel_depth += 1;
        } else if is_closing_delim(txt) {
            rel_depth = rel_depth.saturating_sub(1);
        }

        prev_line = tok.line;
        i += 1;
    }
    limit
}

#[derive(Debug, Clone, Copy)]
struct TacticStep {
    start: usize,
    end: usize,
    is_bare_simp: bool,
    is_branch_container: bool,
}

/// Recursively analyzes a Lean 4 tactic sequence `[start..end)` whose top-level steps align at
/// `seq_col` (or are separated by `;` / `<;>` on the same line).
#[allow(clippy::too_many_arguments)]
fn analyze_tactic_seq(
    source: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
    seq_col: usize,
    enclosing_decl: Option<&str>,
    admit_lines: &mut Vec<usize>,
    non_terminal_simps: &mut Vec<NonTerminalSimpInfo>,
    nested_blocks: &mut Vec<TacticBlockInfo>,
) {
    if start >= end {
        return;
    }

    let mut steps: Vec<TacticStep> = Vec::new();
    let mut i = start;

    while i < end {
        let tok = &tokens[i];
        let txt = tok.text(source);

        // Skip stray semicolons or combinators
        if txt == ";" || txt == "<;>" {
            i += 1;
            continue;
        }

        // Case 1: Focus bullet `·` starts an independent subgoal block.
        if txt == "·" {
            let bullet_col = tok.col;
            let body_start = i + 1;
            let body_end = find_subblock_end(source, tokens, body_start, end, bullet_col);
            if body_start < body_end {
                let sub_col = tokens[body_start].col;
                analyze_tactic_seq(
                    source,
                    tokens,
                    body_start,
                    body_end,
                    sub_col,
                    enclosing_decl,
                    admit_lines,
                    non_terminal_simps,
                    nested_blocks,
                );
            }
            steps.push(TacticStep {
                start: i,
                end: body_end,
                is_bare_simp: false,
                is_branch_container: true,
            });
            i = body_end;
            continue;
        }

        // Case 2: Curly-brace focused tactic block `{ t1; t2 }`
        if txt == "{" {
            let close_idx = find_matching_delim(source, tokens, i, end, "{", "}");
            let inner_start = i + 1;
            if inner_start < close_idx {
                let inner_col = tokens[inner_start].col;
                analyze_tactic_seq(
                    source,
                    tokens,
                    inner_start,
                    close_idx,
                    inner_col,
                    enclosing_decl,
                    admit_lines,
                    non_terminal_simps,
                    nested_blocks,
                );
            }
            let step_end = (close_idx + 1).min(end);
            steps.push(TacticStep {
                start: i,
                end: step_end,
                is_bare_simp: false,
                is_branch_container: true,
            });
            i = step_end;
            continue;
        }

        // Case 3: Match / induction / cases arm `| pat => ...`
        if txt == "|" {
            let arm_col = tok.col;
            if let Some(arrow_idx) = find_fat_arrow(source, tokens, i + 1, end) {
                let body_start = arrow_idx + 1;
                let body_end = find_subblock_end(source, tokens, body_start, end, arm_col);
                if body_start < body_end {
                    let sub_col = tokens[body_start].col;
                    analyze_tactic_seq(
                        source,
                        tokens,
                        body_start,
                        body_end,
                        sub_col,
                        enclosing_decl,
                        admit_lines,
                        non_terminal_simps,
                        nested_blocks,
                    );
                }
                steps.push(TacticStep {
                    start: i,
                    end: body_end,
                    is_bare_simp: false,
                    is_branch_container: true,
                });
                i = body_end;
                continue;
            }
        }

        // Case 4: `case <tag> ... => ...` or `next ... => ...`
        if tok.kind == TokenKind::Ident && matches!(txt, "case" | "case'" | "next") {
            let case_col = tok.col;
            if let Some(arrow_idx) = find_fat_arrow(source, tokens, i + 1, end) {
                let body_start = arrow_idx + 1;
                let body_end = find_subblock_end(source, tokens, body_start, end, case_col);
                if body_start < body_end {
                    let sub_col = tokens[body_start].col;
                    analyze_tactic_seq(
                        source,
                        tokens,
                        body_start,
                        body_end,
                        sub_col,
                        enclosing_decl,
                        admit_lines,
                        non_terminal_simps,
                        nested_blocks,
                    );
                }
                steps.push(TacticStep {
                    start: i,
                    end: body_end,
                    is_bare_simp: false,
                    is_branch_container: true,
                });
                i = body_end;
                continue;
            }
        }

        // Case 5: Regular tactic step at `seq_col` (continues across wrapped lines with col > seq_col
        // and nested delimiters/nested `by` blocks until next step at `col == seq_col` or `;`/`<;>`).
        let step_start = i;
        let step_end = find_single_tactic_step_end(source, tokens, step_start, end, seq_col);

        // Check if tactic head is `admit` (exact proof escape hatch tactic, never a local variable!).
        if tok.kind == TokenKind::Ident && txt == "admit" {
            admit_lines.push(tok.line);
        }

        // Recursively inspect any nested `by` blocks inside this tactic step (e.g. `have h := by ...`).
        scan_range_for_by(
            source,
            tokens,
            step_start,
            step_end,
            0,
            true,
            enclosing_decl,
            nested_blocks,
        );

        let is_bare_simp = is_bare_simp_step(source, tokens, step_start, step_end);
        steps.push(TacticStep {
            start: step_start,
            end: step_end,
            is_bare_simp,
            is_branch_container: false,
        });

        i = step_end;
    }

    // Any bare `simp` / `simp [...]` step followed by another tactic step in this SAME sequence
    // (including a bullet/case handling remaining subgoals!) is a non-terminal simp!
    for (idx, step) in steps.iter().enumerate() {
        if !step.is_bare_simp {
            continue;
        }
        let has_following_tactic = steps[idx + 1..]
            .iter()
            .any(|next| next.start < next.end && (!next.is_branch_container || is_subgoal_continuation(source, tokens, next.start)));
        if has_following_tactic {
            let first_tok = &tokens[step.start];
            let last_tok = &tokens[step.end.saturating_sub(1).max(step.start)];
            let raw = source[first_tok.start..last_tok.end]
                .lines()
                .next()
                .unwrap_or("simp")
                .trim()
                .chars()
                .take(80)
                .collect();
            non_terminal_simps.push(NonTerminalSimpInfo {
                line: first_tok.line,
                snippet: raw,
                enclosing_decl: enclosing_decl.map(str::to_string),
            });
        }
    }
}

fn is_subgoal_continuation(source: &str, tokens: &[Token], tok_idx: usize) -> bool {
    let txt = tokens[tok_idx].text(source);
    matches!(txt, "·" | "{" | "case" | "case'" | "next")
}

/// Returns true when a tactic step starts with bare `simp` (NOT `simp only [...]`, NOT `simp?`).
fn is_bare_simp_step(source: &str, tokens: &[Token], start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    let head = &tokens[start];
    if head.kind != TokenKind::Ident || head.text(source) != "simp" {
        return false;
    }
    // Scan modifiers before `[` / `at` / `;` / `<;>` at relative delimiter depth 0 to check for `only`.
    let mut depth = 0usize;
    let mut i = start + 1;
    while i < end {
        let tok = &tokens[i];
        let txt = tok.text(source);
        if depth == 0 {
            if tok.kind == TokenKind::Ident && txt == "only" {
                return false;
            }
            if matches!(txt, "[" | ";" | "<;>" | "at" | "using") {
                break;
            }
        }
        if is_opening_delim(txt) {
            depth += 1;
        } else if is_closing_delim(txt) {
            depth = depth.saturating_sub(1);
        }
        i += 1;
    }
    true
}

/// Finds the end of a single tactic step starting at `step_start` within a sequence at `seq_col`.
fn find_single_tactic_step_end(
    source: &str,
    tokens: &[Token],
    step_start: usize,
    limit: usize,
    seq_col: usize,
) -> usize {
    let mut i = step_start;
    let mut depth = 0usize;
    let mut prev_line = tokens[step_start].line;

    while i < limit {
        let tok = &tokens[i];
        let txt = tok.text(source);
        let new_line = tok.line > prev_line;

        if i > step_start && depth == 0 {
            if txt == ";" || txt == "<;>" {
                return i;
            }
            if new_line && tok.col <= seq_col {
                return i;
            }
            if new_line && matches!(txt, "|" | "·") {
                return i;
            }
        }

        // Skip over nested `by` blocks as a single opaque unit inside this tactic step!
        if i > step_start && is_by_keyword(source, tokens, i) {
            let nested_end = find_by_block_end(source, tokens, i, limit, depth);
            if nested_end > i {
                prev_line = tokens[nested_end - 1].line;
                i = nested_end;
                continue;
            }
        }

        if is_opening_delim(txt) {
            depth += 1;
        } else if is_closing_delim(txt) {
            depth = depth.saturating_sub(1);
        }

        prev_line = tok.line;
        i += 1;
    }
    limit
}

fn find_subblock_end(
    source: &str,
    tokens: &[Token],
    body_start: usize,
    limit: usize,
    anchor_col: usize,
) -> usize {
    if body_start >= limit {
        return body_start;
    }
    let mut i = body_start;
    let mut depth = 0usize;
    let mut prev_line = tokens[body_start.saturating_sub(1)].line;

    while i < limit {
        let tok = &tokens[i];
        let txt = tok.text(source);
        let new_line = tok.line > prev_line;
        if depth == 0 && new_line && tok.col <= anchor_col {
            return i;
        }
        if is_opening_delim(txt) {
            depth += 1;
        } else if is_closing_delim(txt) {
            depth = depth.saturating_sub(1);
        }
        prev_line = tok.line;
        i += 1;
    }
    limit
}

fn find_fat_arrow(source: &str, tokens: &[Token], start: usize, limit: usize) -> Option<usize> {
    let mut i = start;
    let mut depth = 0usize;
    while i < limit {
        let txt = tokens[i].text(source);
        if depth == 0 && txt == "=>" {
            return Some(i);
        }
        if depth == 0 && matches!(txt, ";" | "·") {
            return None;
        }
        if is_opening_delim(txt) {
            depth += 1;
        } else if is_closing_delim(txt) {
            depth = depth.saturating_sub(1);
        }
        i += 1;
    }
    None
}

fn find_matching_delim(
    source: &str,
    tokens: &[Token],
    open_idx: usize,
    limit: usize,
    open_tok: &str,
    close_tok: &str,
) -> usize {
    let mut depth = 0usize;
    let mut i = open_idx;
    while i < limit {
        let txt = tokens[i].text(source);
        if txt == open_tok {
            depth += 1;
        } else if txt == close_tok {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return i;
            }
        }
        i += 1;
    }
    limit
}

fn is_opening_delim(txt: &str) -> bool {
    matches!(txt, "(" | "[" | "{" | "⟨" | "⟪" | "⦃" | "@[" | "#[")
}

fn is_closing_delim(txt: &str) -> bool {
    matches!(txt, ")" | "]" | "}" | "⟩" | "⟫" | "⦄")
}

fn update_delim_depth(txt: &str, depth: &mut usize) {
    if is_opening_delim(txt) {
        *depth += 1;
    } else if is_closing_delim(txt) {
        *depth = depth.saturating_sub(1);
    }
}

fn is_top_level_command_head(source: &str, tok: &Token) -> bool {
    let txt = tok.text(source);
    if txt == "@[" || txt == "#" {
        return true;
    }
    tok.kind == TokenKind::Ident
        && matches!(
            txt,
            "theorem"
                | "lemma"
                | "def"
                | "abbrev"
                | "opaque"
                | "axiom"
                | "structure"
                | "class"
                | "inductive"
                | "coinductive"
                | "instance"
                | "example"
                | "namespace"
                | "section"
                | "mutual"
                | "end"
                | "import"
                | "open"
                | "set_option"
                | "attribute"
                | "variable"
                | "variables"
                | "universe"
                | "universes"
                | "private"
                | "protected"
                | "public"
                | "noncomputable"
                | "partial"
                | "unsafe"
                | "macro"
                | "syntax"
                | "elab"
        )
}
