#![forbid(unsafe_code)]

use crate::deser_bounds::{
    BlockIoSummary, block_is_silent_swallow, block_unconditionally_exits,
    collect_upper_bounded_by_accept_cond, collect_upper_bounded_by_reject_cond,
    expr_checked_mul_source, expr_is_upper_bounded, extract_callee_name, extract_local_ident,
    extract_path_string, extract_vec_repeat_len, is_catchall_err_pat, is_wild_pat,
    sig_takes_untrusted_bytes, silent_swallow_snippet, simple_ident, type_is_byte_or_reader,
};
use crate::extract::has_test_attr;
use agentlint_core::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use agentlint_core::graph::WorkspaceContext;
use agentlint_core::ir::{FileFacts, SwallowedCallFact};
use quote::ToTokens;
use std::collections::{HashMap, HashSet};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    Block, Expr, ExprAssign, ExprCall, ExprIf, ExprMacro, ExprMatch, ExprMethodCall, FnArg,
    ImplItemFn, ItemFn, ItemImpl, ItemMod, Local, Pat, Signature, Stmt, TraitItemFn,
};

pub const RULE_SWALLOWED_RESULT: &str = "rust/swallowed-critical-result";
pub const RULE_UNBOUNDED_DESER: &str = "rust/unbounded-deser-alloc";
pub const RULE_ATOMIC_WRITE_HYGIENE: &str = "rust/atomic-write-hygiene";
pub const RULE_SYMLINK_UNSAFE_WALK: &str = "rust/symlink-unsafe-dir-walk";
pub const RULE_TOCTOU_EXISTS_WRITE: &str = "rust/toctou-exists-then-write";

pub fn io_rule_metas() -> Vec<RuleMeta> {
    vec![
        RuleMeta {
            id: RULE_SWALLOWED_RESULT.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Error,
            summary: "Critical Result or persistence/economic/sync error silently discarded.".into(),
            why_agents_care: "Agents silence compiler errors with `let _ =`, `.ok();`, empty `if let Err(_)`, or catch-all `Err(_) => continue`, silently corrupting stores, locks, or economic invariants.".into(),
        },
        RuleMeta {
            id: RULE_UNBOUNDED_DESER.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Warning,
            summary: "Uncapped deserialization allocation (`with_capacity`/`reserve`/`vec![0; n]`) or stat-then-read TOCTOU (`fs::metadata` + `fs::read`).".into(),
            why_agents_care: "Untrusted lengths passed to pre-allocators cause OOM aborts, and `fs::metadata().len()` followed by `fs::read()` has a TOCTOU race.".into(),
        },
        RuleMeta {
            id: RULE_ATOMIC_WRITE_HYGIENE.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Warning,
            summary: "Atomic rename lacks durability sync, or production code calls `remove_dir_all`.".into(),
            why_agents_care: "Missing file/dir `sync_all` corrupts crash recovery, and unguarded `remove_dir_all` destroys run directories on CLI mistakes.".into(),
        },
        RuleMeta {
            id: RULE_SYMLINK_UNSAFE_WALK.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Warning,
            summary: "Directory traversal via `fs::read_dir` checks `path.is_dir()` (follows symlinks) instead of `entry.file_type()` / `symlink_metadata()`.".into(),
            why_agents_care: "Agents writing custom `read_dir` loops routinely call `path.is_dir()`, which follows symlink cycles into hangs and escapes workspace roots.".into(),
        },
        RuleMeta {
            id: RULE_TOCTOU_EXISTS_WRITE.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Warning,
            summary: "`path.exists()` check paired with `fs::write`/`File::create` (TOCTOU race and dangling-symlink overwrite).".into(),
            why_agents_care: "Agents implement `--no-overwrite` with `if path.exists() { return Err(..) } fs::write(..)`, which races and follows dangling symlinks; `File::create_new` is atomic and safe.".into(),
        },
    ]
}

const CRITICAL_METHODS: &[&str] = &[
    "sync_all",
    "sync_data",
    "sync_dir",
    "rename",
    "remove_dir_all",
    "create_dir_all",
    "commit",
    "settle_task_proof",
    "fund_task",
    "post_hypothesis",
    "charge_work",
    "record",
    "save_checkpoint",
    "persist",
    "acquire",
    "unlock",
    "truncate_to",
];

pub fn extract_io_pass(
    file: &FileFacts,
    ast: &syn::File,
) -> (Vec<SwallowedCallFact>, Vec<Diagnostic>) {
    let imports_fs_rename = file.imports.iter().any(|imp| {
        !imp.in_test
            && (imp.raw_path.ends_with("fs::rename") || imp.raw_path == "std::fs::*")
    });
    let mut visitor = IoPass1Visitor {
        file,
        imports_fs_rename,
        swallows: Vec::new(),
        diagnostics: Vec::new(),
        in_drop_impl: false,
        current_fn: None,
        current_fn_takes_byte_input: false,
        bounded_vars: HashSet::new(),
        mul_parents: HashMap::new(),
    };
    visitor.visit_file(ast);
    (visitor.swallows, visitor.diagnostics)
}

pub fn resolve_swallowed_calls(ctx: &WorkspaceContext<'_>, file: &FileFacts) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for sw in &file.swallowed_calls {
        let is_critical = sw.is_explicit_critical
            || ctx.graph.is_workspace_result_fn("rust", &sw.callee_name);
        if !is_critical {
            continue;
        }
        let message = if sw.is_catchall_err {
            format!(
                "Catch-all `Err(_)` silently swallows failure from `{}` ({}).",
                sw.callee_name, sw.body_snippet
            )
        } else if !sw.body_snippet.is_empty() {
            format!(
                "`{}` silently discards error result of critical call `{}`.",
                sw.body_snippet, sw.callee_name
            )
        } else {
            format!(
                "`let _ = ...` silently discards result of critical call `{}`.",
                sw.callee_name
            )
        };
        let remediation = if sw.is_catchall_err {
            "Propagate the error or record it explicitly in failure telemetry instead of silently ignoring it.".into()
        } else {
            format!(
                "Propagate the `Result` from `{}` with `?` or handle the `Err` branch explicitly (and poison handles if post-commit).",
                sw.callee_name
            )
        };

        out.push(Diagnostic {
            rule_id: RULE_SWALLOWED_RESULT.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            severity: Severity::Error,
            file: file.rel_path.clone(),
            line: sw.line,
            symbol: Some(sw.callee_name.clone()),
            message,
            why_agents_care: "Swallowing persistence, lock, sync, or settlement errors hides partial commits and breaks fail-closed invariants.".into(),
            remediation,
            evidence: sw.fn_name.clone().map(|f| format!("in_fn={f}")),
        });
    }
    out
}

struct IoPass1Visitor<'a> {
    file: &'a FileFacts,
    imports_fs_rename: bool,
    swallows: Vec<SwallowedCallFact>,
    diagnostics: Vec<Diagnostic>,
    in_drop_impl: bool,
    current_fn: Option<String>,
    current_fn_takes_byte_input: bool,
    /// Per-function upper-bounded variable set (invalidated on reassignment / shadowing!).
    bounded_vars: HashSet<String>,
    /// Tracks `byte_len = len.checked_mul(...)` -> maps `byte_len -> len` so upper-bounding `byte_len`
    /// propagates to `len` (while `checked_mul` alone does NOT prove an upper bound!).
    mul_parents: HashMap<String, String>,
}

impl<'a> IoPass1Visitor<'a> {
    fn fn_is_drop(&self) -> bool {
        self.in_drop_impl && self.current_fn.as_deref() == Some("drop")
    }

    fn inspect_fn_block(&mut self, sig: &Signature, block: &Block) {
        let mut summary = BlockIoSummary::new(self.imports_fs_rename);
        summary.visit_block(block);

        if let Some(line) = summary.rename_line
            && !summary.has_sync
        {
            self.diagnostics.push(Diagnostic {
                rule_id: RULE_ATOMIC_WRITE_HYGIENE.into(),
                language: "rust".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Warning,
                file: self.file.rel_path.clone(),
                line,
                symbol: self.current_fn.clone(),
                message: "Atomic `fs::rename` called without `sync_all`/`sync_dir` durability barrier in this function.".into(),
                why_agents_care: "Rename without syncing both the temp file and parent directory can lose commits or leave torn state across `SIGKILL`/power loss.".into(),
                remediation: "Follow write -> `file.sync_all()?` -> `fs::rename(...)?` -> `parent_dir.sync_all()?`, propagating every error.".into(),
                evidence: None,
            });
        }

        // Exact structural TOCTOU detection: `metadata()` BEFORE `fs::read`/`read_to_end` without reader `.take(...)`.
        if let (Some(meta_line), Some(read_line)) = (summary.metadata_line, summary.whole_file_read_line)
            && meta_line <= read_line
            && !summary.has_reader_take
        {
            self.diagnostics.push(Diagnostic {
                rule_id: RULE_UNBOUNDED_DESER.into(),
                language: "rust".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Warning,
                file: self.file.rel_path.clone(),
                line: read_line,
                symbol: self.current_fn.clone(),
                message: "TOCTOU stat-then-read (`metadata()` + `fs::read`/`read_to_end`) without single-pass `File::take(max + 1)`.".into(),
                why_agents_care: "Checking `metadata().len()` before calling `fs::read()` races with concurrent modification/growth; single-pass `File::take(max + 1)` enforces the cap atomically.".into(),
                remediation: "Open the file once and read via `File::open(path)?.take(MAX_BYTES + 1)` instead of `metadata()` + `fs::read()`.".into(),
                evidence: None,
            });
        }

        // Meta-rule #1 (from adversarial self-audit): `fs::read_dir` + `path.is_dir()` follows symlinks!
        if summary.has_read_dir
            && let Some(line) = summary.path_is_dir_line
            && !summary.has_symlink_safe_check
        {
            self.diagnostics.push(Diagnostic {
                rule_id: RULE_SYMLINK_UNSAFE_WALK.into(),
                language: "rust".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Warning,
                file: self.file.rel_path.clone(),
                line,
                symbol: self.current_fn.clone(),
                message: "`fs::read_dir` loop calls `path.is_dir()`, which follows symlinks and risks cycles or workspace escape.".into(),
                why_agents_care: "Agents hand-rolling `read_dir` loops routinely check `path.is_dir()` instead of `entry.file_type()`, silently following directory symlinks.".into(),
                remediation: "Use `entry.file_type()?` (`!ft.is_symlink() && ft.is_dir()`) or a symlink-safe walker (`follow_links(false)`).".into(),
                evidence: None,
            });
        }

        // Meta-rule #2 (from adversarial self-audit): `path.exists()` BEFORE `fs::write`/`File::create` (TOCTOU + dangling symlink!).
        if let (Some(exists_line), Some(write_line)) = (summary.exists_check_line, summary.file_write_line)
            && exists_line <= write_line
            && !summary.has_create_new_or_atomic
            && !summary.has_symlink_safe_check
        {
            self.diagnostics.push(Diagnostic {
                rule_id: RULE_TOCTOU_EXISTS_WRITE.into(),
                language: "rust".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Warning,
                file: self.file.rel_path.clone(),
                line: write_line,
                symbol: self.current_fn.clone(),
                message: "`path.exists()` guard before `fs::write`/`File::create` has a TOCTOU race and follows dangling symlinks.".into(),
                why_agents_care: "`Path::exists()` returns `false` on dangling symlinks, allowing writes outside the directory; agents routinely write this when implementing `--no-overwrite`.".into(),
                remediation: "Use `File::create_new(&path)` / `OpenOptions::new().write(true).create_new(true)` (or check `symlink_metadata` + atomic temp-file rename for `--force`).".into(),
                evidence: None,
            });
        }

        self.current_fn_takes_byte_input = sig_takes_untrusted_bytes(sig);
        self.bounded_vars.clear();
        self.mul_parents.clear();
        // Caller-supplied integer parameters (not byte slices/readers) are bounded by caller;
        // locals decoded from byte inputs are untrusted until explicitly upper-bounded!
        for arg in &sig.inputs {
            if let FnArg::Typed(pt) = arg
                && !type_is_byte_or_reader(&pt.ty)
                && let Pat::Ident(pi) = pt.pat.as_ref()
            {
                self.bounded_vars.insert(pi.ident.to_string());
            }
        }
    }

    fn record_upper_bounded(&mut self, var: String) {
        if let Some(parent) = self.mul_parents.get(&var).cloned() {
            self.bounded_vars.insert(parent);
        }
        self.bounded_vars.insert(var);
    }

    fn check_unbounded_alloc_arg(&mut self, arg: &Expr, line: usize, api_label: &str) {
        if !self.current_fn_takes_byte_input {
            return;
        }
        if expr_is_upper_bounded(arg, &self.bounded_vars) {
            return;
        }
        let arg_s = arg.to_token_stream().to_string();
        self.diagnostics.push(Diagnostic {
            rule_id: RULE_UNBOUNDED_DESER.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            severity: Severity::Warning,
            file: self.file.rel_path.clone(),
            line,
            symbol: Some(api_label.to_string()),
            message: format!(
                "Deserialization pre-allocates `{api_label}({arg_s})` without a verified upper bound on `{arg_s}`."
            ),
            why_agents_care: "A corrupt or hostile length prefix in a wire/checkpoint frame triggers immediate OOM abort before reading payload bytes.".into(),
            remediation: format!(
                "Validate `{arg_s} <= HARD_CAP` (returning `Err` if `{arg_s} > HARD_CAP`) or cap via `.min(CAP)` immediately before `{api_label}`."
            ),
            evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
        });
    }
}

impl<'ast, 'a> Visit<'ast> for IoPass1Visitor<'a> {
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
        let prev_drop = self.in_drop_impl;
        self.in_drop_impl = node
            .trait_
            .as_ref()
            .and_then(|(_, p, _)| p.segments.last())
            .is_some_and(|s| s.ident == "Drop");
        visit::visit_item_impl(self, node);
        self.in_drop_impl = prev_drop;
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        if has_test_attr(&node.attrs) {
            return;
        }
        let prev_fn = self.current_fn.replace(node.sig.ident.to_string());
        let prev_bytes = self.current_fn_takes_byte_input;
        let prev_bounded = std::mem::take(&mut self.bounded_vars);
        let prev_muls = std::mem::take(&mut self.mul_parents);
        self.inspect_fn_block(&node.sig, &node.block);
        visit::visit_item_fn(self, node);
        self.current_fn = prev_fn;
        self.current_fn_takes_byte_input = prev_bytes;
        self.bounded_vars = prev_bounded;
        self.mul_parents = prev_muls;
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        if has_test_attr(&node.attrs) {
            return;
        }
        let prev_fn = self.current_fn.replace(node.sig.ident.to_string());
        let prev_bytes = self.current_fn_takes_byte_input;
        let prev_bounded = std::mem::take(&mut self.bounded_vars);
        let prev_muls = std::mem::take(&mut self.mul_parents);
        self.inspect_fn_block(&node.sig, &node.block);
        visit::visit_impl_item_fn(self, node);
        self.current_fn = prev_fn;
        self.current_fn_takes_byte_input = prev_bytes;
        self.bounded_vars = prev_bounded;
        self.mul_parents = prev_muls;
    }

    fn visit_trait_item_fn(&mut self, node: &'ast TraitItemFn) {
        if has_test_attr(&node.attrs) {
            return;
        }
        let Some(block) = &node.default else {
            return;
        };
        let prev_fn = self.current_fn.replace(node.sig.ident.to_string());
        let prev_bytes = self.current_fn_takes_byte_input;
        let prev_bounded = std::mem::take(&mut self.bounded_vars);
        let prev_muls = std::mem::take(&mut self.mul_parents);
        self.inspect_fn_block(&node.sig, block);
        visit::visit_trait_item_fn(self, node);
        self.current_fn = prev_fn;
        self.current_fn_takes_byte_input = prev_bytes;
        self.bounded_vars = prev_bounded;
        self.mul_parents = prev_muls;
    }

    fn visit_local(&mut self, node: &'ast Local) {
        if let Some(init) = &node.init {
            // Re-binding / shadowing updates boundedness cleanly (removing stale bounds on shadow!)
            if let Some(ident) = extract_local_ident(&node.pat) {
                if expr_is_upper_bounded(&init.expr, &self.bounded_vars) {
                    self.bounded_vars.insert(ident);
                } else {
                    self.bounded_vars.remove(&ident);
                    if let Some(checked_src) = expr_checked_mul_source(&init.expr) {
                        self.mul_parents.insert(ident, checked_src);
                    }
                }
            }

            // Catch BOTH `let _ = expr;` AND `let _: Result<_, _> = expr;`!
            if !self.fn_is_drop()
                && is_wild_pat(&node.pat)
                && !matches!(init.expr.as_ref(), Expr::Try(_))
                && let Some(callee) = extract_callee_name(&init.expr)
                && callee != "remove_file_if_exists"
                && callee != "remove_file"
            {
                self.swallows.push(SwallowedCallFact {
                    is_explicit_critical: CRITICAL_METHODS.contains(&callee.as_str()),
                    callee_name: callee,
                    is_catchall_err: false,
                    body_snippet: String::new(),
                    fn_name: self.current_fn.clone(),
                    line: node.span().start().line,
                });
            }
        }
        visit::visit_local(self, node);
    }

    fn visit_expr_assign(&mut self, node: &'ast ExprAssign) {
        // Reassignment invalidates stale upper bounds unless RHS is itself provably upper-bounded!
        if let Some(lhs_var) = simple_ident(&node.left) {
            if expr_is_upper_bounded(&node.right, &self.bounded_vars) {
                self.bounded_vars.insert(lhs_var);
            } else {
                self.bounded_vars.remove(&lhs_var);
            }
        }
        visit::visit_expr_assign(self, node);
    }

    fn visit_stmt(&mut self, node: &'ast Stmt) {
        // Catch statement-level `critical_call().ok();` where the resulting Option is discarded!
        if !self.fn_is_drop()
            && let Stmt::Expr(Expr::MethodCall(mc), Some(_semi)) = node
            && mc.method == "ok"
            && mc.args.is_empty()
            && let Some(callee) = extract_callee_name(&mc.receiver)
            && callee != "remove_file_if_exists"
            && callee != "remove_file"
        {
            self.swallows.push(SwallowedCallFact {
                is_explicit_critical: CRITICAL_METHODS.contains(&callee.as_str()),
                callee_name: callee,
                is_catchall_err: false,
                body_snippet: ".ok();".into(),
                fn_name: self.current_fn.clone(),
                line: mc.method.span().start().line,
            });
        }
        visit::visit_stmt(self, node);
    }

    fn visit_expr_if(&mut self, node: &'ast ExprIf) {
        // Catch `if let Err(_) = critical_call() {}` (empty error handler)
        if !self.fn_is_drop()
            && let Expr::Let(el) = node.cond.as_ref()
            && is_catchall_err_pat(&el.pat)
            && block_is_silent_swallow(&node.then_branch)
            && let Some(callee) = extract_callee_name(&el.expr)
        {
            self.swallows.push(SwallowedCallFact {
                is_explicit_critical: CRITICAL_METHODS.contains(&callee.as_str()),
                callee_name: callee,
                is_catchall_err: true,
                body_snippet: "if let Err(_) = ... {}".into(),
                fn_name: self.current_fn.clone(),
                line: node.if_token.span.start().line,
            });
        }

        // Direction-aware upper-bound analysis!
        // 1. Guard clause whose `then_branch` UNCONDITIONALLY exits (`return` / `break` / `continue`):
        //    `if n > MAX { return Err(..); }` or `if n >= MAX { return Err(..); }` proves `n` is upper-bounded AFTER the `if`!
        let guard_exits = block_unconditionally_exits(&node.then_branch);
        if guard_exits {
            let mut bounded_after = Vec::new();
            collect_upper_bounded_by_reject_cond(&node.cond, &mut bounded_after);
            // Visit condition & branches first, then apply post-guard bounds to remaining statements!
            visit::visit_expr(self, &node.cond);
            let saved = self.bounded_vars.clone();
            visit::visit_block(self, &node.then_branch);
            self.bounded_vars = saved;
            if let Some((_, else_branch)) = &node.else_branch {
                let saved_else = self.bounded_vars.clone();
                visit::visit_expr(self, else_branch);
                self.bounded_vars = saved_else;
            }
            for v in bounded_after {
                self.record_upper_bounded(v);
            }
            return;
        }

        // 2. Positive check `if n <= MAX { ... }` / `if n < MAX { ... }`:
        //    `n` is upper-bounded ONLY inside `then_branch` (scoped, does not leak after `if`)!
        let mut bounded_in_then = Vec::new();
        collect_upper_bounded_by_accept_cond(&node.cond, &mut bounded_in_then);
        visit::visit_expr(self, &node.cond);
        let saved = self.bounded_vars.clone();
        for v in bounded_in_then {
            self.record_upper_bounded(v);
        }
        visit::visit_block(self, &node.then_branch);
        self.bounded_vars = saved;
        if let Some((_, else_branch)) = &node.else_branch {
            let saved_else = self.bounded_vars.clone();
            visit::visit_expr(self, else_branch);
            self.bounded_vars = saved_else;
        }
    }

    fn visit_expr_match(&mut self, node: &'ast ExprMatch) {
        if !self.fn_is_drop()
            && let Some(callee) = extract_callee_name(&node.expr)
        {
            for arm in &node.arms {
                if arm.guard.is_some() || !is_catchall_err_pat(&arm.pat) {
                    continue;
                }
                if let Some(snippet) = silent_swallow_snippet(&arm.body) {
                    self.swallows.push(SwallowedCallFact {
                        is_explicit_critical: CRITICAL_METHODS.contains(&callee.as_str()),
                        callee_name: callee.clone(),
                        is_catchall_err: true,
                        body_snippet: snippet.to_string(),
                        fn_name: self.current_fn.clone(),
                        line: arm.pat.span().start().line,
                    });
                }
            }
        }
        visit::visit_expr_match(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast ExprCall) {
        if let Some(full) = extract_path_string(&node.func) {
            if full.ends_with("remove_dir_all") {
                self.diagnostics.push(Diagnostic {
                    rule_id: RULE_ATOMIC_WRITE_HYGIENE.into(),
                    language: "rust".into(),
                    pillar: Pillar::Invariant,
                    severity: Severity::Warning,
                    file: self.file.rel_path.clone(),
                    line: node.span().start().line,
                    symbol: Some(full.clone()),
                    message: "`remove_dir_all` called in non-test production code.".into(),
                    why_agents_care: "Unguarded directory wipes in startup/CLI code can destroy existing run archives on a forgotten `--resume` flag.".into(),
                    remediation: "Refuse non-empty target directories by default and require an explicit overwrite flag.".into(),
                    evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
                });
            }

            if full.ends_with("with_capacity")
                && let Some(arg) = node.args.first()
            {
                self.check_unbounded_alloc_arg(arg, node.span().start().line, &full);
            }
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
        let m = node.method.to_string();
        if matches!(m.as_str(), "reserve" | "reserve_exact" | "try_reserve")
            && m != "try_reserve"
            && let Some(arg) = node.args.first()
        {
            self.check_unbounded_alloc_arg(arg, node.method.span().start().line, &m);
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_macro(&mut self, node: &'ast ExprMacro) {
        if self.current_fn_takes_byte_input
            && node
                .mac
                .path
                .segments
                .last()
                .is_some_and(|s| s.ident == "vec")
            && let Some(len_expr) = extract_vec_repeat_len(node.mac.tokens.clone())
        {
            self.check_unbounded_alloc_arg(
                &len_expr,
                node.mac.path.span().start().line,
                "vec![_; n]",
            );
        }
        visit::visit_expr_macro(self, node);
    }
}
