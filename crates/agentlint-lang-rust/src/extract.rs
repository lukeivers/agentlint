#![forbid(unsafe_code)]

pub use crate::extract_meta::{has_test_attr, return_type_is_result};
use crate::extract_meta::{
    collect_macro_calls, derive_module_segments, fingerprint_block, flatten_use_tree,
    has_allow_dead_code, has_non_exhaustive, is_pub, simple_type_name,
};
use crate::rules_ast;
use crate::rules_io_errors;
use crate::rules_numeric_caps;
use agentlint_core::ir::{
    CallFact, EnumFact, FileFacts, FunctionFact, ImplFact, ImportFact, ReexportFact, StructFact,
    SymbolRefFact, TraitFact, TraitUseFact, TraitUseKind, compute_line_starts, estimate_tokens,
    is_generated_source,
};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    Attribute, Block, Expr, ExprCall, ExprMethodCall, ExprPath, ExprStruct, GenericParam, Item,
    ItemEnum, ItemExternCrate, ItemFn, ItemImpl, ItemMod, ItemStruct, ItemTrait, ItemUse, ReturnType,
    TraitItemFn, Type, TypeParamBound, TypePath, Visibility, WherePredicate,
};

pub fn extract_rust_file(
    rel_path: &str,
    source: &str,
    package: Option<&str>,
    is_test_file: bool,
) -> FileFacts {
    let line_starts = compute_line_starts(source);
    let total_lines = line_starts.len();
    let total_tokens = estimate_tokens(source);
    let first_line = source.lines().next().unwrap_or("").to_string();
    let (module_segments, is_entrypoint, is_lib_root) = derive_module_segments(rel_path);
    let is_generated = is_generated_source(source, "rust");

    let mut facts = FileFacts {
        rel_path: rel_path.to_string(),
        package: package.map(str::to_string),
        module_segments,
        language: "rust".into(),
        is_test_file,
        is_generated,
        is_entrypoint,
        is_lib_root,
        is_lean_module: false,
        total_lines,
        prod_lines: if is_test_file { 0 } else { total_lines },
        total_tokens,
        prod_tokens: if is_test_file { 0 } else { total_tokens },
        test_tokens: if is_test_file { total_tokens } else { 0 },
        first_line,
        inline_suppressions: Vec::new(),
        test_line_ranges: Vec::new(),
        enums: Vec::new(),
        structs: Vec::new(),
        traits: Vec::new(),
        impls: Vec::new(),
        trait_uses: Vec::new(),
        functions: Vec::new(),
        imports: Vec::new(),
        reexports: Vec::new(),
        calls: Vec::new(),
        symbol_refs: Vec::new(),
        wildcard_matches: Vec::new(),
        swallowed_calls: Vec::new(),
        custom_facts: Vec::new(),
        pending_diagnostics: Vec::new(),
        parse_error: None,
    };

    match syn::parse_file(source) {
        Ok(ast) => {
            let mut extractor = RustExtractor {
                facts: &mut facts,
                source,
                line_starts: &line_starts,
                in_test: is_test_file,
                inline_mod_depth: 0,
                current_impl_type: None,
                current_fn: None,
                inline_test_lines: 0,
                inline_test_tokens: 0,
            };
            extractor.visit_file(&ast);
            let inline_test_lines = extractor.inline_test_lines;
            let inline_test_tokens = extractor.inline_test_tokens;

            if !is_test_file {
                facts.prod_lines = total_lines.saturating_sub(inline_test_lines);
                facts.test_tokens = inline_test_tokens.min(total_tokens);
                facts.prod_tokens = total_tokens.saturating_sub(facts.test_tokens);

                // Single-pass extraction of cross-file match/swallow facts + single-file AST/IO/numeric rules!
                let (wildcards, ast_diags) = rules_ast::extract_ast_pass(&facts, &ast);
                let (swallows, io_diags) = rules_io_errors::extract_io_pass(&facts, &ast);
                let num_diags = rules_numeric_caps::run_rust_numeric_rules(&facts, &ast);

                facts.wildcard_matches = wildcards;
                facts.swallowed_calls = swallows;
                facts.pending_diagnostics.extend(ast_diags);
                facts.pending_diagnostics.extend(io_diags);
                facts.pending_diagnostics.extend(num_diags);
            }
        }
        Err(err) => {
            facts.parse_error = Some(err.to_string());
        }
    }

    facts
}

struct RustExtractor<'a> {
    facts: &'a mut FileFacts,
    source: &'a str,
    line_starts: &'a [usize],
    in_test: bool,
    inline_mod_depth: usize,
    current_impl_type: Option<String>,
    current_fn: Option<String>,
    inline_test_lines: usize,
    inline_test_tokens: usize,
}

impl<'a> RustExtractor<'a> {
    fn slice_lines(&self, start_line: usize, end_line: usize) -> &'a str {
        if start_line == 0 || end_line < start_line || self.line_starts.is_empty() {
            return "";
        }
        let lo_idx = start_line.saturating_sub(1).min(self.line_starts.len() - 1);
        let lo_byte = self.line_starts[lo_idx];
        let hi_byte = if end_line < self.line_starts.len() {
            self.line_starts[end_line]
        } else {
            self.source.len()
        };
        if lo_byte <= hi_byte && hi_byte <= self.source.len() {
            &self.source[lo_byte..hi_byte]
        } else {
            ""
        }
    }

    fn account_test_span(&mut self, start_line: usize, end_line: usize) {
        if start_line == 0 || end_line < start_line {
            return;
        }
        self.facts.test_line_ranges.push((start_line, end_line));
        let slice = self.slice_lines(start_line, end_line);
        self.inline_test_lines = self
            .inline_test_lines
            .saturating_add(end_line.saturating_sub(start_line) + 1);
        self.inline_test_tokens = self
            .inline_test_tokens
            .saturating_add(estimate_tokens(slice));
    }

    fn record_inline_crate_path_import(&mut self, path: &syn::Path, line: usize) {
        if path.segments.len() < 2 {
            return;
        }
        let segs: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
        self.record_inline_path_segments(segs, line);
    }

    fn record_inline_path_segments(&mut self, mut segs: Vec<String>, line: usize) {
        if segs.len() < 2 {
            return;
        }
        let first = &segs[0];
        // Only record lowercase crate/module path prefixes (excluding std/core/alloc).
        if !first.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            || matches!(first.as_str(), "std" | "core" | "alloc")
        {
            return;
        }
        if self.inline_mod_depth > 0 {
            let mut absorbed = 0usize;
            while absorbed < self.inline_mod_depth
                && segs.first().map(String::as_str) == Some("super")
            {
                segs.remove(0);
                absorbed += 1;
            }
            if absorbed > 0 && segs.first().map(String::as_str) != Some("super") {
                segs.insert(0, "self".to_string());
            }
        }
        if segs.len() < 2 {
            return;
        }
        let raw_path = segs.join("::");
        let target_package = segs.first().cloned();
        let target_segments = segs[1..].to_vec();
        self.facts.imports.push(ImportFact {
            raw_path,
            target_package,
            target_segments,
            imported_symbols: Vec::new(),
            is_wildcard: false,
            is_reexport: false,
            is_private_import: false,
            line,
            in_test: self.in_test,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn record_fn(
        &mut self,
        name: String,
        vis: &Visibility,
        attrs: &[Attribute],
        output: &ReturnType,
        block: &Block,
        line: usize,
        end_line: usize,
        in_test: bool,
    ) {
        let qualified = match &self.current_impl_type {
            Some(ty) => format!("{ty}::{name}"),
            None => name.clone(),
        };
        let (ast_nodes, body_hash) = if !in_test && end_line.saturating_sub(line) >= 2 {
            let (n, h) = fingerprint_block(block);
            (n, if n >= 12 { Some(h) } else { None })
        } else {
            (0, None)
        };
        let tokens = estimate_tokens(self.slice_lines(line, end_line));
        self.facts.functions.push(FunctionFact {
            name,
            qualified_name: qualified,
            is_public: is_pub(vis),
            in_test,
            returns_result: return_type_is_result(output),
            has_allow_dead_code: has_allow_dead_code(attrs),
            line,
            end_line,
            ast_nodes,
            tokens,
            body_hash,
        });
    }
}

impl<'ast, 'a> Visit<'ast> for RustExtractor<'a> {
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        let entering_test = !self.in_test && has_test_attr(&node.attrs);
        let prev = self.in_test;
        if entering_test {
            self.in_test = true;
            let span = node.span();
            self.account_test_span(span.start().line, span.end().line);
        }
        let is_inline = node.content.is_some();
        if is_inline {
            self.inline_mod_depth += 1;
        }
        visit::visit_item_mod(self, node);
        if is_inline {
            self.inline_mod_depth = self.inline_mod_depth.saturating_sub(1);
        }
        self.in_test = prev;
    }

    fn visit_item_extern_crate(&mut self, node: &'ast ItemExternCrate) {
        let in_test = self.in_test || has_test_attr(&node.attrs);
        let name = node.ident.to_string();
        self.facts.imports.push(ImportFact {
            raw_path: name.clone(),
            target_package: Some(name),
            target_segments: Vec::new(),
            imported_symbols: Vec::new(),
            is_wildcard: false,
            is_reexport: false,
            is_private_import: false,
            line: node.extern_token.span.start().line,
            in_test,
        });
        visit::visit_item_extern_crate(self, node);
    }

    fn visit_item_enum(&mut self, node: &'ast ItemEnum) {
        let in_test = self.in_test || has_test_attr(&node.attrs);
        let variants = node.variants.iter().map(|v| v.ident.to_string()).collect();
        self.facts.enums.push(EnumFact {
            name: node.ident.to_string(),
            variants,
            is_public: is_pub(&node.vis),
            is_non_exhaustive: has_non_exhaustive(&node.attrs),
            line: node.ident.span().start().line,
            in_test,
        });
        visit::visit_item_enum(self, node);
    }

    fn visit_item_struct(&mut self, node: &'ast ItemStruct) {
        let in_test = self.in_test || has_test_attr(&node.attrs);
        let fields = node
            .fields
            .iter()
            .filter_map(|f| f.ident.as_ref().map(ToString::to_string))
            .collect();
        self.facts.structs.push(StructFact {
            name: node.ident.to_string(),
            fields,
            is_public: is_pub(&node.vis),
            line: node.ident.span().start().line,
            in_test,
        });
        visit::visit_item_struct(self, node);
    }

    fn visit_item_trait(&mut self, node: &'ast ItemTrait) {
        let in_test = self.in_test || has_test_attr(&node.attrs);
        let method_count = node
            .items
            .iter()
            .filter(|it| matches!(it, syn::TraitItem::Fn(_)))
            .count();
        self.facts.traits.push(TraitFact {
            name: node.ident.to_string(),
            is_public: is_pub(&node.vis),
            method_count,
            line: node.ident.span().start().line,
            in_test,
        });
        let prev_impl = self.current_impl_type.replace(node.ident.to_string());
        visit::visit_item_trait(self, node);
        self.current_impl_type = prev_impl;
    }

    fn visit_trait_item_fn(&mut self, node: &'ast TraitItemFn) {
        if let Some(block) = &node.default {
            let m_test = self.in_test || has_test_attr(&node.attrs);
            let span = node.span();
            self.record_fn(
                node.sig.ident.to_string(),
                &Visibility::Inherited,
                &node.attrs,
                &node.sig.output,
                block,
                span.start().line,
                span.end().line,
                m_test,
            );
            let prev_fn = self.current_fn.replace(node.sig.ident.to_string());
            let prev_t = self.in_test;
            self.in_test = m_test;
            visit::visit_trait_item_fn(self, node);
            self.in_test = prev_t;
            self.current_fn = prev_fn;
        } else {
            visit::visit_trait_item_fn(self, node);
        }
    }

    fn visit_item_impl(&mut self, node: &'ast ItemImpl) {
        let prev_test = self.in_test;
        let entering_test = !self.in_test && has_test_attr(&node.attrs);
        if entering_test {
            self.in_test = true;
            let span = node.span();
            self.account_test_span(span.start().line, span.end().line);
        }

        let trait_name = node
            .trait_
            .as_ref()
            .and_then(|(_, path, _)| path.segments.last())
            .map(|s| s.ident.to_string());
        let is_trait_impl = trait_name.is_some();
        let target_type = simple_type_name(&node.self_ty);
        self.facts.impls.push(ImplFact {
            trait_name,
            target_type: target_type.clone(),
            line: node.impl_token.span.start().line,
            in_test: self.in_test,
        });

        let prev_impl = self.current_impl_type.replace(target_type);
        for item in &node.items {
            if let syn::ImplItem::Fn(method) = item {
                let m_test = self.in_test || has_test_attr(&method.attrs);
                if m_test && !self.in_test {
                    let span = method.span();
                    self.account_test_span(span.start().line, span.end().line);
                }
                let prev_fn = self.current_fn.replace(method.sig.ident.to_string());
                let span = method.span();
                // Trait impl methods are dispatched via the trait interface, never "dead private helpers".
                let effective_vis = if is_trait_impl {
                    Visibility::Public(Default::default())
                } else {
                    method.vis.clone()
                };
                self.record_fn(
                    method.sig.ident.to_string(),
                    &effective_vis,
                    &method.attrs,
                    &method.sig.output,
                    &method.block,
                    span.start().line,
                    span.end().line,
                    m_test,
                );
                let prev_t = self.in_test;
                self.in_test = m_test;
                visit::visit_impl_item_fn(self, method);
                self.in_test = prev_t;
                self.current_fn = prev_fn;
            } else {
                visit::visit_impl_item(self, item);
            }
        }
        self.current_impl_type = prev_impl;
        self.in_test = prev_test;
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        let entering_test = !self.in_test && has_test_attr(&node.attrs);
        let prev_test = self.in_test;
        if entering_test {
            self.in_test = true;
            let span = node.span();
            self.account_test_span(span.start().line, span.end().line);
        }

        let span = node.span();
        self.record_fn(
            node.sig.ident.to_string(),
            &node.vis,
            &node.attrs,
            &node.sig.output,
            &node.block,
            span.start().line,
            span.end().line,
            self.in_test,
        );

        let prev_fn = self.current_fn.replace(node.sig.ident.to_string());
        visit::visit_item_fn(self, node);
        self.current_fn = prev_fn;
        self.in_test = prev_test;
    }

    fn visit_item_use(&mut self, node: &'ast ItemUse) {
        let in_test = self.in_test || has_test_attr(&node.attrs);
        let line = node.use_token.span.start().line;
        let is_reexport = is_pub(&node.vis) && !in_test;

        let mut flat_paths = Vec::new();
        flatten_use_tree(&node.tree, Vec::new(), &mut flat_paths);

        for item in flat_paths {
            let mut segments = item.segments;
            let is_wildcard = item.is_wildcard;
            let raw_path = if is_wildcard {
                format!("{}::*", segments.join("::"))
            } else {
                segments.join("::")
            };

            // Adjust `super::` inside inline `mod inner { ... }` so it doesn't climb past
            // the enclosing file's module level!
            if self.inline_mod_depth > 0 {
                let mut absorbed = 0usize;
                while absorbed < self.inline_mod_depth
                    && segments.first().map(String::as_str) == Some("super")
                {
                    segments.remove(0);
                    absorbed += 1;
                }
                if absorbed > 0 && segments.first().map(String::as_str) != Some("super") {
                    segments.insert(0, "self".to_string());
                }
            }

            let target_package = segments.first().cloned();
            let target_segments = if segments.len() > 1 {
                segments[1..].to_vec()
            } else {
                Vec::new()
            };

            if is_reexport {
                let exported_symbols = if !is_wildcard
                    && let Some(orig) = segments.last()
                    && orig != "self"
                {
                    let exp = item.alias.clone().unwrap_or_else(|| orig.clone());
                    vec![(exp, orig.clone())]
                } else {
                    Vec::new()
                };
                self.facts.reexports.push(ReexportFact {
                    raw_path: raw_path.clone(),
                    source_path: raw_path.clone(),
                    target_package: target_package.clone(),
                    target_segments: target_segments.clone(),
                    exported_symbols,
                    is_wildcard,
                    line,
                });
            }

            self.facts.imports.push(ImportFact {
                raw_path,
                target_package,
                target_segments,
                imported_symbols: Vec::new(),
                is_wildcard,
                is_reexport,
                is_private_import: false,
                line,
                in_test,
            });
        }
    }

    fn visit_type(&mut self, node: &'ast Type) {
        match node {
            Type::TraitObject(to) => {
                for bound in &to.bounds {
                    if let TypeParamBound::Trait(tb) = bound
                        && let Some(seg) = tb.path.segments.last()
                    {
                        self.facts.trait_uses.push(TraitUseFact {
                            trait_name: seg.ident.to_string(),
                            kind: TraitUseKind::DynamicDispatch,
                            in_test: self.in_test,
                        });
                    }
                }
            }
            Type::ImplTrait(it) => {
                for bound in &it.bounds {
                    if let TypeParamBound::Trait(tb) = bound
                        && let Some(seg) = tb.path.segments.last()
                    {
                        self.facts.trait_uses.push(TraitUseFact {
                            trait_name: seg.ident.to_string(),
                            kind: TraitUseKind::GenericBound,
                            in_test: self.in_test,
                        });
                    }
                }
            }
            _ => {}
        }
        visit::visit_type(self, node);
    }

    fn visit_type_path(&mut self, node: &'ast TypePath) {
        let full_path = node
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>()
            .join("::");
        if let Some(last) = node.path.segments.last() {
            let line = last.ident.span().start().line;
            self.facts.symbol_refs.push(SymbolRefFact {
                name: last.ident.to_string(),
                full_path,
                in_test: self.in_test,
                line,
            });
            self.record_inline_crate_path_import(&node.path, line);
        }
        visit::visit_type_path(self, node);
    }

    fn visit_generic_param(&mut self, node: &'ast GenericParam) {
        if let GenericParam::Type(tp) = node {
            for bound in &tp.bounds {
                if let TypeParamBound::Trait(tb) = bound
                    && let Some(seg) = tb.path.segments.last()
                {
                    self.facts.trait_uses.push(TraitUseFact {
                        trait_name: seg.ident.to_string(),
                        kind: TraitUseKind::GenericBound,
                        in_test: self.in_test,
                    });
                }
            }
        }
        visit::visit_generic_param(self, node);
    }

    fn visit_where_predicate(&mut self, node: &'ast WherePredicate) {
        if let WherePredicate::Type(pt) = node {
            for bound in &pt.bounds {
                if let TypeParamBound::Trait(tb) = bound
                    && let Some(seg) = tb.path.segments.last()
                {
                    self.facts.trait_uses.push(TraitUseFact {
                        trait_name: seg.ident.to_string(),
                        kind: TraitUseKind::GenericBound,
                        in_test: self.in_test,
                    });
                }
            }
        }
        visit::visit_where_predicate(self, node);
    }

    fn visit_expr_struct(&mut self, node: &'ast ExprStruct) {
        let full_path = node
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>()
            .join("::");
        if let Some(last) = node.path.segments.last() {
            let line = node.path.span().start().line;
            self.facts.symbol_refs.push(SymbolRefFact {
                name: last.ident.to_string(),
                full_path,
                in_test: self.in_test,
                line,
            });
            self.record_inline_crate_path_import(&node.path, line);
        }
        visit::visit_expr_struct(self, node);
    }

    fn visit_expr_path(&mut self, node: &'ast ExprPath) {
        let full_path = node
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>()
            .join("::");
        if let Some(last) = node.path.segments.last() {
            let line = node.path.span().start().line;
            self.facts.symbol_refs.push(SymbolRefFact {
                name: last.ident.to_string(),
                full_path,
                in_test: self.in_test,
                line,
            });
            self.record_inline_crate_path_import(&node.path, line);
        }
        visit::visit_expr_path(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast ExprCall) {
        if let Expr::Path(ep) = node.func.as_ref() {
            let full_path = ep
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect::<Vec<_>>()
                .join("::");
            let callee_name = ep
                .path
                .segments
                .last()
                .map(|s| s.ident.to_string())
                .unwrap_or_else(|| full_path.clone());
            let line = node.span().start().line;
            self.facts.calls.push(CallFact {
                callee_name,
                full_path,
                in_test: self.in_test,
                enclosing_fn: self.current_fn.clone(),
                line,
            });
            self.record_inline_crate_path_import(&ep.path, line);
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
        let method = node.method.to_string();
        self.facts.calls.push(CallFact {
            callee_name: method.clone(),
            full_path: method,
            in_test: self.in_test,
            enclosing_fn: self.current_fn.clone(),
            line: node.method.span().start().line,
        });
        visit::visit_expr_method_call(self, node);
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        let mut macro_paths = Vec::new();
        collect_macro_calls(
            node.tokens.clone(),
            self.in_test,
            self.current_fn.as_deref(),
            &mut self.facts.calls,
            &mut macro_paths,
        );
        for (segs, line) in macro_paths {
            self.record_inline_path_segments(segs, line);
        }
        visit::visit_macro(self, node);
    }

    fn visit_item(&mut self, node: &'ast Item) {
        visit::visit_item(self, node);
    }
}
