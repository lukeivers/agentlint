#![forbid(unsafe_code)]

use crate::packages::{LakePackageInfo, ToolchainStatus, inspect_lean_toolchain};
use agentlint_core::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use agentlint_core::graph::WorkspaceContext;
use std::path::Path;

pub const RULE_MISSING_AUTO_IMPLICIT_OFF: &str = "lean/missing-auto-implicit-off";
pub const RULE_UNPINNED_TOOLCHAIN: &str = "lean/unpinned-toolchain";

pub fn lean_config_rule_metas() -> Vec<RuleMeta> {
    vec![
        RuleMeta {
            id: RULE_MISSING_AUTO_IMPLICIT_OFF.into(),
            language: "lean".into(),
            pillar: Pillar::HostileConfig,
            default_severity: Severity::Warning,
            summary: "Lake project does not disable `autoImplicit` (`autoImplicit = false` or `-DautoImplicit=false`).".into(),
            why_agents_care: "With `autoImplicit` enabled (Lean's default), typos in theorem/lemma signatures silently bind fresh free variables instead of failing to compile, letting agents prove vacuous statements.".into(),
        },
        RuleMeta {
            id: RULE_UNPINNED_TOOLCHAIN.into(),
            language: "lean".into(),
            pillar: Pillar::HostileConfig,
            default_severity: Severity::Warning,
            summary: "Lake project is missing `lean-toolchain` or tracks an unpinned channel (`stable`, `nightly`, `master`, `main`).".into(),
            why_agents_care: "Lean 4 tactic and Mathlib APIs evolve rapidly between releases; unpinned toolchains cause non-reproducible elaboration failures across agent runs.".into(),
        },
    ]
}

pub fn audit_lean_configs(
    root: &Path,
    ctx: &WorkspaceContext<'_>,
    cached_pkgs: Option<&[LakePackageInfo]>,
) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let lean_manifests: Vec<_> = ctx
        .graph
        .packages
        .iter()
        .filter(|p| p.language == "lean")
        .collect();
    if lean_manifests.is_empty() {
        return out;
    }

    for manifest in lean_manifests {
        let pkg_info = cached_pkgs.and_then(|list| {
            list.iter()
                .find(|p| p.manifest_path == manifest.manifest_path)
        });

        let auto_implicit_off = pkg_info.is_some_and(|p| p.auto_implicit_disabled);
        if !auto_implicit_off {
            let is_toml = manifest.manifest_path.ends_with(".toml");
            let remediation = if is_toml {
                "Add `[leanOptions]` with `autoImplicit = false` (or `moreLeanArgs = [\"-DautoImplicit=false\"]`) to `lakefile.toml`."
            } else {
                "Add `leanOptions := #[⟨`autoImplicit, false⟩]` (or `moreLeanArgs := #[\"-DautoImplicit=false\"]`) to `package` in `lakefile.lean`."
            };
            out.push(Diagnostic {
                rule_id: RULE_MISSING_AUTO_IMPLICIT_OFF.into(),
                language: "lean".into(),
                pillar: Pillar::HostileConfig,
                severity: Severity::Warning,
                file: manifest.manifest_path.clone(),
                line: 1,
                symbol: Some("autoImplicit".into()),
                message: format!(
                    "Lake package `{}` does not set `autoImplicit = false`.",
                    manifest.name
                ),
                why_agents_care: "With `autoImplicit` left on, misspelled type/variable names in theorem statements silently become universally quantified free variables.".into(),
                remediation: remediation.into(),
                evidence: Some(format!("package={}", manifest.name)),
            });
        }

        let pkg_dir_abs = if manifest.root_dir.is_empty() {
            root.to_path_buf()
        } else {
            root.join(&manifest.root_dir)
        };
        let tc_rel = if manifest.root_dir.is_empty() {
            "lean-toolchain".to_string()
        } else {
            format!("{}/lean-toolchain", manifest.root_dir)
        };

        match inspect_lean_toolchain(&pkg_dir_abs) {
            ToolchainStatus::Pinned(_) => {}
            ToolchainStatus::Missing => {
                out.push(Diagnostic {
                    rule_id: RULE_UNPINNED_TOOLCHAIN.into(),
                    language: "lean".into(),
                    pillar: Pillar::HostileConfig,
                    severity: Severity::Warning,
                    file: manifest.manifest_path.clone(),
                    line: 1,
                    symbol: Some("lean-toolchain".into()),
                    message: format!(
                        "Lake package `{}` is missing a sibling `lean-toolchain` file.",
                        manifest.name
                    ),
                    why_agents_care: "Without a pinned `lean-toolchain`, elan falls back to whatever default toolchain is installed locally, causing irreproducible proof failures.".into(),
                    remediation: format!(
                        "Create `{tc_rel}` pinned to an explicit release (e.g. `leanprover/lean4:v4.36.0`)."
                    ),
                    evidence: None,
                });
            }
            ToolchainStatus::Unpinned(raw_tc) => {
                out.push(Diagnostic {
                    rule_id: RULE_UNPINNED_TOOLCHAIN.into(),
                    language: "lean".into(),
                    pillar: Pillar::HostileConfig,
                    severity: Severity::Warning,
                    file: tc_rel,
                    line: 1,
                    symbol: Some(raw_tc.clone()),
                    message: format!(
                        "`lean-toolchain` for package `{}` uses unpinned channel `{raw_tc}`.",
                        manifest.name
                    ),
                    why_agents_care: "Floating channels (`stable`, `nightly`, `master`, `main`) shift Lean elaborator and library versions underneath agent sessions.".into(),
                    remediation: "Pin `lean-toolchain` to a specific version tag (e.g. `leanprover/lean4:v4.36.0`) or dated nightly (`leanprover/lean4-nightly:nightly-2026-04-01`).".into(),
                    evidence: Some(raw_tc),
                });
            }
        }
    }

    out
}
