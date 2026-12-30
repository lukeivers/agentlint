#![forbid(unsafe_code)]

use agentlint_core::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use oxc_ast::ast::{Argument, ArrowFunctionBody, Expression, Statement};
use oxc_syntax::operator::BinaryOperator;
use std::collections::HashMap;

pub const RULE_SWALLOWED_CATCH: &str = "js/swallowed-catch";
pub const RULE_DEFAULT_EXPORT: &str = "js/default-export-grep-hostility";
pub const RULE_TS_ESCAPE_HATCH: &str = "js/ts-escape-hatch";
pub const RULE_DYNAMIC_EVAL: &str = "js/dynamic-code-or-eval";
pub const RULE_DYNAMIC_SQL: &str = "js/dynamic-sql-interpolation";
pub const RULE_UNHANDLED_JSON_PARSE: &str = "js/unhandled-json-parse";

pub const SQL_EXEC_METHODS: &[&str] = &[
    "prepare",
    "query",
    "execute",
    "exec",
    "raw",
    "$queryRawUnsafe",
    "$executeRawUnsafe",
];

/// Framework/tooling root config stems where `export default` is mandated by the tool loader.
const FRAMEWORK_DEFAULT_EXPORT_CONFIGS: &[&str] = &[
    "astro.config",
    "babel.config",
    "commitlint.config",
    "drizzle.config",
    "esbuild.config",
    "eslint.config",
    "jest.config",
    "metro.config",
    "next.config",
    "nuxt.config",
    "playwright.config",
    "postcss.config",
    "prettier.config",
    "remix.config",
    "rollup.config",
    "stylelint.config",
    "svelte.config",
    "tailwind.config",
    "tsup.config",
    "turbo.config",
    "uno.config",
    "vite.config",
    "vitest.config",
    "webpack.config",
    "windi.config",
    "wrangler.config",
];

pub fn js_rule_metas() -> Vec<RuleMeta> {
    vec![
        RuleMeta {
            id: RULE_SWALLOWED_CATCH.into(),
            language: "js".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Error,
            summary: "Empty `catch {}` block or no-op `.catch(() => {})` silently swallows errors.".into(),
            why_agents_care: "Agents routinely silence runtime failures with empty catch handlers, causing silent data loss or bogus fallback state.".into(),
        },
        RuleMeta {
            id: RULE_DEFAULT_EXPORT.into(),
            language: "js".into(),
            pillar: Pillar::Cognition,
            default_severity: Severity::Info,
            summary: "`export default` lets callers invent arbitrary import aliases, degrading grep-ability.".into(),
            why_agents_care: "Named exports preserve one canonical symbol name across the entire codebase so agents locate all usages in one grep.".into(),
        },
        RuleMeta {
            id: RULE_TS_ESCAPE_HATCH.into(),
            language: "js".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Error,
            summary: "TypeScript escape hatch (`any`, `as unknown as`, `@ts-ignore`, `@ts-nocheck`).".into(),
            why_agents_care: "Agents bypass type errors by widening types to `any` or suppressing the typechecker, silently violating domain invariants.".into(),
        },
        RuleMeta {
            id: RULE_DYNAMIC_EVAL.into(),
            language: "js".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Error,
            summary: "Dynamic code execution (`eval` or `new Function`) hides control flow and introduces injection risk.".into(),
            why_agents_care: "Dynamic code evaluation is opaque to static analyzers and agents cannot trace invariants across string-constructed code.".into(),
        },
        RuleMeta {
            id: RULE_DYNAMIC_SQL.into(),
            language: "js".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Warning,
            summary: "Dynamic string interpolation or concatenation inside SQL query call (`.prepare`/`.query`/`.execute`).".into(),
            why_agents_care: "Interpolating variables into SQL strings breaks query-shape invariants and risks SQL injection when agents extend callers.".into(),
        },
        RuleMeta {
            id: RULE_UNHANDLED_JSON_PARSE.into(),
            language: "js".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Info,
            summary: "`JSON.parse(...)` invoked outside a `try` block in production code.".into(),
            why_agents_care: "Uncaught `JSON.parse` on external payloads or stored rows turns malformed inputs into unhandled crashes instead of boundary errors.".into(),
        },
    ]
}

/// Inspect actual AST comments parsed by oxc (never string literals) for `@ts-ignore` / `@ts-nocheck`.
pub fn scan_ts_suppression_comments(
    rel_path: &str,
    source: &str,
    line_starts: &[usize],
    comments: &[oxc_ast::Comment],
    out: &mut Vec<Diagnostic>,
) {
    let sev = if rel_path.ends_with(".d.ts") {
        Severity::Info
    } else {
        Severity::Error
    };
    for comment in comments {
        let start = (comment.span.start as usize).min(source.len());
        let end = (comment.span.end as usize).min(source.len());
        if start >= end {
            continue;
        }
        let text = &source[start..end];
        if text.contains("@ts-ignore") || text.contains("@ts-nocheck") {
            let line = agentlint_core::ir::byte_to_line(line_starts, comment.span.start);
            out.push(Diagnostic {
                rule_id: RULE_TS_ESCAPE_HATCH.into(),
                language: "js".into(),
                pillar: Pillar::Invariant,
                severity: sev,
                file: rel_path.to_string(),
                line,
                symbol: None,
                message: "TypeScript suppression directive (`@ts-ignore` / `@ts-nocheck`) disables type checking.".into(),
                why_agents_care: "Agents frequently paper over type mismatches with `@ts-ignore` instead of fixing the broken invariant.".into(),
                remediation: "Fix the underlying type contract (or use `@ts-expect-error` with an explicit justification only in tests).".into(),
                evidence: Some(text.trim().chars().take(120).collect()),
            });
        }
    }
}

/// Exact match against known framework/bundler config filenames that mandate `export default`.
pub fn is_framework_config_file(rel_path: &str) -> bool {
    let fname = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let stem = fname.rsplit_once('.').map(|(s, _)| s).unwrap_or(fname);
    FRAMEWORK_DEFAULT_EXPORT_CONFIGS.contains(&stem)
}

pub fn is_noop_catch_handler(arg: &Argument<'_>) -> bool {
    match arg {
        Argument::ArrowFunctionExpression(arrow) => match &arrow.body {
            ArrowFunctionBody::FunctionBody(fb) => fb.statements.is_empty(),
            ArrowFunctionBody::NullLiteral(_) => true,
            ArrowFunctionBody::Identifier(id) => id.name == "undefined",
            _ => false,
        },
        Argument::FunctionExpression(f) => f
            .body
            .as_ref()
            .is_some_and(|b| b.statements.is_empty()),
        _ => false,
    }
}

/// Lexical scope stack tracking whether an identifier binding is provably a static SQL fragment
/// or static bind-placeholder generator (`true`), versus a parameter/dynamic/reassigned binding (`false`),
/// plus `safe_arrays` tracking `const conditions = ['...']` arrays pushed only with static SQL clauses.
#[derive(Default)]
pub struct SqlConstEnv {
    scopes: Vec<HashMap<String, bool>>,
    array_scopes: Vec<HashMap<String, bool>>,
}

impl SqlConstEnv {
    pub fn new() -> Self {
        Self {
            scopes: vec![HashMap::new()],
            array_scopes: vec![HashMap::new()],
        }
    }

    pub fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
        self.array_scopes.push(HashMap::new());
    }

    pub fn pop_scope(&mut self) {
        if self.scopes.len() > 1 {
            self.scopes.pop();
        }
        if self.array_scopes.len() > 1 {
            self.array_scopes.pop();
        }
    }

    pub fn define(&mut self, name: &str, is_static_safe: bool) {
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name.to_string(), is_static_safe);
        }
        if let Some(top) = self.array_scopes.last_mut() {
            top.insert(name.to_string(), false);
        }
    }

    pub fn define_array(&mut self, name: &str, is_safe_array: bool) {
        if let Some(top) = self.array_scopes.last_mut() {
            top.insert(name.to_string(), is_safe_array);
        }
    }

    /// Reassignment to an identifier invalidates static safety in its nearest defining scope.
    pub fn mark_reassigned(&mut self, name: &str) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(slot) = scope.get_mut(name) {
                *slot = false;
                break;
            }
        }
        for scope in self.array_scopes.iter_mut().rev() {
            if let Some(slot) = scope.get_mut(name) {
                *slot = false;
                return;
            }
        }
        self.define(name, false);
    }

    pub fn invalidate_array(&mut self, name: &str) {
        for scope in self.array_scopes.iter_mut().rev() {
            if let Some(slot) = scope.get_mut(name) {
                *slot = false;
                return;
            }
        }
    }

    pub fn is_binding_safe(&self, name: &str) -> bool {
        for scope in self.scopes.iter().rev() {
            if let Some(&safe) = scope.get(name) {
                return safe;
            }
        }
        false
    }

    pub fn is_array_safe(&self, name: &str) -> bool {
        for scope in self.array_scopes.iter().rev() {
            if let Some(&safe) = scope.get(name) {
                return safe;
            }
        }
        false
    }
}

fn is_safe_bind_index_expr(expr: &Expression<'_>, env: &SqlConstEnv) -> bool {
    match expr {
        Expression::NumericLiteral(_) => true,
        Expression::ParenthesizedExpression(pe) => is_safe_bind_index_expr(&pe.expression, env),
        Expression::Identifier(id) => env.is_binding_safe(id.name.as_str()),
        Expression::StaticMemberExpression(me) => me.property.name.as_str() == "length",
        Expression::BinaryExpression(be)
            if matches!(be.operator, BinaryOperator::Addition | BinaryOperator::Subtraction) =>
        {
            is_safe_bind_index_expr(&be.left, env) && is_safe_bind_index_expr(&be.right, env)
        }
        _ => false,
    }
}

/// Returns true iff `expr` is provably constructed solely from static string/numeric literals,
/// safe `const` bindings in scope, or repeated bind-placeholder generators (e.g. `arr.map(() => '?').join(', ')`).
pub fn is_provably_static_sql_expr(expr: &Expression<'_>, env: &SqlConstEnv) -> bool {
    match expr {
        Expression::StringLiteral(_) | Expression::NumericLiteral(_) => true,
        Expression::ParenthesizedExpression(pe) => is_provably_static_sql_expr(&pe.expression, env),
        Expression::TSAsExpression(ts) => is_provably_static_sql_expr(&ts.expression, env),
        Expression::TSSatisfiesExpression(ts) => is_provably_static_sql_expr(&ts.expression, env),
        Expression::Identifier(id) => env.is_binding_safe(id.name.as_str()),
        Expression::TemplateLiteral(tl) => tl.expressions.iter().enumerate().all(|(idx, e)| {
            if is_provably_static_sql_expr(e, env) {
                return true;
            }
            // Allow `$${params.length}` / `$${params.length + 1}` bind parameter indices
            // strictly when the preceding template quasi ends with `$`.
            let preceded_by_dollar = tl
                .quasis
                .get(idx)
                .is_some_and(|q| q.value.raw.as_str().ends_with('$'));
            preceded_by_dollar && is_safe_bind_index_expr(e, env)
        }),
        Expression::BinaryExpression(be) if matches!(be.operator, BinaryOperator::Addition) => {
            is_provably_static_sql_expr(&be.left, env)
                && is_provably_static_sql_expr(&be.right, env)
        }
        Expression::ConditionalExpression(ce) => {
            is_provably_static_sql_expr(&ce.consequent, env)
                && is_provably_static_sql_expr(&ce.alternate, env)
        }
        Expression::CallExpression(call) => is_safe_placeholder_generator_call(call, env),
        _ => false,
    }
}

fn is_safe_placeholder_generator_call(
    call: &oxc_ast::ast::CallExpression<'_>,
    env: &SqlConstEnv,
) -> bool {
    let Expression::StaticMemberExpression(me) = &call.callee else {
        return false;
    };
    let method = me.property.name.as_str();
    match method {
        // `<safe_array_expr>.join(',')` (or `.join()` defaulting to `,`)
        "join" => {
            let sep_safe = match call.arguments.first() {
                None => true,
                Some(arg) => arg
                    .as_expression()
                    .is_some_and(|e| is_provably_static_sql_expr(e, env)),
            };
            sep_safe && is_safe_placeholder_array_expr(&me.object, env)
        }
        // `'?'.repeat(n)` or `'?, '.repeat(n)` or `.slice(...)` / `.trim()` on a static expr
        "repeat" | "slice" | "trim" => is_provably_static_sql_expr(&me.object, env),
        _ => false,
    }
}

pub fn is_safe_placeholder_array_expr(expr: &Expression<'_>, env: &SqlConstEnv) -> bool {
    match expr {
        Expression::ParenthesizedExpression(pe) => is_safe_placeholder_array_expr(&pe.expression, env),
        Expression::Identifier(id) => env.is_array_safe(id.name.as_str()),
        Expression::ArrayExpression(arr) => arr.elements.iter().all(|el| match el {
            oxc_ast::ast::ArrayExpressionElement::SpreadElement(_) => false,
            oxc_ast::ast::ArrayExpressionElement::Elision(_) => true,
            other => other
                .as_expression()
                .is_some_and(|e| is_provably_static_sql_expr(e, env)),
        }),
        Expression::CallExpression(call) => {
            let Expression::StaticMemberExpression(me) = &call.callee else {
                return false;
            };
            match me.property.name.as_str() {
                // `Array(n).fill('?')` / `new Array(n).fill('?')`
                "fill" => call
                    .arguments
                    .first()
                    .and_then(Argument::as_expression)
                    .is_some_and(|e| is_provably_static_sql_expr(e, env)),
                // `items.map(() => '?')` or `items.map((_, i) => '$' + (i + 1))`
                "map" => call
                    .arguments
                    .first()
                    .is_some_and(|arg| is_static_placeholder_mapper(arg, env)),
                // `Array.from({ length: n }, () => '?')`
                "from" => {
                    matches!(&me.object, Expression::Identifier(id) if id.name == "Array")
                        && call
                            .arguments
                            .get(1)
                            .is_some_and(|arg| is_static_placeholder_mapper(arg, env))
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// Checks whether a `.map(...)` / `Array.from(..., mapper)` callback returns only static
/// SQL placeholder expressions (e.g. `() => '?'` or `(_, i) => `$${i + 1}``) without using
/// the element value parameter.
fn is_static_placeholder_mapper(arg: &Argument<'_>, env: &SqlConstEnv) -> bool {
    let mut inner_env = SqlConstEnv::new();
    // Copy outer static-safe bindings into a child scope, and mark the index parameter (2nd param)
    // as numeric/safe while the element value parameter (1st param) is strictly UNSAFE.
    for scope in &env.scopes {
        inner_env.push_scope();
        for (k, &v) in scope {
            inner_env.define(k, v);
        }
    }
    inner_env.push_scope();

    let (params, ret_expr): (&oxc_ast::ast::FormalParameters<'_>, Option<&Expression<'_>>) =
        match arg {
            Argument::ArrowFunctionExpression(arrow) => {
                let expr = match &arrow.body {
                    ArrowFunctionBody::FunctionBody(fb) => single_return_expr(&fb.statements),
                    other => other.as_expression(),
                };
                (&arrow.params, expr)
            }
            Argument::FunctionExpression(f) => {
                let expr = f
                    .body
                    .as_ref()
                    .and_then(|fb| single_return_expr(&fb.statements));
                (&f.params, expr)
            }
            _ => return false,
        };

    if let Some(val_param) = params.items.first()
        && let oxc_ast::ast::BindingPattern::BindingIdentifier(id) = &val_param.pattern
    {
        inner_env.define(id.name.as_str(), false);
    }
    if let Some(idx_param) = params.items.get(1)
        && let oxc_ast::ast::BindingPattern::BindingIdentifier(id) = &idx_param.pattern
    {
        // Numeric loop index in `.map((_, i) => `$${i + 1}`)` is guaranteed integer.
        inner_env.define(id.name.as_str(), true);
    }

    ret_expr.is_some_and(|e| is_provably_static_sql_expr(e, &inner_env))
}

fn single_return_expr<'a>(stmts: &'a [Statement<'a>]) -> Option<&'a Expression<'a>> {
    if stmts.len() != 1 {
        return None;
    }
    match &stmts[0] {
        Statement::ReturnStatement(ret) => ret.argument.as_ref(),
        _ => None,
    }
}

pub fn is_dynamic_sql_arg(arg: &Argument<'_>, env: &SqlConstEnv) -> bool {
    let Some(expr) = arg.as_expression() else {
        return false;
    };
    // Support node-postgres `client.query({ text: `SELECT ...`, values: [...] })` object syntax!
    if let Expression::ObjectExpression(obj) = expr {
        for prop in &obj.properties {
            if let oxc_ast::ast::ObjectPropertyKind::ObjectProperty(op) = prop
                && op
                    .key
                    .static_name()
                    .is_some_and(|n| n.as_str() == Some("text"))
            {
                return is_dynamic_sql_expr(&op.value, env);
            }
        }
        return false;
    }
    is_dynamic_sql_expr(expr, env)
}

fn is_dynamic_sql_expr(expr: &Expression<'_>, env: &SqlConstEnv) -> bool {
    match expr {
        Expression::TemplateLiteral(tl) => {
            if tl.expressions.is_empty() {
                return false;
            }
            let text: String = tl
                .quasis
                .iter()
                .map(|q| q.value.raw.as_str())
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_uppercase();
            if !looks_like_sql_text(&text) {
                return false;
            }
            tl.expressions
                .iter()
                .any(|e| !is_provably_static_sql_expr(e, env))
        }
        Expression::BinaryExpression(be) if matches!(be.operator, BinaryOperator::Addition) => {
            let mut literal_buf = String::new();
            let mut has_unsafe_var = false;
            collect_sql_add_parts(expr, env, &mut literal_buf, &mut has_unsafe_var);
            has_unsafe_var && looks_like_sql_text(&literal_buf.to_ascii_uppercase())
        }
        _ => false,
    }
}

fn collect_sql_add_parts(
    expr: &Expression<'_>,
    env: &SqlConstEnv,
    out: &mut String,
    has_unsafe: &mut bool,
) {
    match expr {
        Expression::StringLiteral(s) => {
            if let Some(txt) = s.value.as_str() {
                out.push_str(txt);
                out.push(' ');
            }
        }
        Expression::BinaryExpression(be) if matches!(be.operator, BinaryOperator::Addition) => {
            collect_sql_add_parts(&be.left, env, out, has_unsafe);
            collect_sql_add_parts(&be.right, env, out, has_unsafe);
        }
        other => {
            if !is_provably_static_sql_expr(other, env) {
                *has_unsafe = true;
            }
        }
    }
}

fn looks_like_sql_text(upper: &str) -> bool {
    upper.contains("SELECT ")
        || upper.contains("INSERT ")
        || upper.contains("UPDATE ")
        || upper.contains("DELETE ")
        || upper.contains("ALTER ")
        || upper.contains("DROP ")
}

/// String- and comment-aware JS/TS tokenizer for structural clone fingerprinting.
/// Preserves string literals verbatim (including embedded whitespace and `//` inside URLs)
/// while skipping `//` and `/* ... */` comments and outer formatting whitespace.
pub fn fingerprint_js_source(src: &str) -> (usize, u64) {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut nodes: usize = 0;
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Single-line comment `// ...`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // String / template literals: preserve full literal contents verbatim!
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            nodes += 1;
            for &ch in &bytes[start..i] {
                hash ^= u64::from(ch);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
            hash ^= 0xfe;
            hash = hash.wrapping_mul(0x0100_0000_01b3);
            continue;
        }

        let start = i;
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
        } else {
            i += 1;
        }
        nodes += 1;
        for &ch in &bytes[start..i] {
            hash ^= u64::from(ch);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    (nodes, hash)
}

pub fn derive_js_segments(rel_path: &str) -> (Vec<String>, bool) {
    let without_ext = rel_path
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(rel_path);
    let mut parts: Vec<String> = without_ext
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let mut is_entrypoint = false;
    if let Some(last) = parts.last()
        && matches!(last.as_str(), "index" | "main" | "server")
    {
        is_entrypoint = true;
    }
    if parts.last().map(String::as_str) == Some("index") {
        parts.pop();
    }
    (parts, is_entrypoint)
}

/// Canonical scope-aware JS/TS package-name extractor:
/// - `'./foo'` / `'../bar'` / `'.'` / `'..'` / `'/abs'` -> `None`
/// - `'@acme/core/utils/a'` -> `Some("@acme/core")`
/// - `'legacy/sub/path'` -> `Some("legacy")`
pub fn extract_js_package_name(specifier: &str) -> Option<String> {
    if specifier.is_empty()
        || specifier.starts_with('.')
        || specifier.starts_with('/')
        || specifier.starts_with("node:")
    {
        return None;
    }
    if specifier.starts_with('@') {
        let mut parts = specifier.split('/');
        let scope = parts.next()?;
        let pkg = parts.next()?;
        Some(format!("{scope}/{pkg}"))
    } else {
        specifier.split('/').next().map(str::to_string)
    }
}
