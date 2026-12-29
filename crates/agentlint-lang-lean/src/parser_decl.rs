#![forbid(unsafe_code)]

use crate::lexer::{Token, TokenKind};
use crate::syntax::{
    AttrItem, DeclInfo, DeclKind, DeclModifiers, EscapeKind, EscapeTokenInfo, LeanSymbolRef,
    ParsedLeanFile,
};
use crate::tactics::analyze_tactic_blocks;
use std::collections::HashSet;

/// Reads a contiguous dot-separated identifier path (`Nat.add_comm`, `«My.Mod».Bar`).
pub fn read_dotted_name(
    source: &str,
    tokens: &[Token],
    start: usize,
) -> Option<(Vec<String>, usize)> {
    if start >= tokens.len() || !tokens[start].is_ident_like() {
        return None;
    }
    let mut segs = vec![tokens[start].ident_name(source).to_string()];
    let mut i = start + 1;
    while i + 1 < tokens.len() {
        let dot = &tokens[i];
        let nxt = &tokens[i + 1];
        if dot.kind == TokenKind::Symbol
            && dot.text(source) == "."
            && tokens[i - 1].end == dot.start
            && dot.end == nxt.start
            && nxt.is_ident_like()
        {
            segs.push(nxt.ident_name(source).to_string());
            i += 2;
        } else {
            break;
        }
    }
    Some((segs, i))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn parse_declaration(
    source: &str,
    tokens: &[Token],
    kind: DeclKind,
    kw_idx: usize,
    decl_end: usize,
    attrs: Vec<AttrItem>,
    modifiers: DeclModifiers,
    namespace_prefix: &str,
    out: &mut ParsedLeanFile,
) {
    let kw_tok = &tokens[kw_idx];
    let mut cursor = kw_idx + 1;

    let name = match kind {
        DeclKind::Example => "<example>".to_string(),
        DeclKind::Instance => {
            if cursor < decl_end && tokens[cursor].text(source) == "(" {
                cursor = skip_balanced(source, tokens, cursor, decl_end);
            }
            if cursor < decl_end
                && tokens[cursor].is_ident_like()
                && !matches!(tokens[cursor].text(source), "where" | "with")
                && tokens
                    .get(cursor + 1)
                    .is_some_and(|nxt| matches!(nxt.text(source), ":" | "(" | "{" | "[" | "⦃"))
            {
                let (segs, next_c) =
                    read_dotted_name(source, tokens, cursor).unwrap_or((Vec::new(), cursor));
                cursor = next_c;
                if segs.is_empty() {
                    "<instance>".to_string()
                } else {
                    segs.join(".")
                }
            } else {
                "<instance>".to_string()
            }
        }
        DeclKind::Macro | DeclKind::Syntax | DeclKind::Elab => format!("<{}>", kw_tok.text(source)),
        DeclKind::Theorem
        | DeclKind::Lemma
        | DeclKind::Def
        | DeclKind::Abbrev
        | DeclKind::Opaque
        | DeclKind::Axiom
        | DeclKind::Structure
        | DeclKind::Class
        | DeclKind::Inductive => {
            if let Some((segs, next_c)) = read_dotted_name(source, tokens, cursor) {
                cursor = next_c;
                segs.join(".")
            } else {
                "<anonymous>".to_string()
            }
        }
    };

    let qualified_name = if namespace_prefix.is_empty() || name.starts_with('<') {
        name.clone()
    } else {
        format!("{namespace_prefix}.{name}")
    };
    if kind == DeclKind::Def && name == "main" && namespace_prefix.is_empty() {
        out.defines_main = true;
    }

    let end_tok = &tokens[decl_end.saturating_sub(1).max(kw_idx)];
    let mut fields_or_ctors = Vec::new();
    let mut class_name = None;
    let mut target_type = None;

    match kind {
        DeclKind::Structure | DeclKind::Class => {
            fields_or_ctors = extract_where_fields(source, tokens, cursor, decl_end);
        }
        DeclKind::Inductive => {
            fields_or_ctors = extract_inductive_ctors(source, tokens, cursor, decl_end);
        }
        DeclKind::Instance => {
            (class_name, target_type) = extract_instance_head(source, tokens, cursor, decl_end);
        }
        DeclKind::Theorem
        | DeclKind::Lemma
        | DeclKind::Def
        | DeclKind::Abbrev
        | DeclKind::Opaque
        | DeclKind::Axiom
        | DeclKind::Example
        | DeclKind::Macro
        | DeclKind::Syntax
        | DeclKind::Elab => {}
    }

    let body_sep = find_decl_body_start(source, tokens, cursor, decl_end);
    extract_typeclass_bounds(
        source,
        tokens,
        cursor,
        body_sep.unwrap_or(decl_end),
        &mut out.trait_uses,
    );

    let blocks = analyze_tactic_blocks(source, tokens, cursor, decl_end, Some(&qualified_name));
    for b in &blocks {
        for &ln in &b.admit_lines {
            out.escapes.push(EscapeTokenInfo {
                kind: EscapeKind::Admit,
                line: ln,
                text: "admit".into(),
                enclosing_decl: Some(qualified_name.clone()),
            });
        }
    }
    out.tactic_blocks.extend(blocks);

    if !matches!(kind, DeclKind::Syntax) {
        let is_record_decl = matches!(kind, DeclKind::Structure | DeclKind::Class);
        scan_escape_tokens(
            source,
            tokens,
            cursor,
            decl_end,
            Some(&qualified_name),
            is_record_decl,
            &mut out.escapes,
        );
    }

    collect_symbol_refs(source, tokens, cursor, decl_end, &name, &mut out.symbol_refs);

    let (body_ast_nodes, body_hash) = if matches!(
        kind,
        DeclKind::Theorem | DeclKind::Lemma | DeclKind::Def | DeclKind::Abbrev
    ) && let Some(bstart) = body_sep
    {
        fingerprint_lean_body(source, tokens, bstart, decl_end)
    } else {
        (0, None)
    };

    out.decls.push(DeclInfo {
        kind,
        name,
        qualified_name,
        modifiers,
        attrs,
        line: kw_tok.line,
        end_line: end_tok.line,
        start_byte: kw_tok.start,
        end_byte: end_tok.end,
        body_ast_nodes,
        body_hash,
        fields_or_ctors,
        class_name,
        target_type,
    });
}

pub(crate) fn extract_typeclass_bounds(
    source: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
    out: &mut Vec<String>,
) {
    let mut i = start;
    while i + 1 < end {
        if tokens[i].text(source) == "[" {
            let mut j = i + 1;
            if j + 2 < end && tokens[j].is_ident_like() && tokens[j + 1].text(source) == ":" {
                j += 2;
            }
            if let Some((segs, _)) = read_dotted_name(source, tokens, j)
                && let Some(last) = segs.last()
                && last.chars().next().is_some_and(char::is_uppercase)
            {
                out.push(last.clone());
            }
        }
        i += 1;
    }
}

/// Scans `[start..end)` for real escape-hatch / kernel-bypass tokens (`sorry`, `native_decide`,
/// `Lean.ofReduceBool`, `Lean.trustCompiler`), skipping field projections (`.sorry`) and
/// backtick name literals (`` `sorry ``, `` ``Lean.ofReduceBool ``).
pub(crate) fn scan_escape_tokens(
    source: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
    enclosing_decl: Option<&str>,
    is_record_decl: bool,
    out: &mut Vec<EscapeTokenInfo>,
) {
    let mut i = start;
    let mut depth = 0usize;
    let mut prev_line = tokens.get(start.saturating_sub(1)).map(|t| t.line).unwrap_or(0);
    while i < end {
        let tok = &tokens[i];
        let txt = tok.text(source);
        let new_line = tok.line > prev_line;

        // In `structure`/`class`, a field declaration `name : Type` at depth 0 on a new line is a
        // field name (e.g. `native_decide : Bool`), not a tactic invocation.
        let is_record_field_name = is_record_decl
            && depth == 0
            && new_line
            && tokens.get(i + 1).is_some_and(|nxt| nxt.text(source) == ":");

        if tok.kind == TokenKind::Ident
            && !is_record_field_name
            && !is_projected_or_quoted(source, tokens, i)
        {
            if txt == "sorry" {
                out.push(EscapeTokenInfo {
                    kind: EscapeKind::Sorry,
                    line: tok.line,
                    text: "sorry".into(),
                    enclosing_decl: enclosing_decl.map(str::to_string),
                });
            } else if txt == "native_decide" {
                out.push(EscapeTokenInfo {
                    kind: EscapeKind::NativeDecide,
                    line: tok.line,
                    text: "native_decide".into(),
                    enclosing_decl: enclosing_decl.map(str::to_string),
                });
            } else if txt == "Lean"
                && i + 2 < end
                && tokens[i + 1].kind == TokenKind::Symbol
                && tokens[i + 1].text(source) == "."
                && tok.end == tokens[i + 1].start
                && tokens[i + 1].end == tokens[i + 2].start
                && tokens[i + 2].kind == TokenKind::Ident
            {
                let rhs = tokens[i + 2].text(source);
                if rhs == "ofReduceBool" {
                    out.push(EscapeTokenInfo {
                        kind: EscapeKind::OfReduceBool,
                        line: tok.line,
                        text: "Lean.ofReduceBool".into(),
                        enclosing_decl: enclosing_decl.map(str::to_string),
                    });
                    prev_line = tokens[i + 2].line;
                    i += 3;
                    continue;
                } else if rhs == "trustCompiler" {
                    out.push(EscapeTokenInfo {
                        kind: EscapeKind::TrustCompiler,
                        line: tok.line,
                        text: "Lean.trustCompiler".into(),
                        enclosing_decl: enclosing_decl.map(str::to_string),
                    });
                    prev_line = tokens[i + 2].line;
                    i += 3;
                    continue;
                }
            } else if txt == "ofReduceBool" {
                out.push(EscapeTokenInfo {
                    kind: EscapeKind::OfReduceBool,
                    line: tok.line,
                    text: "ofReduceBool".into(),
                    enclosing_decl: enclosing_decl.map(str::to_string),
                });
            } else if txt == "trustCompiler" {
                out.push(EscapeTokenInfo {
                    kind: EscapeKind::TrustCompiler,
                    line: tok.line,
                    text: "trustCompiler".into(),
                    enclosing_decl: enclosing_decl.map(str::to_string),
                });
            }
        }
        if matches!(txt, "(" | "[" | "{" | "⟨" | "@[" | "#[") {
            depth += 1;
        } else if matches!(txt, ")" | "]" | "}" | "⟩") {
            depth = depth.saturating_sub(1);
        }
        prev_line = tok.line;
        i += 1;
    }
}

fn skip_balanced(source: &str, tokens: &[Token], open_idx: usize, limit: usize) -> usize {
    let mut depth = 0usize;
    let mut i = open_idx;
    while i < limit {
        let txt = tokens[i].text(source);
        if matches!(txt, "(" | "[" | "{" | "⟨" | "@[" | "#[") {
            depth += 1;
        } else if matches!(txt, ")" | "]" | "}" | "⟩") {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return i + 1;
            }
        }
        i += 1;
    }
    limit
}

fn extract_where_fields(source: &str, tokens: &[Token], start: usize, end: usize) -> Vec<String> {
    let mut fields = Vec::new();
    let mut depth = 0usize;
    let mut where_idx = None;
    for (idx, tok) in tokens.iter().enumerate().take(end).skip(start) {
        let txt = tok.text(source);
        if depth == 0 && tok.kind == TokenKind::Ident && txt == "where" {
            where_idx = Some(idx);
            break;
        }
        if matches!(txt, "(" | "[" | "{" | "⟨") {
            depth += 1;
        } else if matches!(txt, ")" | "]" | "}" | "⟩") {
            depth = depth.saturating_sub(1);
        }
    }
    let Some(widx) = where_idx else {
        return fields;
    };
    let mut i = widx + 1;
    let mut field_col = None;
    let mut prev_line = tokens[widx].line;
    depth = 0;

    while i < end {
        let tok = &tokens[i];
        let txt = tok.text(source);
        let new_line = tok.line > prev_line;
        if depth == 0 && tok.kind == TokenKind::Ident && txt == "deriving" {
            break;
        }
        if depth == 0 && new_line && tok.is_ident_like() {
            let fcol = *field_col.get_or_insert(tok.col);
            if tok.col == fcol
                && tokens
                    .get(i + 1)
                    .is_some_and(|nxt| matches!(nxt.text(source), ":" | "(" | "{" | "[" | ":="))
            {
                fields.push(tok.ident_name(source).to_string());
            }
        }
        if matches!(txt, "(" | "[" | "{" | "⟨") {
            depth += 1;
        } else if matches!(txt, ")" | "]" | "}" | "⟩") {
            depth = depth.saturating_sub(1);
        }
        prev_line = tok.line;
        i += 1;
    }
    fields
}

fn extract_inductive_ctors(source: &str, tokens: &[Token], start: usize, end: usize) -> Vec<String> {
    let mut ctors = Vec::new();
    let mut depth = 0usize;
    let mut i = start;
    while i < end {
        let tok = &tokens[i];
        let txt = tok.text(source);
        if depth == 0 && tok.kind == TokenKind::Ident && txt == "deriving" {
            break;
        }
        if depth == 0 && txt == "|" && i + 1 < end && tokens[i + 1].is_ident_like() {
            ctors.push(tokens[i + 1].ident_name(source).to_string());
        }
        if matches!(txt, "(" | "[" | "{" | "⟨") {
            depth += 1;
        } else if matches!(txt, ")" | "]" | "}" | "⟩") {
            depth = depth.saturating_sub(1);
        }
        i += 1;
    }
    ctors
}

fn extract_instance_head(
    source: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
) -> (Option<String>, Option<String>) {
    let mut depth = 0usize;
    let mut colon_idx = None;
    for (idx, tok) in tokens.iter().enumerate().take(end).skip(start) {
        let txt = tok.text(source);
        if depth == 0 && txt == ":" {
            colon_idx = Some(idx);
            break;
        }
        if matches!(txt, "(" | "[" | "{" | "⟨") {
            depth += 1;
        } else if matches!(txt, ")" | "]" | "}" | "⟩") {
            depth = depth.saturating_sub(1);
        }
    }
    let Some(cidx) = colon_idx else {
        return (None, None);
    };
    let Some((class_segs, mut next_i)) = read_dotted_name(source, tokens, cidx + 1) else {
        return (None, None);
    };
    let class_name = class_segs.last().cloned();
    while next_i < end && tokens[next_i].text(source) == "(" {
        next_i += 1;
    }
    let target_type =
        read_dotted_name(source, tokens, next_i).and_then(|(segs, _)| segs.last().cloned());
    (class_name, target_type)
}

fn find_decl_body_start(source: &str, tokens: &[Token], start: usize, end: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate().take(end).skip(start) {
        let txt = tok.text(source);
        if depth == 0 && (txt == ":=" || txt == "|") {
            return Some(idx + 1);
        }
        if matches!(txt, "(" | "[" | "{" | "⟨") {
            depth += 1;
        } else if matches!(txt, ")" | "]" | "}" | "⟩") {
            depth = depth.saturating_sub(1);
        }
    }
    None
}

fn is_projected_or_quoted(source: &str, tokens: &[Token], idx: usize) -> bool {
    if idx == 0 {
        return false;
    }
    let prev = &tokens[idx - 1];
    let tok = &tokens[idx];
    prev.end == tok.start
        && (prev.kind == TokenKind::Backtick
            || (prev.kind == TokenKind::Symbol && prev.text(source) == "."))
}

fn collect_symbol_refs(
    source: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
    self_name: &str,
    out: &mut Vec<LeanSymbolRef>,
) {
    let mut seen_on_line: HashSet<(usize, String)> = HashSet::new();
    let mut i = start;
    while i < end {
        let tok = &tokens[i];
        if tok.is_ident_like() && !is_projected_or_quoted(source, tokens, i) {
            if let Some((segs, next_i)) = read_dotted_name(source, tokens, i) {
                let full_path = segs.join(".");
                let leaf = segs.last().cloned().unwrap_or_default();
                if leaf != self_name && !is_lean_noise_keyword(&leaf) {
                    if seen_on_line.insert((tok.line, full_path.clone())) {
                        out.push(LeanSymbolRef {
                            name: leaf,
                            full_path,
                            line: tok.line,
                        });
                    }
                }
                i = next_i;
                continue;
            }
        }
        i += 1;
    }
}

fn is_lean_noise_keyword(s: &str) -> bool {
    matches!(
        s,
        "by" | "fun"
            | "let"
            | "have"
            | "show"
            | "from"
            | "in"
            | "if"
            | "then"
            | "else"
            | "match"
            | "with"
            | "do"
            | "return"
            | "where"
            | "for"
            | "while"
            | "try"
            | "catch"
            | "finally"
            | "Type"
            | "Prop"
            | "Sort"
            | "true"
            | "false"
            | "intro"
            | "intros"
            | "rintro"
            | "exact"
            | "apply"
            | "refine"
            | "rw"
            | "simp"
            | "only"
            | "at"
            | "rfl"
            | "cases"
            | "rcases"
            | "induction"
            | "constructor"
            | "obtain"
            | "calc"
            | "omega"
            | "ring"
            | "linarith"
            | "trivial"
            | "assumption"
            | "_"
    )
}

/// Computes a structural body token count and FNV-1a 64-bit hash over declaration body tokens
/// for cross-file clone detection. Hashes literals verbatim and skips pure constant data tables
/// (fewer than 3 non-literal identifier tokens) so numeric certificate lists never false-collide.
fn fingerprint_lean_body(
    source: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
) -> (usize, Option<u64>) {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut nodes = 0usize;
    let mut ident_count = 0usize;

    for tok in &tokens[start..end] {
        let tag: &[u8] = match tok.kind {
            TokenKind::Ident => {
                ident_count += 1;
                let s = tok.text(source);
                if is_lean_noise_keyword(s) {
                    s.as_bytes()
                } else if s.chars().next().is_some_and(char::is_uppercase) {
                    b"T"
                } else {
                    b"v"
                }
            }
            TokenKind::GuillemetIdent => {
                ident_count += 1;
                b"v"
            }
            TokenKind::Number | TokenKind::StringLit | TokenKind::CharLit => {
                tok.text(source).as_bytes()
            }
            TokenKind::Backtick => b"`",
            TokenKind::Symbol => tok.text(source).as_bytes(),
        };
        for &b in tag {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
        nodes += 1;
    }

    if nodes >= 16 && ident_count >= 3 {
        (nodes, Some(hash))
    } else {
        (0, None)
    }
}
