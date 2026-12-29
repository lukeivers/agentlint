#![forbid(unsafe_code)]

use proc_macro2::TokenTree;
use quote::ToTokens;
use std::collections::HashSet;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    BinOp, Block, Expr, ExprCall, ExprClosure, ExprMethodCall, FnArg, ItemFn, Pat, Signature, Stmt,
    Type,
};

/// Structural per-function IO summary (does not merge inner functions or closures!).
pub(crate) struct BlockIoSummary {
    imports_fs_rename: bool,
    pub rename_line: Option<usize>,
    pub has_sync: bool,
    pub metadata_line: Option<usize>,
    pub whole_file_read_line: Option<usize>,
    pub has_reader_take: bool,
    pub has_read_dir: bool,
    pub path_is_dir_line: Option<usize>,
    pub has_symlink_safe_check: bool,
    pub exists_check_line: Option<usize>,
    pub file_write_line: Option<usize>,
    pub has_create_new_or_atomic: bool,
}

impl BlockIoSummary {
    pub fn new(imports_fs_rename: bool) -> Self {
        Self {
            imports_fs_rename,
            rename_line: None,
            has_sync: false,
            metadata_line: None,
            whole_file_read_line: None,
            has_reader_take: false,
            has_read_dir: false,
            path_is_dir_line: None,
            has_symlink_safe_check: false,
            exists_check_line: None,
            file_write_line: None,
            has_create_new_or_atomic: false,
        }
    }
}

impl<'ast> Visit<'ast> for BlockIoSummary {
    fn visit_item_fn(&mut self, _node: &'ast ItemFn) {}
    fn visit_expr_closure(&mut self, _node: &'ast ExprClosure) {}

    fn visit_expr_call(&mut self, node: &'ast ExprCall) {
        if let Some(p) = extract_path_string(&node.func) {
            let line = node.span().start().line;
            if self.rename_line.is_none()
                && (p == "fs::rename"
                    || p == "std::fs::rename"
                    || p == "tokio::fs::rename"
                    || p == "async_std::fs::rename"
                    || (self.imports_fs_rename && p == "rename"))
            {
                self.rename_line = Some(line);
            }
            if p.contains("sync_dir") {
                self.has_sync = true;
            }
            if p == "fs::metadata"
                || p == "std::fs::metadata"
                || p == "tokio::fs::metadata"
                || p == "fs::symlink_metadata"
                || p == "std::fs::symlink_metadata"
            {
                if self.metadata_line.is_none() {
                    self.metadata_line = Some(line);
                }
                if p.contains("symlink_metadata") {
                    self.has_symlink_safe_check = true;
                }
            }
            if p == "fs::read_dir" || p == "std::fs::read_dir" || p == "tokio::fs::read_dir" {
                self.has_read_dir = true;
            }
            if self.whole_file_read_line.is_none()
                && (p == "fs::read"
                    || p == "std::fs::read"
                    || p == "fs::read_to_string"
                    || p == "std::fs::read_to_string")
            {
                self.whole_file_read_line = Some(line);
            }
            if p == "fs::write"
                || p == "std::fs::write"
                || p == "File::create"
                || p == "fs::File::create"
                || p == "std::fs::File::create"
            {
                if self.file_write_line.is_none() {
                    self.file_write_line = Some(line);
                }
            }
            if p.ends_with("File::create_new") {
                self.has_create_new_or_atomic = true;
            }
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
        let m = node.method.to_string();
        let line = node.method.span().start().line;
        match m.as_str() {
            "sync_all" | "sync_data" => self.has_sync = true,
            "metadata" => {
                if self.metadata_line.is_none() {
                    self.metadata_line = Some(line);
                }
            }
            "symlink_metadata" | "file_type" | "is_symlink" => {
                self.has_symlink_safe_check = true;
            }
            "take" => {
                let is_iter_chain = matches!(
                    node.receiver.as_ref(),
                    Expr::MethodCall(inner)
                        if matches!(
                            inner.method.to_string().as_str(),
                            "iter"
                                | "into_iter"
                                | "iter_mut"
                                | "chars"
                                | "lines"
                                | "filter"
                                | "map"
                                | "skip"
                                | "rev"
                        )
                );
                if !is_iter_chain {
                    self.has_reader_take = true;
                }
            }
            "read_to_end" | "read_to_string" => {
                if self.whole_file_read_line.is_none() {
                    self.whole_file_read_line = Some(line);
                }
            }
            "is_dir" => {
                let recv = node.receiver.to_token_stream().to_string();
                if !recv.contains("file_type")
                    && !recv.contains("ft")
                    && self.path_is_dir_line.is_none()
                {
                    self.path_is_dir_line = Some(line);
                }
            }
            "exists" => {
                if self.exists_check_line.is_none() {
                    self.exists_check_line = Some(line);
                }
            }
            "create_new" => {
                self.has_create_new_or_atomic = true;
            }
            _ => {}
        }
        visit::visit_expr_method_call(self, node);
    }
}

pub(crate) fn extract_vec_repeat_len(tokens: proc_macro2::TokenStream) -> Option<Expr> {
    let mut seen_semi = false;
    let mut rhs = proc_macro2::TokenStream::new();
    for tt in tokens {
        if !seen_semi {
            if let TokenTree::Punct(p) = &tt
                && p.as_char() == ';'
            {
                seen_semi = true;
            }
        } else {
            rhs.extend(std::iter::once(tt));
        }
    }
    if !seen_semi {
        return None;
    }
    syn::parse2::<Expr>(rhs).ok()
}

pub(crate) fn is_wild_pat(pat: &Pat) -> bool {
    match pat {
        Pat::Wild(_) => true,
        Pat::Type(pt) => is_wild_pat(&pt.pat),
        _ => false,
    }
}

pub(crate) fn sig_takes_untrusted_bytes(sig: &Signature) -> bool {
    for arg in &sig.inputs {
        if let FnArg::Typed(pt) = arg
            && type_is_byte_or_reader(&pt.ty)
        {
            return true;
        }
    }
    for gp in &sig.generics.params {
        if let syn::GenericParam::Type(tp) = gp
            && tp.bounds.iter().any(bound_is_read)
        {
            return true;
        }
    }
    if let Some(wc) = &sig.generics.where_clause {
        for pred in &wc.predicates {
            if let syn::WherePredicate::Type(pt) = pred
                && pt.bounds.iter().any(bound_is_read)
            {
                return true;
            }
        }
    }
    false
}

fn bound_is_read(b: &syn::TypeParamBound) -> bool {
    if let syn::TypeParamBound::Trait(tb) = b
        && let Some(seg) = tb.path.segments.last()
    {
        return seg.ident == "Read" || seg.ident == "BufRead";
    }
    false
}

pub(crate) fn type_is_byte_or_reader(ty: &Type) -> bool {
    match ty {
        Type::Reference(tr) => type_is_byte_or_reader(&tr.elem),
        Type::Slice(ts) => {
            matches!(ts.elem.as_ref(), Type::Path(tp) if tp.path.is_ident("u8"))
        }
        Type::Path(tp) => tp.path.segments.last().is_some_and(|s| {
            matches!(
                s.ident.to_string().as_str(),
                "Cursor" | "BufReader" | "File" | "Reader" | "ByteReader"
            )
        }),
        Type::ImplTrait(it) => it.bounds.iter().any(bound_is_read),
        Type::TraitObject(to) => to.bounds.iter().any(bound_is_read),
        _ => false,
    }
}

pub(crate) fn extract_local_ident(pat: &Pat) -> Option<String> {
    match pat {
        Pat::Ident(pi) => Some(pi.ident.to_string()),
        Pat::Type(pt) => extract_local_ident(&pt.pat),
        _ => None,
    }
}

/// Returns true iff `expr` is provably upper-bounded (literal, `UPPER_CASE` constant, `.len()`,
/// `.min(...)`, `.clamp(...)`, or variable already proved upper-bounded in scope).
/// Intentionally does NOT treat arbitrary `checked_*` arithmetic as a memory ceiling!
pub(crate) fn expr_is_upper_bounded(expr: &Expr, bounded_vars: &HashSet<String>) -> bool {
    match expr {
        Expr::Lit(_) => true,
        Expr::Path(ep) => {
            let Some(seg) = ep.path.segments.last() else {
                return false;
            };
            let name = seg.ident.to_string();
            bounded_vars.contains(&name)
                || (name.len() >= 2
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
        }
        Expr::MethodCall(mc) => {
            let m = mc.method.to_string();
            match m.as_str() {
                "len" => true,
                "min" => {
                    expr_is_upper_bounded(&mc.receiver, bounded_vars)
                        || mc
                            .args
                            .first()
                            .is_some_and(|a| expr_is_upper_bounded(a, bounded_vars))
                }
                "clamp" => mc
                    .args
                    .get(1)
                    .is_some_and(|hi| expr_is_upper_bounded(hi, bounded_vars)),
                _ => false,
            }
        }
        Expr::Try(t) => expr_is_upper_bounded(&t.expr, bounded_vars),
        Expr::Cast(c) => expr_is_upper_bounded(&c.expr, bounded_vars),
        Expr::Paren(p) => expr_is_upper_bounded(&p.expr, bounded_vars),
        Expr::Binary(b) => match b.op {
            BinOp::Div(_) | BinOp::Rem(_) | BinOp::Shr(_) => {
                expr_is_upper_bounded(&b.left, bounded_vars)
                    || (matches!(b.op, BinOp::Rem(_))
                        && expr_is_upper_bounded(&b.right, bounded_vars))
            }
            _ => {
                expr_is_upper_bounded(&b.left, bounded_vars)
                    && expr_is_upper_bounded(&b.right, bounded_vars)
            }
        },
        _ => false,
    }
}

pub(crate) fn expr_checked_mul_source(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Try(t) => expr_checked_mul_source(&t.expr),
        Expr::MethodCall(mc) => {
            let m = mc.method.to_string();
            if matches!(m.as_str(), "checked_mul" | "saturating_mul") {
                if let Expr::Path(ep) = mc.receiver.as_ref() {
                    return ep.path.segments.last().map(|s| s.ident.to_string());
                }
            } else if matches!(m.as_str(), "ok_or" | "ok_or_else") {
                return expr_checked_mul_source(&mc.receiver);
            }
            None
        }
        _ => None,
    }
}

pub(crate) fn block_unconditionally_exits(block: &Block) -> bool {
    let Some(last) = block.stmts.last() else {
        return false;
    };
    match last {
        Stmt::Expr(expr, _) => expr_unconditionally_exits(expr),
        Stmt::Macro(sm) => sm.mac.path.segments.last().is_some_and(|s| {
            matches!(
                s.ident.to_string().as_str(),
                "panic" | "unreachable" | "bail" | "todo" | "unimplemented"
            )
        }),
        _ => false,
    }
}

fn expr_unconditionally_exits(expr: &Expr) -> bool {
    match expr {
        Expr::Return(_) | Expr::Break(_) | Expr::Continue(_) => true,
        Expr::Block(b) => block_unconditionally_exits(&b.block),
        Expr::Macro(m) => m.mac.path.segments.last().is_some_and(|s| {
            matches!(
                s.ident.to_string().as_str(),
                "panic" | "unreachable" | "bail" | "todo" | "unimplemented"
            )
        }),
        _ => false,
    }
}

pub(crate) fn collect_upper_bounded_by_reject_cond(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::Paren(p) => collect_upper_bounded_by_reject_cond(&p.expr, out),
        Expr::Binary(b) => match b.op {
            BinOp::Or(_) => {
                collect_upper_bounded_by_reject_cond(&b.left, out);
                collect_upper_bounded_by_reject_cond(&b.right, out);
            }
            BinOp::Gt(_) | BinOp::Ge(_) => {
                if let Some(id) = simple_ident(&b.left) {
                    out.push(id);
                }
                collect_checked_add_args(&b.left, out);
            }
            BinOp::Lt(_) | BinOp::Le(_) => {
                if let Some(id) = simple_ident(&b.right) {
                    out.push(id);
                }
                collect_checked_add_args(&b.right, out);
            }
            BinOp::Ne(_) => {
                if let Some(id) = simple_ident(&b.left) {
                    out.push(id);
                }
            }
            _ => {}
        },
        _ => {}
    }
}

pub(crate) fn collect_upper_bounded_by_accept_cond(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::Paren(p) => collect_upper_bounded_by_accept_cond(&p.expr, out),
        Expr::Binary(b) => match b.op {
            BinOp::And(_) => {
                collect_upper_bounded_by_accept_cond(&b.left, out);
                collect_upper_bounded_by_accept_cond(&b.right, out);
            }
            BinOp::Lt(_) | BinOp::Le(_) => {
                if let Some(id) = simple_ident(&b.left) {
                    out.push(id);
                }
                collect_checked_add_args(&b.left, out);
            }
            BinOp::Gt(_) | BinOp::Ge(_) => {
                if let Some(id) = simple_ident(&b.right) {
                    out.push(id);
                }
                collect_checked_add_args(&b.right, out);
            }
            BinOp::Eq(_) => {
                if let Some(id) = simple_ident(&b.left) {
                    out.push(id);
                }
            }
            _ => {}
        },
        _ => {}
    }
}

fn collect_checked_add_args(expr: &Expr, out: &mut Vec<String>) {
    if let Expr::MethodCall(mc) = expr
        && matches!(
            mc.method.to_string().as_str(),
            "checked_add" | "saturating_add"
        )
    {
        for arg in &mc.args {
            if let Some(id) = simple_ident(arg) {
                out.push(id);
            }
        }
    }
}

pub(crate) fn simple_ident(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Path(ep) if ep.path.segments.len() == 1 => {
            Some(ep.path.segments[0].ident.to_string())
        }
        Expr::Cast(c) => simple_ident(&c.expr),
        Expr::Paren(p) => simple_ident(&p.expr),
        _ => None,
    }
}

pub(crate) fn block_is_silent_swallow(block: &Block) -> bool {
    if block.stmts.is_empty() {
        return true;
    }
    if block.stmts.len() == 1
        && let Stmt::Expr(inner, _) = &block.stmts[0]
    {
        return silent_swallow_snippet(inner).is_some();
    }
    false
}

pub(crate) fn silent_swallow_snippet(expr: &Expr) -> Option<&'static str> {
    match expr {
        Expr::Block(b) if b.block.stmts.is_empty() => Some("{}"),
        Expr::Tuple(t) if t.elems.is_empty() => Some("()"),
        Expr::Block(b) if b.block.stmts.len() == 1 => match &b.block.stmts[0] {
            Stmt::Expr(inner, _) => silent_swallow_snippet(inner),
            _ => None,
        },
        Expr::Continue(_) => Some("continue"),
        Expr::Call(c) => {
            let p = extract_path_string(&c.func)?;
            if p.ends_with("Default::default") {
                Some("Default::default()")
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(crate) fn is_catchall_err_pat(pat: &Pat) -> bool {
    let Pat::TupleStruct(ts) = pat else {
        return false;
    };
    let is_err = ts.path.segments.last().is_some_and(|s| s.ident == "Err");
    is_err && ts.elems.len() == 1 && matches!(ts.elems[0], Pat::Wild(_) | Pat::Ident(_))
}

pub(crate) fn extract_path_string(expr: &Expr) -> Option<String> {
    if let Expr::Path(ep) = expr {
        Some(
            ep.path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect::<Vec<_>>()
                .join("::"),
        )
    } else {
        None
    }
}

pub(crate) fn extract_callee_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Call(c) => {
            if let Expr::Path(ep) = c.func.as_ref() {
                ep.path.segments.last().map(|s| s.ident.to_string())
            } else {
                None
            }
        }
        Expr::MethodCall(mc) => Some(mc.method.to_string()),
        Expr::Await(a) => extract_callee_name(&a.base),
        _ => None,
    }
}
