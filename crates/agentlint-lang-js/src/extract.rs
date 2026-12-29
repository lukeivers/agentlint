#![forbid(unsafe_code)]

use crate::rules::{
    RULE_DEFAULT_EXPORT, RULE_DYNAMIC_EVAL, RULE_DYNAMIC_SQL, RULE_SWALLOWED_CATCH,
    RULE_TS_ESCAPE_HATCH, RULE_UNHANDLED_JSON_PARSE, SQL_EXEC_METHODS, SqlConstEnv,
    derive_js_segments, extract_js_package_name, fingerprint_js_source, is_dynamic_sql_arg,
    is_framework_config_file, is_noop_catch_handler, is_provably_static_sql_expr,
    scan_ts_suppression_comments,
};
use agentlint_core::diagnostic::{Diagnostic, Pillar, Severity};
use agentlint_core::ir::{
    CallFact, EnumFact, FileFacts, FunctionFact, ImportFact, ReexportFact, SymbolRefFact,
    TraitFact, byte_to_line, compute_line_starts, estimate_tokens,
};
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, ArrowFunctionExpression, AssignmentExpression, AssignmentTarget, BindingPattern,
    BlockStatement, CallExpression, CatchClause, ExportAllDeclaration, ExportDefaultDeclaration,
    ExportFromDeclaration, Expression, FormalParameters, Function, ImportDeclaration,
    ImportExpression, NewExpression, Program, Statement, TSAsExpression, TSEnumDeclaration,
    TSInterfaceDeclaration, TSType, TryStatement, VariableDeclaration, VariableDeclarationKind,
    VariableDeclarator,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};

pub fn extract_js_file(
    rel_path: &str,
    source: &str,
    package: Option<&str>,
    is_test_file: bool,
) -> FileFacts {
    let line_starts = compute_line_starts(source);
    let total_lines = line_starts.len();
    let total_tokens = estimate_tokens(source);
    let first_line = source.lines().next().unwrap_or("").to_string();
    let (module_segments, is_entrypoint) = derive_js_segments(rel_path);

    let mut facts = FileFacts {
        rel_path: rel_path.to_string(),
        package: package.map(str::to_string),
        module_segments,
        language: "js".into(),
        is_test_file,
        is_entrypoint,
        is_lib_root: is_entrypoint,
        total_lines,
        prod_lines: if is_test_file { 0 } else { total_lines },
        total_tokens,
        prod_tokens: if is_test_file { 0 } else { total_tokens },
        test_tokens: if is_test_file { total_tokens } else { 0 },
        first_line,
        raw_source: source.to_string(),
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

    let allocator = Allocator::default();
    let source_type = SourceType::from_path(rel_path).unwrap_or_else(|_| SourceType::mjs());
    let ret = Parser::new(&allocator, source, source_type).parse();
    // Fail closed on ANY Oxc syntax error diagnostic (even if Oxc partially recovered a body!).
    if !ret.diagnostics.is_empty() {
        facts.parse_error = Some(ret.diagnostics[0].to_string());
        if ret.program.body.is_empty() {
            return facts;
        }
    }

    if !is_test_file {
        scan_ts_suppression_comments(
            rel_path,
            source,
            &line_starts,
            &ret.program.comments,
            &mut facts.pending_diagnostics,
        );
    }

    let mut visitor = JsExtractor {
        facts: &mut facts,
        source,
        line_starts: &line_starts,
        is_test_file,
        is_dts: rel_path.ends_with(".d.ts"),
        in_try_depth: 0,
        current_fn: None,
        sql_env: SqlConstEnv::new(),
    };
    visitor.visit_program(&ret.program);

    facts
}

struct JsExtractor<'a> {
    facts: &'a mut FileFacts,
    source: &'a str,
    line_starts: &'a [usize],
    is_test_file: bool,
    is_dts: bool,
    in_try_depth: usize,
    current_fn: Option<String>,
    sql_env: SqlConstEnv,
}

impl<'a> JsExtractor<'a> {
    fn line(&self, offset: u32) -> usize {
        byte_to_line(self.line_starts, offset)
    }

    fn slice_span(&self, start: u32, end: u32) -> &str {
        let lo = (start as usize).min(self.source.len());
        let hi = (end as usize).min(self.source.len());
        if lo <= hi {
            &self.source[lo..hi]
        } else {
            ""
        }
    }

    fn bind_pattern_unsafe(&mut self, pat: &BindingPattern<'_>) {
        match pat {
            BindingPattern::BindingIdentifier(id) => {
                self.sql_env.define(id.name.as_str(), false);
            }
            BindingPattern::ObjectPattern(obj) => {
                for prop in &obj.properties {
                    self.bind_pattern_unsafe(&prop.value);
                }
                if let Some(rest) = &obj.rest {
                    self.bind_pattern_unsafe(&rest.argument);
                }
            }
            BindingPattern::ArrayPattern(arr) => {
                for el in &arr.elements {
                    if let Some(pat) = el.as_binding_pattern() {
                        self.bind_pattern_unsafe(pat);
                    }
                }
                if let Some(rest) = &arr.rest {
                    self.bind_pattern_unsafe(&rest.argument);
                }
            }
            BindingPattern::AssignmentPattern(ap) => {
                self.bind_pattern_unsafe(&ap.left);
            }
        }
    }

    fn bind_params_unsafe(&mut self, params: &FormalParameters<'_>) {
        for item in &params.items {
            self.bind_pattern_unsafe(&item.pattern);
        }
        if let Some(rest) = &params.rest {
            self.bind_pattern_unsafe(&rest.rest.argument);
        }
    }

    fn record_var_decl(&mut self, decl: &VariableDeclaration<'_>) {
        let is_const = matches!(decl.kind, VariableDeclarationKind::Const);
        for d in &decl.declarations {
            if let BindingPattern::BindingIdentifier(id) = &d.id {
                let safe = is_const
                    && d.init
                        .as_ref()
                        .is_some_and(|e| is_provably_static_sql_expr(e, &self.sql_env));
                self.sql_env.define(id.name.as_str(), safe);
            } else {
                self.bind_pattern_unsafe(&d.id);
            }
        }
    }

    fn record_function(&mut self, name: String, start: u32, end: u32) {
        let line = self.line(start);
        let end_line = self.line(end);
        let body_text = self.slice_span(start, end);
        let tokens = estimate_tokens(body_text);
        let (ast_nodes, body_hash) = if !self.is_test_file && end_line.saturating_sub(line) >= 3 {
            let (n, h) = fingerprint_js_source(body_text);
            (n, if n >= 12 { Some(h) } else { None })
        } else {
            (0, None)
        };
        self.facts.functions.push(FunctionFact {
            name: name.clone(),
            qualified_name: name,
            is_public: true,
            in_test: self.is_test_file,
            returns_result: false,
            has_allow_dead_code: false,
            line,
            end_line,
            ast_nodes,
            tokens,
            body_hash,
        });
    }
}

impl<'a, 'b> Visit<'a> for JsExtractor<'b> {
    fn visit_program(&mut self, it: &Program<'a>) {
        // Pre-seed module-level `const` bindings so hoisted functions declared above a
        // module-level SQL fragment constant resolve accurately.
        for stmt in &it.body {
            match stmt {
                Statement::VariableDeclaration(vd) => self.record_var_decl(vd),
                Statement::ExportNamedDeclaration(_) => {}
                _ => {}
            }
        }
        walk::walk_program(self, it);
    }

    fn visit_block_statement(&mut self, it: &BlockStatement<'a>) {
        self.sql_env.push_scope();
        walk::walk_block_statement(self, it);
        self.sql_env.pop_scope();
    }

    fn visit_variable_declaration(&mut self, it: &VariableDeclaration<'a>) {
        self.record_var_decl(it);
        walk::walk_variable_declaration(self, it);
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        if let AssignmentTarget::AssignmentTargetIdentifier(id) = &it.left {
            self.sql_env.mark_reassigned(id.name.as_str());
        }
        walk::walk_assignment_expression(self, it);
    }

    fn visit_import_declaration(&mut self, it: &ImportDeclaration<'a>) {
        let raw_path = it.source.value.as_str().unwrap_or_default().to_string();
        let line = self.line(it.span.start);
        let is_wildcard = it.specifiers.as_ref().is_some_and(|specs| {
            specs.iter().any(|s| {
                matches!(
                    s,
                    oxc_ast::ast::ImportDeclarationSpecifier::ImportNamespaceSpecifier(_)
                )
            })
        });
        if let Some(specs) = &it.specifiers {
            for s in specs {
                if let oxc_ast::ast::ImportDeclarationSpecifier::ImportSpecifier(named) = s {
                    let sym = named.imported.name().as_str().to_string();
                    if !sym.is_empty() {
                        self.facts.symbol_refs.push(SymbolRefFact {
                            name: sym.clone(),
                            full_path: format!("{raw_path}::{sym}"),
                            in_test: self.is_test_file,
                            line,
                        });
                    }
                }
            }
        }
        let target_package = extract_js_package_name(&raw_path);
        self.facts.imports.push(ImportFact {
            raw_path,
            target_package,
            target_segments: Vec::new(),
            is_wildcard,
            line,
            in_test: self.is_test_file,
        });
        walk::walk_import_declaration(self, it);
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        // Dynamic `import('legacy/sub')`
        if let Expression::StringLiteral(lit) = &it.source
            && let Some(spec) = lit.value.as_str()
        {
            self.facts.imports.push(ImportFact {
                raw_path: spec.to_string(),
                target_package: extract_js_package_name(spec),
                target_segments: Vec::new(),
                is_wildcard: false,
                line: self.line(it.span.start),
                in_test: self.is_test_file,
            });
        }
        walk::walk_import_expression(self, it);
    }

    fn visit_export_all_declaration(&mut self, it: &ExportAllDeclaration<'a>) {
        if !self.is_test_file {
            let src = it.source.value.as_str().unwrap_or_default();
            let raw_path = format!("export * from '{src}'");
            self.facts.reexports.push(ReexportFact {
                raw_path,
                is_wildcard: true,
                line: self.line(it.span.start),
            });
            self.facts.imports.push(ImportFact {
                raw_path: src.to_string(),
                target_package: extract_js_package_name(src),
                target_segments: Vec::new(),
                is_wildcard: true,
                line: self.line(it.span.start),
                in_test: false,
            });
        }
        walk::walk_export_all_declaration(self, it);
    }

    fn visit_export_from_declaration(&mut self, it: &ExportFromDeclaration<'a>) {
        if !self.is_test_file {
            let src = it.source.value.as_str().unwrap_or_default().to_string();
            let target_package = extract_js_package_name(&src);
            self.facts.reexports.push(ReexportFact {
                raw_path: src.clone(),
                is_wildcard: false,
                line: self.line(it.span.start),
            });
            self.facts.imports.push(ImportFact {
                raw_path: src,
                target_package,
                target_segments: Vec::new(),
                is_wildcard: false,
                line: self.line(it.span.start),
                in_test: false,
            });
        }
        walk::walk_export_from_declaration(self, it);
    }

    fn visit_export_default_declaration(&mut self, it: &ExportDefaultDeclaration<'a>) {
        if !self.is_test_file && !is_framework_config_file(&self.facts.rel_path) {
            self.facts.pending_diagnostics.push(Diagnostic {
                rule_id: RULE_DEFAULT_EXPORT.into(),
                language: "js".into(),
                pillar: Pillar::Cognition,
                severity: Severity::Info,
                file: self.facts.rel_path.clone(),
                line: self.line(it.span.start),
                symbol: Some("default".into()),
                message: "`export default` allows every importer to rename the exported symbol.".into(),
                why_agents_care: "Named exports give every symbol a single grep-able name across the workspace.".into(),
                remediation: "Prefer a named export (`export function Foo(...)` / `export const Foo = ...`) unless required by a framework entrypoint.".into(),
                evidence: None,
            });
        }
        walk::walk_export_default_declaration(self, it);
    }

    fn visit_ts_enum_declaration(&mut self, it: &TSEnumDeclaration<'a>) {
        let variants = it
            .body
            .members
            .iter()
            .filter_map(|m| m.id.static_name().as_str().map(str::to_string))
            .collect();
        self.facts.enums.push(EnumFact {
            name: it.id.name.to_string(),
            variants,
            is_public: true,
            is_non_exhaustive: false,
            line: self.line(it.span.start),
            in_test: self.is_test_file,
        });
        walk::walk_ts_enum_declaration(self, it);
    }

    fn visit_ts_interface_declaration(&mut self, it: &TSInterfaceDeclaration<'a>) {
        self.facts.traits.push(TraitFact {
            name: it.id.name.to_string(),
            is_public: true,
            method_count: it.body.body.len(),
            line: self.line(it.span.start),
            in_test: self.is_test_file,
        });
        walk::walk_ts_interface_declaration(self, it);
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: oxc_syntax::scope::ScopeFlags) {
        let name = it.id.as_ref().map(|id| id.name.to_string());
        let prev = if let Some(n) = name {
            if let Some(body) = &it.body {
                self.record_function(n.clone(), body.span.start, body.span.end);
            }
            self.current_fn.replace(n)
        } else {
            self.current_fn.clone()
        };
        // Reset try depth across function boundaries so deferred callbacks inside a `try` aren't treated as caught!
        let prev_try = self.in_try_depth;
        self.in_try_depth = 0;
        self.sql_env.push_scope();
        self.bind_params_unsafe(&it.params);
        walk::walk_function(self, it, flags);
        self.sql_env.pop_scope();
        self.in_try_depth = prev_try;
        self.current_fn = prev;
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        let prev_try = self.in_try_depth;
        self.in_try_depth = 0;
        self.sql_env.push_scope();
        self.bind_params_unsafe(&it.params);
        walk::walk_arrow_function_expression(self, it);
        self.sql_env.pop_scope();
        self.in_try_depth = prev_try;
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if let BindingPattern::BindingIdentifier(id) = &it.id
            && let Some(init) = &it.init
            && let Expression::ArrowFunctionExpression(arrow) = init
        {
            let name = id.name.to_string();
            let sp = arrow.body.span();
            self.record_function(name.clone(), sp.start, sp.end);
            let prev = self.current_fn.replace(name);
            walk::walk_variable_declarator(self, it);
            self.current_fn = prev;
            return;
        }
        walk::walk_variable_declarator(self, it);
    }

    fn visit_try_statement(&mut self, it: &TryStatement<'a>) {
        self.in_try_depth += 1;
        self.visit_block_statement(&it.block);
        self.in_try_depth -= 1;
        if let Some(handler) = &it.handler {
            self.visit_catch_clause(handler);
        }
        if let Some(finalizer) = &it.finalizer {
            self.visit_block_statement(finalizer);
        }
    }

    fn visit_catch_clause(&mut self, it: &CatchClause<'a>) {
        if !self.is_test_file && it.body.body.is_empty() {
            self.facts.pending_diagnostics.push(Diagnostic {
                rule_id: RULE_SWALLOWED_CATCH.into(),
                language: "js".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Error,
                file: self.facts.rel_path.clone(),
                line: self.line(it.span.start),
                symbol: self.current_fn.clone(),
                message: "Empty `catch {}` block silently swallows runtime exceptions.".into(),
                why_agents_care: "Swallowing exceptions masks invariant violations, failed I/O, and auth errors.".into(),
                remediation: "Handle the specific expected error type, return an explicit error result, or rethrow.".into(),
                evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
            });
        }
        walk::walk_catch_clause(self, it);
    }

    fn visit_ts_type(&mut self, it: &TSType<'a>) {
        if !self.is_test_file && matches!(it, TSType::TSAnyKeyword(_)) {
            self.facts.pending_diagnostics.push(Diagnostic {
                rule_id: RULE_TS_ESCAPE_HATCH.into(),
                language: "js".into(),
                pillar: Pillar::Invariant,
                severity: if self.is_dts {
                    Severity::Info
                } else {
                    Severity::Error
                },
                file: self.facts.rel_path.clone(),
                line: self.line(it.span().start),
                symbol: Some("any".into()),
                message: "Explicit `any` type disables TypeScript soundness checks.".into(),
                why_agents_care: "Agents insert `any` to silence compiler errors, letting malformed data cross module boundaries.".into(),
                remediation: "Use `unknown` at untrusted boundaries and narrow via an explicit schema parser or type guard.".into(),
                evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
            });
        }
        walk::walk_ts_type(self, it);
    }

    fn visit_ts_as_expression(&mut self, it: &TSAsExpression<'a>) {
        if !self.is_test_file
            && let Expression::TSAsExpression(inner) = &it.expression
            && matches!(
                inner.type_annotation,
                TSType::TSUnknownKeyword(_) | TSType::TSAnyKeyword(_)
            )
        {
            self.facts.pending_diagnostics.push(Diagnostic {
                rule_id: RULE_TS_ESCAPE_HATCH.into(),
                language: "js".into(),
                pillar: Pillar::Invariant,
                severity: Severity::Error,
                file: self.facts.rel_path.clone(),
                line: self.line(it.span.start),
                symbol: Some("as unknown as".into()),
                message: "Double type-assertion (`as unknown as ...`) bypasses TypeScript structural compatibility.".into(),
                why_agents_care: "Double assertions let agents force incompatible domain types together without runtime validation.".into(),
                remediation: "Validate and construct the target type through a typed parser/adapter instead of casting.".into(),
                evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
            });
        }
        walk::walk_ts_as_expression(self, it);
    }

    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        if let Expression::Identifier(id) = &it.callee {
            let name = id.name.to_string();
            let line = self.line(it.span.start);
            self.facts.symbol_refs.push(SymbolRefFact {
                name: name.clone(),
                full_path: name.clone(),
                in_test: self.is_test_file,
                line,
            });
            if !self.is_test_file && name == "Function" {
                self.facts.pending_diagnostics.push(Diagnostic {
                    rule_id: RULE_DYNAMIC_EVAL.into(),
                    language: "js".into(),
                    pillar: Pillar::Invariant,
                    severity: Severity::Error,
                    file: self.facts.rel_path.clone(),
                    line,
                    symbol: Some("new Function".into()),
                    message: "`new Function(...)` dynamically compiles string code.".into(),
                    why_agents_care: "Dynamic code execution breaks static traceability and opens injection surfaces.".into(),
                    remediation: "Replace dynamic code strings with explicit dispatch tables or typed AST interpreters.".into(),
                    evidence: None,
                });
            }
        }
        walk::walk_new_expression(self, it);
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        let line = self.line(it.span.start);
        match &it.callee {
            Expression::Identifier(id) => {
                let name = id.name.to_string();
                self.facts.calls.push(CallFact {
                    callee_name: name.clone(),
                    full_path: name.clone(),
                    in_test: self.is_test_file,
                    enclosing_fn: self.current_fn.clone(),
                    line,
                });
                // CommonJS `require('./module')` / `require('legacy/sub')` import edge extraction!
                if name == "require"
                    && let Some(Argument::StringLiteral(lit)) = it.arguments.first()
                    && let Some(spec) = lit.value.as_str()
                {
                    self.facts.imports.push(ImportFact {
                        raw_path: spec.to_string(),
                        target_package: extract_js_package_name(spec),
                        target_segments: Vec::new(),
                        is_wildcard: false,
                        line,
                        in_test: self.is_test_file,
                    });
                }
                if !self.is_test_file && name == "eval" {
                    self.facts.pending_diagnostics.push(Diagnostic {
                        rule_id: RULE_DYNAMIC_EVAL.into(),
                        language: "js".into(),
                        pillar: Pillar::Invariant,
                        severity: Severity::Error,
                        file: self.facts.rel_path.clone(),
                        line,
                        symbol: Some("eval".into()),
                        message: "`eval(...)` dynamically executes string code.".into(),
                        why_agents_care: "Dynamic `eval` defeats static analysis and allows arbitrary injection.".into(),
                        remediation: "Replace `eval` with explicit parsing or structured dispatch.".into(),
                        evidence: None,
                    });
                }
            }
            Expression::StaticMemberExpression(me) => {
                let prop = me.property.name.to_string();
                let obj_name = match &me.object {
                    Expression::Identifier(id) => Some(id.name.as_str()),
                    _ => None,
                };
                let full_path = match obj_name {
                    Some(o) => format!("{o}.{prop}"),
                    None => prop.clone(),
                };
                self.facts.calls.push(CallFact {
                    callee_name: prop.clone(),
                    full_path: full_path.clone(),
                    in_test: self.is_test_file,
                    enclosing_fn: self.current_fn.clone(),
                    line,
                });

                if !self.is_test_file {
                    if prop == "catch"
                        && let Some(arg) = it.arguments.first()
                        && is_noop_catch_handler(arg)
                    {
                        self.facts.pending_diagnostics.push(Diagnostic {
                            rule_id: RULE_SWALLOWED_CATCH.into(),
                            language: "js".into(),
                            pillar: Pillar::Invariant,
                            severity: Severity::Error,
                            file: self.facts.rel_path.clone(),
                            line,
                            symbol: self.current_fn.clone(),
                            message: "Promise `.catch(...)` handler silently swallows rejections.".into(),
                            why_agents_care: "No-op promise catch handlers hide async write/network/auth failures.".into(),
                            remediation: "Log/propagate the rejection or handle only the exact expected error code.".into(),
                            evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
                        });
                    }

                    if SQL_EXEC_METHODS.contains(&prop.as_str())
                        && let Some(arg) = it.arguments.first()
                        && is_dynamic_sql_arg(arg, &self.sql_env)
                    {
                        self.facts.pending_diagnostics.push(Diagnostic {
                            rule_id: RULE_DYNAMIC_SQL.into(),
                            language: "js".into(),
                            pillar: Pillar::Invariant,
                            severity: Severity::Warning,
                            file: self.facts.rel_path.clone(),
                            line,
                            symbol: Some(full_path.clone()),
                            message: format!(
                                "Dynamic string interpolation/concatenation inside SQL `.{prop}(...)` call."
                            ),
                            why_agents_care: "Concatenated or interpolated SQL queries obscure table/column contracts and risk injection when agents extend callers.".into(),
                            remediation: "Use static SQL literals with bind parameters (`?` / `$1`), or select between a fixed allowlist of static SQL queries.".into(),
                            evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
                        });
                    }

                    if full_path == "JSON.parse" && self.in_try_depth == 0 {
                        self.facts.pending_diagnostics.push(Diagnostic {
                            rule_id: RULE_UNHANDLED_JSON_PARSE.into(),
                            language: "js".into(),
                            pillar: Pillar::Invariant,
                            severity: Severity::Info,
                            file: self.facts.rel_path.clone(),
                            line,
                            symbol: Some("JSON.parse".into()),
                            message: "`JSON.parse(...)` called outside a `try` boundary.".into(),
                            why_agents_care: "Malformed external JSON crashes unguarded callers instead of returning a clean boundary validation error.".into(),
                            remediation: "Wrap external `JSON.parse` in a canonical safe-parser helper that validates the parsed shape.".into(),
                            evidence: self.current_fn.clone().map(|f| format!("in_fn={f}")),
                        });
                    }
                }
            }
            _ => {}
        }
        walk::walk_call_expression(self, it);
    }
}
