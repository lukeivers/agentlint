#![forbid(unsafe_code)]

use crate::diagnostic::Severity;
use crate::walk::compile_strict_glob;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ExtendsSpec {
    Single(String),
    Multiple(Vec<String>),
}

impl ExtendsSpec {
    pub fn paths(&self) -> Vec<&str> {
        match self {
            Self::Single(s) => vec![s.as_str()],
            Self::Multiple(v) => v.iter().map(String::as_str).collect(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentLintConfig {
    /// Optional base config path(s) relative to this config file (e.g. `extends = "../base.toml"`).
    pub extends: Option<ExtendsSpec>,
    pub workspace: WorkspaceConfig,
    pub thresholds: ThresholdsConfig,
    pub rules: BTreeMap<String, RuleLevelOverride>,
    /// Per-path rule overrides (standard linter `overrides` / `per-file-ignores`).
    pub overrides: Vec<PathOverrideConfig>,
    pub invariants: InvariantsConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathOverrideConfig {
    pub files: Vec<String>,
    pub rules: BTreeMap<String, RuleLevelOverride>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleLevelOverride {
    Off,
    Info,
    Warning,
    Error,
}

impl RuleLevelOverride {
    pub fn into_severity(self) -> Option<Severity> {
        match self {
            Self::Off => None,
            Self::Info => Some(Severity::Info),
            Self::Warning => Some(Severity::Warning),
            Self::Error => Some(Severity::Error),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceConfig {
    pub exclude: Vec<String>,
    pub test_globs: Vec<String>,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            exclude: vec![
                "target/**".into(),
                ".git/**".into(),
                "**/node_modules/**".into(),
                ".lake/**".into(),
                "**/.lake/**".into(),
                "**/dist/**".into(),
                "**/build/**".into(),
            ],
            test_globs: vec![
                "**/tests/**".into(),
                "**/test/**".into(),
                "**/__tests__/**".into(),
                "**/tests.rs".into(),
                "**/tests_*.rs".into(),
                "**/*_tests.rs".into(),
                "**/*_test.rs".into(),
                "**/test_*.rs".into(),
                "**/*.test.*".into(),
                "**/*.spec.*".into(),
                "**/benches/**".into(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThresholdsConfig {
    /// Minimum production token floor for low-reuse (`fan_in <= 2`) internal modules before
    /// flagging `core/fragmented-micro-module` (set `0` to disable).
    pub min_prod_tokens: usize,
    pub warn_prod_tokens: usize,
    pub max_prod_tokens: usize,
    pub max_prod_lines: usize,
    pub max_context_cone_files: usize,
    pub max_context_cone_tokens: usize,
    pub max_fan_in: usize,
    pub min_clone_ast_nodes: usize,
    pub max_file_bytes: usize,
}

impl Default for ThresholdsConfig {
    fn default() -> Self {
        Self {
            min_prod_tokens: 900,
            warn_prod_tokens: 14_000,
            max_prod_tokens: 20_000,
            max_prod_lines: 2_000,
            max_context_cone_files: 32,
            max_context_cone_tokens: 80_000,
            max_fan_in: 16,
            min_clone_ast_nodes: 40,
            max_file_bytes: 16 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InvariantsConfig {
    pub forbid_home_paths: bool,
    pub forbid_external_deps: bool,
    /// When false (default), inline `agentlint-ignore[...]` comments cannot silence declared invariants.
    pub allow_inline_ignore: bool,
    pub required_header: Vec<RequiredHeaderRule>,
    pub boundary: Vec<BoundaryRule>,
    pub authority: Vec<AuthorityRule>,
    pub mandatory_pair: Vec<MandatoryPairRule>,
    pub forbidden_pattern: Vec<ForbiddenPatternRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequiredHeaderRule {
    pub glob: String,
    #[serde(default = "default_header_line")]
    pub line: usize,
    pub contains: String,
    #[serde(default)]
    pub exclude_tests: bool,
    pub reason: String,
}

fn default_header_line() -> usize {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundaryRule {
    pub name: String,
    pub from: Vec<String>,
    #[serde(default)]
    pub forbid_packages: Vec<String>,
    #[serde(default)]
    pub forbid_import_prefixes: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorityRule {
    pub name: String,
    pub symbol: String,
    pub allow_in: Vec<String>,
    #[serde(default = "default_true")]
    pub exclude_tests: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MandatoryPairRule {
    pub name: String,
    pub trigger: String,
    pub require_in_file: Vec<String>,
    #[serde(default)]
    pub scope: Vec<String>,
    #[serde(default = "default_true")]
    pub exclude_tests: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForbiddenPatternRule {
    pub name: String,
    /// Optional custom rule ID (e.g. `"custom/no-math-random"`). Defaults to `invariant/forbidden-pattern`.
    #[serde(default)]
    pub id: Option<String>,
    pub glob: String,
    #[serde(default)]
    pub literal: Option<String>,
    #[serde(default)]
    pub regex: Option<String>,
    #[serde(default)]
    pub severity: Option<RuleLevelOverride>,
    #[serde(default)]
    pub remediation: Option<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default = "default_true")]
    pub exclude_tests: bool,
    pub reason: String,
}

fn default_true() -> bool {
    true
}

impl AgentLintConfig {
    pub fn load_from_dir(
        root: &Path,
        explicit_path: Option<&Path>,
    ) -> Result<(Self, Option<String>), String> {
        let candidate = match explicit_path {
            Some(p) => Some(p.to_path_buf()),
            None => {
                let default_path = root.join("agentlint.toml");
                if default_path.is_file() {
                    Some(default_path)
                } else {
                    None
                }
            }
        };

        let Some(path) = candidate else {
            return Ok((Self::default(), None));
        };

        let mut visited = HashSet::new();
        let cfg = Self::load_recursive(&path, &mut visited)?;
        cfg.validate()?;

        let display = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        Ok((cfg, Some(display)))
    }

    fn load_recursive(path: &Path, visited: &mut HashSet<PathBuf>) -> Result<Self, String> {
        let canonical = path
            .canonicalize()
            .map_err(|e| format!("failed to resolve config `{}`: {e}", path.display()))?;
        if !visited.insert(canonical.clone()) {
            return Err(format!(
                "cyclic `extends` detected involving config `{}`",
                canonical.display()
            ));
        }

        let raw = fs::read_to_string(&canonical)
            .map_err(|e| format!("failed to read config `{}`: {e}", canonical.display()))?;
        let raw_doc: toml::Value = raw
            .parse()
            .map_err(|e| format!("failed to parse TOML in `{}`: {e}", canonical.display()))?;
        let child: Self = toml::from_str(&raw)
            .map_err(|e| format!("failed to parse config `{}`: {e}", canonical.display()))?;

        let Some(ref extends) = child.extends else {
            return Ok(child);
        };

        let base_dir = canonical.parent().unwrap_or_else(|| Path::new("."));
        let mut merged = Self::default();
        for rel in extends.paths() {
            let parent_path = base_dir.join(rel);
            let parent = Self::load_recursive(&parent_path, visited)?;
            merged = merge_configs(merged, parent, None);
        }

        Ok(merge_configs(merged, child, Some(&raw_doc)))
    }

    /// Returns custom rule IDs declared via `[[invariants.forbidden_pattern]]` `id = "..."`.
    pub fn custom_rule_ids(&self) -> HashSet<String> {
        self.invariants
            .forbidden_pattern
            .iter()
            .filter_map(|r| r.id.clone())
            .collect()
    }

    /// Fail-closed validation of every configured glob pattern, regex, and numeric invariant.
    pub fn validate(&self) -> Result<(), String> {
        for pat in &self.workspace.exclude {
            compile_strict_glob(pat)
                .map_err(|e| format!("invalid glob in `workspace.exclude`: {e}"))?;
        }
        for pat in &self.workspace.test_globs {
            compile_strict_glob(pat)
                .map_err(|e| format!("invalid glob in `workspace.test_globs`: {e}"))?;
        }
        if self.thresholds.max_file_bytes == 0 {
            return Err("invalid `thresholds.max_file_bytes`: must be > 0".into());
        }
        for (i, ov) in self.overrides.iter().enumerate() {
            if ov.files.is_empty() {
                return Err(format!(
                    "invalid `overrides[{i}]`: `files` must contain at least one glob"
                ));
            }
            for pat in &ov.files {
                compile_strict_glob(pat)
                    .map_err(|e| format!("invalid glob in `overrides[{i}].files`: {e}"))?;
            }
        }
        for rule in &self.invariants.required_header {
            if rule.line == 0 {
                return Err(format!(
                    "invalid `invariants.required_header` rule for `{}`: `line` must be >= 1",
                    rule.glob
                ));
            }
            compile_strict_glob(&rule.glob)
                .map_err(|e| format!("invalid glob in `invariants.required_header`: {e}"))?;
        }
        for rule in &self.invariants.boundary {
            if rule.from.is_empty() {
                return Err(format!(
                    "invalid `invariants.boundary` (`{}`): `from` must not be empty",
                    rule.name
                ));
            }
            for pat in &rule.from {
                compile_strict_glob(pat).map_err(|e| {
                    format!("invalid glob in `invariants.boundary` (`{}`): {e}", rule.name)
                })?;
            }
        }
        for rule in &self.invariants.authority {
            if rule.symbol.trim().is_empty() {
                return Err(format!(
                    "invalid `invariants.authority` (`{}`): `symbol` must not be empty",
                    rule.name
                ));
            }
            for pat in &rule.allow_in {
                compile_strict_glob(pat).map_err(|e| {
                    format!(
                        "invalid glob in `invariants.authority` (`{}`): {e}",
                        rule.name
                    )
                })?;
            }
        }
        for rule in &self.invariants.mandatory_pair {
            if rule.trigger.trim().is_empty() {
                return Err(format!(
                    "invalid `invariants.mandatory_pair` (`{}`): `trigger` must not be empty",
                    rule.name
                ));
            }
            if rule.require_in_file.is_empty() {
                return Err(format!(
                    "invalid `invariants.mandatory_pair` (`{}`): `require_in_file` must not be empty",
                    rule.name
                ));
            }
            for pat in &rule.scope {
                compile_strict_glob(pat).map_err(|e| {
                    format!(
                        "invalid glob in `invariants.mandatory_pair` (`{}`): {e}",
                        rule.name
                    )
                })?;
            }
        }
        for rule in &self.invariants.forbidden_pattern {
            compile_strict_glob(&rule.glob).map_err(|e| {
                format!(
                    "invalid glob in `invariants.forbidden_pattern` (`{}`): {e}",
                    rule.name
                )
            })?;
            match (&rule.literal, &rule.regex) {
                (None, None) => {
                    return Err(format!(
                        "invalid `invariants.forbidden_pattern` (`{}`): must set `literal` or `regex`",
                        rule.name
                    ));
                }
                (Some(_), Some(_)) => {
                    return Err(format!(
                        "invalid `invariants.forbidden_pattern` (`{}`): set either `literal` or `regex`, not both",
                        rule.name
                    ));
                }
                (Some(lit), None) if lit.is_empty() => {
                    return Err(format!(
                        "invalid `invariants.forbidden_pattern` (`{}`): `literal` must not be empty",
                        rule.name
                    ));
                }
                (None, Some(re)) => {
                    Regex::new(re).map_err(|e| {
                        format!(
                            "invalid regex in `invariants.forbidden_pattern` (`{}` -> `{re}`): {e}",
                            rule.name
                        )
                    })?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Merges child config onto base config. When `child_raw` is provided, only keys explicitly
/// set in the child TOML override scalar fields on the base config; lists of invariants and
/// overrides append cleanly.
fn merge_configs(
    mut base: AgentLintConfig,
    child: AgentLintConfig,
    child_raw: Option<&toml::Value>,
) -> AgentLintConfig {
    let has = |section: &str, key: &str| -> bool {
        match child_raw {
            None => true,
            Some(doc) => doc
                .get(section)
                .and_then(toml::Value::as_table)
                .is_some_and(|t| t.contains_key(key)),
        }
    };

    if has("workspace", "exclude") {
        base.workspace.exclude = child.workspace.exclude;
    }
    if has("workspace", "test_globs") {
        base.workspace.test_globs = child.workspace.test_globs;
    }

    if has("thresholds", "min_prod_tokens") {
        base.thresholds.min_prod_tokens = child.thresholds.min_prod_tokens;
    }
    if has("thresholds", "warn_prod_tokens") {
        base.thresholds.warn_prod_tokens = child.thresholds.warn_prod_tokens;
    }
    if has("thresholds", "max_prod_tokens") {
        base.thresholds.max_prod_tokens = child.thresholds.max_prod_tokens;
    }
    if has("thresholds", "max_prod_lines") {
        base.thresholds.max_prod_lines = child.thresholds.max_prod_lines;
    }
    if has("thresholds", "max_context_cone_files") {
        base.thresholds.max_context_cone_files = child.thresholds.max_context_cone_files;
    }
    if has("thresholds", "max_context_cone_tokens") {
        base.thresholds.max_context_cone_tokens = child.thresholds.max_context_cone_tokens;
    }
    if has("thresholds", "max_fan_in") {
        base.thresholds.max_fan_in = child.thresholds.max_fan_in;
    }
    if has("thresholds", "min_clone_ast_nodes") {
        base.thresholds.min_clone_ast_nodes = child.thresholds.min_clone_ast_nodes;
    }
    if has("thresholds", "max_file_bytes") {
        base.thresholds.max_file_bytes = child.thresholds.max_file_bytes;
    }

    for (k, v) in child.rules {
        base.rules.insert(k, v);
    }
    base.overrides.extend(child.overrides);

    if has("invariants", "forbid_home_paths") {
        base.invariants.forbid_home_paths = child.invariants.forbid_home_paths;
    }
    if has("invariants", "forbid_external_deps") {
        base.invariants.forbid_external_deps = child.invariants.forbid_external_deps;
    }
    if has("invariants", "allow_inline_ignore") {
        base.invariants.allow_inline_ignore = child.invariants.allow_inline_ignore;
    }
    base.invariants
        .required_header
        .extend(child.invariants.required_header);
    base.invariants.boundary.extend(child.invariants.boundary);
    base.invariants.authority.extend(child.invariants.authority);
    base.invariants
        .mandatory_pair
        .extend(child.invariants.mandatory_pair);
    base.invariants
        .forbidden_pattern
        .extend(child.invariants.forbidden_pattern);
    base.extends = None;
    base
}
