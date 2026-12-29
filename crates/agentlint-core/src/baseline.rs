#![forbid(unsafe_code)]

use crate::diagnostic::Diagnostic;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// Line-number-independent ratchet baseline file.
///
/// Fingerprints each finding by `(rule_id, file, symbol, message_hash)` with multiplicity counts
/// so moving lines above an existing issue does not churn the baseline, while introducing a NEW
/// occurrence in the same file still fails CI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineFile {
    pub version: u32,
    pub entries: BTreeMap<String, usize>,
}

impl BaselineFile {
    pub fn from_diagnostics(diagnostics: &[Diagnostic]) -> Self {
        let mut entries = BTreeMap::new();
        for d in diagnostics {
            let key = fingerprint_diagnostic(d);
            *entries.entry(key).or_insert(0) += 1;
        }
        Self {
            version: 1,
            entries,
        }
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read baseline `{}`: {e}", path.display()))?;
        let parsed: Self = serde_json::from_str(&raw)
            .map_err(|e| format!("failed to parse baseline `{}`: {e}", path.display()))?;
        if parsed.version != 1 {
            return Err(format!(
                "unsupported baseline version {} in `{}` (expected 1)",
                parsed.version,
                path.display()
            ));
        }
        Ok(parsed)
    }

    pub fn to_json_pretty(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize baseline: {e}"))
    }

    /// Removes at most the baselined multiplicity of each matching fingerprint,
    /// returning `(new_diagnostics, baselined_count)`.
    pub fn filter_new(&self, diagnostics: Vec<Diagnostic>) -> (Vec<Diagnostic>, usize) {
        let mut remaining = self.entries.clone();
        let mut new_diags = Vec::with_capacity(diagnostics.len());
        let mut baselined = 0usize;

        for d in diagnostics {
            let key = fingerprint_diagnostic(&d);
            if let Some(count) = remaining.get_mut(&key)
                && *count > 0
            {
                *count -= 1;
                baselined += 1;
                continue;
            }
            new_diags.push(d);
        }

        (new_diags, baselined)
    }
}

pub fn fingerprint_diagnostic(d: &Diagnostic) -> String {
    let sym = d.symbol.as_deref().unwrap_or("-");
    let norm_msg = normalize_numbers(&d.message);
    let h = fnv1a_64(&norm_msg);
    format!("{}|{}|{}|{:016x}", d.rule_id, d.file, sym, h)
}

/// Replaces volatile line/count digits inside messages when fingerprinting so edits elsewhere
/// in a file don't invalidate a baselined finding unnecessarily.
fn normalize_numbers(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_digits = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            if !in_digits {
                out.push('#');
                in_digits = true;
            }
        } else {
            in_digits = false;
            out.push(ch);
        }
    }
    out
}

fn fnv1a_64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}
