#![forbid(unsafe_code)]

use agentlint_core::{Engine, RunOptions};
use agentlint_lang_sql::SqlPlugin;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SQL_TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn make_temp_sql(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let id = SQL_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "agentlint_sql_test_{name}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    for (rel, content) in files {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create dirs");
        }
        fs::write(&p, content).expect("write file");
    }
    dir
}

#[test]
fn catches_missing_rls_permissive_policy_unguarded_delete_plaintext_secret_and_select_star() {
    let dir = make_temp_sql(
        "sql_rules",
        &[(
            "migrations/001_init.sql",
            r#"
CREATE TABLE app.accounts (
  id uuid PRIMARY KEY,
  token_hash text NOT NULL,
  lease_token uuid NOT NULL
);
ALTER TABLE app.accounts ENABLE ROW LEVEL SECURITY;

CREATE TABLE app.exposed_tokens (
  id uuid PRIMARY KEY,
  client_secret text NOT NULL
);

CREATE POLICY open_write ON app.accounts FOR INSERT WITH CHECK (true);
CREATE POLICY admin_write ON app.accounts FOR ALL TO service_role USING (true) WITH CHECK (true);
CREATE POLICY guard_restrictive ON app.accounts AS RESTRICTIVE FOR UPDATE USING (true);
CREATE VIEW app.all_accounts AS SELECT * FROM app.accounts;
DELETE FROM app.exposed_tokens;
"#,
        )],
    );

    let mut engine = Engine::new();
    engine.register_plugin(Box::new(SqlPlugin::new()));
    let report = engine
        .run(&dir, &RunOptions::default())
        .expect("run sql plugin");

    let ids: Vec<&str> = report.diagnostics.iter().map(|d| d.rule_id.as_str()).collect();
    assert!(ids.contains(&"sql/table-missing-rls"), "missing rls: {ids:?}");
    assert!(ids.contains(&"sql/plaintext-secret-column"), "missing plaintext secret: {ids:?}");
    assert!(ids.contains(&"sql/select-star-in-view"), "missing select star view: {ids:?}");
    assert!(ids.contains(&"sql/unguarded-mutation"), "missing unguarded delete: {ids:?}");

    // ONLY `open_write` should trigger `sql/permissive-rls-policy` — NOT `TO service_role` or `AS RESTRICTIVE`!
    let pol_hits: Vec<Option<&str>> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "sql/permissive-rls-policy")
        .map(|d| d.symbol.as_deref())
        .collect();
    assert_eq!(pol_hits, vec![Some("app.accounts.open_write")]);

    // `app.accounts` has RLS; `token_hash` & `lease_token` (uuid) are clean!
    assert!(!report.diagnostics.iter().any(|d| {
        d.rule_id == "sql/table-missing-rls" && d.symbol.as_deref() == Some("app.accounts")
    }));
    assert!(!report.diagnostics.iter().any(|d| {
        d.rule_id == "sql/plaintext-secret-column"
            && d.symbol.as_deref() == Some("app.accounts.token_hash")
    }));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn handles_dollar_quoting_cte_mutations_exact_lines_and_ordered_rls_replay() {
    let dir = make_temp_sql(
        "sql_advanced",
        &[
            (
                "db/migrations/001_init/up.sql",
                r#"CREATE TABLE accounts (
  id uuid PRIMARY KEY
);
CREATE TABLE revoked_rls (
  id uuid PRIMARY KEY
);
CREATE TABLE commented_rls (
  id uuid PRIMARY KEY
);
-- ALTER TABLE commented_rls ENABLE ROW LEVEL SECURITY;

DO $body$
BEGIN
  PERFORM 1;
END;
$body$;

ALTER TABLE public.accounts ENABLE ROW LEVEL SECURITY;
ALTER TABLE revoked_rls ENABLE ROW LEVEL SECURITY;
"#,
            ),
            (
                "db/migrations/002_later/up.sql",
                r#"ALTER TABLE revoked_rls DISABLE ROW LEVEL SECURITY;

UPDATE accounts SET id = id WHERE id IS NOT NULL;

UPDATE accounts SET id = id;

WITH doomed AS (SELECT id FROM accounts)
DELETE FROM accounts;
"#,
            ),
        ],
    );

    let mut engine = Engine::new();
    engine.register_plugin(Box::new(SqlPlugin::new()));
    let report = engine
        .run(&dir, &RunOptions::default())
        .expect("run sql advanced");

    // 1. `public.accounts` matched `accounts` across nested migration directories -> NOT flagged!
    // 2. `commented_rls` (only in `--` comment) and `revoked_rls` (disabled in 002) ARE flagged!
    let mut missing_rls: Vec<&str> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "sql/table-missing-rls")
        .filter_map(|d| d.symbol.as_deref())
        .collect();
    missing_rls.sort();
    assert_eq!(missing_rls, vec!["commented_rls", "revoked_rls"]);

    // 3. Exact line numbers on mutations:
    //    - line 3 guarded UPDATE must NOT be blamed
    //    - line 5 unguarded UPDATE MUST report line 5
    //    - line 7 WITH CTE unguarded DELETE MUST report line 7
    let mut mut_lines: Vec<usize> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "sql/unguarded-mutation")
        .map(|d| d.line)
        .collect();
    mut_lines.sort();
    assert_eq!(mut_lines, vec![5, 7], "wrong mutation lines: {mut_lines:?}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn parses_sqlite_create_trigger_begin_end_blocks_without_false_parse_errors() {
    let dir = make_temp_sql(
        "sqlite_trigger",
        &[(
            "drizzle/0004_trigger.sql",
            r#"CREATE TABLE `profile_names` (
  `username` text PRIMARY KEY NOT NULL,
  `owner` text NOT NULL
);

--> statement-breakpoint
CREATE TRIGGER reserve_profile_insert
AFTER INSERT ON profiles WHEN NEW.username IS NOT NULL
BEGIN
  INSERT INTO profile_names(username, owner) VALUES (NEW.username, NEW.owner) ON CONFLICT DO NOTHING;
  SELECT CASE WHEN NEW.username = '' THEN 0 ELSE 1 END;
END;
"#,
        )],
    );

    let mut engine = Engine::new();
    engine.register_plugin(Box::new(SqlPlugin::new()));
    let report = engine
        .run(&dir, &RunOptions::default())
        .expect("run sqlite trigger test");

    assert!(
        report.diagnostics.is_empty(),
        "expected 0 parse errors on valid SQLite trigger, got: {:#?}",
        report.diagnostics
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn parses_postgres_create_procedure_dollar_quoted_block_without_false_parse_errors() {
    let dir = make_temp_sql(
        "pg_create_procedure",
        &[(
            "migrations/003_cleanup.sql",
            r#"CREATE PROCEDURE cleanup_archived_tasks()
LANGUAGE SQL
AS $$
    DELETE FROM tasks
    WHERE status = 'archived'
      AND archived_at < NOW() - INTERVAL '90 days';
$$;

CALL cleanup_archived_tasks();
"#,
        )],
    );

    let mut engine = Engine::new();
    engine.register_plugin(Box::new(SqlPlugin::new()));
    let report = engine
        .run(&dir, &RunOptions::default())
        .expect("run pg procedure test");

    assert!(
        report.diagnostics.is_empty(),
        "expected 0 parse errors on valid Postgres CREATE PROCEDURE, got: {:#?}",
        report.diagnostics
    );

    let _ = fs::remove_dir_all(&dir);
}
