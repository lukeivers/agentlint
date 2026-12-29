#![forbid(unsafe_code)]

use crate::diagnostic::Diagnostic;
use serde::{Deserialize, Serialize};

/// Precomputes 0-based byte offsets of every line start in `source` for O(1) line slicing
/// and O(log L) byte-offset-to-line lookup across all language plugins.
pub fn compute_line_starts(source: &str) -> Vec<usize> {
    if source.is_empty() {
        return Vec::new();
    }
    let mut starts = Vec::with_capacity(source.len() / 32 + 1);
    starts.push(0);
    for (i, b) in source.bytes().enumerate() {
        if b == b'\n' && i + 1 < source.len() {
            starts.push(i + 1);
        }
    }
    starts
}

/// Converts a 0-based byte offset into a 1-based line number using `compute_line_starts`.
pub fn byte_to_line(line_starts: &[usize], offset: u32) -> usize {
    if line_starts.is_empty() {
        return 1;
    }
    let pos = offset as usize;
    match line_starts.binary_search(&pos) {
        Ok(i) => i + 1,
        Err(i) => i.max(1),
    }
}

/// Fast, deterministic code-aware token estimator (approximates BPE token counts
/// within ~5-10% on source code without external vocab tables).
pub fn estimate_tokens(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut tokens = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            tokens += 1;
            i += 1;
        } else if b.is_ascii_whitespace() {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let len = i - start;
            // Long snake_case/camelCase identifiers typically split into ~1 token per 6 chars.
            tokens += len.div_ceil(6).max(1);
        } else if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            tokens += (i - start).div_ceil(3).max(1);
        } else {
            // Group short multi-char operators (`::`, `->`, `=>`, `==`, `!=`, `<=`, `>=`, `&&`, `||`)
            if i + 1 < bytes.len() {
                let pair = [b, bytes[i + 1]];
                if matches!(
                    &pair,
                    b"::" | b"->" | b"=>" | b"==" | b"!=" | b"<=" | b">=" | b"&&" | b"||" | b".."
                ) {
                    tokens += 1;
                    i += 2;
                    continue;
                }
            }
            tokens += 1;
            i += 1;
        }
    }

    tokens
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageManifest {
    pub name: String,
    pub manifest_path: String,
    pub root_dir: String,
    pub language: String,
    pub entry_file: Option<String>,
    pub internal_deps: Vec<String>,
    pub external_deps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnumFact {
    pub name: String,
    pub variants: Vec<String>,
    pub is_public: bool,
    pub is_non_exhaustive: bool,
    pub line: usize,
    pub in_test: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructFact {
    pub name: String,
    pub fields: Vec<String>,
    pub is_public: bool,
    pub line: usize,
    pub in_test: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraitFact {
    pub name: String,
    pub is_public: bool,
    pub method_count: usize,
    pub line: usize,
    pub in_test: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImplFact {
    pub trait_name: Option<String>,
    pub target_type: String,
    pub line: usize,
    pub in_test: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TraitUseKind {
    DynamicDispatch,
    GenericBound,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraitUseFact {
    pub trait_name: String,
    pub kind: TraitUseKind,
    pub in_test: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionFact {
    pub name: String,
    pub qualified_name: String,
    pub is_public: bool,
    pub in_test: bool,
    pub returns_result: bool,
    pub has_allow_dead_code: bool,
    pub line: usize,
    pub end_line: usize,
    pub ast_nodes: usize,
    pub tokens: usize,
    pub body_hash: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportFact {
    pub raw_path: String,
    pub target_package: Option<String>,
    pub target_segments: Vec<String>,
    pub is_wildcard: bool,
    pub line: usize,
    pub in_test: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReexportFact {
    pub raw_path: String,
    pub is_wildcard: bool,
    pub line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallFact {
    pub callee_name: String,
    pub full_path: String,
    pub in_test: bool,
    pub enclosing_fn: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolRefFact {
    pub name: String,
    pub full_path: String,
    pub in_test: bool,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct WildcardMatchFact {
    pub enum_hint: Option<String>,
    /// Leading lowercase path segment for qualified enum paths (`foo::Bar::Baz` -> `Some("foo")`).
    pub path_root: Option<String>,
    pub bare_variants: Vec<String>,
    pub fail_closed: bool,
    pub high_risk_fn: bool,
    pub fn_name: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct SwallowedCallFact {
    pub callee_name: String,
    pub is_explicit_critical: bool,
    pub is_catchall_err: bool,
    pub body_snippet: String,
    pub fn_name: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct FileFacts {
    pub rel_path: String,
    pub package: Option<String>,
    pub module_segments: Vec<String>,
    pub language: String,
    pub is_test_file: bool,
    pub is_entrypoint: bool,
    pub is_lib_root: bool,
    pub total_lines: usize,
    pub prod_lines: usize,
    pub total_tokens: usize,
    pub prod_tokens: usize,
    pub test_tokens: usize,
    pub first_line: String,
    pub raw_source: String,
    /// Inclusive 1-based line ranges `(start, end)` of inline `#[cfg(test)]` modules/functions.
    pub test_line_ranges: Vec<(usize, usize)>,
    pub enums: Vec<EnumFact>,
    pub structs: Vec<StructFact>,
    pub traits: Vec<TraitFact>,
    pub impls: Vec<ImplFact>,
    pub trait_uses: Vec<TraitUseFact>,
    pub functions: Vec<FunctionFact>,
    pub imports: Vec<ImportFact>,
    pub reexports: Vec<ReexportFact>,
    pub calls: Vec<CallFact>,
    /// Non-call symbol references (struct literals, function values passed to `.map(fn)`, type paths).
    pub symbol_refs: Vec<SymbolRefFact>,
    pub wildcard_matches: Vec<WildcardMatchFact>,
    pub swallowed_calls: Vec<SwallowedCallFact>,
    /// Generic plugin-defined cross-file facts: `(kind, key, line)` (e.g. SQL table creation & RLS enablement).
    pub custom_facts: Vec<(String, String, usize)>,
    pub pending_diagnostics: Vec<Diagnostic>,
    pub parse_error: Option<String>,
}
