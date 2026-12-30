#![forbid(unsafe_code)]

use crate::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use crate::graph::WorkspaceContext;
use crate::graph_resolve::cone_exceeds_budget;
use std::collections::HashSet;

pub const RULE_PARSE_ERROR: &str = "core/parse-error";
pub const RULE_MODULE_MONOLITH: &str = "core/module-token-monolith";
pub const RULE_FRAGMENTED_MICRO_MODULE: &str = "core/fragmented-micro-module";
pub const RULE_CONTEXT_CONE: &str = "core/context-cone-bloat";
pub const RULE_GOD_HUB_FAN_IN: &str = "core/god-hub-fan-in";
pub const RULE_GREP_HOSTILE_REEXPORT: &str = "core/grep-hostile-reexport";
pub const RULE_SINGLE_IMPL_ABSTRACTION: &str = "core/single-impl-abstraction";
pub const RULE_DUPLICATE_INVARIANT_HELPER: &str = "core/duplicate-invariant-helper";
pub const RULE_DEAD_SAFETY_HELPER: &str = "core/dead-safety-helper";

pub fn core_rule_metas() -> Vec<RuleMeta> {
    vec![
        RuleMeta {
            id: RULE_PARSE_ERROR.into(),
            language: "core".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Error,
            summary: "Source file failed to parse or could not be decoded as valid UTF-8.".into(),
            why_agents_care: "Unparseable files silently disable AST invariant checks; failing closed prevents broken agent edits from passing lint.".into(),
        },
        RuleMeta {
            id: RULE_MODULE_MONOLITH.into(),
            language: "core".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Warning,
            summary: "Production module exceeds agent single-read token or line budget.".into(),
            why_agents_care: "True mega-monoliths (>20k tokens / >2,000 lines) overflow single-read tool windows, force pagination turns, and cause concurrent edit collisions.".into(),
        },
        RuleMeta {
            id: RULE_FRAGMENTED_MICRO_MODULE.into(),
            language: "core".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Info,
            summary: "Tiny low-reuse internal micro-module fragments cohesive logic across extra files.".into(),
            why_agents_care: "Over-fragmenting code into tiny single- or dual-caller files (or split `impl` shards) can add Read tool hops; reported as advisory Info so existing repos are not forced into churn.".into(),
        },
        RuleMeta {
            id: RULE_CONTEXT_CONE.into(),
            language: "core".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Warning,
            summary: "Transitive internal import cone exceeds agent context budget.".into(),
            why_agents_care: "When editing one file forces an agent to open 32+ files and 80k+ tokens of transitive dependencies, reasoning degrades before coding even starts.".into(),
        },
        RuleMeta {
            id: RULE_GOD_HUB_FAN_IN.into(),
            language: "core".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Info,
            summary: "Single non-entrypoint module has excessive inbound dependency fan-in.".into(),
            why_agents_care: "High fan-in god hubs create wide regression blast radii and merge bottlenecks when multiple agents work concurrently.".into(),
        },
        RuleMeta {
            id: RULE_GREP_HOSTILE_REEXPORT.into(),
            language: "core".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Warning,
            summary: "Wildcard glob re-export obscures canonical symbol locations.".into(),
            why_agents_care: "Glob re-exports (`pub use x::*`, `export *`) break 1-hop grep-ability and pull unrelated symbols into an agent's context.".into(),
        },
        RuleMeta {
            id: RULE_SINGLE_IMPL_ABSTRACTION.into(),
            language: "core".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Info,
            summary: "Workspace trait/interface has only one implementation and zero polymorphic usage.".into(),
            why_agents_care: "1:1 interface-to-impl indirection forces agents to read extra files and bounce through trait definitions without any real polymorphism.".into(),
        },
        RuleMeta {
            id: RULE_DUPLICATE_INVARIANT_HELPER.into(),
            language: "core".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Warning,
            summary: "Structurally identical non-trivial logic is duplicated across multiple files.".into(),
            why_agents_care: "Stateless agent sessions fix one copy of a rule, hash, normalizer, or validator and silently leave sibling copies drifting.".into(),
        },
        RuleMeta {
            id: RULE_DEAD_SAFETY_HELPER.into(),
            language: "core".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Error,
            summary: "Non-public production function is unwired (0 production callers; test-only or `#[allow(dead_code)]`).".into(),
            why_agents_care: "Agents frequently write recovery, validation, or helper functions that pass unit tests or silence warnings with `#[allow(dead_code)]` while never getting wired into production.".into(),
        },
    ]
}

pub fn run_core_rules(ctx: &WorkspaceContext<'_>) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let t = &ctx.config.thresholds;

    for file in &ctx.graph.files {
        // 0. Fail closed on parse / decode errors (even in test files!)
        if let Some(err) = &file.parse_error {
            out.push(Diagnostic {
                rule_id: RULE_PARSE_ERROR.into(),
                language: file.language.clone(),
                pillar: Pillar::Invariant,
                severity: Severity::Error,
                file: file.rel_path.clone(),
                line: 1,
                symbol: None,
                message: format!("Failed to parse `{}`: {err}", file.rel_path),
                why_agents_care: "A syntax or encoding error disables AST invariant checks; failing closed ensures broken edits cannot silently pass.".into(),
                remediation: "Fix the syntax or encoding error (or adjust `thresholds.max_file_bytes` if the file intentionally exceeds the size limit).".into(),
                evidence: Some(err.chars().take(160).collect()),
            });
        }

        if file.is_test_file || file.is_generated {
            continue;
        }

        // 1. Module token / line monolith budget
        if file.prod_tokens > t.max_prod_tokens || file.prod_lines > t.max_prod_lines {
            let sev = if file.prod_tokens > t.max_prod_tokens.saturating_mul(2)
                || file.prod_lines > t.max_prod_lines.saturating_mul(2)
            {
                Severity::Error
            } else {
                Severity::Warning
            };
            out.push(Diagnostic {
                rule_id: RULE_MODULE_MONOLITH.into(),
                language: file.language.clone(),
                pillar: Pillar::Cognition,
                severity: sev,
                file: file.rel_path.clone(),
                line: 1,
                symbol: None,
                message: format!(
                    "Production module has ~{} tokens ({} prod lines / {} total lines), exceeding budget ({} tokens / {} lines).",
                    file.prod_tokens, file.prod_lines, file.total_lines, t.max_prod_tokens, t.max_prod_lines
                ),
                why_agents_care: "Oversized files exceed single-read context windows, induce lost-in-the-middle errors, and cause patch collisions when agents edit concurrently.".into(),
                remediation: "Split along vertical domain/responsibility boundaries into cohesive sibling modules (~3,000-12,000 prod tokens each) with explicit imports (avoid `pub use *` barrels).".into(),
                evidence: Some(format!("prod_tokens={}, prod_lines={}, total_lines={}", file.prod_tokens, file.prod_lines, file.total_lines)),
            });
        } else if file.prod_tokens > t.warn_prod_tokens {
            out.push(Diagnostic {
                rule_id: RULE_MODULE_MONOLITH.into(),
                language: file.language.clone(),
                pillar: Pillar::Cognition,
                severity: Severity::Info,
                file: file.rel_path.clone(),
                line: 1,
                symbol: None,
                message: format!(
                    "Production module is approaching context ceiling (~{} tokens, {} prod lines).",
                    file.prod_tokens, file.prod_lines
                ),
                why_agents_care: "Modules approaching single-read limits tend to grow into monoliths over successive agent edits.".into(),
                remediation: "Consider extracting cohesive sub-responsibilities before adding new logic to this file.".into(),
                evidence: Some(format!("prod_tokens={}, warn_threshold={}", file.prod_tokens, t.warn_prod_tokens)),
            });
        }

        // 1b. Fragmented micro-module (lower bound of two-sided agent context physics):
        //     Flags tiny low-reuse internal helpers (< min_prod_tokens, < 120 prod lines) that
        //     are either imported by only 1-2 same-package files OR are split inherent `impl`
        //     shards for a type defined in another file — exempting entrypoints, library roots,
        //     public package.json `exports` targets, high-fan-in shared contracts, pure explicit
        //     barrels, pure Rust `mod.rs` directory indices, and SQL migrations.
        let is_pure_mod_index = file.rel_path.ends_with("/mod.rs")
            && file.functions.is_empty()
            && file.structs.is_empty()
            && file.enums.is_empty()
            && file.traits.is_empty()
            && file.impls.is_empty();
        if t.min_prod_tokens > 0
            && file.language != "sql"
            && file.package.is_some()
            && !file.is_entrypoint
            && !file.is_lib_root
            && !is_pure_mod_index
            && !ctx.graph.pure_explicit_barrels.contains(&file.rel_path)
            && !ctx.graph.package_exported_files.contains(&file.rel_path)
            && file.prod_tokens > 0
            && file.prod_tokens < t.min_prod_tokens
            && file.prod_lines < 120
        {
            let file_importers = ctx
                .graph
                .importers
                .get(&file.rel_path)
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            if !file_importers.is_empty() && file_importers.len() <= 2 {
                let all_same_pkg = file_importers.iter().all(|imp_path| {
                    ctx.graph
                        .file_by_path
                        .get(imp_path)
                        .is_some_and(|&idx| ctx.graph.files[idx].package == file.package)
                });
                let fits_in_importer = file_importers.iter().any(|imp_path| {
                    ctx.graph.file_by_path.get(imp_path).is_some_and(|&idx| {
                        ctx.graph.files[idx].prod_tokens.saturating_add(file.prod_tokens)
                            <= t.max_prod_tokens
                    })
                });
                if all_same_pkg && fits_in_importer {
                    let targets = file_importers.join("`, `");
                    out.push(Diagnostic {
                        rule_id: RULE_FRAGMENTED_MICRO_MODULE.into(),
                        language: file.language.clone(),
                        pillar: Pillar::Cognition,
                        severity: Severity::Info,
                        file: file.rel_path.clone(),
                        line: 1,
                        symbol: None,
                        message: format!(
                            "Micro-module (~{} prod tokens, {} prod lines) is only imported by {} same-package file(s) (`{targets}`).",
                            file.prod_tokens,
                            file.prod_lines,
                            file_importers.len()
                        ),
                        why_agents_care: "Tiny single/dual-caller files force extra Read tool hops and prompt-cache re-sends without reducing blast radius.".into(),
                        remediation: format!(
                            "Inline/co-locate into `{targets}` to keep related logic readable in a single tool call."
                        ),
                        evidence: Some(format!(
                            "prod_tokens={}, prod_lines={}, fan_in={}, importers={}",
                            file.prod_tokens,
                            file.prod_lines,
                            file_importers.len(),
                            file_importers.join(",")
                        )),
                    });
                }
            } else if file_importers.is_empty() {
                // Case B: tiny split inherent `impl` shard (e.g. `impl StateMachine<'_>` living in
                // a 50-line sibling file while `struct StateMachine` lives in another file).
                let local_types: HashSet<&str> = file
                    .structs
                    .iter()
                    .map(|s| s.name.as_str())
                    .chain(file.enums.iter().map(|e| e.name.as_str()))
                    .collect();
                let foreign_inherent_target = file
                    .impls
                    .iter()
                    .find(|imp| {
                        !imp.in_test
                            && imp.trait_name.is_none()
                            && !local_types.contains(imp.target_type.as_str())
                            && ctx
                                .graph
                                .is_workspace_nominal_type(&file.language, &imp.target_type)
                    })
                    .map(|imp| imp.target_type.as_str());
                if let Some(target_ty) = foreign_inherent_target {
                    out.push(Diagnostic {
                        rule_id: RULE_FRAGMENTED_MICRO_MODULE.into(),
                        language: file.language.clone(),
                        pillar: Pillar::Cognition,
                        severity: Severity::Info,
                        file: file.rel_path.clone(),
                        line: 1,
                        symbol: Some(target_ty.to_string()),
                        message: format!(
                            "Micro-module (~{} prod tokens, {} prod lines) is a split inherent `impl {target_ty}` shard separated from its owning module.",
                            file.prod_tokens, file.prod_lines
                        ),
                        why_agents_care: "Splitting inherent `impl` methods of a workspace type into tiny sibling files hides methods from single-file reads and forces extra grep/read hops.".into(),
                        remediation: format!(
                            "Merge this tiny `impl {target_ty}` shard into its sibling domain handler or owning `{target_ty}` module."
                        ),
                        evidence: Some(format!(
                            "prod_tokens={}, prod_lines={}, split_impl_target={target_ty}",
                            file.prod_tokens, file.prod_lines
                        )),
                    });
                }
            }
        }

        // 2. Context cone budget (report root-cause hubs cleanly instead of spamming every downstream leaf):
        //    - Exempt binary composition roots (`src/main.rs`, `src/bin/*.rs`) when zero domain modules depend on them.
        //    - Exempt pure explicit named re-export facades (`export { A } from './a'`, zero wildcards, zero logic).
        //    - Report shared multi-caller domain hub bottlenecks (`domain_fan_in >= 2` or `downstream_inheritors >= 2`
        //      or `is_lib_root`) as `Warning`; report top-level composition leaves (`domain_fan_in == 0`) and
        //      single-caller pipeline stages (`domain_fan_in == 1` with <= 1 inheritor) as `Info` so agents are
        //      never pushed into carving tiny sibling helper files out of cohesive moderate-sized modules.
        let domain_fan = ctx
            .graph
            .domain_fan_in
            .get(&file.rel_path)
            .copied()
            .unwrap_or(0);
        let is_binary_composition_root = file.is_entrypoint && !file.is_lib_root && domain_fan == 0;
        let is_pure_barrel = ctx.graph.pure_explicit_barrels.contains(&file.rel_path);
        if !is_binary_composition_root
            && !is_pure_barrel
            && let Some(cone) = ctx.graph.context_cones.get(&file.rel_path)
            && cone_exceeds_budget(cone, t.max_context_cone_files, t.max_context_cone_tokens)
            && cone.inherited_from.is_none()
        {
            let is_shared_hub = domain_fan >= 2 || cone.downstream_inheritors >= 2 || file.is_lib_root;
            let severity = if is_shared_hub {
                Severity::Warning
            } else {
                Severity::Info
            };
            let role_label = if is_shared_hub {
                "Context-cone bottleneck"
            } else if domain_fan == 1 {
                "Single-caller pipeline cone"
            } else {
                "Top-level composition cone"
            };
            let inherit_note = if cone.downstream_inheritors > 0 {
                format!(
                    " (bloat inherited by {} downstream files)",
                    cone.downstream_inheritors
                )
            } else {
                String::new()
            };
            out.push(Diagnostic {
                rule_id: RULE_CONTEXT_CONE.into(),
                language: file.language.clone(),
                pillar: Pillar::Cognition,
                severity,
                file: file.rel_path.clone(),
                line: 1,
                symbol: None,
                message: format!(
                    "{role_label}: transitive import cone spans {} files (~{} prod tokens, max depth {}){inherit_note}.",
                    cone.reachable_files, cone.total_prod_tokens, cone.max_depth
                ),
                why_agents_care: "Large transitive cones force agents to chase many files and exhaust attention budget before making a local change.".into(),
                remediation: "Break this bottleneck hub: sever cycles, separate lightweight shared types from heavy implementations, and eliminate wildcard barrel re-exports (avoid carving tiny helper files out of cohesive <14k-token modules).".into(),
                evidence: Some(format!("deepest_chain={}", cone.sample_chain.join(" -> "))),
            });
        }

        // 3. God-hub fan-in (ignore entrypoints and lightweight <2k-token contract/type modules)
        let is_lightweight_contract = file.is_entrypoint || file.prod_tokens < 2_000;
        if !is_lightweight_contract
            && let Some(&fan) = ctx.graph.fan_in.get(&file.rel_path)
            && fan > t.max_fan_in
        {
            out.push(Diagnostic {
                rule_id: RULE_GOD_HUB_FAN_IN.into(),
                language: file.language.clone(),
                pillar: Pillar::Cognition,
                severity: Severity::Info,
                file: file.rel_path.clone(),
                line: 1,
                symbol: None,
                message: format!(
                    "Non-contract module is imported directly by {} workspace files (threshold {}).",
                    fan, t.max_fan_in
                ),
                why_agents_care: "High fan-in implementation files become regression magnets and merge bottlenecks for parallel agent sessions.".into(),
                remediation: "Split stable shared data types/contracts from heavy implementation logic so callers import only the small contract surface.".into(),
                evidence: Some(format!("fan_in={fan}")),
            });
        }

        // 4. Grep-hostile wildcard re-exports
        for re in &file.reexports {
            if re.is_wildcard {
                out.push(Diagnostic {
                    rule_id: RULE_GREP_HOSTILE_REEXPORT.into(),
                    language: file.language.clone(),
                    pillar: Pillar::Cognition,
                    severity: Severity::Warning,
                    file: file.rel_path.clone(),
                    line: re.line,
                    symbol: None,
                    message: format!("Wildcard re-export `{}` obscures symbol definitions.", re.raw_path),
                    why_agents_care: "Glob re-exports hide where symbols are defined, defeat 1-hop text search, and cause agents to hallucinate import paths.".into(),
                    remediation: "Replace wildcard re-export with explicit named re-exports (`pub use module::{SymA, SymB};`) or have callers import directly from the owning module.".into(),
                    evidence: Some(re.raw_path.clone()),
                });
            }
        }

        // 5. Single-implementation trait indirection (language-scoped; skip extension traits on foreign/primitive/blanket targets!)
        for tr in &file.traits {
            if tr.in_test {
                continue;
            }
            let key = (file.language.clone(), tr.name.clone());
            let prod_impls: Vec<_> = ctx
                .graph
                .trait_impls
                .get(&key)
                .map(|v| v.iter().filter(|i| !i.in_test).collect())
                .unwrap_or_default();
            let poly_uses = ctx.graph.trait_poly_uses.get(&key).copied().unwrap_or(0);
            if prod_impls.len() == 1
                && poly_uses == 0
                && !tr.is_public
                && ctx
                    .graph
                    .is_workspace_nominal_type(&file.language, &prod_impls[0].target_type)
            {
                out.push(Diagnostic {
                    rule_id: RULE_SINGLE_IMPL_ABSTRACTION.into(),
                    language: file.language.clone(),
                    pillar: Pillar::Cognition,
                    severity: Severity::Info,
                    file: file.rel_path.clone(),
                    line: tr.line,
                    symbol: Some(tr.name.clone()),
                    message: format!(
                        "Private trait `{}` has only 1 production impl (`{}`) and no polymorphic/dyn uses.",
                        tr.name, prod_impls[0].target_type
                    ),
                    why_agents_care: "Unnecessary 1:1 trait indirection doubles symbol jumps without providing abstraction value.".into(),
                    remediation: format!(
                        "Inline methods directly onto `{}` unless a second implementation or generic/dyn boundary is actively planned.",
                        prod_impls[0].target_type
                    ),
                    evidence: Some(format!("sole_impl={}:{}", prod_impls[0].file, prod_impls[0].line)),
                });
            }
        }

        // 6. Unwired non-public production helpers (package-scoped call-graph check, zero cross-crate contamination!)
        for func in &file.functions {
            if func.in_test || func.is_public {
                continue;
            }
            // Skip language entrypoints & trait hooks that are invoked implicitly by runtime/compiler.
            if matches!(
                func.name.as_str(),
                "main" | "drop" | "default" | "fmt" | "from" | "into" | "eq" | "cmp" | "partial_cmp" | "hash" | "clone" | "next"
            ) {
                continue;
            }
            let prod_calls = ctx.graph.scoped_call_count(
                &file.language,
                file.package.as_deref(),
                &func.name,
                &func.qualified_name,
                false,
            );
            let test_calls = ctx.graph.scoped_call_count(
                &file.language,
                file.package.as_deref(),
                &func.name,
                &func.qualified_name,
                true,
            );

            if prod_calls == 0 && (func.has_allow_dead_code || test_calls > 0) {
                let sev = if test_calls > 0 {
                    Severity::Error
                } else {
                    Severity::Warning
                };
                out.push(Diagnostic {
                    rule_id: RULE_DEAD_SAFETY_HELPER.into(),
                    language: file.language.clone(),
                    pillar: Pillar::Invariant,
                    severity: sev,
                    file: file.rel_path.clone(),
                    line: func.line,
                    symbol: Some(func.qualified_name.clone()),
                    message: format!(
                        "Non-public production function `{}` has 0 production call sites ({} test calls, allow_dead_code={}).",
                        func.qualified_name, test_calls, func.has_allow_dead_code
                    ),
                    why_agents_care: "Unwired helpers that only run in unit tests or sit behind `#[allow(dead_code)]` create false confidence in safety/recovery paths.".into(),
                    remediation: "Wire this helper into the production execution path, move it under `#[cfg(test)]` if test-only, or delete it.".into(),
                    evidence: Some(format!("prod_calls={prod_calls}, test_calls={test_calls}")),
                });
            }
        }
    }

    // 7. Duplicate logic across files (ranked by objective structural weight & cross-package spread, zero keyword lists!)
    let mut emitted_clones: HashSet<(u64, String)> = HashSet::new();
    for cluster in &ctx.graph.clone_clusters {
        let distinct_packages: HashSet<Option<&str>> = cluster
            .members
            .iter()
            .map(|m| m.package.as_deref())
            .collect();
        let max_nodes = cluster.members.iter().map(|m| m.ast_nodes).max().unwrap_or(0);
        let cross_package = distinct_packages.len() >= 2;

        let severity = if cross_package || max_nodes >= 60 {
            Severity::Warning
        } else {
            Severity::Info
        };

        let anchor = &cluster.members[0];
        for dup in cluster.members.iter().skip(1) {
            if !emitted_clones.insert((cluster.body_hash, dup.file.clone())) {
                continue;
            }
            let lang = ctx
                .graph
                .file_by_path
                .get(&dup.file)
                .map(|&i| ctx.graph.files[i].language.clone())
                .unwrap_or_else(|| "core".into());
            out.push(Diagnostic {
                rule_id: RULE_DUPLICATE_INVARIANT_HELPER.into(),
                language: lang,
                pillar: Pillar::Invariant,
                severity,
                file: dup.file.clone(),
                line: dup.line,
                symbol: Some(dup.fn_name.clone()),
                message: format!(
                    "Function `{}` ({} AST nodes) is a structural clone of `{}` in `{}:{}`.",
                    dup.fn_name, dup.ast_nodes, anchor.fn_name, anchor.file, anchor.line
                ),
                why_agents_care: "Duplicated non-trivial functions create split sources of truth that silently diverge across stateless agent sessions.".into(),
                remediation: format!(
                    "Consolidate into one shared canonical helper (e.g. re-exporting from `{}`) unless intentional independent verification is required.",
                    anchor.file
                ),
                evidence: Some(format!(
                    "cluster_size={}, cross_package={}, ast_nodes={}",
                    cluster.members.len(),
                    cross_package,
                    dup.ast_nodes
                )),
            });
        }
    }

    out
}
