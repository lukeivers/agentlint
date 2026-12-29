#![forbid(unsafe_code)]

pub(crate) struct SqlStatementChunk<'a> {
    pub text: &'a str,
    pub start_line: usize,
}

/// Real SQL statement splitter respecting `'...'`, `"..."`, `` `...` ``, Postgres `E'...'` escapes,
/// `--` line comments, nested `/* ... */` block comments, Postgres dollar-quoted blocks
/// (`$$...$$` / `$tag$...$tag$`), and SQLite/SQL `CREATE TRIGGER ... BEGIN ...; END;` compound blocks.
pub(crate) fn split_sql_statements(source: &str) -> Vec<SqlStatementChunk<'_>> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut chunks = Vec::new();

    let mut i = 0;
    let mut line = 1usize;
    let mut stmt_start: Option<(usize, usize)> = None;
    let mut block_comment_depth = 0usize;

    // Tracks SQLite/standard SQL `CREATE [TEMP|TEMPORARY] TRIGGER ... BEGIN ... END;` bodies
    // so semicolons inside trigger blocks do not prematurely split the statement.
    let mut leading_words: Vec<String> = Vec::new();
    let mut in_trigger_stmt = false;
    let mut trigger_begin_depth = 0usize;
    let mut case_depth = 0usize;

    while i < len {
        let b = bytes[i];

        if block_comment_depth > 0 {
            if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                block_comment_depth += 1;
                i += 2;
            } else if b == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                block_comment_depth -= 1;
                i += 2;
            } else {
                if b == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            continue;
        }

        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            block_comment_depth = 1;
            i += 2;
            continue;
        }

        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        if b.is_ascii_whitespace() {
            if b == b'\n' {
                line += 1;
            }
            i += 1;
            continue;
        }

        if b == b';' && trigger_begin_depth == 0 {
            if let Some((start_byte, start_line)) = stmt_start.take() {
                let text = source[start_byte..i].trim();
                if !text.is_empty() {
                    chunks.push(SqlStatementChunk { text, start_line });
                }
            }
            leading_words.clear();
            in_trigger_stmt = false;
            case_depth = 0;
            i += 1;
            continue;
        }

        if stmt_start.is_none() {
            stmt_start = Some((i, line));
        }

        if (b == b'E' || b == b'e')
            && i + 1 < len
            && bytes[i + 1] == b'\''
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            i += 2;
            while i < len {
                match bytes[i] {
                    b'\\' => {
                        i += 1;
                        if i < len {
                            if bytes[i] == b'\n' {
                                line += 1;
                            }
                            i += 1;
                        }
                    }
                    b'\'' => {
                        if i + 1 < len && bytes[i + 1] == b'\'' {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    }
                    b'\n' => {
                        line += 1;
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            continue;
        }

        if b == b'\'' {
            i += 1;
            while i < len {
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    if bytes[i] == b'\n' {
                        line += 1;
                    }
                    i += 1;
                }
            }
            continue;
        }

        if b == b'"' || b == b'`' {
            let quote = b;
            i += 1;
            while i < len {
                if bytes[i] == quote {
                    if i + 1 < len && bytes[i + 1] == quote {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    if bytes[i] == b'\n' {
                        line += 1;
                    }
                    i += 1;
                }
            }
            continue;
        }

        if b == b'$'
            && let Some(tag_end) = parse_dollar_tag(bytes, i)
        {
            let tag = &bytes[i..=tag_end];
            i = tag_end + 1;
            while i < len {
                if bytes[i] == b'$' && bytes[i..].starts_with(tag) {
                    i += tag.len();
                    break;
                }
                if bytes[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            continue;
        }

        // Scan SQL keyword identifiers to detect `CREATE [TEMP|TEMPORARY] TRIGGER` and `BEGIN`/`CASE`/`END`.
        if b.is_ascii_alphabetic() || b == b'_' {
            let word_start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = source[word_start..i].to_ascii_uppercase();
            if leading_words.len() < 4 {
                leading_words.push(word.clone());
                if leading_words[0] == "CREATE"
                    && leading_words.iter().any(|w| w == "TRIGGER")
                {
                    in_trigger_stmt = true;
                }
            }
            if in_trigger_stmt {
                match word.as_str() {
                    "BEGIN" => trigger_begin_depth += 1,
                    "CASE" if trigger_begin_depth > 0 => case_depth += 1,
                    "END" => {
                        if case_depth > 0 {
                            case_depth -= 1;
                        } else if trigger_begin_depth > 0 {
                            trigger_begin_depth -= 1;
                        }
                    }
                    _ => {}
                }
            }
            continue;
        }

        i += 1;
    }

    if let Some((start_byte, start_line)) = stmt_start {
        let text = source[start_byte..].trim();
        if !text.is_empty() {
            chunks.push(SqlStatementChunk { text, start_line });
        }
    }

    chunks
}

fn parse_dollar_tag(bytes: &[u8], pos: usize) -> Option<usize> {
    if pos + 1 >= bytes.len() || bytes[pos] != b'$' {
        return None;
    }
    if bytes[pos + 1] == b'$' {
        return Some(pos + 1);
    }
    if !(bytes[pos + 1].is_ascii_alphabetic() || bytes[pos + 1] == b'_') {
        return None;
    }
    let mut j = pos + 2;
    while j < bytes.len() {
        let c = bytes[j];
        if c == b'$' {
            return Some(j);
        }
        if !(c.is_ascii_alphanumeric() || c == b'_') {
            return None;
        }
        j += 1;
    }
    None
}
