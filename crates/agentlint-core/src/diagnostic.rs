#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Pillar {
    Invariant,
    DeclaredInvariant,
    Cognition,
    HostileConfig,
}

impl Pillar {
    pub fn label(self) -> &'static str {
        match self {
            Self::Invariant => "Invariant & Soundness",
            Self::DeclaredInvariant => "Declared Invariants",
            Self::Cognition => "Agent Cognition & Context Physics",
            Self::HostileConfig => "Human-Linter Hostility",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleMeta {
    pub id: String,
    pub language: String,
    pub pillar: Pillar,
    pub default_severity: Severity,
    pub summary: String,
    pub why_agents_care: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Diagnostic {
    pub rule_id: String,
    pub language: String,
    pub pillar: Pillar,
    pub severity: Severity,
    pub file: String,
    pub line: usize,
    pub symbol: Option<String>,
    pub message: String,
    pub why_agents_care: String,
    pub remediation: String,
    pub evidence: Option<String>,
}
