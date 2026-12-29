#![forbid(unsafe_code)]

use agentlint_core::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use agentlint_core::graph::WorkspaceContext;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub const RULE_HOSTILE_TSCONFIG: &str = "js/loose-tsconfig";
pub const RULE_HOSTILE_ESLINT: &str = "js/hostile-eslint-config";

pub fn config_rule_metas() -> Vec<RuleMeta> {
    vec![
        RuleMeta {
            id: RULE_HOSTILE_TSCONFIG.into(),
            language: "js".into(),
            pillar: Pillar::HostileConfig,
            default_severity: Severity::Warning,
            summary: "`tsconfig.json` lacks strict compiler invariants (`strict` or `noUncheckedIndexedAccess`).".into(),
            why_agents_care: "Loose TypeScript compiler settings let agents silently slip `undefined` indexing and implicit `any` bugs past type checking.".into(),
        },
        RuleMeta {
            id: RULE_HOSTILE_ESLINT.into(),
            language: "js".into(),
            pillar: Pillar::HostileConfig,
            default_severity: Severity::Warning,
            summary: "ESLint/Biome config enforces micro-function fragmentation or blocking style churn.".into(),
            why_agents_care: "Tight `max-lines-per-function` or blocking formatting lint rules shatter locality of behavior and waste agent turns.".into(),
        },
    ]
}

pub fn audit_js_configs(root: &Path, ctx: &WorkspaceContext<'_>) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let has_js = ctx.graph.files.iter().any(|f| f.language == "js");
    if !has_js {
        return out;
    }

    let tsconfig = root.join("tsconfig.json");
    if tsconfig.is_file() {
        let mut visited = HashSet::new();
        if let Some(merged_co) = load_tsconfig_compiler_options(&tsconfig, &mut visited) {
            let strict = merged_co
                .get("strict")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let unchecked_idx = merged_co
                .get("noUncheckedIndexedAccess")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);

            if !strict {
                out.push(Diagnostic {
                    rule_id: RULE_HOSTILE_TSCONFIG.into(),
                    language: "js".into(),
                    pillar: Pillar::HostileConfig,
                    severity: Severity::Warning,
                    file: "tsconfig.json".into(),
                    line: 1,
                    symbol: Some("compilerOptions.strict".into()),
                    message: "`tsconfig.json` does not set `\"strict\": true`.".into(),
                    why_agents_care: "Enabling strict null/implicit-any checks catches whole classes of agent bugs deterministically at compile time.".into(),
                    remediation: "Set `\"strict\": true` and `\"noUncheckedIndexedAccess\": true` in `tsconfig.json`.".into(),
                    evidence: None,
                });
            } else if !unchecked_idx {
                out.push(Diagnostic {
                    rule_id: RULE_HOSTILE_TSCONFIG.into(),
                    language: "js".into(),
                    pillar: Pillar::HostileConfig,
                    severity: Severity::Info,
                    file: "tsconfig.json".into(),
                    line: 1,
                    symbol: Some("compilerOptions.noUncheckedIndexedAccess".into()),
                    message: "`tsconfig.json` omits `\"noUncheckedIndexedAccess\": true`.".into(),
                    why_agents_care: "Without `noUncheckedIndexedAccess`, agents treat `arr[i]` and `record[key]` as non-nullable and trigger runtime `TypeError`s.".into(),
                    remediation: "Add `\"noUncheckedIndexedAccess\": true` under `compilerOptions`.".into(),
                    evidence: None,
                });
            }
        }
    }

    for name in [".eslintrc.json", ".eslintrc"] {
        let p = root.join(name);
        if let Ok(raw) = fs::read_to_string(&p)
            && let Ok(doc) = serde_json::from_str::<serde_json::Value>(&strip_jsonc(&raw))
            && let Some(rules) = doc.get("rules").and_then(serde_json::Value::as_object)
            && let Some(ml) = rules.get("max-lines-per-function")
            && !eslint_rule_is_off(ml)
        {
            let cap = ml
                .as_array()
                .and_then(|a| a.get(1))
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.get("max").and_then(serde_json::Value::as_u64))
                });
            if let Some(max_l) = cap
                && max_l < 60
            {
                out.push(Diagnostic {
                    rule_id: RULE_HOSTILE_ESLINT.into(),
                    language: "js".into(),
                    pillar: Pillar::HostileConfig,
                    severity: Severity::Warning,
                    file: name.into(),
                    line: 1,
                    symbol: Some("max-lines-per-function".into()),
                    message: format!(
                        "`max-lines-per-function` capped at {max_l} incentivizes hyper-fragmentation."
                    ),
                    why_agents_care: "Forcing agents to chop cohesive logic into tiny helper functions shatters locality of behavior.".into(),
                    remediation: "Raise `max-lines-per-function` or manage module size via `agentlint` token budgets.".into(),
                    evidence: Some(format!("max={max_l}")),
                });
            }
        }
    }

    out
}

/// Checks whether an ESLint rule entry is disabled (`"off"`, `0`, `["off", ...]`, or `[0, ...]`).
fn eslint_rule_is_off(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::String(s) => s.eq_ignore_ascii_case("off"),
        serde_json::Value::Number(n) => n.as_u64() == Some(0),
        serde_json::Value::Array(arr) => arr.first().is_some_and(eslint_rule_is_off),
        _ => false,
    }
}

/// Loads `compilerOptions` from `tsconfig.json` using full JSONC parsing and following
/// relative `"extends"` inheritance chains (with cycle detection).
fn load_tsconfig_compiler_options(
    path: &Path,
    visited: &mut HashSet<PathBuf>,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let canonical = path.canonicalize().ok()?;
    if !visited.insert(canonical.clone()) {
        return None;
    }
    let raw = fs::read_to_string(&canonical).ok()?;
    let doc: serde_json::Value = serde_json::from_str(&strip_jsonc(&raw)).ok()?;

    let mut merged = serde_json::Map::new();
    if let Some(extends) = doc.get("extends") {
        let base_dir = canonical.parent()?;
        let base_specs: Vec<&str> = match extends {
            serde_json::Value::String(s) => vec![s.as_str()],
            serde_json::Value::Array(arr) => {
                arr.iter().filter_map(serde_json::Value::as_str).collect()
            }
            _ => Vec::new(),
        };
        for spec in base_specs {
            if spec.starts_with('.') {
                let mut cand = base_dir.join(spec);
                if !cand.is_file() && cand.extension().is_none() {
                    cand.set_extension("json");
                }
                if let Some(parent_co) = load_tsconfig_compiler_options(&cand, visited) {
                    for (k, v) in parent_co {
                        merged.insert(k, v);
                    }
                }
            }
        }
    }

    if let Some(co) = doc
        .get("compilerOptions")
        .and_then(serde_json::Value::as_object)
    {
        for (k, v) in co {
            merged.insert(k.clone(), v.clone());
        }
    }
    Some(merged)
}

/// Real JSONC preprocessor: strips `//` inline comments, `/* ... */` block comments,
/// and trailing commas before `}` or `]` while preserving `"..."` string literals verbatim.
pub fn strip_jsonc(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut no_comments = Vec::with_capacity(len);
    let mut i = 0;
    let mut in_str = false;

    while i < len {
        let b = bytes[i];
        if in_str {
            no_comments.push(b);
            if b == b'\\' && i + 1 < len {
                no_comments.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            no_comments.push(b);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    no_comments.push(b'\n');
                }
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        no_comments.push(b);
        i += 1;
    }

    // Strip trailing commas `,` followed only by whitespace and `}` or `]` outside strings.
    let mut out = Vec::with_capacity(no_comments.len());
    let mut j = 0;
    in_str = false;
    while j < no_comments.len() {
        let b = no_comments[j];
        if in_str {
            out.push(b);
            if b == b'\\' && j + 1 < no_comments.len() {
                out.push(no_comments[j + 1]);
                j += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            j += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push(b);
            j += 1;
            continue;
        }
        if b == b',' {
            let mut k = j + 1;
            while k < no_comments.len() && no_comments[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < no_comments.len() && matches!(no_comments[k], b'}' | b']') {
                j += 1;
                continue;
            }
        }
        out.push(b);
        j += 1;
    }

    String::from_utf8_lossy(&out).into_owned()
}
