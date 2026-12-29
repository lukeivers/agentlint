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

/// Strips `/* ... */` block comments (respecting string literals) and language-specific line comments
/// (`//` for rust/js, `--` for sql) while preserving Rust `#![...]` / `#[...]` attributes and exact
/// 1-based line numbers.
pub(crate) fn strip_comments_by_line(source: &str, language: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut block_depth = 0usize;
    let is_sql = language == "sql";

    for (idx, line) in source.lines().enumerate() {
        let bytes = line.as_bytes();
        let mut buf = String::with_capacity(line.len());
        let mut i = 0;
        let mut in_str: Option<u8> = None;

        while i < bytes.len() {
            let b = bytes[i];
            if block_depth > 0 {
                if b == b'/'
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

            if b == b'"' || ((is_sql || language == "js") && b == b'\'') {
                in_str = Some(b);
                buf.push(b as char);
                i += 1;
                continue;
            }

            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_depth = 1;
                i += 2;
                continue;
            }

            if (!is_sql && b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/')
                || (is_sql && b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-')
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
