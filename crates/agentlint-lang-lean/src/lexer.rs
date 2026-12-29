#![forbid(unsafe_code)]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentKind {
    Line,
    Block,
    DocBlock,
    ModDoc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Ident,
    GuillemetIdent,
    Number,
    StringLit,
    CharLit,
    Backtick,
    Symbol,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub col: usize,
}

impl Token {
    pub fn text<'a>(&self, source: &'a str) -> &'a str {
        &source[self.start..self.end]
    }

    /// Returns the unescaped identifier name (strips `«` and `»` from guillemet identifiers).
    pub fn ident_name<'a>(&self, source: &'a str) -> &'a str {
        let raw = self.text(source);
        if self.kind == TokenKind::GuillemetIdent {
            raw.strip_prefix('«')
                .and_then(|s| s.strip_suffix('»'))
                .unwrap_or(raw)
        } else {
            raw
        }
    }

    pub fn is_ident_like(&self) -> bool {
        matches!(self.kind, TokenKind::Ident | TokenKind::GuillemetIdent)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommentToken {
    pub kind: CommentKind,
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexError {
    pub line: usize,
    pub col: usize,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct LexResult {
    pub tokens: Vec<Token>,
    pub comments: Vec<CommentToken>,
    pub errors: Vec<LexError>,
}

/// Full Lean 4 lexical scanner with exact 1-based line/column spans, nested `/- ... -/` comments,
/// doc comments (`/--`, `/-!`), raw strings (`r#"..."#`), interpolated strings (`s!"..."`,
/// `m!"..."`, `f!"..."`), char literals distinguished cleanly from identifier primes (`x'`, `h''`)
/// and Mathlib operators (`''`, `(f + g)'`), French guillemet identifiers (`«...»`), and Unicode
/// mathematical identifiers.
pub fn lex_lean(source: &str) -> LexResult {
    let mut tokens = Vec::new();
    let mut comments = Vec::new();
    let mut errors = Vec::new();
    let bytes = source.as_bytes();
    let len = bytes.len();

    let mut i = if source.starts_with('\u{feff}') { 3 } else { 0 };
    let mut line = 1usize;
    let mut col = 1usize;

    while i < len {
        let b = bytes[i];

        // Whitespace
        if b == b'\n' {
            line += 1;
            col = 1;
            i += 1;
            continue;
        }
        if b == b'\r' || b == b' ' || b == b'\t' {
            col += 1;
            i += 1;
            continue;
        }

        // `--` line comment
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            let start = i;
            let start_line = line;
            let start_col = col;
            i += 2;
            col += 2;
            while i < len && bytes[i] != b'\n' {
                let ch = next_char(source, i);
                i += ch.len_utf8();
                col += 1;
            }
            comments.push(CommentToken {
                kind: CommentKind::Line,
                start,
                end: i,
                line: start_line,
                col: start_col,
            });
            continue;
        }

        // Nested `/- ... -/` block comment (including `/--` and `/-!`; `/--/` is empty block comment)
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'-' {
            let start = i;
            let start_line = line;
            let start_col = col;
            let is_empty_block = i + 3 < len && bytes[i + 2] == b'-' && bytes[i + 3] == b'/';
            let kind = if is_empty_block {
                CommentKind::Block
            } else if i + 2 < len && bytes[i + 2] == b'-' {
                CommentKind::DocBlock
            } else if i + 2 < len && bytes[i + 2] == b'!' {
                CommentKind::ModDoc
            } else {
                CommentKind::Block
            };
            i += 2;
            col += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if bytes[i] == b'\n' {
                    line += 1;
                    col = 1;
                    i += 1;
                } else if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'-' {
                    depth += 1;
                    i += 2;
                    col += 2;
                } else if bytes[i] == b'-' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                    col += 2;
                } else {
                    let ch = next_char(source, i);
                    i += ch.len_utf8();
                    col += 1;
                }
            }
            if depth > 0 {
                errors.push(LexError {
                    line: start_line,
                    col: start_col,
                    message: "unterminated block comment `/- ... -/`".into(),
                });
            }
            comments.push(CommentToken {
                kind,
                start,
                end: i,
                line: start_line,
                col: start_col,
            });
            continue;
        }

        // Raw string literal `r#"..."#` (requires >= 1 `#`)
        if b == b'r'
            && let Some(hashes) = count_raw_string_hashes(bytes, i)
        {
            let start = i;
            let start_line = line;
            let start_col = col;
            i += 1 + hashes + 1;
            col += 1 + hashes + 1;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'\n' {
                    line += 1;
                    col = 1;
                    i += 1;
                } else if bytes[i] == b'"' && has_n_hashes(bytes, i + 1, hashes) {
                    i += 1 + hashes;
                    col += 1 + hashes;
                    closed = true;
                    break;
                } else {
                    let ch = next_char(source, i);
                    i += ch.len_utf8();
                    col += 1;
                }
            }
            if !closed {
                errors.push(LexError {
                    line: start_line,
                    col: start_col,
                    message: "unterminated raw string literal".into(),
                });
            }
            tokens.push(Token {
                kind: TokenKind::StringLit,
                start,
                end: i,
                line: start_line,
                col: start_col,
            });
            continue;
        }

        // Double-quoted string literal `"..."`
        if b == b'"' {
            let start = i;
            let start_line = line;
            let start_col = col;
            let closed = scan_quoted_string(source, &mut i, &mut line, &mut col);
            if !closed {
                errors.push(LexError {
                    line: start_line,
                    col: start_col,
                    message: "unterminated string literal".into(),
                });
            }
            tokens.push(Token {
                kind: TokenKind::StringLit,
                start,
                end: i,
                line: start_line,
                col: start_col,
            });
            continue;
        }

        // French guillemet identifier `«...»`
        if b == 0xC2 && i + 1 < len && bytes[i + 1] == 0xAB {
            let start = i;
            let start_line = line;
            let start_col = col;
            i += 2;
            col += 1;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'\n' {
                    line += 1;
                    col = 1;
                    i += 1;
                } else if bytes[i] == 0xC2 && i + 1 < len && bytes[i + 1] == 0xBB {
                    i += 2;
                    col += 1;
                    closed = true;
                    break;
                } else {
                    let ch = next_char(source, i);
                    i += ch.len_utf8();
                    col += 1;
                }
            }
            if !closed {
                errors.push(LexError {
                    line: start_line,
                    col: start_col,
                    message: "unterminated guillemet identifier `«...»`".into(),
                });
            }
            tokens.push(Token {
                kind: TokenKind::GuillemetIdent,
                start,
                end: i,
                line: start_line,
                col: start_col,
            });
            continue;
        }

        // Character literal `'a'`, `'\n'`, `'\''`, `'"'`, `'\x41'`, `'\u0041'`
        // Note: identifier primes (`x'`, `h''`) were already consumed inside the Ident loop below;
        // standalone `'` or `''` (Mathlib image `f '' s`, derivative `(f + g)'`) fall through to Symbol.
        if b == b'\''
            && let Some((byte_len, char_len)) = match_char_literal(&source[i..])
        {
            let start = i;
            let start_line = line;
            let start_col = col;
            i += byte_len;
            col += char_len;
            tokens.push(Token {
                kind: TokenKind::CharLit,
                start,
                end: i,
                line: start_line,
                col: start_col,
            });
            continue;
        }

        // Backtick name prefix `` ` `` or `` `` ``
        if b == b'`' {
            let start = i;
            let start_line = line;
            let start_col = col;
            if i + 1 < len && bytes[i + 1] == b'`' {
                i += 2;
                col += 2;
            } else {
                i += 1;
                col += 1;
            }
            tokens.push(Token {
                kind: TokenKind::Backtick,
                start,
                end: i,
                line: start_line,
                col: start_col,
            });
            continue;
        }

        // Numeric literal
        if b.is_ascii_digit() {
            let start = i;
            let start_line = line;
            let start_col = col;
            scan_number(bytes, &mut i, &mut col);
            tokens.push(Token {
                kind: TokenKind::Number,
                start,
                end: i,
                line: start_line,
                col: start_col,
            });
            continue;
        }

        let ch = next_char(source, i);

        // Non-ASCII whitespace (e.g. NBSP)
        if ch.is_whitespace() {
            i += ch.len_utf8();
            col += 1;
            continue;
        }

        // Identifier / keyword (including Unicode, subscripts, primes `x'`, `h''`, `?`, `!`)
        if is_lean_id_first(ch) {
            let start = i;
            let start_line = line;
            let start_col = col;
            i += ch.len_utf8();
            col += 1;
            while i < len {
                let next_c = next_char(source, i);
                if is_lean_id_rest(next_c) {
                    i += next_c.len_utf8();
                    col += 1;
                } else {
                    break;
                }
            }

            // Lean 4 interpolated string literals: `s!"..."`, `m!"..."`, `f!"..."`
            let ident_slice = &source[start..i];
            if matches!(ident_slice, "s!" | "m!" | "f!") && i < len && bytes[i] == b'"' {
                let closed = scan_interpolated_string(source, &mut i, &mut line, &mut col);
                if !closed {
                    errors.push(LexError {
                        line: start_line,
                        col: start_col,
                        message: format!("unterminated interpolated string `{ident_slice}\"...\"`"),
                    });
                }
                tokens.push(Token {
                    kind: TokenKind::StringLit,
                    start,
                    end: i,
                    line: start_line,
                    col: start_col,
                });
                continue;
            }

            tokens.push(Token {
                kind: TokenKind::Ident,
                start,
                end: i,
                line: start_line,
                col: start_col,
            });
            continue;
        }

        // Multi-character and single-character symbols / operators
        let start = i;
        let start_line = line;
        let start_col = col;
        let (sym_bytes, sym_chars) = match_symbol(source, i);
        i += sym_bytes;
        col += sym_chars;
        tokens.push(Token {
            kind: TokenKind::Symbol,
            start,
            end: i,
            line: start_line,
            col: start_col,
        });
    }

    LexResult {
        tokens,
        comments,
        errors,
    }
}

fn next_char(source: &str, idx: usize) -> char {
    source[idx..].chars().next().unwrap_or('\0')
}

fn count_raw_string_hashes(bytes: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    let mut hashes = 0usize;
    while j < bytes.len() && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    if hashes >= 1 && j < bytes.len() && bytes[j] == b'"' {
        Some(hashes)
    } else {
        None
    }
}

fn has_n_hashes(bytes: &[u8], start: usize, n: usize) -> bool {
    if start + n > bytes.len() {
        return false;
    }
    bytes[start..start + n].iter().all(|&b| b == b'#')
}

fn scan_quoted_string(source: &str, i: &mut usize, line: &mut usize, col: &mut usize) -> bool {
    let bytes = source.as_bytes();
    let len = bytes.len();
    *i += 1;
    *col += 1;
    while *i < len {
        let b = bytes[*i];
        if b == b'\n' {
            *line += 1;
            *col = 1;
            *i += 1;
        } else if b == b'\\' && *i + 1 < len {
            *i += 1;
            *col += 1;
            if bytes[*i] == b'\n' {
                *line += 1;
                *col = 1;
                *i += 1;
            } else {
                let ch = next_char(source, *i);
                *i += ch.len_utf8();
                *col += 1;
            }
        } else if b == b'"' {
            *i += 1;
            *col += 1;
            return true;
        } else {
            let ch = next_char(source, *i);
            *i += ch.len_utf8();
            *col += 1;
        }
    }
    false
}

/// Scans an interpolated string (`s!"..."`, `m!"..."`, `f!"..."`), properly handling `{ ... }`
/// embedded Lean expressions with nested strings, char literals, comments, guillemets, and braces.
fn scan_interpolated_string(
    source: &str,
    i: &mut usize,
    line: &mut usize,
    col: &mut usize,
) -> bool {
    let bytes = source.as_bytes();
    let len = bytes.len();
    *i += 1;
    *col += 1;
    while *i < len {
        let b = bytes[*i];
        if b == b'\n' {
            *line += 1;
            *col = 1;
            *i += 1;
        } else if b == b'\\' && *i + 1 < len {
            *i += 1;
            *col += 1;
            if bytes[*i] == b'\n' {
                *line += 1;
                *col = 1;
                *i += 1;
            } else {
                let ch = next_char(source, *i);
                *i += ch.len_utf8();
                *col += 1;
            }
        } else if b == b'"' {
            *i += 1;
            *col += 1;
            return true;
        } else if b == b'{' {
            *i += 1;
            *col += 1;
            if !scan_interpolation_expr(source, i, line, col) {
                return false;
            }
        } else {
            let ch = next_char(source, *i);
            *i += ch.len_utf8();
            *col += 1;
        }
    }
    false
}

fn scan_interpolation_expr(
    source: &str,
    i: &mut usize,
    line: &mut usize,
    col: &mut usize,
) -> bool {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut depth = 1usize;
    while *i < len && depth > 0 {
        let b = bytes[*i];
        if b == b'\n' {
            *line += 1;
            *col = 1;
            *i += 1;
        } else if b == b'{' {
            depth += 1;
            *i += 1;
            *col += 1;
        } else if b == b'}' {
            depth -= 1;
            *i += 1;
            *col += 1;
        } else if b == b'"' {
            if !scan_quoted_string(source, i, line, col) {
                return false;
            }
        } else if b == b'-' && *i + 1 < len && bytes[*i + 1] == b'-' {
            *i += 2;
            *col += 2;
            while *i < len && bytes[*i] != b'\n' {
                let ch = next_char(source, *i);
                *i += ch.len_utf8();
                *col += 1;
            }
        } else if b == b'/' && *i + 1 < len && bytes[*i + 1] == b'-' {
            let mut cd = 1usize;
            *i += 2;
            *col += 2;
            while *i < len && cd > 0 {
                if bytes[*i] == b'\n' {
                    *line += 1;
                    *col = 1;
                    *i += 1;
                } else if bytes[*i] == b'/' && *i + 1 < len && bytes[*i + 1] == b'-' {
                    cd += 1;
                    *i += 2;
                    *col += 2;
                } else if bytes[*i] == b'-' && *i + 1 < len && bytes[*i + 1] == b'/' {
                    cd -= 1;
                    *i += 2;
                    *col += 2;
                } else {
                    let ch = next_char(source, *i);
                    *i += ch.len_utf8();
                    *col += 1;
                }
            }
        } else if b == b'\''
            && let Some((blen, clen)) = match_char_literal(&source[*i..])
        {
            *i += blen;
            *col += clen;
        } else {
            let ch = next_char(source, *i);
            *i += ch.len_utf8();
            *col += 1;
        }
    }
    depth == 0
}

fn match_char_literal(rest: &str) -> Option<(usize, usize)> {
    let bytes = rest.as_bytes();
    if bytes.first() != Some(&b'\'') || bytes.len() < 3 {
        return None;
    }
    if bytes[1] == b'\\' {
        let esc = *bytes.get(2)?;
        if esc == b'x' {
            if bytes.len() >= 6
                && bytes[3].is_ascii_hexdigit()
                && bytes[4].is_ascii_hexdigit()
                && bytes[5] == b'\''
            {
                return Some((6, 6));
            }
            return None;
        }
        if esc == b'u' {
            if bytes.len() >= 8
                && bytes[3..7].iter().all(u8::is_ascii_hexdigit)
                && bytes[7] == b'\''
            {
                return Some((8, 8));
            }
            return None;
        }
        let ch = rest[2..].chars().next()?;
        if ch == '\n' || ch == '\r' {
            return None;
        }
        let end = 2 + ch.len_utf8();
        if bytes.get(end) == Some(&b'\'') {
            return Some((end + 1, 4));
        }
        return None;
    }
    let ch = rest[1..].chars().next()?;
    if ch == '\'' || ch == '\n' || ch == '\r' {
        return None;
    }
    let end = 1 + ch.len_utf8();
    if bytes.get(end) == Some(&b'\'') {
        Some((end + 1, 3))
    } else {
        None
    }
}

fn scan_number(bytes: &[u8], i: &mut usize, col: &mut usize) {
    let len = bytes.len();
    if bytes[*i] == b'0' && *i + 1 < len {
        match bytes[*i + 1] {
            b'x' | b'X' => {
                *i += 2;
                *col += 2;
                while *i < len && (bytes[*i].is_ascii_hexdigit() || bytes[*i] == b'_') {
                    *i += 1;
                    *col += 1;
                }
                return;
            }
            b'b' | b'B' => {
                *i += 2;
                *col += 2;
                while *i < len && matches!(bytes[*i], b'0' | b'1' | b'_') {
                    *i += 1;
                    *col += 1;
                }
                return;
            }
            b'o' | b'O' => {
                *i += 2;
                *col += 2;
                while *i < len && (matches!(bytes[*i], b'0'..=b'7') || bytes[*i] == b'_') {
                    *i += 1;
                    *col += 1;
                }
                return;
            }
            _ => {}
        }
    }
    while *i < len && (bytes[*i].is_ascii_digit() || bytes[*i] == b'_') {
        *i += 1;
        *col += 1;
    }
    // Decimal fraction only when `.` is followed immediately by a digit (avoids `1..10`, `1.add`)
    if *i + 1 < len && bytes[*i] == b'.' && bytes[*i + 1].is_ascii_digit() {
        *i += 1;
        *col += 1;
        while *i < len && (bytes[*i].is_ascii_digit() || bytes[*i] == b'_') {
            *i += 1;
            *col += 1;
        }
    }
    // Optional scientific exponent `e10`, `e-3`, `E+2`
    if *i < len && matches!(bytes[*i], b'e' | b'E') {
        let mut j = *i + 1;
        if j < len && matches!(bytes[j], b'+' | b'-') {
            j += 1;
        }
        if j < len && bytes[j].is_ascii_digit() {
            while j < len && (bytes[j].is_ascii_digit() || bytes[j] == b'_') {
                j += 1;
            }
            *col += j - *i;
            *i = j;
        }
    }
}

pub fn is_lean_id_first(c: char) -> bool {
    if c.is_ascii_alphabetic() || c == '_' {
        return true;
    }
    if c.is_ascii() {
        return false;
    }
    // Exclude Lean 4 core keyword/binder symbols `λ`, `Π`, `Σ`.
    if matches!(c, 'λ' | 'Π' | 'Σ') {
        return false;
    }
    c.is_alphabetic() || matches!(c, '\u{2100}'..='\u{214F}' | '\u{1D400}'..='\u{1D7FF}')
}

pub fn is_lean_id_rest(c: char) -> bool {
    if c.is_ascii_alphanumeric() || matches!(c, '_' | '\'' | '!' | '?') {
        return true;
    }
    if c.is_ascii() {
        return false;
    }
    is_lean_id_first(c)
        || matches!(
            c,
            '\u{2070}'..='\u{209F}' // superscripts & subscripts (`⁰..⁹`, `₀..₉`, `ₐ..ₜ`)
            | '\u{00B2}' | '\u{00B3}' | '\u{00B9}' // `²`, `³`, `¹`
            | '\u{1D62}'..='\u{1D6A}' // Greek & Latin subscripts (`ᵢ`, `ᵣ`, `ᵤ`, `ᵥ`, `ᵦ`..)
        )
}

fn match_symbol(source: &str, i: usize) -> (usize, usize) {
    let rest = &source[i..];
    for multi in [
        "<;>", "<->", "...", ">>=", ":=", "=>", "->", "<-", "<=", ">=", "!=", "==", "&&", "||",
        "++", "::", "..", "|>", "<|", ">>", "<<", "@[", "#[", "''", "//",
    ] {
        if rest.starts_with(multi) {
            return (multi.len(), multi.len());
        }
    }
    let ch = next_char(source, i);
    (ch.len_utf8(), 1)
}
