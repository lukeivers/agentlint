#![forbid(unsafe_code)]

use crate::extract::{has_test_attr, return_type_is_result};
use crate::numeric_helpers::{
    block_is_modular_lcg, block_multiplies_checked_place_by_zero, block_performs_bitmixing,
    expr_fits_in_unsigned, expr_has_sort_alloc, expr_is_growth_ceiling,
    expr_is_passed_budget_param, expr_multiplies_checked_place_by_zero,
    extract_finiteness_checked_places, extract_int_lit, is_nan_path,
};
use agentlint_core::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use agentlint_core::ir::FileFacts;
use quote::ToTokens;
use std::collections::HashSet;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    BinOp, Block, Expr, ExprBinary, ExprCast, ExprIf, ExprMacro, ExprMethodCall, FnArg, ImplItemFn,
    ItemFn, ItemImpl, ItemMod, Pat, Signature, Stmt, TraitItemFn, Type,
};

pub const RULE_NAN_MUL_ZERO: &str = "rust/nan-mul-zero-sanitizer";
pub const RULE_NARROWING_OR_WRAPPING: &str = "rust/narrowing-cast-or-wrapping";
pub const RULE_RELEASE_VANISHING_ASSERT: &str = "rust/release-vanishing-invariant";
pub const RULE_SILENT_CAP_STARVATION: &str = "rust/silent-cap-or-starvation";
pub const RULE_HOT_LOOP_SORT: &str = "rust/hot-loop-sort-work";

pub fn numeric_rule_metas() -> Vec<RuleMeta> {
    vec![
        RuleMeta {
            id: RULE_NAN_MUL_ZERO.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Error,
            summary: "Non-finite float guard multiplies checked variable by `0.0` (`NaN * 0.0` remains `NaN`).".into(),
            why_agents_care: "Classic LLM numerical bug that silently leaves NaN/Inf intact inside gradient or metric sanitizers.".into(),
        },
        RuleMeta {
            id: RULE_NARROWING_OR_WRAPPING.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Info,
            summary: "Wrapping integer arithmetic outside bit-mixing/hash/PRNG functions, or unchecked narrowing `as u8`/`as u16` in fallible code.".into(),
            why_agents_care: "Silent truncation and wrapping arithmetic cause ID collisions and balance/rank wraparound past small test scales.".into(),
        },
        RuleMeta {
            id: RULE_RELEASE_VANISHING_ASSERT.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Info,
            summary: "`debug_assert!` used inside a fallible (`Result`-returning) production function (vanishes in `--release`).".into(),
            why_agents_care: "Invariants guarded only by `debug_assert!` inside functions that already return `Result` pass debug tests while silently vanishing in `--release`.".into(),
        },
        RuleMeta {
            id: RULE_SILENT_CAP_STARVATION.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Warning,
            summary: "Caller-supplied parameter or budget silently clamped downward via `.min(CONST)`.".into(),
            why_agents_care: "Hidden inner clamps nullify outer tier escalation or configured budgets while logs still claim escalation occurred.".into(),
        },
        RuleMeta {
            id: RULE_HOT_LOOP_SORT.into(),
            language: "rust".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Warning,
            summary: "Heavy allocation or cloning inside `.sort_by(...)` comparator.".into(),
            why_agents_care: "Agents frequently put `.clone()`, `format!`, or scoring logic inside O(N log N) sort comparators instead of precomputing keys.".into(),
        },
    ]
}

pub fn run_rust_numeric_rules(file: &FileFacts, ast: &syn::File) -> Vec<Diagnostic> {
    let mut visitor = NumericCapsVisitor {
        file,
        diagnostics: Vec::new(),
        current_fn: None,
        current_fn_returns_result: false,
        current_fn_is_modular_prng_or_hash: false,
        current_fn_params: HashSet::new(),
    };
    visitor.visit_file(ast);
    visitor.diagnostics
}

struct NumericCapsVisitor<'a> {
    file: &'a FileFacts,
    diagnostics: Vec<Diagnostic>,
    current_fn: Option<String>,
    current_fn_returns_result: bool,
    current_fn_is_modular_prng_or_hash: bool,
    current_fn_params: HashSet<String>,
}

impl<'a> NumericCapsVisitor<'a> {
    fn enter_fn(&mut self, sig: &Signature, block: &Block) -> (Option<String>, bool, bool, HashSet<String>) {
        let prev_fn = self.current_fn.replace(sig.ident.to_string());
        let prev_res = self.current_fn_returns_result;
        let prev_mod = self.current_fn_is_modular_prng_or_hash;
        let prev_params = std::mem::take(&mut self.current_fn_params);

        self.current_fn_returns_result = return_type_is_result(&sig.output);
        // Structural modular PRNG/hash detection (zero filename or function-name shortcuts!):
        // exempts functions performing bitwise mixing (XOR/shifts/rotations) OR modular LCG
        // state transitions (`wrapping_mul(LARGE_CONST)` paired with `wrapping_add`).
        self.current_fn_is_modular_prng_or_hash =
            block_performs_bitmixing(block) || block_is_modular_lcg(block);

        for input in &sig.inputs {
            if let FnArg::Typed(pt) = input
                && let Pat::Ident(pi) = pt.pat.as_ref()
            {
                self.current_fn_params.insert(pi.ident.to_string());
            }
        }
        (prev_fn, prev_res, prev_mod, prev_params)
    }

    fn emit_debug_assert(&mut self, name: &str, line: usize) {
        self.diagnostics.push(Diagnostic {
            rule_id: RULE_RELEASE_VANISHING_ASSERT.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            severity: Severity::Info,
            file: self.file.rel_path.clone(),
            line,
            symbol: Some(format!("{name}!")),
            message: format!(
                "`{name}!` inside `Result`-returning function is stripped in `--release` builds."
            ),
            why_agents_care: "Because this function already returns `Result`, checking an invariant only via `debug_assert!` drops protection in `--release` builds.".into(),
            remediation: "Return `Err(...)` in release builds for domain invariants, or keep `debug_assert!` strictly for internal-only debug sanity checks.".into(),
            evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
        });
    }
}

impl<'ast, 'a> Visit<'ast> for NumericCapsVisitor<'a> {
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if has_test_attr(&node.attrs) {
            return;
        }
        visit::visit_item_mod(self, node);
    }

    fn visit_item_impl(&mut self, node: &'ast ItemImpl) {
        if has_test_attr(&node.attrs) {
            return;
        }
        visit::visit_item_impl(self, node);
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        if has_test_attr(&node.attrs) {
            return;
        }
        let saved = self.enter_fn(&node.sig, &node.block);
        visit::visit_item_fn(self, node);
        (
            self.current_fn,
            self.current_fn_returns_result,
            self.current_fn_is_modular_prng_or_hash,
            self.current_fn_params,
        ) = saved;
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        if has_test_attr(&node.attrs) {
            return;
        }
        let saved = self.enter_fn(&node.sig, &node.block);
        visit::visit_impl_item_fn(self, node);
        (
            self.current_fn,
            self.current_fn_returns_result,
            self.current_fn_is_modular_prng_or_hash,
            self.current_fn_params,
        ) = saved;
    }

    fn visit_trait_item_fn(&mut self, node: &'ast TraitItemFn) {
        if has_test_attr(&node.attrs) {
            return;
        }
        let Some(block) = &node.default else {
            return;
        };
        let saved = self.enter_fn(&node.sig, block);
        visit::visit_trait_item_fn(self, node);
        (
            self.current_fn,
            self.current_fn_returns_result,
            self.current_fn_is_modular_prng_or_hash,
            self.current_fn_params,
        ) = saved;
    }

    fn visit_expr_if(&mut self, node: &'ast ExprIf) {
        // Polarity-aware non-finite guard inspection!
        // `non_finite_in_then`: vars known non-finite in `then_branch` (e.g. `!x.is_finite()`, `x.is_nan()`).
        // `non_finite_in_else`: vars known non-finite in `else_branch` (e.g. `if x.is_finite() { ... } else { ... }`).
        let (non_finite_in_then, non_finite_in_else) = extract_finiteness_checked_places(&node.cond);
        let hit_then = !non_finite_in_then.is_empty()
            && block_multiplies_checked_place_by_zero(&node.then_branch, &non_finite_in_then);
        let hit_else = !non_finite_in_else.is_empty()
            && node
                .else_branch
                .as_ref()
                .is_some_and(|(_, eb)| expr_multiplies_checked_place_by_zero(eb, &non_finite_in_else));

        if hit_then || hit_else {
            self.diagnostics.push(Diagnostic {
                rule_id: RULE_NAN_MUL_ZERO.into(),
                language: "rust".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Error,
                file: self.file.rel_path.clone(),
                line: node.if_token.span.start().line,
                symbol: self.current_fn.clone(),
                message: "Non-finite float guard uses `* 0.0` / `*= 0.0`; in IEEE-754, `NaN * 0.0` and `Inf * 0.0` remain `NaN`.".into(),
                why_agents_care: "Agents repeatedly write scaling-by-zero gradient sanitizers that compile cleanly and pass finite tests while letting NaN poison weights.".into(),
                remediation: "Overwrite non-finite elements directly by assignment (`*x = 0.0;`) and add a unit test injecting `f32::NAN` and `f32::INFINITY`.".into(),
                evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
            });
        }
        visit::visit_expr_if(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
        let method = node.method.to_string();

        if (method == "sort_by" || method == "sort_unstable_by")
            && let Some(arg) = node.args.first()
            && expr_has_sort_alloc(arg)
        {
            self.diagnostics.push(Diagnostic {
                rule_id: RULE_HOT_LOOP_SORT.into(),
                language: "rust".into(),
                pillar: Pillar::Cognition,
                severity: Severity::Warning,
                file: self.file.rel_path.clone(),
                line: node.method.span().start().line,
                symbol: self.current_fn.clone(),
                message: format!(
                    "Comparator inside `.{method}(...)` allocates or clones per comparison."
                ),
                why_agents_care: "Agents put allocations, string formatting, or scoring calls inside O(N log N) sort closures, creating hidden quadratic blowups.".into(),
                remediation: "Precompute sort keys once before sorting (Schwartzian transform / indexed key slice) and compare cheap scalar/borrowed keys.".into(),
                evidence: None,
            });
        }

        // Wrapping arithmetic outside structural bit-mixing / modular LCG PRNG functions
        if !self.current_fn_is_modular_prng_or_hash
            && matches!(
                method.as_str(),
                "wrapping_add" | "wrapping_sub" | "wrapping_mul"
            )
        {
            let is_modular_cursor = matches!(
                node.receiver.as_ref(),
                Expr::Field(ef) if ef.member.to_token_stream().to_string().contains("cursor")
            );
            if !is_modular_cursor {
                self.diagnostics.push(Diagnostic {
                    rule_id: RULE_NARROWING_OR_WRAPPING.into(),
                    language: "rust".into(),
                    pillar: Pillar::Invariant,
                    severity: Severity::Warning,
                    file: self.file.rel_path.clone(),
                    line: node.method.span().start().line,
                    symbol: Some(method.clone()),
                    message: format!(
                        "Wrapping arithmetic `.{method}(...)` used outside bitwise/hash/PRNG logic."
                    ),
                    why_agents_care: "Wrapping IDs, counters, ranks, or balances silently collides state at scale.".into(),
                    remediation: "Use `checked_add`/`checked_sub`/`checked_mul` with explicit overflow handling.".into(),
                    evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
                });
            }
        }

        // Structural parameter-budget clamping
        if method == "min"
            && let Some(arg) = node.args.first()
            && let Some(val) = extract_int_lit(arg)
            && val >= 2
            && !expr_is_growth_ceiling(&node.receiver)
            && expr_is_passed_budget_param(&node.receiver, &self.current_fn_params)
        {
            let recv = node.receiver.to_token_stream().to_string();
            self.diagnostics.push(Diagnostic {
                rule_id: RULE_SILENT_CAP_STARVATION.into(),
                language: "rust".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Warning,
                file: self.file.rel_path.clone(),
                line: node.method.span().start().line,
                symbol: Some(format!(".min({val})")),
                message: format!(
                    "Caller-supplied budget `{recv}` is silently clamped downward via `.min({val})`."
                ),
                why_agents_care: "Hidden inner clamps nullify outer tier escalation or configured budgets while logs claim escalation occurred.".into(),
                remediation: "Honor the caller-provided budget directly or make the sub-budget an explicit parameter/config field.".into(),
                evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
            });
        }

        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_cast(&mut self, node: &'ast ExprCast) {
        // Range-checked narrowing `as u8` / `as u16` inside fallible (`Result`-returning) functions:
        // only exempt if THIS cast expression itself is provably masked/clamped into target width!
        if self.current_fn_returns_result
            && !matches!(node.expr.as_ref(), Expr::Lit(_))
            && let Type::Path(tp) = node.ty.as_ref()
            && let Some(seg) = tp.path.segments.last()
        {
            let target = seg.ident.to_string();
            let max_val = match target.as_str() {
                "u8" => Some(u8::MAX as u64),
                "u16" => Some(u16::MAX as u64),
                _ => None,
            };
            if let Some(target_max) = max_val
                && !expr_fits_in_unsigned(&node.expr, target_max)
            {
                let expr_s = node.expr.to_token_stream().to_string();
                self.diagnostics.push(Diagnostic {
                    rule_id: RULE_NARROWING_OR_WRAPPING.into(),
                    language: "rust".into(),
                    pillar: Pillar::Invariant,
                    severity: Severity::Info,
                    file: self.file.rel_path.clone(),
                    line: node.as_token.span.start().line,
                    symbol: Some(format!("as {target}")),
                    message: format!(
                        "Unchecked narrowing cast `({expr_s}) as {target}` inside `Result`-returning function."
                    ),
                    why_agents_care: "Silent truncation aliases IDs, levels, or counts once workloads pass 255 / 65535.".into(),
                    remediation: format!(
                        "Use `{target}::try_from(...)` and return an error on overflow (or mask explicitly with `& 0x{target_max:x}` if packing bytes)."
                    ),
                    evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
                });
            }
        }
        visit::visit_expr_cast(self, node);
    }

    fn visit_expr_macro(&mut self, node: &'ast ExprMacro) {
        if self.current_fn_returns_result
            && let Some(seg) = node.mac.path.segments.last()
        {
            let name = seg.ident.to_string();
            if matches!(
                name.as_str(),
                "debug_assert" | "debug_assert_eq" | "debug_assert_ne"
            ) {
                self.emit_debug_assert(&name, node.mac.path.span().start().line);
            }
        }
        visit::visit_expr_macro(self, node);
    }

    fn visit_stmt(&mut self, node: &'ast Stmt) {
        if self.current_fn_returns_result
            && let Stmt::Macro(sm) = node
            && let Some(seg) = sm.mac.path.segments.last()
        {
            let name = seg.ident.to_string();
            if matches!(
                name.as_str(),
                "debug_assert" | "debug_assert_eq" | "debug_assert_ne"
            ) {
                self.emit_debug_assert(&name, sm.mac.path.span().start().line);
            }
        }
        visit::visit_stmt(self, node);
    }

    fn visit_expr_binary(&mut self, node: &'ast ExprBinary) {
        if matches!(node.op, BinOp::Eq(_) | BinOp::Ne(_))
            && (is_nan_path(&node.left) || is_nan_path(&node.right))
        {
            self.diagnostics.push(Diagnostic {
                rule_id: RULE_NAN_MUL_ZERO.into(),
                language: "rust".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Error,
                file: self.file.rel_path.clone(),
                line: node.span().start().line,
                symbol: self.current_fn.clone(),
                message: "Direct `== NAN` / `!= NAN` comparison is always false/true in IEEE-754.".into(),
                why_agents_care: "Causes silent non-finite checks to never trigger.".into(),
                remediation: "Use `.is_nan()` or `!x.is_finite()` instead.".into(),
                evidence: None,
            });
        }
        visit::visit_expr_binary(self, node);
    }
}
