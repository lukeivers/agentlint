#![forbid(unsafe_code)]

mod splitter;

use agentlint_core::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use agentlint_core::graph::WorkspaceContext;
use agentlint_core::ir::{FileFacts, PackageManifest, estimate_tokens, is_generated_source};
use agentlint_core::plugin::LanguagePlugin;
use agentlint_core::walk::WalkedFile;
use splitter::split_sql_statements;
use sqlparser::ast::{
    AlterTableOperation, ColumnDef, CreatePolicyCommand, CreatePolicyType, DataType, Expr, Query,
    SelectItem, SetExpr, Statement, Value,
};
use sqlparser::dialect::{PostgreSqlDialect, SQLiteDialect};
use sqlparser::parser::Parser;
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub const RULE_TABLE_MISSING_RLS: &str = "sql/table-missing-rls";
pub const RULE_PERMISSIVE_RLS: &str = "sql/permissive-rls-policy";
pub const RULE_UNGUARDED_MUTATION: &str = "sql/unguarded-mutation";
pub const RULE_PLAINTEXT_SECRET_COL: &str = "sql/plaintext-secret-column";
pub const RULE_SELECT_STAR_VIEW: &str = "sql/select-star-in-view";

const FACT_TABLE_CREATED: &str = "sql_table_created";
const FACT_RLS_ENABLED: &str = "sql_rls_enabled";
const FACT_RLS_DISABLED: &str = "sql_rls_disabled";

/// Privileged backend/system database roles where an explicit `TO <role>` policy is intentional.
const PRIVILEGED_BACKEND_ROLES: &[&str] = &["service_role", "postgres", "supabase_admin"];

pub struct SqlPlugin;

impl SqlPlugin {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SqlPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguagePlugin for SqlPlugin {
    fn id(&self) -> &'static str {
        "sql"
    }

    fn display_name(&self) -> &'static str {
        "SQL"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["sql"]
    }

    fn rules(&self) -> Vec<RuleMeta> {
        vec![
            RuleMeta {
                id: RULE_TABLE_MISSING_RLS.into(),
                language: "sql".into(),
                pillar: Pillar::Invariant,
                default_severity: Severity::Warning,
                summary: "Table created in an RLS-enabled Postgres migration tree lacks active Row Level Security.".into(),
                why_agents_care: "Agents adding a new Postgres/Supabase table routinely forget `ALTER TABLE ... ENABLE ROW LEVEL SECURITY`, silently exposing rows.".into(),
            },
            RuleMeta {
                id: RULE_PERMISSIVE_RLS.into(),
                language: "sql".into(),
                pillar: Pillar::Invariant,
                default_severity: Severity::Error,
                summary: "Permissive write RLS policy allows unconditional `USING (true)` or `WITH CHECK (true)` for non-admin roles.".into(),
                why_agents_care: "Agents often unblock failing RLS tests with `WITH CHECK (true)` instead of enforcing owner/tenant predicates.".into(),
            },
            RuleMeta {
                id: RULE_UNGUARDED_MUTATION.into(),
                language: "sql".into(),
                pillar: Pillar::Invariant,
                default_severity: Severity::Error,
                summary: "`DELETE` or `UPDATE` statement (including inside `WITH` CTEs) lacks a `WHERE` clause.".into(),
                why_agents_care: "Unfiltered mutations inside migration or helper SQL wipe or overwrite every row in a table.".into(),
            },
            RuleMeta {
                id: RULE_PLAINTEXT_SECRET_COL.into(),
                language: "sql".into(),
                pillar: Pillar::Invariant,
                default_severity: Severity::Warning,
                summary: "Text column named like a credential (`password`/`secret`/`token`/`api_key`) lacks hash/encrypted qualifier.".into(),
                why_agents_care: "Guards against agents accidentally persisting plaintext credentials or Personal Access Tokens instead of digests/hashes.".into(),
            },
            RuleMeta {
                id: RULE_SELECT_STAR_VIEW.into(),
                language: "sql".into(),
                pillar: Pillar::Invariant,
                default_severity: Severity::Warning,
                summary: "`CREATE VIEW` uses `SELECT *`, obscuring the view's projected column contract.".into(),
                why_agents_care: "Views with `SELECT *` hide their column surface from agents, drift when recreated after base-table changes (or dynamically in SQLite), and risk leaking internal columns.".into(),
            },
        ]
    }

    fn discover_packages(
        &self,
        _root: &Path,
        _walked_files: &[WalkedFile],
    ) -> Result<Vec<PackageManifest>, String> {
        Ok(Vec::new())
    }

    fn extract_file(
        &self,
        _root: &Path,
        rel_path: &str,
        source: &str,
        package: Option<&str>,
        is_test_file: bool,
    ) -> FileFacts {
        extract_sql_file(rel_path, source, package, is_test_file)
    }

    /// Pass 2 (O(N) ordered cross-file migration replay):
    /// Runs once per migration root (anchored on the first production SQL file in that root),
    /// replaying `ENABLE` / `DISABLE ROW LEVEL SECURITY` in deterministic sorted migration order
    /// and excluding test SQL files.
    fn run_rules(&self, ctx: &WorkspaceContext<'_>, file: &FileFacts) -> Vec<Diagnostic> {
        if file.is_test_file {
            return Vec::new();
        }
        let my_root = migration_group_root(&file.rel_path);

        // Execute the cross-file replay strictly once per migration root (O(N) total across workspace!).
        let first_in_group = ctx
            .graph
            .files
            .iter()
            .filter(|f| {
                f.language == "sql"
                    && !f.is_test_file
                    && migration_group_root(&f.rel_path) == my_root
            })
            .min_by(|a, b| a.rel_path.cmp(&b.rel_path));
        if first_in_group.map(|f| f.rel_path.as_str()) != Some(file.rel_path.as_str()) {
            return Vec::new();
        }

        let mut group_files: Vec<&FileFacts> = ctx
            .graph
            .files
            .iter()
            .filter(|f| {
                f.language == "sql"
                    && !f.is_test_file
                    && migration_group_root(&f.rel_path) == my_root
            })
            .collect();
        group_files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

        // Replay ordered RLS events across migrations (`ENABLE` sets true, `DISABLE` sets false).
        let mut rls_state: HashMap<String, bool> = HashMap::new();
        let mut ever_used_rls = false;
        let mut created_tables: Vec<(&str, String, usize)> = Vec::new();

        for f in &group_files {
            for (kind, tbl, line) in &f.custom_facts {
                match kind.as_str() {
                    FACT_TABLE_CREATED => {
                        created_tables.push((f.rel_path.as_str(), tbl.clone(), *line));
                    }
                    FACT_RLS_ENABLED => {
                        ever_used_rls = true;
                        rls_state.insert(tbl.clone(), true);
                    }
                    FACT_RLS_DISABLED => {
                        rls_state.insert(tbl.clone(), false);
                    }
                    _ => {}
                }
            }
        }

        if !ever_used_rls {
            return Vec::new();
        }

        let mut out = Vec::new();
        let mut reported: HashSet<String> = HashSet::new();
        for (src_file, table, line) in created_tables {
            let enabled = rls_state.get(&table).copied().unwrap_or(false);
            if !enabled && reported.insert(table.clone()) {
                let disabled_later = rls_state.get(&table) == Some(&false);
                let msg = if disabled_later {
                    format!(
                        "Table `{table}` in RLS-enabled migration root `{my_root}` had Row Level Security disabled in a later migration."
                    )
                } else {
                    format!(
                        "Table `{table}` is created in RLS-enabled migration root `{my_root}` but never has `ENABLE ROW LEVEL SECURITY` across migrations."
                    )
                };
                out.push(Diagnostic {
                    rule_id: RULE_TABLE_MISSING_RLS.into(),
                    language: "sql".into(),
                    pillar: Pillar::Invariant,
                    severity: Severity::Warning,
                    file: src_file.to_string(),
                    line,
                    symbol: Some(table.clone()),
                    message: msg,
                    why_agents_care: "When a migration tree relies on Postgres RLS, omitting or disabling `ROW LEVEL SECURITY` on a table leaves rows unguarded.".into(),
                    remediation: format!(
                        "Add `ALTER TABLE {table} ENABLE ROW LEVEL SECURITY;` and explicit tenant/owner policies (or confirm table is intentionally public/internal)."
                    ),
                    evidence: Some(format!("migration_root={my_root}")),
                });
            }
        }
        out
    }

    fn audit_configs(&self, _root: &Path, _ctx: &WorkspaceContext<'_>) -> Vec<Diagnostic> {
        Vec::new()
    }
}

fn migration_group_root(rel_path: &str) -> &str {
    let dir = rel_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let mut offset = 0;
    for seg in dir.split('/') {
        let seg_end = offset + seg.len();
        if seg.eq_ignore_ascii_case("migrations") {
            return &dir[..seg_end];
        }
        offset = seg_end + 1;
    }
    dir
}

/// PostgreSQL-faithful identifier normalization:
/// - Unquoted identifiers fold to ASCII lowercase (`Accounts` -> `accounts`).
/// - Double-quoted identifiers preserve case (`"MixedCase"` -> `MixedCase`, `"accounts"` -> `accounts`).
/// - Default `public.` schema prefix is stripped so `public.accounts` matches `accounts`.
fn normalize_object_name(name: &sqlparser::ast::ObjectName) -> String {
    let parts: Vec<String> = name
        .0
        .iter()
        .filter_map(|p| p.as_ident())
        .map(normalize_ident)
        .collect();
    if parts.len() == 2 && parts[0] == "public" {
        parts[1].clone()
    } else {
        parts.join(".")
    }
}

fn normalize_ident(ident: &sqlparser::ast::Ident) -> String {
    match ident.quote_style {
        Some('"') => ident.value.clone(),
        _ => ident.value.to_ascii_lowercase(),
    }
}

fn extract_sql_file(
    rel_path: &str,
    source: &str,
    package: Option<&str>,
    is_test_file: bool,
) -> FileFacts {
    let total_lines = source.lines().count();
    let total_tokens = estimate_tokens(source);
    let first_line = source.lines().next().unwrap_or("").to_string();

    let mut facts = FileFacts {
        rel_path: rel_path.to_string(),
        package: package.map(str::to_string),
        module_segments: Vec::new(),
        language: "sql".into(),
        is_test_file,
        is_generated: is_generated_source(source, "sql"),
        is_entrypoint: false,
        is_lib_root: false,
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

    let chunks = split_sql_statements(source);
    let mut parse_errors: Vec<String> = Vec::new();

    for chunk in chunks {
        let parsed = Parser::parse_sql(&PostgreSqlDialect {}, chunk.text)
            .or_else(|_| Parser::parse_sql(&SQLiteDialect {}, chunk.text));
        match parsed {
            Ok(stmts) => {
                for stmt in &stmts {
                    inspect_statement(
                        stmt,
                        rel_path,
                        chunk.text,
                        chunk.start_line,
                        is_test_file,
                        &mut facts,
                    );
                }
            }
            Err(err) => {
                // Skip valid PostgreSQL procedural `DO $$ ... $$` and `CREATE FUNCTION/PROCEDURE`
                // blocks that sqlparser doesn't yet model, while failing closed on real SQL syntax errors!
                let upper = chunk.text.trim_start().to_ascii_uppercase();
                let is_pg_procedural = upper.starts_with("DO ")
                    || upper.starts_with("DO$")
                    || upper.starts_with("DO\n")
                    || upper.starts_with("CREATE POLICY ")
                    || upper.starts_with("CREATE FUNCTION ")
                    || upper.starts_with("CREATE OR REPLACE FUNCTION ")
                    || upper.starts_with("CREATE PROCEDURE ")
                    || upper.starts_with("CREATE OR REPLACE PROCEDURE ");
                if !is_pg_procedural {
                    parse_errors.push(format!("line {}: {err}", chunk.start_line));
                }
            }
        }
    }

    if !parse_errors.is_empty() {
        facts.parse_error = Some(parse_errors.join("; "));
    }

    facts
}

fn inspect_statement(
    stmt: &Statement,
    rel_path: &str,
    chunk_text: &str,
    chunk_start_line: usize,
    is_test_file: bool,
    facts: &mut FileFacts,
) {
    match stmt {
        Statement::CreateTable(ct) => {
            let tbl = normalize_object_name(&ct.name);
            if !ct.temporary {
                facts
                    .custom_facts
                    .push((FACT_TABLE_CREATED.into(), tbl.clone(), chunk_start_line));
            }
            if !is_test_file {
                for col in &ct.columns {
                    check_plaintext_secret_column(
                        col,
                        &tbl,
                        rel_path,
                        chunk_text,
                        chunk_start_line,
                        &mut facts.pending_diagnostics,
                    );
                }
            }
        }
        Statement::AlterTable(at) => {
            let tbl = normalize_object_name(&at.name);
            for op in &at.operations {
                match op {
                    AlterTableOperation::EnableRowLevelSecurity => {
                        facts.custom_facts.push((
                            FACT_RLS_ENABLED.into(),
                            tbl.clone(),
                            chunk_start_line,
                        ));
                    }
                    AlterTableOperation::DisableRowLevelSecurity => {
                        facts.custom_facts.push((
                            FACT_RLS_DISABLED.into(),
                            tbl.clone(),
                            chunk_start_line,
                        ));
                    }
                    AlterTableOperation::AddColumn { column_def, .. } if !is_test_file => {
                        check_plaintext_secret_column(
                            column_def,
                            &tbl,
                            rel_path,
                            chunk_text,
                            chunk_start_line,
                            &mut facts.pending_diagnostics,
                        );
                    }
                    _ => {}
                }
            }
        }
        Statement::CreatePolicy(cp) if !is_test_file => {
            // Restrictive policies combine via `AND` and never grant access on their own.
            if matches!(cp.policy_type, Some(CreatePolicyType::Restrictive)) {
                return;
            }
            // Exempt policies explicitly scoped ONLY to privileged backend roles (e.g. `TO service_role`).
            if let Some(roles) = &cp.to
                && !roles.is_empty()
                && roles.iter().all(|r| {
                    let rn = r.to_string().replace('"', "").to_ascii_lowercase();
                    PRIVILEGED_BACKEND_ROLES.contains(&rn.as_str())
                })
            {
                return;
            }

            let is_write = matches!(
                cp.command,
                None | Some(CreatePolicyCommand::All)
                    | Some(CreatePolicyCommand::Insert)
                    | Some(CreatePolicyCommand::Update)
                    | Some(CreatePolicyCommand::Delete)
            );
            let using_true = cp.using.as_ref().is_some_and(is_literal_true);
            let check_true = cp.with_check.as_ref().is_some_and(is_literal_true);
            if is_write && (using_true || check_true) {
                let pol_name = cp.name.to_string();
                let tbl = normalize_object_name(&cp.table_name);
                facts.pending_diagnostics.push(Diagnostic {
                    rule_id: RULE_PERMISSIVE_RLS.into(),
                    language: "sql".into(),
                    pillar: Pillar::Invariant,
                    severity: Severity::Error,
                    file: rel_path.to_string(),
                    line: chunk_start_line,
                    symbol: Some(format!("{tbl}.{pol_name}")),
                    message: format!(
                        "Permissive write RLS policy `{pol_name}` on `{tbl}` uses unconditional `true` predicate."
                    ),
                    why_agents_care: "Unconditional `USING (true)` / `WITH CHECK (true)` on permissive write policies disables row-level tenant isolation.".into(),
                    remediation: "Bind the policy explicitly to the authenticated actor (`auth.uid()`, owner/member check) or scope it strictly `TO service_role`.".into(),
                    evidence: None,
                });
            }
        }
        Statement::Delete(del) if !is_test_file => {
            if del.selection.is_none() {
                emit_unguarded_dml(rel_path, chunk_start_line, "DELETE", &mut facts.pending_diagnostics);
            }
        }
        Statement::Update(upd) if !is_test_file => {
            if upd.selection.is_none() {
                emit_unguarded_dml(rel_path, chunk_start_line, "UPDATE", &mut facts.pending_diagnostics);
            }
        }
        Statement::Query(query) if !is_test_file => {
            // Inspect `WITH cte AS (...) UPDATE ...` / `WITH cte AS (...) DELETE ...` and data-modifying CTEs!
            inspect_query_dml(query, rel_path, chunk_start_line, &mut facts.pending_diagnostics);
        }
        Statement::CreateView(cv) if !is_test_file => {
            if query_has_select_star(&cv.query.body) {
                let vname = normalize_object_name(&cv.name);
                facts.pending_diagnostics.push(Diagnostic {
                    rule_id: RULE_SELECT_STAR_VIEW.into(),
                    language: "sql".into(),
                    pillar: Pillar::Invariant,
                    severity: Severity::Warning,
                    file: rel_path.to_string(),
                    line: chunk_start_line,
                    symbol: Some(vname.clone()),
                    message: format!("View `{vname}` uses `SELECT *` instead of explicit projected columns."),
                    why_agents_care: "`SELECT *` views obscure their column contract from agents and can expose internal columns when views are recreated across migrations (or dynamically in SQLite).".into(),
                    remediation: "List explicit projected columns in the view definition.".into(),
                    evidence: None,
                });
            }
        }
        _ => {}
    }
}

/// Recursively inspects CTEs (`WITH ...`) and query bodies (`SetExpr::Delete`, `SetExpr::Update`)
/// so `WITH`-prefixed DML statements never bypass `sql/unguarded-mutation`.
fn inspect_query_dml(
    query: &Query,
    rel_path: &str,
    chunk_start_line: usize,
    out: &mut Vec<Diagnostic>,
) {
    if let Some(with) = &query.with {
        for cte in &with.cte_tables {
            inspect_query_dml(&cte.query, rel_path, chunk_start_line, out);
        }
    }
    inspect_set_expr_dml(&query.body, rel_path, chunk_start_line, out);
}

fn inspect_set_expr_dml(
    body: &SetExpr,
    rel_path: &str,
    chunk_start_line: usize,
    out: &mut Vec<Diagnostic>,
) {
    match body {
        SetExpr::Delete(Statement::Delete(del)) if del.selection.is_none() => {
            emit_unguarded_dml(rel_path, chunk_start_line, "DELETE", out);
        }
        SetExpr::Update(Statement::Update(upd)) if upd.selection.is_none() => {
            emit_unguarded_dml(rel_path, chunk_start_line, "UPDATE", out);
        }
        SetExpr::Query(q) => inspect_query_dml(q, rel_path, chunk_start_line, out),
        SetExpr::SetOperation { left, right, .. } => {
            inspect_set_expr_dml(left, rel_path, chunk_start_line, out);
            inspect_set_expr_dml(right, rel_path, chunk_start_line, out);
        }
        _ => {}
    }
}

fn emit_unguarded_dml(rel_path: &str, line: usize, kind: &str, out: &mut Vec<Diagnostic>) {
    let msg = if kind == "DELETE" {
        "`DELETE` statement without a `WHERE` clause wipes the entire table."
    } else {
        "`UPDATE` statement without a `WHERE` clause overwrites every row."
    };
    let rem = if kind == "DELETE" {
        "Add an explicit `WHERE` filter (or use `TRUNCATE` only when intentionally wiping an ephemeral table)."
    } else {
        "Scope the `UPDATE` with an explicit `WHERE` predicate."
    };
    out.push(Diagnostic {
        rule_id: RULE_UNGUARDED_MUTATION.into(),
        language: "sql".into(),
        pillar: Pillar::Invariant,
        severity: Severity::Error,
        file: rel_path.to_string(),
        line,
        symbol: Some(kind.into()),
        message: msg.into(),
        why_agents_care: "Unfiltered mutations in migration or script SQL cause catastrophic data loss or row corruption.".into(),
        remediation: rem.into(),
        evidence: None,
    });
}

fn check_plaintext_secret_column(
    col: &ColumnDef,
    table: &str,
    rel_path: &str,
    chunk_text: &str,
    chunk_start_line: usize,
    out: &mut Vec<Diagnostic>,
) {
    let is_text_like = matches!(
        col.data_type,
        DataType::Text
            | DataType::Varchar(_)
            | DataType::Char(_)
            | DataType::String(_)
            | DataType::CharacterVarying(_)
    );
    if !is_text_like {
        return;
    }
    let col_name = col.name.value.to_ascii_lowercase();
    let tokens: Vec<&str> = col_name.split('_').collect();

    let safe_qualifier = tokens.iter().any(|&t| {
        matches!(
            t,
            "hash"
                | "hashed"
                | "digest"
                | "sha256"
                | "sha512"
                | "bcrypt"
                | "argon2"
                | "encrypted"
                | "ciphertext"
                | "id"
                | "prefix"
                | "hint"
                | "last4"
                | "count"
                | "type"
                | "kind"
                | "version"
                | "len"
                | "length"
                | "url"
                | "uri"
                | "name"
                | "label"
                | "at"
        )
    });
    if safe_qualifier {
        return;
    }

    let sensitive = tokens
        .iter()
        .any(|&t| matches!(t, "password" | "passwd" | "secret" | "token" | "apikey"))
        || col_name == "api_key"
        || col_name.ends_with("_api_key")
        || col_name == "private_key"
        || col_name.ends_with("_private_key")
        || col_name == "signing_key"
        || col_name.ends_with("_signing_key");

    if sensitive {
        let rel_line = find_column_line(chunk_text, &col.name.value).unwrap_or(1);
        let line = chunk_start_line + rel_line.saturating_sub(1);
        out.push(Diagnostic {
            rule_id: RULE_PLAINTEXT_SECRET_COL.into(),
            language: "sql".into(),
            pillar: Pillar::Invariant,
            severity: Severity::Warning,
            file: rel_path.to_string(),
            line,
            symbol: Some(format!("{table}.{col_name}")),
            message: format!(
                "Text column `{table}.{col_name}` looks like a plaintext credential/secret without `_hash`/`_encrypted` suffix."
            ),
            why_agents_care: "Prevents agents from storing plaintext tokens or secrets in database tables instead of SHA-256 hashes or ciphertext.".into(),
            remediation: "Store only cryptographic hashes (`token_hash`) or E2EE ciphertext (`secret_ciphertext`) and enforce hash-format `CHECK` constraints.".into(),
            evidence: None,
        });
    }
}

fn is_literal_true(expr: &Expr) -> bool {
    match expr {
        Expr::Value(v) => matches!(v.value, Value::Boolean(true)),
        Expr::Nested(inner) => is_literal_true(inner),
        _ => false,
    }
}

fn query_has_select_star(body: &SetExpr) -> bool {
    match body {
        SetExpr::Select(sel) => sel.projection.iter().any(|item| {
            matches!(
                item,
                SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(_, _)
            )
        }),
        SetExpr::Query(q) => query_has_select_star(&q.body),
        SetExpr::SetOperation { left, right, .. } => {
            query_has_select_star(left) || query_has_select_star(right)
        }
        _ => false,
    }
}

fn find_column_line(chunk: &str, col_name: &str) -> Option<usize> {
    let lower_needle = col_name.to_ascii_lowercase();
    for (idx, line) in chunk.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("--") {
            continue;
        }
        let lower_line = trimmed.to_ascii_lowercase();
        if let Some(pos) = lower_line.find(&lower_needle) {
            let bytes = lower_line.as_bytes();
            let end = pos + lower_needle.len();
            let left_ok = pos == 0 || !(bytes[pos - 1].is_ascii_alphanumeric() || bytes[pos - 1] == b'_');
            let right_ok = end == bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
            if left_ok && right_ok {
                return Some(idx + 1);
            }
        }
    }
    None
}
