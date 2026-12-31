#![forbid(unsafe_code)]

use crate::lexer::{Token, TokenKind, lex_lean};
use crate::packages::{
    LakeExeSpec, LakeLibSpec, LakeOptionsSummary, LakePackageInfo, apply_lean_cli_args,
    normalize_src_dir,
};

struct LakeBlockOptions {
    src_dir: Option<String>,
    roots: Vec<String>,
    root: Option<String>,
    options: LakeOptionsSummary,
}

/// Parses `lakefile.lean` using the Lean 4 lexer token stream (zero regex shortcuts).
pub fn parse_lakefile_lean(
    raw: &str,
    manifest_path: &str,
    root_dir: &str,
    fallback_name: &str,
) -> LakePackageInfo {
    let lexed = lex_lean(raw);
    let tokens = &lexed.tokens;
    let n = tokens.len();

    let mut name = fallback_name.to_string();
    let mut src_dir = None;
    let mut libs = Vec::new();
    let mut exes = Vec::new();
    let mut internal_deps = Vec::new();
    let mut external_deps = Vec::new();
    let mut auto_implicit_disabled = false;
    let mut pkg_options = LakeOptionsSummary::default();

    let mut i = 0usize;
    while i < n {
        let tok = &tokens[i];
        if tok.kind != TokenKind::Ident {
            i += 1;
            continue;
        }
        let txt = tok.text(raw);
        if txt == "package" && i + 1 < n && tokens[i + 1].is_ident_like() {
            name = tokens[i + 1].ident_name(raw).to_string();
            let block_end = find_lake_block_end(raw, tokens, i + 2, tok.col);
            let opts = parse_lake_block_options(raw, tokens, i + 2, block_end);
            if opts.src_dir.is_some() {
                src_dir = opts.src_dir;
            }
            if opts.options.auto_implicit == Some(false) {
                auto_implicit_disabled = true;
            }
            pkg_options = opts.options;
            i = block_end;
            continue;
        }
        if txt == "lean_lib" && i + 1 < n && tokens[i + 1].is_ident_like() {
            let lib_name = tokens[i + 1].ident_name(raw).to_string();
            let block_end = find_lake_block_end(raw, tokens, i + 2, tok.col);
            let opts = parse_lake_block_options(raw, tokens, i + 2, block_end);
            let roots = if opts.roots.is_empty() {
                vec![lib_name.clone()]
            } else {
                opts.roots
            };
            let lib_auto_off = opts.options.auto_implicit == Some(false);
            libs.push(LakeLibSpec {
                name: lib_name,
                src_dir: opts.src_dir,
                roots,
                auto_implicit_disabled: lib_auto_off,
                options: opts.options,
            });
            i = block_end;
            continue;
        }
        if txt == "lean_exe" && i + 1 < n && tokens[i + 1].is_ident_like() {
            let exe_name = tokens[i + 1].ident_name(raw).to_string();
            let block_end = find_lake_block_end(raw, tokens, i + 2, tok.col);
            let opts = parse_lake_block_options(raw, tokens, i + 2, block_end);
            let root_mod = opts.root.unwrap_or_else(|| exe_name.clone());
            exes.push(LakeExeSpec {
                name: exe_name,
                src_dir: opts.src_dir,
                root: root_mod,
            });
            i = block_end;
            continue;
        }
        if txt == "require" && i + 1 < n {
            let block_end = find_lake_block_end(raw, tokens, i + 1, tok.col);
            parse_lake_require(
                raw,
                tokens,
                i + 1,
                block_end,
                &mut internal_deps,
                &mut external_deps,
            );
            i = block_end;
            continue;
        }
        i += 1;
    }

    if !auto_implicit_disabled && !libs.is_empty() && libs.iter().all(|l| l.auto_implicit_disabled)
    {
        auto_implicit_disabled = true;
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

fn find_lake_block_end(raw: &str, tokens: &[Token], start: usize, anchor_col: usize) -> usize {
    let mut i = start;
    let mut depth = 0usize;
    let mut prev_line = tokens[start.saturating_sub(1)].line;
    while i < tokens.len() {
        let tok = &tokens[i];
        let txt = tok.text(raw);
        let new_line = tok.line > prev_line;
        if depth == 0
            && new_line
            && tok.col <= anchor_col
            && (txt == "@["
                || (tok.kind == TokenKind::Ident
                    && matches!(
                        txt,
                        "package"
                            | "lean_lib"
                            | "lean_exe"
                            | "require"
                            | "script"
                            | "target"
                            | "extern_lib"
                            | "def"
                            | "open"
                            | "import"
                    )))
        {
            return i;
        }
        if matches!(txt, "(" | "[" | "{" | "⟨" | "@[" | "#[") {
            depth += 1;
        } else if matches!(txt, ")" | "]" | "}" | "⟩") {
            depth = depth.saturating_sub(1);
        }
        prev_line = tok.line;
        i += 1;
    }
    tokens.len()
}

fn parse_lake_block_options(
    raw: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
) -> LakeBlockOptions {
    let mut src_dir = None;
    let mut roots = Vec::new();
    let mut root = None;
    let mut options = LakeOptionsSummary::default();

    let mut i = start;
    while i + 2 < end {
        if tokens[i].kind == TokenKind::Ident && tokens[i + 1].text(raw) == ":=" {
            let field = tokens[i].text(raw);
            let val_idx = i + 2;
            match field {
                "srcDir" => {
                    if tokens[val_idx].kind == TokenKind::StringLit {
                        src_dir = normalize_src_dir(&unquote_lean_str(tokens[val_idx].text(raw)));
                    }
                }
                "root" => {
                    if let Some(name) = read_backtick_or_ident(raw, tokens, val_idx, end) {
                        root = Some(name);
                    }
                }
                "roots" => {
                    if tokens[val_idx].text(raw) == "#[" || tokens[val_idx].text(raw) == "[" {
                        let arr_end = find_bracket_close(raw, tokens, val_idx, end);
                        let mut j = val_idx + 1;
                        while j < arr_end {
                            if tokens[j].kind == TokenKind::Backtick
                                && let Some(name) = read_backtick_or_ident(raw, tokens, j, arr_end)
                            {
                                roots.push(name);
                            }
                            j += 1;
                        }
                    }
                }
                "leanOptions" => {
                    if tokens[val_idx].text(raw) == "#[" || tokens[val_idx].text(raw) == "[" {
                        let arr_end = find_bracket_close(raw, tokens, val_idx, end);
                        parse_lake_lean_options(raw, tokens, val_idx, arr_end, &mut options);
                    }
                }
                "moreLeanArgs" | "weakLeanArgs" => {
                    if tokens[val_idx].text(raw) == "#[" || tokens[val_idx].text(raw) == "[" {
                        let arr_end = find_bracket_close(raw, tokens, val_idx, end);
                        let strs: Vec<String> = tokens[val_idx + 1..arr_end]
                            .iter()
                            .filter(|t| t.kind == TokenKind::StringLit)
                            .map(|t| unquote_lean_str(t.text(raw)))
                            .collect();
                        let refs: Vec<&str> = strs.iter().map(String::as_str).collect();
                        apply_lean_cli_args(&refs, &mut options);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }

    LakeBlockOptions {
        src_dir,
        roots,
        root,
        options,
    }
}

fn parse_lake_lean_options(
    raw: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
    out: &mut LakeOptionsSummary,
) {
    let mut i = start;
    while i < end {
        if tokens[i].kind == TokenKind::Backtick
            && let Some(opt_name) = read_backtick_or_ident(raw, tokens, i, end)
        {
            let mut j = i + 2;
            while j < end && !matches!(tokens[j].text(raw), "⟩" | ")" | "]") {
                let txt = tokens[j].text(raw);
                match opt_name.as_str() {
                    "autoImplicit" => {
                        if txt == "false" {
                            out.auto_implicit = Some(false);
                            break;
                        } else if txt == "true" {
                            out.auto_implicit = Some(true);
                            break;
                        }
                    }
                    "linter.all" if txt == "false" => {
                        out.linter_all_disabled = true;
                        break;
                    }
                    "maxHeartbeats" => {
                        if let Ok(n) = txt.parse::<u64>() {
                            out.max_heartbeats = Some(n);
                            break;
                        }
                    }
                    "synthInstance.maxHeartbeats" => {
                        if let Ok(n) = txt.parse::<u64>() {
                            out.synth_max_heartbeats = Some(n);
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
        }
        i += 1;
    }
}

fn parse_lake_require(
    raw: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
    internal_deps: &mut Vec<String>,
    external_deps: &mut Vec<String>,
) {
    if start >= end {
        return;
    }
    let mut dep_name = if tokens[start].kind == TokenKind::StringLit {
        unquote_lean_str(tokens[start].text(raw))
    } else if tokens[start].is_ident_like() {
        tokens[start].ident_name(raw).to_string()
    } else {
        return;
    };

    if start + 2 < end && tokens[start + 1].text(raw) == "/" {
        let rhs = &tokens[start + 2];
        if rhs.kind == TokenKind::StringLit {
            dep_name = unquote_lean_str(rhs.text(raw));
        } else if rhs.is_ident_like() {
            dep_name = rhs.ident_name(raw).to_string();
        }
    }

    let mut is_local_path = false;
    let mut i = start;
    while i < end {
        if tokens[i].kind == TokenKind::Ident && tokens[i].text(raw) == "from" {
            if i + 1 < end && tokens[i + 1].kind == TokenKind::StringLit {
                is_local_path = true;
            }
            break;
        }
        i += 1;
    }

    if is_local_path {
        if !internal_deps.contains(&dep_name) {
            internal_deps.push(dep_name);
        }
    } else if !external_deps.contains(&dep_name) {
        external_deps.push(dep_name);
    }
}

fn read_backtick_or_ident(
    raw: &str,
    tokens: &[Token],
    idx: usize,
    limit: usize,
) -> Option<String> {
    let start = if tokens[idx].kind == TokenKind::Backtick {
        idx + 1
    } else {
        idx
    };
    if start >= limit || !tokens[start].is_ident_like() {
        return None;
    }
    let mut out = tokens[start].ident_name(raw).to_string();
    let mut i = start + 1;
    while i + 1 < limit
        && tokens[i].text(raw) == "."
        && tokens[i - 1].end == tokens[i].start
        && tokens[i].end == tokens[i + 1].start
        && tokens[i + 1].is_ident_like()
    {
        out.push('.');
        out.push_str(tokens[i + 1].ident_name(raw));
        i += 2;
    }
    Some(out)
}

fn find_bracket_close(raw: &str, tokens: &[Token], open_idx: usize, limit: usize) -> usize {
    let mut depth = 0usize;
    let mut i = open_idx;
    while i < limit {
        let txt = tokens[i].text(raw);
        if matches!(txt, "[" | "#[" | "@[") {
            depth += 1;
        } else if txt == "]" {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return i;
            }
        }
        i += 1;
    }
    limit
}

fn unquote_lean_str(s: &str) -> String {
    let inner = s
        .strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .unwrap_or(s);
    inner.replace("\\\"", "\"").replace("\\\\", "\\")
}
