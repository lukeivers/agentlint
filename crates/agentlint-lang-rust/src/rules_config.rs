#![forbid(unsafe_code)]

use agentlint_core::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use agentlint_core::graph::WorkspaceContext;
use std::fs;
use std::path::Path;

pub const RULE_HOSTILE_CLIPPY: &str = "rust/hostile-clippy-config";
pub const RULE_HOSTILE_RUSTFMT: &str = "rust/hostile-rustfmt-config";
pub const RULE_MISSING_WORKSPACE_SAFETY: &str = "rust/missing-workspace-safety-lints";

pub fn config_rule_metas() -> Vec<RuleMeta> {
    vec![
        RuleMeta {
            id: RULE_HOSTILE_CLIPPY.into(),
            language: "rust".into(),
            pillar: Pillar::HostileConfig,
            default_severity: Severity::Warning,
            summary: "Human-aesthetic Clippy lint group or hyper-fragmentation cap configured as blocking.".into(),
            why_agents_care: "`clippy::pedantic`/`nursery` and low `too-many-lines-threshold` force agents into high-churn style rewrites and artificial micro-fragmentation.".into(),
        },
        RuleMeta {
            id: RULE_HOSTILE_RUSTFMT.into(),
            language: "rust".into(),
            pillar: Pillar::HostileConfig,
            default_severity: Severity::Info,
            summary: "Tight human-width formatting rule in `rustfmt.toml`.".into(),
            why_agents_care: "Narrow line-wrapping widths (< 80 cols) split expressions awkwardly and create noisy diffs without aiding machine comprehension.".into(),
        },
        RuleMeta {
            id: RULE_MISSING_WORKSPACE_SAFETY.into(),
            language: "rust".into(),
            pillar: Pillar::HostileConfig,
            default_severity: Severity::Info,
            summary: "Workspace `Cargo.toml` does not declare `[workspace.lints.rust]` safety baseline.".into(),
            why_agents_care: "Declaring workspace-wide `unsafe_code = \"forbid\"` (or explicit lint table) guarantees every new crate added by an agent inherits safety invariants automatically.".into(),
        },
    ]
}

pub fn audit_rust_configs(root: &Path, ctx: &WorkspaceContext<'_>) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let has_rust = ctx.graph.files.iter().any(|f| f.language == "rust");
    if !has_rust {
        return out;
    }

    // 1. Audit root Cargo.toml `[workspace.lints]`
    let root_cargo = root.join("Cargo.toml");
    if let Ok(raw) = fs::read_to_string(&root_cargo)
        && let Ok(doc) = raw.parse::<toml::Value>()
    {
        let ws_lints = doc.get("workspace").and_then(|w| w.get("lints"));
        let ws_rust_lints = ws_lints.and_then(|l| l.get("rust"));
        let crate_lints = doc.get("lints");

        if doc.get("workspace").is_some() && ws_rust_lints.is_none() {
            out.push(Diagnostic {
                rule_id: RULE_MISSING_WORKSPACE_SAFETY.into(),
                language: "rust".into(),
                pillar: Pillar::HostileConfig,
                severity: Severity::Info,
                file: "Cargo.toml".into(),
                line: 1,
                symbol: Some("[workspace.lints.rust]".into()),
                message: "Workspace `Cargo.toml` does not define `[workspace.lints.rust]` (e.g. `unsafe_code = \"forbid\"`).".into(),
                why_agents_care: "Centralizing compiler-enforced safety lints in `[workspace.lints]` ensures every crate added by an agent inherits them automatically.".into(),
                remediation: "Add `[workspace.lints.rust]` with `unsafe_code = \"forbid\"` (and `[lints] workspace = true` in member crates).".into(),
                evidence: None,
            });
        }

        for lint_tbl in [ws_lints, crate_lints].into_iter().flatten() {
            if let Some(clippy) = lint_tbl.get("clippy").and_then(toml::Value::as_table) {
                for group in ["pedantic", "nursery"] {
                    if let Some(val) = clippy.get(group) {
                        let s = val.to_string();
                        if s.contains("deny") || s.contains("forbid") {
                            out.push(Diagnostic {
                                rule_id: RULE_HOSTILE_CLIPPY.into(),
                                language: "rust".into(),
                                pillar: Pillar::HostileConfig,
                                severity: Severity::Warning,
                                file: "Cargo.toml".into(),
                                line: 1,
                                symbol: Some(format!("clippy::{group}")),
                                message: format!(
                                    "`clippy::{group}` is set to deny/forbid in `Cargo.toml`."
                                ),
                                why_agents_care: "Blocking builds on aesthetic Clippy groups burns agent turns on style churn and encourages risky refactors of hot loops.".into(),
                                remediation: format!(
                                    "Downgrade `clippy::{group}` or replace with targeted correctness lints (`undocumented_unsafe_blocks`, `fallible_impl_from`, etc.) plus `agentlint`."
                                ),
                                evidence: Some(format!("{group} = {s}")),
                            });
                        }
                    }
                }
            }
        }
    }

    // 2. Audit clippy.toml / .clippy.toml
    for name in ["clippy.toml", ".clippy.toml"] {
        let p = root.join(name);
        if let Ok(raw) = fs::read_to_string(&p)
            && let Ok(doc) = raw.parse::<toml::Value>()
        {
            if let Some(lines) = doc
                .get("too-many-lines-threshold")
                .and_then(toml::Value::as_integer)
                && lines < 80
            {
                out.push(Diagnostic {
                    rule_id: RULE_HOSTILE_CLIPPY.into(),
                    language: "rust".into(),
                    pillar: Pillar::HostileConfig,
                    severity: Severity::Warning,
                    file: name.into(),
                    line: 1,
                    symbol: Some("too-many-lines-threshold".into()),
                    message: format!(
                        "`too-many-lines-threshold = {lines}` incentivizes hyper-fragmentation."
                    ),
                    why_agents_care: "Forcing agents to chop cohesive linear logic into tiny helper functions shatters locality of behavior.".into(),
                    remediation: "Raise `too-many-lines-threshold` (>= 120) or govern modularity at the module token-band level via `agentlint`.".into(),
                    evidence: Some(format!("too-many-lines-threshold = {lines}")),
                });
            }
        }
    }

    // 3. Audit rustfmt.toml / .rustfmt.toml
    for name in ["rustfmt.toml", ".rustfmt.toml"] {
        let p = root.join(name);
        if let Ok(raw) = fs::read_to_string(&p)
            && let Ok(doc) = raw.parse::<toml::Value>()
            && let Some(width) = doc.get("max_width").and_then(toml::Value::as_integer)
            && width < 80
        {
            out.push(Diagnostic {
                rule_id: RULE_HOSTILE_RUSTFMT.into(),
                language: "rust".into(),
                pillar: Pillar::HostileConfig,
                severity: Severity::Info,
                file: name.into(),
                line: 1,
                symbol: Some("max_width".into()),
                message: format!("Narrow `max_width = {width}` in `{name}`."),
                why_agents_care: "Artificial narrow line wraps split grep-able call expressions across lines and inflate patch context.".into(),
                remediation: "Use default `max_width = 100` (or wider) and run formatting automatically outside the agent lint loop.".into(),
                evidence: Some(format!("max_width = {width}")),
            });
        }
    }

    out
}
