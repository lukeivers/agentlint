#![forbid(unsafe_code)]

use crate::lexer::{Token, TokenKind};
use crate::parser_decl::{
    extract_typeclass_bounds, parse_declaration, read_dotted_name, scan_escape_tokens,
};
use crate::syntax::{
    AttrCommandInfo, AttrItem, AttrScope, DeclKind, DeclModifiers, EscapeKind, EscapeTokenInfo,
    LeanImportInfo, OpenInfo, ParsedLeanFile, SetOptionInfo,
};
use crate::tactics::analyze_tactic_blocks;

#[derive(Debug, Clone)]
enum ScopeFrame {
    Namespace(Vec<String>),
    Section(Option<String>),
    Mutual,
}

/// Indentation- and scope-aware Lean 4 structural command & declaration parser.
pub fn parse_lean(source: &str, tokens: &[Token]) -> ParsedLeanFile {
    let mut out = ParsedLeanFile::default();
    let mut scope_stack: Vec<ScopeFrame> = Vec::new();
    let mut pending_attrs: Vec<AttrItem> = Vec::new();
    let mut pending_mods = DeclModifiers::default();
    let mut decl_anchor_col: Option<usize> = None;

    let n = tokens.len();
    let mut i = 0usize;

    while i < n {
        let tok = &tokens[i];
        let txt = tok.text(source);

        // Lean 4.22+ `module` header command (only valid before imports/declarations)
        if tok.kind == TokenKind::Ident
            && txt == "module"
            && !out.has_module_header
            && out.imports.is_empty()
            && out.decls.is_empty()
            && tok.col == 1
            && tokens.get(i + 1).is_none_or(|nxt| nxt.line > tok.line)
        {
            out.has_module_header = true;
            i += 1;
            continue;
        }

        if tok.kind == TokenKind::Ident && txt == "prelude" && tok.col == 1 {
            i += 1;
            continue;
        }

        // Declaration attributes `@[...]`
        if txt == "@[" {
            if decl_anchor_col.is_none() {
                decl_anchor_col = Some(tok.col);
            }
            let (items, next_i) = parse_attr_bracket(source, tokens, i);
            pending_attrs.extend(items);
            i = next_i;
            continue;
        }

        // Declaration / import / section modifiers
        if tok.kind == TokenKind::Ident && apply_modifier(txt, &mut pending_mods) {
            if decl_anchor_col.is_none() {
                decl_anchor_col = Some(tok.col);
            }
            i += 1;
            continue;
        }

        // Import command: `[public|private] [meta] import [all] Mod.Path`
        if tok.kind == TokenKind::Ident && txt == "import" {
            let imp_line = tok.line;
            i += 1;
            let mut is_all = false;
            if i < n && tokens[i].kind == TokenKind::Ident && tokens[i].text(source) == "all" {
                is_all = true;
                i += 1;
            }
            if let Some((segs, next_i)) = read_dotted_name(source, tokens, i) {
                let raw_path = segs.join(".");
                out.imports.push(LeanImportInfo {
                    raw_path,
                    segments: segs,
                    line: imp_line,
                    is_public: pending_mods.is_public,
                    is_private: pending_mods.is_private,
                    is_meta: pending_mods.is_meta,
                    is_all,
                });
                i = next_i;
            }
            pending_attrs.clear();
            pending_mods = DeclModifiers::default();
            decl_anchor_col = None;
            continue;
        }

        // Scope commands: `namespace`, `section`, `mutual`, `end`
        if tok.kind == TokenKind::Ident && txt == "namespace" {
            i += 1;
            if let Some((segs, next_i)) = read_dotted_name(source, tokens, i) {
                scope_stack.push(ScopeFrame::Namespace(segs));
                i = next_i;
            }
            pending_attrs.clear();
            pending_mods = DeclModifiers::default();
            decl_anchor_col = None;
            continue;
        }

        if tok.kind == TokenKind::Ident && txt == "section" {
            let sec_line = tok.line;
            i += 1;
            let sec_name = if i < n
                && tokens[i].line == sec_line
                && tokens[i].is_ident_like()
                && !is_command_keyword(tokens[i].text(source))
            {
                let (segs, next_i) = read_dotted_name(source, tokens, i).unwrap_or((Vec::new(), i));
                i = next_i;
                if segs.is_empty() {
                    None
                } else {
                    Some(segs.join("."))
                }
            } else {
                None
            };
            scope_stack.push(ScopeFrame::Section(sec_name));
            pending_attrs.clear();
            pending_mods = DeclModifiers::default();
            decl_anchor_col = None;
            continue;
        }

        if tok.kind == TokenKind::Ident && txt == "mutual" {
            scope_stack.push(ScopeFrame::Mutual);
            i += 1;
            pending_attrs.clear();
            pending_mods = DeclModifiers::default();
            decl_anchor_col = None;
            continue;
        }

        if tok.kind == TokenKind::Ident && txt == "end" {
            let end_line = tok.line;
            i += 1;
            let target = if i < n
                && tokens[i].line == end_line
                && tokens[i].is_ident_like()
                && !is_command_keyword(tokens[i].text(source))
            {
                let (segs, next_i) = read_dotted_name(source, tokens, i).unwrap_or((Vec::new(), i));
                i = next_i;
                if segs.is_empty() {
                    None
                } else {
                    Some(segs)
                }
            } else {
                None
            };
            pop_scope(&mut scope_stack, target.as_deref());
            pending_attrs.clear();
            pending_mods = DeclModifiers::default();
            decl_anchor_col = None;
            continue;
        }

        // `open [scoped] ... [in]`
        if tok.kind == TokenKind::Ident && txt == "open" {
            let (open_info, next_i) = parse_open_command(source, tokens, i);
            out.opens.push(open_info);
            i = next_i;
            pending_attrs.clear();
            pending_mods = DeclModifiers::default();
            decl_anchor_col = None;
            continue;
        }

        // `set_option <opt> <val> [in]`
        if tok.kind == TokenKind::Ident && txt == "set_option" {
            let (opt_info, next_i) = parse_set_option_command(source, tokens, i);
            if let Some(info) = opt_info {
                out.set_options.push(info);
            }
            i = next_i;
            pending_attrs.clear();
            pending_mods = DeclModifiers::default();
            decl_anchor_col = None;
            continue;
        }

        // `attribute [...] <targets> [in]`
        if tok.kind == TokenKind::Ident && txt == "attribute" {
            let (attr_cmd, next_i) = parse_attribute_command(source, tokens, i);
            if let Some(cmd) = attr_cmd {
                out.attr_commands.push(cmd);
            }
            i = next_i;
            pending_attrs.clear();
            pending_mods = DeclModifiers::default();
            decl_anchor_col = None;
            continue;
        }

        // `variable` / `variables`: extract `[ClassName ...]` typeclass bounds
        if tok.kind == TokenKind::Ident && matches!(txt, "variable" | "variables") {
            let cmd_end = find_command_end(source, tokens, i + 1, tok.col);
            extract_typeclass_bounds(source, tokens, i + 1, cmd_end, &mut out.trait_uses);
            i = cmd_end;
            pending_attrs.clear();
            pending_mods = DeclModifiers::default();
            decl_anchor_col = None;
            continue;
        }

        // `universe` / `universes`
        if tok.kind == TokenKind::Ident && matches!(txt, "universe" | "universes") {
            let cmd_end = find_command_end(source, tokens, i + 1, tok.col);
            i = cmd_end;
            pending_attrs.clear();
            pending_mods = DeclModifiers::default();
            decl_anchor_col = None;
            continue;
        }

        // Declarations (`theorem`, `lemma`, `def`, `abbrev`, `opaque`, `axiom`, `structure`,
        // `class`, `inductive`, `coinductive`, `instance`, `example`, `macro`, `syntax`, `elab`)
        if tok.kind == TokenKind::Ident
            && let Some(kind) = match_decl_kind(txt)
        {
            let anchor_col = decl_anchor_col.unwrap_or(tok.col);
            let decl_end = find_command_end(source, tokens, i + 1, anchor_col);
            let attrs = std::mem::take(&mut pending_attrs);
            let mods = std::mem::take(&mut pending_mods);
            decl_anchor_col = None;
            let ns_prefix = current_namespace(&scope_stack);

            parse_declaration(
                source,
                tokens,
                kind,
                i,
                decl_end,
                attrs,
                mods,
                &ns_prefix,
                &mut out,
            );
            i = decl_end;
            continue;
        }

        // Any other command (`initialize`, `#eval`, `notation`, `infix`, Lake DSL, etc.):
        // still scan for `sorry`/`native_decide`/`Lean.ofReduceBool`/`by` blocks so nothing hides!
        let cmd_anchor = decl_anchor_col.unwrap_or(tok.col);
        pending_attrs.clear();
        pending_mods = DeclModifiers::default();
        decl_anchor_col = None;

        let cmd_end = find_command_end(source, tokens, i + 1, cmd_anchor);
        let is_syntax_only = tok.kind == TokenKind::Ident
            && matches!(
                txt,
                "notation"
                    | "infix"
                    | "infixl"
                    | "infixr"
                    | "prefix"
                    | "postfix"
                    | "declare_syntax_cat"
            );
        if !is_syntax_only {
            scan_escape_tokens(source, tokens, i, cmd_end, None, false, &mut out.escapes);
            let blocks = analyze_tactic_blocks(source, tokens, i, cmd_end, None);
            for b in &blocks {
                for &ln in &b.admit_lines {
                    out.escapes.push(EscapeTokenInfo {
                        kind: EscapeKind::Admit,
                        line: ln,
                        text: "admit".into(),
                        enclosing_decl: None,
                    });
                }
            }
            out.tactic_blocks.extend(blocks);
        }
        i = cmd_end;
    }

    out
}

fn apply_modifier(txt: &str, mods: &mut DeclModifiers) -> bool {
    match txt {
        "private" => mods.is_private = true,
        "protected" => mods.is_protected = true,
        "public" => mods.is_public = true,
        "meta" => mods.is_meta = true,
        "noncomputable" => mods.is_noncomputable = true,
        "partial" => mods.is_partial = true,
        "unsafe" => mods.is_unsafe = true,
        "local" => mods.is_local = true,
        "scoped" => mods.is_scoped = true,
        "nonrec" => {}
        _ => return false,
    }
    true
}

fn match_decl_kind(txt: &str) -> Option<DeclKind> {
    match txt {
        "theorem" => Some(DeclKind::Theorem),
        "lemma" => Some(DeclKind::Lemma),
        "def" => Some(DeclKind::Def),
        "abbrev" => Some(DeclKind::Abbrev),
        "opaque" => Some(DeclKind::Opaque),
        "axiom" => Some(DeclKind::Axiom),
        "structure" => Some(DeclKind::Structure),
        "class" => Some(DeclKind::Class),
        "inductive" | "coinductive" => Some(DeclKind::Inductive),
        "instance" => Some(DeclKind::Instance),
        "example" => Some(DeclKind::Example),
        "macro" | "macro_rules" => Some(DeclKind::Macro),
        "syntax" => Some(DeclKind::Syntax),
        "elab" | "elab_rules" => Some(DeclKind::Elab),
        _ => None,
    }
}

fn parse_attr_bracket(source: &str, tokens: &[Token], open_idx: usize) -> (Vec<AttrItem>, usize) {
    let n = tokens.len();
    let mut items = Vec::new();
    let mut i = open_idx + 1;
    let mut depth = 1usize;
    let mut seg_start = i;

    while i < n && depth > 0 {
        let txt = tokens[i].text(source);
        if matches!(txt, "(" | "[" | "{" | "⟨" | "@[" | "#[") {
            depth += 1;
        } else if matches!(txt, ")" | "]" | "}" | "⟩") {
            depth -= 1;
            if depth == 0 {
                if let Some(item) = parse_single_attr_item(source, tokens, seg_start, i) {
                    items.push(item);
                }
                i += 1;
                break;
            }
        } else if depth == 1 && txt == "," {
            if let Some(item) = parse_single_attr_item(source, tokens, seg_start, i) {
                items.push(item);
            }
            seg_start = i + 1;
        }
        i += 1;
    }

    (items, i)
}

fn parse_single_attr_item(
    source: &str,
    tokens: &[Token],
    mut start: usize,
    end: usize,
) -> Option<AttrItem> {
    if start >= end {
        return None;
    }
    let line = tokens[start].line;
    let mut scope = AttrScope::Global;
    let mut is_removal = false;

    while start < end {
        let txt = tokens[start].text(source);
        if tokens[start].kind == TokenKind::Ident && txt == "local" {
            scope = AttrScope::Local;
            start += 1;
        } else if tokens[start].kind == TokenKind::Ident && txt == "scoped" {
            scope = AttrScope::Scoped;
            start += 1;
        } else if txt == "-" {
            is_removal = true;
            start += 1;
        } else {
            break;
        }
    }

    if start >= end {
        return None;
    }
    let (segs, _) = read_dotted_name(source, tokens, start)?;
    Some(AttrItem {
        name: segs.join("."),
        scope,
        is_removal,
        line,
    })
}

fn parse_open_command(source: &str, tokens: &[Token], open_idx: usize) -> (OpenInfo, usize) {
    let n = tokens.len();
    let open_tok = &tokens[open_idx];
    let open_col = open_tok.col;
    let mut i = open_idx + 1;
    let mut is_scoped = false;
    let mut targets = Vec::new();
    let mut has_in = false;

    if i < n && tokens[i].kind == TokenKind::Ident && tokens[i].text(source) == "scoped" {
        is_scoped = true;
        i += 1;
    }

    let mut depth = 0usize;
    let mut prev_line = open_tok.line;
    while i < n {
        let tok = &tokens[i];
        let txt = tok.text(source);
        let new_line = tok.line > prev_line;

        if depth == 0 {
            if tok.kind == TokenKind::Ident && txt == "in" {
                has_in = true;
                i += 1;
                break;
            }
            if new_line && (tok.col <= open_col || is_command_start(source, tok)) {
                break;
            }
            if tok.is_ident_like() && !matches!(txt, "hiding" | "renaming") {
                if let Some((segs, next_i)) = read_dotted_name(source, tokens, i) {
                    targets.push(segs.join("."));
                    prev_line = tokens[next_i - 1].line;
                    i = next_i;
                    continue;
                }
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

    (
        OpenInfo {
            is_scoped,
            targets,
            has_in,
            line: open_tok.line,
        },
        i,
    )
}

fn parse_set_option_command(
    source: &str,
    tokens: &[Token],
    opt_idx: usize,
) -> (Option<SetOptionInfo>, usize) {
    let n = tokens.len();
    let opt_tok = &tokens[opt_idx];
    let Some((segs, mut i)) = read_dotted_name(source, tokens, opt_idx + 1) else {
        return (None, opt_idx + 1);
    };
    let option_name = segs.join(".");
    let value = if i < n {
        let v = tokens[i].text(source).to_string();
        i += 1;
        v
    } else {
        String::new()
    };
    let mut has_in = false;
    if i < n && tokens[i].kind == TokenKind::Ident && tokens[i].text(source) == "in" {
        has_in = true;
        i += 1;
    }
    (
        Some(SetOptionInfo {
            option_name,
            value,
            has_in,
            line: opt_tok.line,
        }),
        i,
    )
}

fn parse_attribute_command(
    source: &str,
    tokens: &[Token],
    attr_idx: usize,
) -> (Option<AttrCommandInfo>, usize) {
    let n = tokens.len();
    let attr_tok = &tokens[attr_idx];
    let attr_col = attr_tok.col;
    let mut i = attr_idx + 1;
    if i >= n || tokens[i].text(source) != "[" {
        return (None, i);
    }
    let (items, next_i) = parse_attr_bracket(source, tokens, i);
    i = next_i;

    let mut targets = Vec::new();
    let mut has_in = false;
    let mut prev_line = tokens[i.saturating_sub(1)].line;

    while i < n {
        let tok = &tokens[i];
        let txt = tok.text(source);
        let new_line = tok.line > prev_line;

        if tok.kind == TokenKind::Ident && txt == "in" {
            has_in = true;
            i += 1;
            break;
        }
        if new_line && (tok.col <= attr_col || is_command_start(source, tok)) {
            break;
        }
        if tok.is_ident_like() {
            if let Some((segs, next_j)) = read_dotted_name(source, tokens, i) {
                targets.push(segs.join("."));
                prev_line = tokens[next_j - 1].line;
                i = next_j;
                continue;
            }
        }
        prev_line = tok.line;
        i += 1;
    }

    (
        Some(AttrCommandInfo {
            items,
            targets,
            has_in,
            line: attr_tok.line,
        }),
        i,
    )
}

fn find_command_end(source: &str, tokens: &[Token], start: usize, anchor_col: usize) -> usize {
    let n = tokens.len();
    let mut i = start;
    let mut depth = 0usize;
    let mut prev_line = tokens[start.saturating_sub(1)].line;

    while i < n {
        let tok = &tokens[i];
        let txt = tok.text(source);
        let new_line = tok.line > prev_line;

        if depth == 0 && new_line && (tok.col <= anchor_col || tok.col == 1) && is_command_start(source, tok) {
            return i;
        }

        if matches!(txt, "(" | "[" | "{" | "⟨" | "⟪" | "⦃" | "@[" | "#[") {
            depth += 1;
        } else if matches!(txt, ")" | "]" | "}" | "⟩" | "⟫" | "⦄") {
            depth = depth.saturating_sub(1);
        }
        prev_line = tok.line;
        i += 1;
    }
    n
}

fn is_command_start(source: &str, tok: &Token) -> bool {
    let txt = tok.text(source);
    if txt == "@[" || txt == "#" {
        return true;
    }
    tok.kind == TokenKind::Ident && is_command_keyword(txt)
}

fn is_command_keyword(txt: &str) -> bool {
    matches!(
        txt,
        "import"
            | "public"
            | "private"
            | "protected"
            | "meta"
            | "noncomputable"
            | "partial"
            | "unsafe"
            | "local"
            | "scoped"
            | "nonrec"
            | "theorem"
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
            | "open"
            | "set_option"
            | "attribute"
            | "variable"
            | "variables"
            | "universe"
            | "universes"
            | "export"
            | "macro"
            | "macro_rules"
            | "syntax"
            | "elab"
            | "elab_rules"
            | "notation"
            | "infix"
            | "infixl"
            | "infixr"
            | "prefix"
            | "postfix"
            | "declare_syntax_cat"
            | "initialize"
            | "builtin_initialize"
            | "prelude"
    )
}

fn current_namespace(stack: &[ScopeFrame]) -> String {
    let mut segs: Vec<&str> = Vec::new();
    for frame in stack {
        if let ScopeFrame::Namespace(ns) = frame {
            for s in ns {
                segs.push(s.as_str());
            }
        }
    }
    segs.join(".")
}

fn pop_scope(stack: &mut Vec<ScopeFrame>, target: Option<&[String]>) {
    let Some(target_segs) = target else {
        stack.pop();
        return;
    };
    let target_joined = target_segs.join(".");
    for idx in (0..stack.len()).rev() {
        let matches = match &stack[idx] {
            ScopeFrame::Namespace(ns) => *ns == target_segs || ns.join(".") == target_joined,
            ScopeFrame::Section(Some(sec)) => *sec == target_joined,
            ScopeFrame::Section(None) | ScopeFrame::Mutual => false,
        };
        if matches {
            stack.truncate(idx);
            return;
        }
    }
    stack.pop();
}
