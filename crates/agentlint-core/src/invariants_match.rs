#![forbid(unsafe_code)]

use regex::Regex;

/// Home-directory prefixes constructed via `concat!` so this file never self-matches.
const UNIX_HOME_PREFIXES: &[&str] = &[concat!("/", "Users", "/"), concat!("/", "home", "/")];
const WIN_HOME_PREFIXES: &[&str] = &[
    concat!("C:\\", "Users", "\\"),
    concat!("C:\\\\", "Users", "\\\\"),
    concat!("c:\\", "Users", "\\"),
    concat!("c:\\\\", "Users", "\\\\"),
];

/// Detects absolute user home paths while avoiding relative imports like `'../pages/home/Hero'`.
pub(crate) fn find_home_path_leak(line: &str) -> Option<&'static str> {
    let bytes = line.as_bytes();
    for &prefix in UNIX_HOME_PREFIXES {
        let mut start = 0;
        while let Some(rel) = line[start..].find(prefix) {
            let idx = start + rel;
            let after = idx + prefix.len();
            let before_ok = if idx == 0 {
                true
            } else {
                let prev = bytes[idx - 1];
                prev.is_ascii_whitespace()
                    || matches!(prev, b'"' | b'\'' | b'`' | b'(' | b'=' | b',' | b'[' | b'{')
                    || (prev == b':' && !(idx >= 2 && bytes[idx - 2] == b'/'))
            };
            let after_ok = after < bytes.len()
                && (bytes[after].is_ascii_alphanumeric() || matches!(bytes[after], b'_' | b'-'));
            if before_ok && after_ok {
                return Some(prefix);
            }
            start = idx + 1;
        }
    }
    for &prefix in WIN_HOME_PREFIXES {
        if let Some(idx) = line.find(prefix) {
            let after = idx + prefix.len();
            if after < bytes.len()
                && (bytes[after].is_ascii_alphanumeric() || matches!(bytes[after], b'_' | b'-'))
            {
                return Some(prefix);
            }
        }
    }
    None
}

pub(crate) fn pattern_matches_line(
    literal: Option<&str>,
    regex: Option<&Regex>,
    line: &str,
) -> bool {
    if let Some(lit) = literal {
        line.contains(lit)
    } else if let Some(re) = regex {
        re.is_match(line)
    } else {
        false
    }
}

/// Checks whether `sym` appears in `path` bounded by non-identifier separators (`::`, `.`, `/`, etc.),
/// so `mint` matches `auth::mint` and `ctx.mint` without falsely matching `minted_count`.
pub(crate) fn matches_symbol_path(path: &str, sym: &str) -> bool {
    if sym.is_empty() {
        return false;
    }
    let bytes = path.as_bytes();
    let mut start = 0;
    while let Some(rel) = path[start..].find(sym) {
        let idx = start + rel;
        let end = idx + sym.len();
        let left_ok = idx == 0 || !is_ident_byte(bytes[idx - 1]);
        let right_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Returns the byte length of a valid Lean 4 character literal starting at `rest` (which begins
/// with `'`), or `None` if `'` is not a character literal (e.g. identifier prime `x'`, Mathlib
/// image operator `''`, or derivative notation `(f + g)'`).
pub(crate) fn lean_char_lit_len(rest: &str) -> Option<usize> {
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
                return Some(6);
            }
            return None;
        }
        if esc == b'u' {
            if bytes.len() >= 8
                && bytes[3..7].iter().all(u8::is_ascii_hexdigit)
                && bytes[7] == b'\''
            {
                return Some(8);
            }
            return None;
        }
        let ch = rest[2..].chars().next()?;
        if ch == '\n' || ch == '\r' {
            return None;
        }
        let end = 2 + ch.len_utf8();
        if bytes.get(end) == Some(&b'\'') {
            return Some(end + 1);
        }
        return None;
    }
    let ch = rest[1..].chars().next()?;
    if ch == '\'' || ch == '\n' || ch == '\r' {
        return None;
    }
    let end = 1 + ch.len_utf8();
    if bytes.get(end) == Some(&b'\'') {
        Some(end + 1)
    } else {
        None
    }
}

/// Checks whether the character immediately before byte offset `idx` in `source` can end a Lean 4
/// identifier (meaning a following `'` is a prime suffix like `x'`, `α'`, `f''`, not a char literal).
pub(crate) fn is_preceded_by_lean_ident(source: &str, idx: usize) -> bool {
    let Some(prev) = source[..idx].chars().next_back() else {
        return false;
    };
    prev.is_alphanumeric() || matches!(prev, '_' | '\'' | '!' | '?' | '»')
}

/// Strips block comments (respecting string literals) and language-specific line comments
/// (`//` for rust/js, `--` for sql/lean, nested `/- ... -/` for lean, `/* ... */` for non-lean)
/// while preserving Rust `#![...]` / `#[...]` attributes and exact 1-based line numbers.
pub(crate) fn strip_comments_by_line(source: &str, language: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut block_depth = 0usize;
    let is_sql = language == "sql";
    let is_lean = language == "lean";

    for (idx, line) in source.lines().enumerate() {
        let bytes = line.as_bytes();
        let mut buf = String::with_capacity(line.len());
        let mut i = 0;
        let mut in_str: Option<u8> = None;

        while i < bytes.len() {
            let b = bytes[i];
            if block_depth > 0 {
                if is_lean {
                    if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
                        block_depth += 1;
                        i += 2;
                    } else if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                        block_depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                } else if b == b'/'
                    && i + 1 < bytes.len()
                    && bytes[i + 1] == b'*'
                    && (is_sql || language == "rust")
                {
                    block_depth += 1;
                    i += 2;
                } else if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    block_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }

            if let Some(q) = in_str {
                buf.push(b as char);
                if b == b'\\' && !is_sql && i + 1 < bytes.len() {
                    buf.push(bytes[i + 1] as char);
                    i += 2;
                    continue;
                }
                if b == q {
                    in_str = None;
                }
                i += 1;
                continue;
            }

            // Lean French guillemet identifier `«...»`
            if is_lean && b == 0xC2 && i + 1 < bytes.len() && bytes[i + 1] == 0xAB {
                let start = i;
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == 0xC2 && i + 1 < bytes.len() && bytes[i + 1] == 0xBB {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                buf.push_str(&line[start..i]);
                continue;
            }

            // Lean char literal `'a'`, `'\n'`, `'"'` (never mis-lexing identifier primes `x'`)
            if is_lean
                && b == b'\''
                && !is_preceded_by_lean_ident(line, i)
                && let Some(clen) = lean_char_lit_len(&line[i..])
            {
                buf.push_str(&line[i..i + clen]);
                i += clen;
                continue;
            }

            if b == b'"' || ((is_sql || language == "js") && b == b'\'') {
                in_str = Some(b);
                buf.push(b as char);
                i += 1;
                continue;
            }

            if is_lean && b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
                block_depth = 1;
                i += 2;
                continue;
            }

            if !is_lean && b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_depth = 1;
                i += 2;
                continue;
            }

            if ((!is_sql && !is_lean)
                && b == b'/'
                && i + 1 < bytes.len()
                && bytes[i + 1] == b'/')
                || ((is_sql || is_lean)
                    && b == b'-'
                    && i + 1 < bytes.len()
                    && bytes[i + 1] == b'-')
            {
                break;
            }

            if b < 0x80 {
                buf.push(b as char);
                i += 1;
            } else if let Some(ch) = line[i..].chars().next() {
                buf.push(ch);
                i += ch.len_utf8();
            } else {
                i += 1;
            }
        }
        out.push((idx + 1, buf));
    }
    out
}
