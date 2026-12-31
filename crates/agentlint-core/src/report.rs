#![forbid(unsafe_code)]

use crate::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::{self, ErrorKind, Write};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanguageStats {
    pub files: usize,
    pub prod_files: usize,
    pub test_files: usize,
    pub total_lines: usize,
    pub prod_tokens: usize,
    pub test_tokens: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HotspotEntry {
    pub file: String,
    pub errors: usize,
    pub warnings: usize,
    pub infos: usize,
    pub prod_tokens: usize,
    pub context_cone_files: usize,
    pub context_cone_tokens: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditReport {
    pub root: String,
    pub config_used: Option<String>,
    pub elapsed_ms: u64,
    pub languages: BTreeMap<String, LanguageStats>,
    pub total_files: usize,
    pub total_prod_tokens: usize,
    pub error_count: usize,
    pub warning_count: usize,
    pub info_count: usize,
    pub suppressed_count: usize,
    pub baselined_count: usize,
    pub by_pillar: BTreeMap<String, usize>,
    pub by_rule: BTreeMap<String, usize>,
    pub hotspots: Vec<HotspotEntry>,
    pub diagnostics: Vec<Diagnostic>,
    #[serde(skip)]
    pub rule_metas: Vec<RuleMeta>,
}

impl AuditReport {
    pub fn render_human(&self, max_diagnostics: usize) -> String {
        let mut s = String::new();
        s.push_str(&format!(
            "agentlint audit — {} ({} ms)\n",
            sanitize_terminal(&self.root),
            self.elapsed_ms
        ));
        if let Some(cfg) = &self.config_used {
            s.push_str(&format!("Config: {}\n", sanitize_terminal(cfg)));
        } else {
            s.push_str("Config: zero-config defaults (run `agentlint init` to declare invariants)\n");
        }
        s.push_str(&format!(
            "Scanned: {} files (~{} prod tokens)\n",
            self.total_files, self.total_prod_tokens
        ));
        for (lang, st) in &self.languages {
            s.push_str(&format!(
                "  - {}: {} files ({} prod, {} test), {} lines, ~{} prod tokens\n",
                sanitize_terminal(lang),
                st.files,
                st.prod_files,
                st.test_files,
                st.total_lines,
                st.prod_tokens
            ));
        }

        s.push_str(&format!(
            "\nFindings: {} errors, {} warnings, {} info\n",
            self.error_count, self.warning_count, self.info_count
        ));
        if self.suppressed_count > 0 || self.baselined_count > 0 {
            s.push_str(&format!(
                "Filtered: {} inline-suppressed, {} baselined\n",
                self.suppressed_count, self.baselined_count
            ));
        }

        if !self.by_pillar.is_empty() {
            s.push_str("\nBy Pillar:\n");
            for (pillar, count) in &self.by_pillar {
                s.push_str(&format!("  - {:<34} {:>5}\n", sanitize_terminal(pillar), count));
            }
        }

        if !self.by_rule.is_empty() {
            s.push_str("\nTop Rules:\n");
            let mut rules: Vec<_> = self.by_rule.iter().collect();
            rules.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            for (rule, count) in rules.into_iter().take(15) {
                s.push_str(&format!("  - {:<38} {:>5}\n", sanitize_terminal(rule), count));
            }
        }

        if !self.hotspots.is_empty() {
            s.push_str("\nTop Agent-Friction Hotspots:\n");
            s.push_str("  File                                              Err Warn Info  ProdTok  ConeFiles\n");
            for h in self.hotspots.iter().take(12) {
                let clean_file = sanitize_terminal(&h.file);
                s.push_str(&format!(
                    "  {:<50} {:>3} {:>4} {:>4} {:>8} {:>10}\n",
                    truncate_left(&clean_file, 50),
                    h.errors,
                    h.warnings,
                    h.infos,
                    h.prod_tokens,
                    h.context_cone_files
                ));
            }
        }

        if !self.diagnostics.is_empty() {
            let shown = self.diagnostics.len().min(max_diagnostics);
            s.push_str(&format!(
                "\nDiagnostics (showing {shown} of {}):\n",
                self.diagnostics.len()
            ));
            for d in self.diagnostics.iter().take(shown) {
                s.push_str(&format!(
                    "\n[{}] {} — {}:{}\n  {}\n  Fix: {}\n",
                    d.severity.as_str().to_uppercase(),
                    sanitize_terminal(&d.rule_id),
                    sanitize_terminal(&d.file),
                    d.line,
                    sanitize_terminal(&d.message),
                    sanitize_terminal(&d.remediation)
                ));
                if let Some(ev) = &d.evidence {
                    s.push_str(&format!("  Evidence: {}\n", sanitize_terminal(ev)));
                }
            }
            if self.diagnostics.len() > shown {
                s.push_str(&format!(
                    "\n... {} more findings omitted (use `--max-diagnostics 0` or `--format agent` for full output).\n",
                    self.diagnostics.len() - shown
                ));
            }
        } else {
            s.push_str("\nClean pass — 0 agent-native lint findings.\n");
        }

        s
    }

    pub fn render_agent_markdown(&self, max_diagnostics: usize) -> String {
        let mut s = String::new();
        let mut extra = String::new();
        if self.suppressed_count > 0 {
            extra.push_str(&format!(", {} suppressed", self.suppressed_count));
        }
        if self.baselined_count > 0 {
            extra.push_str(&format!(", {} baselined", self.baselined_count));
        }
        s.push_str(&format!(
            "# agentlint report ({} errors, {} warnings, {} info{extra})\n\n",
            self.error_count, self.warning_count, self.info_count
        ));
        let limit = if max_diagnostics == 0 {
            self.diagnostics.len()
        } else {
            self.diagnostics.len().min(max_diagnostics)
        };
        for d in self.diagnostics.iter().take(limit) {
            s.push_str(&format!(
                "- **[{}]** `{}` `{}:{}` — {} **Action:** {}\n",
                d.severity.as_str(),
                sanitize_md_code(&d.rule_id),
                sanitize_md_code(&d.file),
                d.line,
                sanitize_md_text(&d.message),
                sanitize_md_text(&d.remediation)
            ));
        }
        s
    }

    pub fn render_sarif(&self) -> Result<String, String> {
        let active_rule_ids: HashSet<&str> = self
            .diagnostics
            .iter()
            .map(|d| d.rule_id.as_str())
            .collect();

        let rules_json: Vec<serde_json::Value> = self
            .rule_metas
            .iter()
            .filter(|r| active_rule_ids.is_empty() || active_rule_ids.contains(r.id.as_str()))
            .map(|r| {
                serde_json::json!({
                    "id": r.id,
                    "shortDescription": { "text": r.summary },
                    "fullDescription": { "text": r.why_agents_care },
                    "properties": {
                        "language": r.language,
                        "pillar": r.pillar.label()
                    }
                })
            })
            .collect();

        let results: Vec<serde_json::Value> = self
            .diagnostics
            .iter()
            .map(|d| {
                let level = match d.severity {
                    Severity::Error => "error",
                    Severity::Warning => "warning",
                    Severity::Info => "note",
                };
                serde_json::json!({
                    "ruleId": d.rule_id,
                    "level": level,
                    "message": {
                        "text": format!("{} Remediation: {}", d.message, d.remediation)
                    },
                    "locations": [{
                        "physicalLocation": {
                            "artifactLocation": {
                                "uri": percent_encode_uri_path(&d.file),
                                "uriBaseId": "%SRCROOT%"
                            },
                            "region": { "startLine": d.line.max(1) }
                        }
                    }]
                })
            })
            .collect();

        let root_uri = format!(
            "file://{}/",
            percent_encode_uri_path(&self.root.replace('\\', "/").trim_end_matches('/').to_string())
        );

        let sarif = serde_json::json!({
            "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
            "version": "2.1.0",
            "runs": [{
                "tool": {
                    "driver": {
                        "name": "agentlint",
                        "version": env!("CARGO_PKG_VERSION"),
                        "rules": rules_json
                    }
                },
                "originalUriBaseIds": {
                    "%SRCROOT%": { "uri": root_uri }
                },
                "results": results
            }]
        });

        serde_json::to_string_pretty(&sarif).map_err(|e| format!("SARIF serialization failed: {e}"))
    }
}

pub fn pillar_sort_key(p: Pillar) -> u8 {
    match p {
        Pillar::DeclaredInvariant => 0,
        Pillar::Invariant => 1,
        Pillar::Cognition => 2,
        Pillar::HostileConfig => 3,
    }
}

/// Strips ASCII control characters (including ANSI ESC, CR, LF) so untrusted repo content
/// cannot inject terminal escape sequences or fake diagnostic lines.
pub fn sanitize_terminal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch == '\t' {
            out.push(' ');
        } else if ch.is_control() {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

fn sanitize_md_text(s: &str) -> String {
    sanitize_terminal(s)
}

fn sanitize_md_code(s: &str) -> String {
    sanitize_terminal(s).replace('`', "'")
}

/// Percent-encodes relative file paths per RFC 3986 while preserving `/` path separators.
fn percent_encode_uri_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        let safe = b.is_ascii_alphanumeric()
            || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn truncate_left(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let skip = count - max_chars + 3;
    let tail: String = s.chars().skip(skip).collect();
    format!("...{tail}")
}

/// BrokenPipe-safe stdout writer shared by `agentlint` and companion CLIs so piping into
/// `head` / `jq` never panics with exit 101.
pub fn write_stdout_safe(text: &str) -> Result<(), String> {
    let mut out = io::stdout().lock();
    match out.write_all(text.as_bytes()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(format!("stdout write failed: {e}")),
    }
}
