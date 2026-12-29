#![forbid(unsafe_code)]

use crate::syntax::{AttrScope, DeclKind, EscapeKind, ParsedLeanFile};
use agentlint_core::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};

pub const RULE_PROOF_ESCAPE_HATCH: &str = "lean/proof-escape-hatch";
pub const RULE_CUSTOM_AXIOM: &str = "lean/custom-axiom";
pub const RULE_KERNEL_BYPASS: &str = "lean/kernel-bypass";
pub const RULE_PARTIAL_DEFINITION: &str = "lean/partial-definition";
pub const RULE_MEGA_BARREL_IMPORT: &str = "lean/mega-barrel-import";
pub const RULE_UNSCOPED_SET_OPTION: &str = "lean/unscoped-set-option";
pub const RULE_UNSCOPED_OPEN: &str = "lean/unscoped-open";
pub const RULE_GLOBAL_ATTR_MUTATION: &str = "lean/global-attribute-mutation";
pub const RULE_NON_TERMINAL_SIMP: &str = "lean/non-terminal-simp";
pub const RULE_MONOLITHIC_TACTIC_BLOCK: &str = "lean/monolithic-tactic-block";

const MEGA_BARREL_ROOTS: &[&str] = &["Mathlib", "Batteries", "Aesop", "Init", "Std"];
const MONOLITHIC_TACTIC_MAX_LINES: usize = 80;
const MONOLITHIC_TACTIC_MAX_TOKENS: usize = 600;

pub fn lean_source_rule_metas() -> Vec<RuleMeta> {
    vec![
        RuleMeta {
            id: RULE_PROOF_ESCAPE_HATCH.into(),
            language: "lean".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Error,
            summary: "`sorry` or `admit` proof escape hatch in production Lean file.".into(),
            why_agents_care: "Agents routinely leave `sorry` or `admit` stubs to make builds green while silently invalidating the entire theorem dependency chain.".into(),
        },
        RuleMeta {
            id: RULE_CUSTOM_AXIOM.into(),
            language: "lean".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Error,
            summary: "Custom `axiom` declaration in production Lean file.".into(),
            why_agents_care: "Unsound or unproved `axiom` declarations bypass Lean's kernel entirely and allow agents to silently assume the goal they were asked to prove.".into(),
        },
        RuleMeta {
            id: RULE_KERNEL_BYPASS.into(),
            language: "lean".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Error,
            summary: "Kernel bypass (`native_decide`, `Lean.ofReduceBool`, `Lean.trustCompiler`, `@[implemented_by]`, `@[extern]`, or `unsafe`).".into(),
            why_agents_care: "Compiler-trusted evaluation, native FFI overrides, and `unsafe` code expand the trusted computing base outside Lean's kernel and can introduce silent unsoundness.".into(),
        },
        RuleMeta {
            id: RULE_PARTIAL_DEFINITION.into(),
            language: "lean".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Warning,
            summary: "`partial def` bypasses Lean's termination checker and creates an opaque definition.".into(),
            why_agents_care: "Agents reach for `partial def` to silence termination errors, producing opaque functions whose behavior can no longer be proved or unfolded in the kernel.".into(),
        },
        RuleMeta {
            id: RULE_MEGA_BARREL_IMPORT.into(),
            language: "lean".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Warning,
            summary: "Root mega-barrel import (`import Mathlib`, `Batteries`, `Aesop`, `Init`, `Std`) pulls massive transitive environment.".into(),
            why_agents_care: "Importing an entire ecosystem root floods tactic/simp search, slows elaboration, and destroys module-level context locality for agents.".into(),
        },
        RuleMeta {
            id: RULE_UNSCOPED_SET_OPTION.into(),
            language: "lean".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Warning,
            summary: "File-wide `set_option` without `in` leaks compiler/linter settings across the rest of the file.".into(),
            why_agents_care: "Unscoped `set_option` mutates elaboration and linter behavior for every later declaration; disabling `linter.*`, `sorryAsError`, or enabling `autoImplicit` globally hides bugs.".into(),
        },
        RuleMeta {
            id: RULE_UNSCOPED_OPEN.into(),
            language: "lean".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Info,
            summary: "File-wide `open` / `open scoped` without `in` leaks namespace symbols across the entire file.".into(),
            why_agents_care: "File-wide `open` statements obscure symbol provenance, break 1-hop grep-ability, and cause ambiguous overloads during local agent edits.".into(),
        },
        RuleMeta {
            id: RULE_GLOBAL_ATTR_MUTATION.into(),
            language: "lean".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Warning,
            summary: "Unscoped `attribute [simp|ext|instance]` globally mutates tactic/typeclass sets for existing symbols.".into(),
            why_agents_care: "Global attribute mutations silently alter `simp`, `ext`, and typeclass synthesis in downstream modules, causing non-local proof breakages across agent sessions.".into(),
        },
        RuleMeta {
            id: RULE_NON_TERMINAL_SIMP.into(),
            language: "lean".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Warning,
            summary: "Non-terminal bare `simp` / `simp [...]` followed by another tactic in the same proof sequence.".into(),
            why_agents_care: "Non-terminal bare `simp` produces fragile intermediate goal states that break whenever upstream `@[simp]` lemmas change; replace with `simp only [...]` or make it terminal.".into(),
        },
        RuleMeta {
            id: RULE_MONOLITHIC_TACTIC_BLOCK.into(),
            language: "lean".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Warning,
            summary: "Single `by` tactic proof block exceeds 80 lines or 600 tokens.".into(),
            why_agents_care: "Monolithic tactic proofs hide intermediate proof states, cause quadratic elaboration times, and prevent agents from verifying or repairing sub-goals locally.".into(),
        },
    ]
}

pub fn run_lean_source_rules(
    rel_path: &str,
    parsed: &ParsedLeanFile,
    is_test_file: bool,
    is_generated: bool,
) -> Vec<Diagnostic> {
    if is_test_file || is_generated {
        return Vec::new();
    }

    let is_lakefile = rel_path == "lakefile.lean" || rel_path.ends_with("/lakefile.lean");
    let mut out = Vec::new();

    // 1 & 3. Proof escape hatches (`sorry`, `admit`) & token-level kernel bypasses
    for esc in &parsed.escapes {
        match esc.kind {
            EscapeKind::Sorry | EscapeKind::Admit => {
                out.push(Diagnostic {
                    rule_id: RULE_PROOF_ESCAPE_HATCH.into(),
                    language: "lean".into(),
                    pillar: Pillar::Invariant,
                    severity: Severity::Error,
                    file: rel_path.to_string(),
                    line: esc.line,
                    symbol: esc.enclosing_decl.clone(),
                    message: format!(
                        "Proof escape hatch `{}` leaves an unverified hole in production code.",
                        esc.text
                    ),
                    why_agents_care: "Any `sorry` or `admit` poisons every downstream theorem with `sorryAx`, making the proof unsound.".into(),
                    remediation: "Complete the proof term or tactic sequence and remove `sorry`/`admit`.".into(),
                    evidence: Some(esc.text.clone()),
                });
            }
            EscapeKind::NativeDecide | EscapeKind::OfReduceBool | EscapeKind::TrustCompiler => {
                out.push(Diagnostic {
                    rule_id: RULE_KERNEL_BYPASS.into(),
                    language: "lean".into(),
                    pillar: Pillar::Invariant,
                    severity: Severity::Error,
                    file: rel_path.to_string(),
                    line: esc.line,
                    symbol: esc.enclosing_decl.clone(),
                    message: format!(
                        "Kernel bypass `{}` trusts compiled code outside Lean's kernel.",
                        esc.text
                    ),
                    why_agents_care: "`native_decide`, `Lean.ofReduceBool`, and `Lean.trustCompiler` expand the trusted computing base to the native compiler and runtime.".into(),
                    remediation: "Replace `native_decide` with kernel-checked `decide` (or an explicit structural proof) and eliminate compiler-trusted reduction axioms.".into(),
                    evidence: Some(esc.text.clone()),
                });
            }
        }
    }

    // 2, 3, 4. Declaration-level rules: `axiom`, `unsafe`, `@[implemented_by]`, `@[extern]`, `partial def`
    for decl in &parsed.decls {
        if decl.kind == DeclKind::Axiom {
            out.push(Diagnostic {
                rule_id: RULE_CUSTOM_AXIOM.into(),
                language: "lean".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Error,
                file: rel_path.to_string(),
                line: decl.line,
                symbol: Some(decl.qualified_name.clone()),
                message: format!(
                    "Custom `axiom {}` introduces an unproved assumption into the logical context.",
                    decl.qualified_name
                ),
                why_agents_care: "Unproved axioms bypass kernel verification and can render downstream theorems vacuous or inconsistent.".into(),
                remediation: "Replace `axiom` with a proved `theorem`/`lemma`, or parameterize the theorem explicitly over the hypothesis.".into(),
                evidence: Some(format!("axiom {}", decl.name)),
            });
        }

        if decl.modifiers.is_unsafe {
            out.push(Diagnostic {
                rule_id: RULE_KERNEL_BYPASS.into(),
                language: "lean".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Error,
                file: rel_path.to_string(),
                line: decl.line,
                symbol: Some(decl.qualified_name.clone()),
                message: format!(
                    "`unsafe` declaration `{}` bypasses Lean's soundness and termination checks.",
                    decl.qualified_name
                ),
                why_agents_care: "`unsafe` declarations allow arbitrary casts, unchecked recursion, and runtime UB outside kernel guarantees.".into(),
                remediation: "Remove `unsafe` and implement a total, kernel-checked definition.".into(),
                evidence: Some(format!("unsafe {}", decl.name)),
            });
        }

        for attr in &decl.attrs {
            if matches!(attr.name.as_str(), "implemented_by" | "extern") {
                out.push(Diagnostic {
                    rule_id: RULE_KERNEL_BYPASS.into(),
                    language: "lean".into(),
                    pillar: Pillar::Invariant,
                    severity: Severity::Error,
                    file: rel_path.to_string(),
                    line: attr.line,
                    symbol: Some(decl.qualified_name.clone()),
                    message: format!(
                        "Attribute `@[{}]` on `{}` replaces kernel-verified evaluation with unverified runtime code.",
                        attr.name, decl.qualified_name
                    ),
                    why_agents_care: "`@[implemented_by]` and `@[extern]` create a semantic gap between what Lean's kernel proves and what compiled binaries execute.".into(),
                    remediation: format!(
                        "Remove `@[{}]` or isolate FFI/runtime overrides outside verified proof modules.",
                        attr.name
                    ),
                    evidence: Some(format!("@[{}]", attr.name)),
                });
            }
        }

        if decl.kind == DeclKind::Def && decl.modifiers.is_partial {
            out.push(Diagnostic {
                rule_id: RULE_PARTIAL_DEFINITION.into(),
                language: "lean".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Warning,
                file: rel_path.to_string(),
                line: decl.line,
                symbol: Some(decl.qualified_name.clone()),
                message: format!(
                    "`partial def {}` bypasses termination checking and cannot be unfolded in proofs.",
                    decl.qualified_name
                ),
                why_agents_care: "`partial def` produces an opaque constant in Lean's logic, preventing agents from proving properties about it later.".into(),
                remediation: "Provide a structural/well-founded `termination_by` measure (or explicit fuel parameter) and remove `partial`.".into(),
                evidence: Some(format!("partial def {}", decl.name)),
            });
        }
    }

    // 5. Mega-barrel root imports (`import Mathlib`, `Batteries`, `Aesop`, `Init`, `Std`)
    for imp in &parsed.imports {
        if imp.segments.len() == 1 && MEGA_BARREL_ROOTS.contains(&imp.segments[0].as_str()) {
            out.push(Diagnostic {
                rule_id: RULE_MEGA_BARREL_IMPORT.into(),
                language: "lean".into(),
                pillar: Pillar::Cognition,
                severity: Severity::Warning,
                file: rel_path.to_string(),
                line: imp.line,
                symbol: Some(imp.raw_path.clone()),
                message: format!(
                    "Root mega-barrel import `import {}` pulls the entire library bundle instead of targeted submodules.",
                    imp.raw_path
                ),
                why_agents_care: "Mega-barrel root imports bloat elaboration context, slow builds dramatically, and flood `simp`/typeclass search with unrelated lemmas.".into(),
                remediation: format!(
                    "Replace `import {}` with specific submodule imports (e.g. `import {}.Data.List.Basic`).",
                    imp.raw_path, imp.raw_path
                ),
                evidence: Some(format!("import {}", imp.raw_path)),
            });
        }
    }

    // 6. Unscoped `set_option` without `in`
    for opt in &parsed.set_options {
        if opt.has_in {
            continue;
        }
        let disables_linter =
            opt.option_name.starts_with("linter.") && opt.value == "false";
        let enables_auto_implicit = matches!(
            opt.option_name.as_str(),
            "autoImplicit" | "relaxedAutoImplicit"
        ) && opt.value == "true";
        let disables_sorry_error =
            opt.option_name == "sorryAsError" && opt.value == "false";

        let dangerous = disables_linter || enables_auto_implicit || disables_sorry_error;
        let (severity, pillar, detail) = if dangerous {
            (
                Severity::Error,
                Pillar::Invariant,
                format!(
                    "Unscoped `set_option {} {}` weakens safety/linter invariants for the rest of the file.",
                    opt.option_name, opt.value
                ),
            )
        } else {
            (
                Severity::Warning,
                Pillar::Cognition,
                format!(
                    "File-wide `set_option {} {}` lacks `in` scoping.",
                    opt.option_name, opt.value
                ),
            )
        };
        out.push(Diagnostic {
            rule_id: RULE_UNSCOPED_SET_OPTION.into(),
            language: "lean".into(),
            pillar,
            severity,
            file: rel_path.to_string(),
            line: opt.line,
            symbol: Some(opt.option_name.clone()),
            message: detail,
            why_agents_care: "Unscoped `set_option` silently changes elaboration or disables warnings for every subsequent declaration in the file.".into(),
            remediation: format!(
                "Scope with `set_option {} {} in` directly above the single declaration that needs it (or remove safety-weakening options).",
                opt.option_name, opt.value
            ),
            evidence: Some(format!("set_option {} {}", opt.option_name, opt.value)),
        });
    }

    // 7. Unscoped `open` / `open scoped` without `in` (exempt Lake manifest `lakefile.lean`)
    if !is_lakefile {
        for op in &parsed.opens {
            if op.has_in {
                continue;
            }
            let kw = if op.is_scoped { "open scoped" } else { "open" };
            let target_str = if op.targets.is_empty() {
                String::new()
            } else {
                format!(" {}", op.targets.join(" "))
            };
            out.push(Diagnostic {
                rule_id: RULE_UNSCOPED_OPEN.into(),
                language: "lean".into(),
                pillar: Pillar::Cognition,
                severity: Severity::Info,
                file: rel_path.to_string(),
                line: op.line,
                symbol: op.targets.first().cloned(),
                message: format!(
                    "File-wide `{kw}{target_str}` without `in` leaks namespace symbols across subsequent declarations."
                ),
                why_agents_care: "Unscoped `open` obscures where identifiers originate, hurting 1-hop grep-ability and causing unexpected name collisions for agents.".into(),
                remediation: format!(
                    "Prefer `{kw}{target_str} in` scoped to the declaration that uses it, or qualify names explicitly."
                ),
                evidence: Some(format!("{kw}{target_str}")),
            });
        }
    }

    // 8 & 3. `attribute [...]` commands: global `simp`/`ext`/`instance` mutation AND `implemented_by`/`extern`
    for cmd in &parsed.attr_commands {
        for item in &cmd.items {
            if matches!(item.name.as_str(), "implemented_by" | "extern") {
                out.push(Diagnostic {
                    rule_id: RULE_KERNEL_BYPASS.into(),
                    language: "lean".into(),
                    pillar: Pillar::Invariant,
                    severity: Severity::Error,
                    file: rel_path.to_string(),
                    line: item.line,
                    symbol: cmd.targets.first().cloned(),
                    message: format!(
                        "`attribute [{}]` overrides kernel-verified code with unverified runtime implementation.",
                        item.name
                    ),
                    why_agents_care: "`implemented_by` and `extern` bypass Lean's kernel verification guarantees for runtime execution.".into(),
                    remediation: format!("Remove `attribute [{}]` from proof modules.", item.name),
                    evidence: Some(format!("attribute [{}]", item.name)),
                });
            }
            if !cmd.has_in
                && item.scope == AttrScope::Global
                && matches!(item.name.as_str(), "simp" | "ext" | "instance")
            {
                let prefix = if item.is_removal { "-" } else { "" };
                out.push(Diagnostic {
                    rule_id: RULE_GLOBAL_ATTR_MUTATION.into(),
                    language: "lean".into(),
                    pillar: Pillar::Cognition,
                    severity: Severity::Warning,
                    file: rel_path.to_string(),
                    line: item.line,
                    symbol: cmd.targets.first().cloned(),
                    message: format!(
                        "Unscoped `attribute [{prefix}{}]` globally mutates `{}` outside its defining declaration.",
                        item.name,
                        cmd.targets.join(", ")
                    ),
                    why_agents_care: "Global `attribute [simp|ext|instance]` mutations leak into every downstream importer and break distant proofs non-locally.".into(),
                    remediation: format!(
                        "Scope the mutation with `attribute [local {prefix}{}]` / `attribute [scoped {prefix}{}]` or append `in`.",
                        item.name, item.name
                    ),
                    evidence: Some(format!("attribute [{prefix}{}] {}", item.name, cmd.targets.join(" "))),
                });
            }
        }
    }

    // 9. Non-terminal bare `simp` / `simp [...]`
    for block in &parsed.tactic_blocks {
        for nts in &block.non_terminal_simps {
            out.push(Diagnostic {
                rule_id: RULE_NON_TERMINAL_SIMP.into(),
                language: "lean".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Warning,
                file: rel_path.to_string(),
                line: nts.line,
                symbol: nts.enclosing_decl.clone(),
                message: format!(
                    "Non-terminal bare `{}` is followed by another tactic in the same proof sequence.",
                    nts.snippet
                ),
                why_agents_care: "Bare `simp` relies on the global `@[simp]` set; when followed by another tactic, any upstream `@[simp]` addition silently changes the intermediate goal and breaks the proof.".into(),
                remediation: "Pin the rewrite set with `simp only [...]` (discover exact lemmas via `simp?`) or close the goal directly so `simp` is terminal.".into(),
                evidence: Some(nts.snippet.clone()),
            });
        }
    }

    // 10. Monolithic `by` tactic blocks (> 80 lines or > 600 tokens), avoiding duplicate reports for
    // nested `by` blocks inside an already-reported monolithic outer `by`.
    let mut reported_ranges: Vec<(usize, usize)> = Vec::new();
    let mut outer_first: Vec<&_> = parsed.tactic_blocks.iter().collect();
    outer_first.sort_by_key(|b| (b.is_nested, b.start_line, std::cmp::Reverse(b.line_span)));

    for block in outer_first {
        if block.line_span <= MONOLITHIC_TACTIC_MAX_LINES
            && block.token_count <= MONOLITHIC_TACTIC_MAX_TOKENS
        {
            continue;
        }
        let enclosed = reported_ranges
            .iter()
            .any(|&(s, e)| block.start_line >= s && block.end_line <= e);
        if enclosed {
            continue;
        }
        reported_ranges.push((block.start_line, block.end_line));
        out.push(Diagnostic {
            rule_id: RULE_MONOLITHIC_TACTIC_BLOCK.into(),
            language: "lean".into(),
            pillar: Pillar::Cognition,
            severity: Severity::Warning,
            file: rel_path.to_string(),
            line: block.start_line,
            symbol: block.enclosing_decl.clone(),
            message: format!(
                "Monolithic `by` tactic block spans {} lines (~{} tokens), exceeding budget ({} lines / {} tokens).",
                block.line_span,
                block.token_count,
                MONOLITHIC_TACTIC_MAX_LINES,
                MONOLITHIC_TACTIC_MAX_TOKENS
            ),
            why_agents_care: "Giant tactic scripts obscure intermediate goals, slow kernel/elaborator feedback loops, and defeat localized proof repair by agents.".into(),
            remediation: "Extract intermediate `have`/sub-proof steps into named private helper lemmas with explicit signatures.".into(),
            evidence: Some(format!("lines={}, tokens={}", block.line_span, block.token_count)),
        });
    }

    out
}
