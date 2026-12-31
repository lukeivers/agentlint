#![forbid(unsafe_code)]

use crate::packages::{LakePackageInfo, ToolchainStatus, inspect_lean_toolchain};
use crate::rules::{
    MAX_SAFE_HEARTBEATS, MAX_SAFE_SYNTH_HEARTBEATS, RULE_HEARTBEAT_INFLATION,
};
use agentlint_core::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use agentlint_core::graph::WorkspaceContext;
use std::path::Path;

pub const RULE_MISSING_AUTO_IMPLICIT_OFF: &str = "lean/missing-auto-implicit-off";
pub const RULE_UNPINNED_TOOLCHAIN: &str = "lean/unpinned-toolchain";
pub const RULE_LAKEFILE_HOSTILE_OPTIONS: &str = "lean/lakefile-hostile-options";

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
        RuleMeta {
            id: RULE_LAKEFILE_HOSTILE_OPTIONS.into(),
            language: "lean".into(),
            pillar: Pillar::HostileConfig,
            default_severity: Severity::Warning,
            summary: "Lake manifest sets hostile options (`autoImplicit = true`, `linter.all = false`, or nested `-j<N>` thread oversubscription).".into(),
            why_agents_care: "Per-target `autoImplicit = true` or `linter.all = false` hides soundness/type bugs across sub-libraries, while `weakLeanArgs = [\"-jN\"]` multiplies Lake parallelism and OOMs normal machines.".into(),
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

        if let Some(pkg) = pkg_info {
            // 1. Explicit `autoImplicit = true` at package or `[[lean_lib]]` level
            let mut auto_true_targets: Vec<String> = Vec::new();
            if pkg.options.auto_implicit == Some(true) {
                auto_true_targets.push(format!("package:{}", pkg.name));
            }
            for lib in &pkg.libs {
                if lib.options.auto_implicit == Some(true) {
                    auto_true_targets.push(lib.name.clone());
                }
            }
            if !auto_true_targets.is_empty() {
                let sample: Vec<&str> = auto_true_targets.iter().take(5).map(String::as_str).collect();
                out.push(Diagnostic {
                    rule_id: RULE_LAKEFILE_HOSTILE_OPTIONS.into(),
                    language: "lean".into(),
                    pillar: Pillar::HostileConfig,
                    severity: Severity::Error,
                    file: manifest.manifest_path.clone(),
                    line: 1,
                    symbol: Some("autoImplicit".into()),
                    message: format!(
                        "Lake manifest explicitly enables `autoImplicit = true` on {} target(s): {}.",
                        auto_true_targets.len(),
                        sample.join(", ")
                    ),
                    why_agents_care: "Re-enabling `autoImplicit = true` in sub-libraries lets misspelled identifiers silently turn into universally quantified free variables.".into(),
                    remediation: "Set `autoImplicit = false` uniformly at package root and remove `autoImplicit = true` overrides.".into(),
                    evidence: Some(format!("targets={}", sample.join(","))),
                });
            }

            // 2. Global `linter.all = false` suppression in Lake manifest
            let mut linter_off_targets: Vec<String> = Vec::new();
            if pkg.options.linter_all_disabled {
                linter_off_targets.push(format!("package:{}", pkg.name));
            }
            for lib in &pkg.libs {
                if lib.options.linter_all_disabled {
                    linter_off_targets.push(lib.name.clone());
                }
            }
            if !linter_off_targets.is_empty() {
                let sample: Vec<&str> = linter_off_targets.iter().take(5).map(String::as_str).collect();
                out.push(Diagnostic {
                    rule_id: RULE_LAKEFILE_HOSTILE_OPTIONS.into(),
                    language: "lean".into(),
                    pillar: Pillar::HostileConfig,
                    severity: Severity::Warning,
                    file: manifest.manifest_path.clone(),
                    line: 1,
                    symbol: Some("linter.all".into()),
                    message: format!(
                        "Lake manifest disables `linter.all = false` on {} target(s): {}.",
                        linter_off_targets.len(),
                        sample.join(", ")
                    ),
                    why_agents_care: "Disabling all Lean linters across entire libraries hides unused variables, deprecated tactics, and dead code across agent edits.".into(),
                    remediation: "Remove `linter.all = false` and silence only specific style linters locally if needed.".into(),
                    evidence: Some(format!("targets={}", sample.join(","))),
                });
            }

            // 3. Nested `-j<N>` thread oversubscription in `weakLeanArgs` / `moreLeanArgs`
            let mut thread_flags: Vec<String> = pkg.options.nested_thread_args.clone();
            for lib in &pkg.libs {
                thread_flags.extend(lib.options.nested_thread_args.iter().cloned());
            }
            thread_flags.sort();
            thread_flags.dedup();
            if !thread_flags.is_empty() {
                out.push(Diagnostic {
                    rule_id: RULE_LAKEFILE_HOSTILE_OPTIONS.into(),
                    language: "lean".into(),
                    pillar: Pillar::HostileConfig,
                    severity: Severity::Warning,
                    file: manifest.manifest_path.clone(),
                    line: 1,
                    symbol: Some("weakLeanArgs".into()),
                    message: format!(
                        "Lake manifest hardcodes per-process Lean thread flag(s) ({}), multiplying Lake's parallel jobs and spiking RAM.",
                        thread_flags.join(", ")
                    ),
                    why_agents_care: "Hardcoding `-jN` inside `weakLeanArgs`/`moreLeanArgs` causes nested thread oversubscription (`lake_jobs * N`) and triggers OOM kills on consumer laptops.".into(),
                    remediation: "Remove `-j` / `--threads` from `lakefile.toml` / `lakefile.lean` and let callers control parallelism via `lake build -j`.".into(),
                    evidence: Some(format!("flags={}", thread_flags.join(","))),
                });
            }

            // 4. Inflated `maxHeartbeats` / `synthInstance.maxHeartbeats` in Lake manifest
            let mut hb_targets: Vec<String> = Vec::new();
            let check_hb = |label: &str, opts: &crate::packages::LakeOptionsSummary, acc: &mut Vec<String>| {
                if let Some(hb) = opts.max_heartbeats
                    && (hb == 0 || hb > MAX_SAFE_HEARTBEATS)
                {
                    acc.push(format!("{label}(maxHeartbeats={hb})"));
                }
                if let Some(shb) = opts.synth_max_heartbeats
                    && (shb == 0 || shb > MAX_SAFE_SYNTH_HEARTBEATS)
                {
                    acc.push(format!("{label}(synthInstance.maxHeartbeats={shb})"));
                }
            };
            check_hb(&format!("package:{}", pkg.name), &pkg.options, &mut hb_targets);
            for lib in &pkg.libs {
                check_hb(&lib.name, &lib.options, &mut hb_targets);
            }
            if !hb_targets.is_empty() {
                let sample: Vec<&str> = hb_targets.iter().take(5).map(String::as_str).collect();
                out.push(Diagnostic {
                    rule_id: RULE_HEARTBEAT_INFLATION.into(),
                    language: "lean".into(),
                    pillar: Pillar::HostileConfig,
                    severity: Severity::Warning,
                    file: manifest.manifest_path.clone(),
                    line: 1,
                    symbol: Some("maxHeartbeats".into()),
                    message: format!(
                        "Lake manifest inflates heartbeat budget on {} target(s): {}.",
                        hb_targets.len(),
                        sample.join(", ")
                    ),
                    why_agents_care: "Global multi-million heartbeat budgets mask quadratic elaboration slowdowns across entire sub-libraries.".into(),
                    remediation: "Keep package-level heartbeat budgets at Lean defaults and split slow declarations instead.".into(),
                    evidence: Some(format!("targets={}", sample.join(","))),
                });
            }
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
