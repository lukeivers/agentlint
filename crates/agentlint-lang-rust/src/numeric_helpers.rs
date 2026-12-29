#![forbid(unsafe_code)]

use quote::ToTokens;
use std::collections::HashSet;
use syn::visit::{self, Visit};
use syn::{
    BinOp, Block, Expr, ExprBinary, ExprLit, ExprMacro, ExprMethodCall, ExprUnary, Lit, UnOp,
};

pub(crate) fn block_performs_bitmixing(block: &Block) -> bool {
    struct BitFinder(bool);
    impl<'ast> Visit<'ast> for BitFinder {
        fn visit_expr_binary(&mut self, node: &'ast ExprBinary) {
            if matches!(
                node.op,
                BinOp::BitXor(_)
                    | BinOp::BitXorAssign(_)
                    | BinOp::Shl(_)
                    | BinOp::ShlAssign(_)
                    | BinOp::Shr(_)
                    | BinOp::ShrAssign(_)
            ) {
                self.0 = true;
                return;
            }
            visit::visit_expr_binary(self, node);
        }
        fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
            let m = node.method.to_string();
            if matches!(m.as_str(), "rotate_left" | "rotate_right" | "swap_bytes") {
                self.0 = true;
                return;
            }
            visit::visit_expr_method_call(self, node);
        }
    }
    let mut f = BitFinder(false);
    f.visit_block(block);
    f.0
}

pub(crate) fn block_is_modular_lcg(block: &Block) -> bool {
    struct LcgFinder {
        has_large_odd_wrapping_mul: bool,
        has_wrapping_add: bool,
    }
    impl<'ast> Visit<'ast> for LcgFinder {
        fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
            let m = node.method.to_string();
            if m == "wrapping_mul"
                && let Some(arg) = node.args.first()
                && let Some(val) = extract_int_lit_u128(arg)
                && val >= 0x1_0000
                && val % 2 == 1
            {
                self.has_large_odd_wrapping_mul = true;
            } else if m == "wrapping_add" {
                self.has_wrapping_add = true;
            }
            visit::visit_expr_method_call(self, node);
        }
    }
    let mut f = LcgFinder {
        has_large_odd_wrapping_mul: false,
        has_wrapping_add: false,
    };
    f.visit_block(block);
    f.has_large_odd_wrapping_mul && f.has_wrapping_add
}

pub(crate) fn expr_fits_in_unsigned(expr: &Expr, target_max: u64) -> bool {
    match expr {
        Expr::Paren(p) => expr_fits_in_unsigned(&p.expr, target_max),
        Expr::Lit(_) => true,
        Expr::Binary(b) => match b.op {
            BinOp::BitAnd(_) => {
                extract_int_lit(&b.right).is_some_and(|m| m <= target_max)
                    || extract_int_lit(&b.left).is_some_and(|m| m <= target_max)
            }
            BinOp::Rem(_) => {
                extract_int_lit(&b.right).is_some_and(|d| d >= 1 && d - 1 <= target_max)
            }
            _ => false,
        },
        Expr::MethodCall(mc) => match mc.method.to_string().as_str() {
            "min" => mc
                .args
                .first()
                .and_then(extract_int_lit)
                .is_some_and(|v| v <= target_max),
            "clamp" => mc
                .args
                .get(1)
                .and_then(extract_int_lit)
                .is_some_and(|v| v <= target_max),
            _ => false,
        },
        Expr::Path(ep) => {
            ep.path.segments.len() >= 2
                && ep.path.segments.last().is_some_and(|s| {
                    s.ident
                        .to_string()
                        .chars()
                        .next()
                        .is_some_and(char::is_uppercase)
                })
        }
        _ => false,
    }
}

pub(crate) fn expr_is_growth_ceiling(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::MethodCall(mc) if matches!(
            mc.method.to_string().as_str(),
            "saturating_mul" | "saturating_add" | "checked_mul" | "pow"
        )
    )
}

pub(crate) fn expr_is_passed_budget_param(expr: &Expr, params: &HashSet<String>) -> bool {
    match expr {
        Expr::Field(ef) => {
            let field = ef.member.to_token_stream().to_string().to_ascii_lowercase();
            let looks_like_budget = field.contains("budget")
                || field.contains("max_nodes")
                || field.contains("max_search")
                || field.contains("fuel")
                || field.contains("max_depth")
                || field.contains("max_unfold");
            looks_like_budget
                && root_ident_of_expr(&ef.base).is_some_and(|base| params.contains(&base))
        }
        Expr::Path(ep) if ep.path.segments.len() == 1 => {
            let name = ep.path.segments[0].ident.to_string();
            let lower = name.to_ascii_lowercase();
            params.contains(&name)
                && (lower.contains("budget")
                    || lower.contains("max_nodes")
                    || lower.contains("fuel")
                    || lower.contains("max_depth"))
        }
        _ => false,
    }
}

pub(crate) fn is_nan_path(expr: &Expr) -> bool {
    if let Expr::Path(ep) = expr {
        ep.path.segments.last().is_some_and(|s| s.ident == "NAN")
    } else {
        false
    }
}

pub(crate) fn extract_finiteness_checked_places(cond: &Expr) -> (Vec<String>, Vec<String>) {
    let mut in_then = Vec::new();
    let mut in_else = Vec::new();
    collect_finiteness_places(cond, false, &mut in_then, &mut in_else);
    (in_then, in_else)
}

fn collect_finiteness_places(
    expr: &Expr,
    negated: bool,
    in_then: &mut Vec<String>,
    in_else: &mut Vec<String>,
) {
    match expr {
        Expr::Paren(p) => collect_finiteness_places(&p.expr, negated, in_then, in_else),
        Expr::Unary(ExprUnary {
            op: UnOp::Not(_),
            expr: inner,
            ..
        }) => collect_finiteness_places(inner, !negated, in_then, in_else),
        Expr::Binary(b) if matches!(b.op, BinOp::Or(_) | BinOp::And(_)) => {
            collect_finiteness_places(&b.left, negated, in_then, in_else);
            collect_finiteness_places(&b.right, negated, in_then, in_else);
        }
        Expr::MethodCall(mc) => {
            let m = mc.method.to_string();
            let place = normalize_place(&mc.receiver);
            if place.is_empty() {
                return;
            }
            match m.as_str() {
                "is_finite" => {
                    if negated {
                        in_then.push(place);
                    } else {
                        in_else.push(place);
                    }
                }
                "is_nan" | "is_infinite" => {
                    if negated {
                        in_else.push(place);
                    } else {
                        in_then.push(place);
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn normalize_place(expr: &Expr) -> String {
    match expr {
        Expr::Paren(p) => normalize_place(&p.expr),
        Expr::Reference(r) => normalize_place(&r.expr),
        Expr::Unary(ExprUnary {
            op: UnOp::Deref(_),
            expr: inner,
            ..
        }) => normalize_place(inner),
        Expr::Path(_) | Expr::Field(_) | Expr::Index(_) => {
            expr.to_token_stream().to_string().replace(' ', "")
        }
        _ => String::new(),
    }
}

fn root_ident_of_expr(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Path(ep) => ep.path.segments.last().map(|s| s.ident.to_string()),
        Expr::Field(ef) => root_ident_of_expr(&ef.base),
        Expr::Unary(eu) => root_ident_of_expr(&eu.expr),
        Expr::Paren(ep) => root_ident_of_expr(&ep.expr),
        Expr::Reference(er) => root_ident_of_expr(&er.expr),
        Expr::Index(ei) => root_ident_of_expr(&ei.expr),
        _ => None,
    }
}

pub(crate) fn block_multiplies_checked_place_by_zero(
    block: &Block,
    checked_places: &[String],
) -> bool {
    struct Finder<'a> {
        checked: &'a [String],
        found: bool,
    }
    impl<'ast, 'a> Visit<'ast> for Finder<'a> {
        fn visit_expr_binary(&mut self, node: &'ast ExprBinary) {
            if matches!(node.op, BinOp::MulAssign(_)) && is_float_zero_lit(&node.right) {
                let lhs_place = normalize_place(&node.left);
                if !lhs_place.is_empty() && self.checked.iter().any(|c| c == &lhs_place) {
                    self.found = true;
                    return;
                }
            }
            if matches!(node.op, BinOp::Mul(_)) {
                let other = if is_float_zero_lit(&node.right) {
                    Some(node.left.as_ref())
                } else if is_float_zero_lit(&node.left) {
                    Some(node.right.as_ref())
                } else {
                    None
                };
                if let Some(expr) = other {
                    let place = normalize_place(expr);
                    if !place.is_empty() && self.checked.iter().any(|c| c == &place) {
                        self.found = true;
                        return;
                    }
                }
            }
            visit::visit_expr_binary(self, node);
        }
    }
    let mut f = Finder {
        checked: checked_places,
        found: false,
    };
    f.visit_block(block);
    f.found
}

pub(crate) fn expr_multiplies_checked_place_by_zero(
    expr: &Expr,
    checked_places: &[String],
) -> bool {
    match expr {
        Expr::Block(b) => block_multiplies_checked_place_by_zero(&b.block, checked_places),
        _ => false,
    }
}

fn is_float_zero_lit(expr: &Expr) -> bool {
    if let Expr::Lit(ExprLit {
        lit: Lit::Float(lf),
        ..
    }) = expr
    {
        lf.base10_parse::<f64>().is_ok_and(|v| v == 0.0)
    } else {
        false
    }
}

pub(crate) fn expr_has_sort_alloc(expr: &Expr) -> bool {
    struct Finder(bool);
    impl<'ast> Visit<'ast> for Finder {
        fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
            if matches!(
                node.method.to_string().as_str(),
                "clone" | "to_string" | "to_owned"
            ) {
                self.0 = true;
                return;
            }
            visit::visit_expr_method_call(self, node);
        }
        fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
            if let Expr::Path(ep) = node.func.as_ref()
                && ep.path.segments.len() >= 2
            {
                let a = ep.path.segments[ep.path.segments.len() - 2].ident.to_string();
                let b = ep.path.segments[ep.path.segments.len() - 1].ident.to_string();
                if matches!(a.as_str(), "Vec" | "HashMap" | "BTreeMap" | "String") && b == "new" {
                    self.0 = true;
                    return;
                }
            }
            visit::visit_expr_call(self, node);
        }
        fn visit_expr_macro(&mut self, node: &'ast ExprMacro) {
            if node
                .mac
                .path
                .segments
                .last()
                .is_some_and(|s| s.ident == "format")
            {
                self.0 = true;
                return;
            }
            visit::visit_expr_macro(self, node);
        }
    }
    let mut f = Finder(false);
    f.visit_expr(expr);
    f.0
}

pub(crate) fn extract_int_lit(expr: &Expr) -> Option<u64> {
    if let Expr::Lit(ExprLit {
        lit: Lit::Int(li), ..
    }) = expr
    {
        li.base10_parse::<u64>().ok()
    } else {
        None
    }
}

fn extract_int_lit_u128(expr: &Expr) -> Option<u128> {
    if let Expr::Lit(ExprLit {
        lit: Lit::Int(li), ..
    }) = expr
    {
        li.base10_parse::<u128>().ok()
    } else {
        None
    }
}
