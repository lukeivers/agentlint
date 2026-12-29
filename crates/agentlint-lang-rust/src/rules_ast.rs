#![forbid(unsafe_code)]

use crate::extract::has_test_attr;
use agentlint_core::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use agentlint_core::graph::{WorkspaceContext, normalize_pkg_ident};
use agentlint_core::ir::{FileFacts, WildcardMatchFact};
use quote::ToTokens;
use std::collections::HashSet;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Arm, Expr, ExprMatch, ImplItemFn, ItemFn, ItemImpl, ItemMod, Pat, TraitItemFn, Type};

pub const RULE_WILDCARD_MATCH_ENUM: &str = "rust/wildcard-match-workspace-enum";
pub const RULE_CODEC_FIELD_ELISION: &str = "rust/codec-field-elision";

pub fn ast_rule_metas() -> Vec<RuleMeta> {
    vec![
        RuleMeta {
            id: RULE_WILDCARD_MATCH_ENUM.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Warning,
            summary: "Wildcard `_ =>` arm on a workspace-defined enum bypasses exhaustiveness.".into(),
            why_agents_care: "When an agent adds a new AST, state, or verdict variant, fail-open `_ =>` arms compile silently and hide missing handlers across the workspace.".into(),
        },
        RuleMeta {
            id: RULE_CODEC_FIELD_ELISION.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Error,
            summary: "Struct pattern `..` elides fields inside serialization/hashing code.".into(),
            why_agents_care: "Adding a field to a stateful struct silently omits it from checkpoints or canonical hashes unless every field is explicitly destructured.".into(),
        },
    ]
}

const CODEC_FN_SUBSTRINGS: &[&str] = &[
    "encode",
    "decode",
    "serialize",
    "deserialize",
    "to_bytes",
    "from_bytes",
    "checkpoint",
    "snapshot",
    "fingerprint",
];

fn is_codec_fn_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if CODEC_FN_SUBSTRINGS.iter().any(|k| lower.contains(k)) {
        return true;
    }
    // Match `hash` as a whole underscore-separated token (`hash`, `canonical_hash`, `state_hash`)
    // without matching unrelated words like `hashmap_lookup`.
    lower.split('_').any(|tok| tok == "hash")
}

/// Pass 1 (single-parse): extracts wildcard match candidates and single-file codec field-elision diagnostics.
pub fn extract_ast_pass(file: &FileFacts, ast: &syn::File) -> (Vec<WildcardMatchFact>, Vec<Diagnostic>) {
    let mut visitor = AstPass1Visitor {
        file,
        wildcards: Vec::new(),
        diagnostics: Vec::new(),
        in_codec_trait_impl: false,
        current_impl_type: None,
        current_fn: None,
        current_fn_is_codec: false,
    };
    visitor.visit_file(ast);
    (visitor.wildcards, visitor.diagnostics)
}

/// Pass 2 (zero re-parsing): resolves extracted wildcard matches against the Rust workspace enum table.
pub fn resolve_wildcard_matches(ctx: &WorkspaceContext<'_>, file: &FileFacts) -> Vec<Diagnostic> {
    let ws_pkg_idents: HashSet<String> = ctx
        .graph
        .packages
        .iter()
        .filter(|p| p.language == "rust")
        .map(|p| normalize_pkg_ident(&p.name))
        .collect();

    let mut out = Vec::new();
    for wm in &file.wildcard_matches {
        // Never misattribute explicitly external crate paths like `serde_json::Value::Null`
        // (resolved dynamically against actual workspace packages & local modules, zero hardcoded crate list!).
        if let Some(root) = &wm.path_root
            && !matches!(root.as_str(), "crate" | "self" | "super")
            && !ws_pkg_idents.contains(&normalize_pkg_ident(root))
        {
            let is_local_mod = file.package.as_deref().is_some_and(|pkg| {
                let norm = normalize_pkg_ident(pkg);
                ctx.graph.files.iter().any(|f| {
                    f.language == "rust"
                        && f.package.as_deref().map(normalize_pkg_ident).as_deref()
                            == Some(norm.as_str())
                        && f.module_segments.first().map(String::as_str) == Some(root.as_str())
                })
            });
            if !is_local_mod {
                continue;
            }
        }
        let target_enum = if let Some(en) = &wm.enum_hint {
            if ctx.graph.is_workspace_enum_in_lang("rust", en)
                && !is_imported_strictly_external(file, en, &ws_pkg_idents)
            {
                Some(en.clone())
            } else {
                None
            }
        } else if !wm.bare_variants.is_empty() {
            // Require >= 2 bare variants OR 1 bare variant that unambiguously belongs to an imported/local enum.
            if wm.bare_variants.len() >= 2 {
                let mut common: Option<HashSet<String>> = None;
                for v in &wm.bare_variants {
                    if let Some(owners) = ctx.graph.variant_to_enums.get(&("rust".into(), v.clone())) {
                        let set: HashSet<String> = owners.iter().cloned().collect();
                        common = match common {
                            None => Some(set),
                            Some(prev) => Some(prev.intersection(&set).cloned().collect()),
                        };
                    }
                }
                common.and_then(|s| if s.len() == 1 { s.into_iter().next() } else { None })
            } else {
                let v = &wm.bare_variants[0];
                // Resolve single bare variant only if this file explicitly imports `...::EnumName::*` or `...::Variant`.
                let imported_v = file.imports.iter().any(|imp| {
                    !imp.in_test
                        && (imp.raw_path.ends_with(&format!("::{v}")) || imp.is_wildcard)
                });
                if imported_v {
                    ctx.graph
                        .variant_to_enums
                        .get(&("rust".into(), v.clone()))
                        .and_then(|owners| if owners.len() == 1 { Some(owners[0].clone()) } else { None })
                } else {
                    None
                }
            }
        } else {
            None
        };

        let Some(enum_name) = target_enum else {
            continue;
        };
        if !ctx.graph.is_workspace_enum_in_lang("rust", &enum_name)
            || ctx.graph.is_workspace_enum_non_exhaustive_in_lang(
                "rust",
                file.package.as_deref(),
                &enum_name,
            )
        {
            continue;
        }

        let severity = if wm.fail_closed {
            Severity::Info
        } else if wm.high_risk_fn {
            Severity::Error
        } else {
            Severity::Warning
        };
        let kind_note = if wm.fail_closed {
            "fail-closed wildcard"
        } else {
            "fail-open wildcard"
        };

        out.push(Diagnostic {
            rule_id: RULE_WILDCARD_MATCH_ENUM.into(),
            language: "rust".into(),
            pillar: Pillar::Invariant,
            severity,
            file: file.rel_path.clone(),
            line: wm.line,
            symbol: Some(enum_name.clone()),
            message: format!(
                "Wildcard `_ =>` ({kind_note}) on workspace enum `{enum_name}` disables compiler exhaustiveness checking."
            ),
            why_agents_care: "Agents adding a new variant to an internal enum rely on the compiler to find every affected match; `_ =>` silently skips new variants.".into(),
            remediation: format!(
                "List every remaining `{enum_name}` variant explicitly so future variant additions fail to compile until handled."
            ),
            evidence: wm.fn_name.clone().map(|f| format!("in_fn={f}")),
        });
    }
    out
}

/// Returns true iff `file` explicitly imports `enum_name` from a non-workspace external crate
/// (e.g. `use serde_json::Value;`) and does NOT define `enum_name` locally.
fn is_imported_strictly_external(
    file: &FileFacts,
    enum_name: &str,
    ws_pkg_idents: &HashSet<String>,
) -> bool {
    if file.enums.iter().any(|e| !e.in_test && e.name == enum_name) {
        return false;
    }
    let suffix = format!("::{enum_name}");
    let mut saw_external = false;
    for imp in &file.imports {
        if imp.in_test || !imp.raw_path.ends_with(&suffix) {
            continue;
        }
        let Some(root) = imp.target_package.as_deref() else {
            return false;
        };
        if matches!(root, "crate" | "self" | "super")
            || ws_pkg_idents.contains(&normalize_pkg_ident(root))
        {
            return false;
        }
        saw_external = true;
    }
    saw_external
}

struct AstPass1Visitor<'a> {
    file: &'a FileFacts,
    wildcards: Vec<WildcardMatchFact>,
    diagnostics: Vec<Diagnostic>,
    in_codec_trait_impl: bool,
    current_impl_type: Option<String>,
    current_fn: Option<String>,
    current_fn_is_codec: bool,
}

impl<'ast, 'a> Visit<'ast> for AstPass1Visitor<'a> {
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
        let prev_trait = self.in_codec_trait_impl;
        let prev_type = self.current_impl_type.clone();
        self.in_codec_trait_impl = node
            .trait_
            .as_ref()
            .and_then(|(_, p, _)| p.segments.last())
            .is_some_and(|s| {
                matches!(
                    s.ident.to_string().as_str(),
                    "Serialize" | "Deserialize" | "Hash" | "PartialEq" | "Eq"
                )
            });
        self.current_impl_type = impl_self_type_name(&node.self_ty);
        visit::visit_item_impl(self, node);
        self.in_codec_trait_impl = prev_trait;
        self.current_impl_type = prev_type;
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        if has_test_attr(&node.attrs) {
            return;
        }
        let name = node.sig.ident.to_string();
        let prev_fn = self.current_fn.replace(name.clone());
        let prev_codec = self.current_fn_is_codec;
        self.current_fn_is_codec = self.in_codec_trait_impl || is_codec_fn_name(&name);
        visit::visit_item_fn(self, node);
        self.current_fn = prev_fn;
        self.current_fn_is_codec = prev_codec;
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        if has_test_attr(&node.attrs) {
            return;
        }
        let name = node.sig.ident.to_string();
        let prev_fn = self.current_fn.replace(name.clone());
        let prev_codec = self.current_fn_is_codec;
        self.current_fn_is_codec = self.in_codec_trait_impl || is_codec_fn_name(&name);
        visit::visit_impl_item_fn(self, node);
        self.current_fn = prev_fn;
        self.current_fn_is_codec = prev_codec;
    }

    fn visit_trait_item_fn(&mut self, node: &'ast TraitItemFn) {
        if has_test_attr(&node.attrs) || node.default.is_none() {
            return;
        }
        let name = node.sig.ident.to_string();
        let prev_fn = self.current_fn.replace(name.clone());
        let prev_codec = self.current_fn_is_codec;
        self.current_fn_is_codec = is_codec_fn_name(&name);
        visit::visit_trait_item_fn(self, node);
        self.current_fn = prev_fn;
        self.current_fn_is_codec = prev_codec;
    }

    fn visit_expr_match(&mut self, node: &'ast ExprMatch) {
        if let Some(wild_arm) = node.arms.iter().find(|a| is_unguarded_catchall(a)) {
            let mut enum_hint: Option<String> = None;
            let mut path_root: Option<String> = None;
            let mut bare_variants: Vec<String> = Vec::new();
            for arm in &node.arms {
                if std::ptr::eq(arm, wild_arm) {
                    continue;
                }
                collect_enum_hints_from_pat(
                    &arm.pat,
                    self.current_impl_type.as_deref(),
                    &mut enum_hint,
                    &mut path_root,
                    &mut bare_variants,
                );
            }
            if enum_hint.is_some() || !bare_variants.is_empty() {
                let high_risk_fn = self
                    .current_fn
                    .as_deref()
                    .map(is_high_risk_semantic_fn)
                    .unwrap_or(false);
                self.wildcards.push(WildcardMatchFact {
                    enum_hint,
                    path_root,
                    bare_variants,
                    fail_closed: is_fail_closed_body(&wild_arm.body),
                    high_risk_fn,
                    fn_name: self.current_fn.clone(),
                    line: wild_arm.pat.span().start().line,
                });
            }
        }
        visit::visit_expr_match(self, node);
    }

    fn visit_pat(&mut self, node: &'ast Pat) {
        if self.current_fn_is_codec
            && let Pat::Struct(ps) = node
            && ps.rest.is_some()
        {
            let type_name = ps.path.to_token_stream().to_string();
            self.diagnostics.push(Diagnostic {
                rule_id: RULE_CODEC_FIELD_ELISION.into(),
                language: "rust".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Error,
                file: self.file.rel_path.clone(),
                line: ps.span().start().line,
                symbol: Some(type_name.clone()),
                message: format!(
                    "Struct pattern `{type_name} {{ .. }}` elides fields inside serialization/hashing function."
                ),
                why_agents_care: "Field elision `..` lets future agent edits add struct fields without updating checkpoints, codecs, or canonical hashes.".into(),
                remediation: "Destructure every struct field explicitly (binding ignored transient fields by name) so new fields fail to compile until handled.".into(),
                evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
            });
        }
        visit::visit_pat(self, node);
    }
}

fn impl_self_type_name(ty: &Type) -> Option<String> {
    if let Type::Path(tp) = ty
        && let Some(seg) = tp.path.segments.last()
    {
        return Some(seg.ident.to_string());
    }
    None
}

fn is_high_risk_semantic_fn(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.contains("subst")
        || l.contains("shift")
        || l.contains("norm")
        || l.contains("beta")
        || l.split('_').any(|t| t == "hash")
        || l.contains("canon")
        || l.contains("verify")
        || l.contains("check")
        || l.contains("eval")
        || l.contains("encode")
        || l.contains("decode")
        || l.contains("compile")
}

/// Matches `_ => ...` AND unguarded catch-all variable bindings like `other => ...` (lowercase ident, no subpattern).
fn is_unguarded_catchall(arm: &Arm) -> bool {
    if arm.guard.is_some() {
        return false;
    }
    match &arm.pat {
        Pat::Wild(_) => true,
        Pat::Ident(pi) if pi.subpat.is_none() => {
            let name = pi.ident.to_string();
            name.chars()
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        }
        _ => false,
    }
}

fn is_fail_closed_body(expr: &Expr) -> bool {
    match expr {
        Expr::Block(b) if b.block.stmts.len() == 1 => {
            if let syn::Stmt::Expr(inner, _) = &b.block.stmts[0] {
                return is_fail_closed_body(inner);
            }
            false
        }
        Expr::Return(r) => r.expr.as_deref().is_some_and(is_fail_closed_body),
        Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Bool(b),
            ..
        }) => !b.value,
        Expr::Path(p) => p.path.is_ident("None"),
        Expr::Call(c) => {
            if let Expr::Path(p) = c.func.as_ref() {
                p.path.segments.last().is_some_and(|s| s.ident == "Err")
            } else {
                false
            }
        }
        Expr::Macro(m) => m
            .mac
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "unreachable" || s.ident == "panic"),
        _ => false,
    }
}

fn collect_enum_hints_from_pat(
    pat: &Pat,
    current_impl_type: Option<&str>,
    matched_enum: &mut Option<String>,
    path_root: &mut Option<String>,
    bare_variants: &mut Vec<String>,
) {
    match pat {
        Pat::Or(po) => {
            for p in &po.cases {
                collect_enum_hints_from_pat(
                    p,
                    current_impl_type,
                    matched_enum,
                    path_root,
                    bare_variants,
                );
            }
        }
        Pat::Reference(pr) => collect_enum_hints_from_pat(
            &pr.pat,
            current_impl_type,
            matched_enum,
            path_root,
            bare_variants,
        ),
        Pat::Paren(pp) => collect_enum_hints_from_pat(
            &pp.pat,
            current_impl_type,
            matched_enum,
            path_root,
            bare_variants,
        ),
        Pat::Tuple(pt) => {
            for el in &pt.elems {
                collect_enum_hints_from_pat(
                    el,
                    current_impl_type,
                    matched_enum,
                    path_root,
                    bare_variants,
                );
            }
        }
        Pat::Slice(ps) => {
            for el in &ps.elems {
                collect_enum_hints_from_pat(
                    el,
                    current_impl_type,
                    matched_enum,
                    path_root,
                    bare_variants,
                );
            }
        }
        Pat::TupleStruct(ts) => {
            inspect_enum_path(
                &ts.path,
                current_impl_type,
                matched_enum,
                path_root,
                bare_variants,
            );
            for el in &ts.elems {
                collect_enum_hints_from_pat(
                    el,
                    current_impl_type,
                    matched_enum,
                    path_root,
                    bare_variants,
                );
            }
        }
        Pat::Struct(ps) => inspect_enum_path(
            &ps.path,
            current_impl_type,
            matched_enum,
            path_root,
            bare_variants,
        ),
        Pat::Path(pp) => inspect_enum_path(
            &pp.path,
            current_impl_type,
            matched_enum,
            path_root,
            bare_variants,
        ),
        Pat::Ident(pi) => {
            let name = pi.ident.to_string();
            if name.chars().next().is_some_and(char::is_uppercase)
                && !matches!(name.as_str(), "Some" | "None" | "Ok" | "Err")
            {
                bare_variants.push(name);
            }
            if let Some((_, sub)) = &pi.subpat {
                collect_enum_hints_from_pat(
                    sub,
                    current_impl_type,
                    matched_enum,
                    path_root,
                    bare_variants,
                );
            }
        }
        _ => {}
    }
}

fn inspect_enum_path(
    path: &syn::Path,
    current_impl_type: Option<&str>,
    matched_enum: &mut Option<String>,
    path_root: &mut Option<String>,
    bare_variants: &mut Vec<String>,
) {
    let segs: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
    if segs.len() >= 2 {
        let candidate = &segs[segs.len() - 2];
        if candidate == "Self" {
            if let Some(ty) = current_impl_type {
                *matched_enum = Some(ty.to_string());
            }
            return;
        }
        if candidate.chars().next().is_some_and(char::is_uppercase)
            && !matches!(
                candidate.as_str(),
                "Option" | "Result" | "Ordering" | "ErrorKind"
            )
        {
            *matched_enum = Some(candidate.clone());
            if segs.len() >= 3
                && segs[0]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase())
            {
                *path_root = Some(segs[0].clone());
            }
        }
    } else if segs.len() == 1
        && segs[0].chars().next().is_some_and(char::is_uppercase)
        && !matches!(segs[0].as_str(), "Some" | "None" | "Ok" | "Err")
    {
        bare_variants.push(segs[0].clone());
    }
}
