#![forbid(unsafe_code)]

use agentlint_core::{Engine, RunOptions};
use agentlint_lang_js::JsPlugin;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static JS_TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn make_temp_js(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let id = JS_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "agentlint_js_test_{name}_{}_{}",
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
fn catches_js_and_ts_agent_failure_modes_and_verifies_graph_resolution() {
    let dir = make_temp_js(
        "js_ts_rules",
        &[
            (
                "package.json",
                r#"{"name":"demo-app","type":"module","dependencies":{"@acme/core":"^1.0.0"}}"#,
            ),
            (
                "packages/core/package.json",
                r#"{"name":"@acme/core","main":"./src/index.ts"}"#,
            ),
            (
                "packages/core/src/index.ts",
                "export const VERSION = 1;\n",
            ),
            (
                "tsconfig.json",
                r#"{"compilerOptions":{"target":"ES2022"}}"#,
            ),
            (
                "src/barrel.ts",
                "import { VERSION } from '@acme/core';\nexport * from './service.js';\nexport default function main() { return VERSION; }\n",
            ),
            (
                "src/service.ts",
                r#"
// @ts-ignore
export async function run(db: any, col: string, raw: string) {
  const data = JSON.parse(raw);
  const coerced = data as unknown as number;
  try {
    await db.prepare(`SELECT * FROM users WHERE ${col} = ?`).all();
  } catch (e) {}
  await Promise.resolve().catch(() => {});
  return eval("1 + 1") + coerced;
}
"#,
            ),
            (
                "test/service.test.mjs",
                r#"
export function testSwallowIsIgnoredInTests() {
  try { JSON.parse("{"); } catch {}
}
"#,
            ),
        ],
    );

    let mut engine = Engine::new();
    engine.register_plugin(Box::new(JsPlugin::new()));
    let report = engine
        .run(&dir, &RunOptions::default())
        .expect("run js plugin");

    let ids: Vec<&str> = report.diagnostics.iter().map(|d| d.rule_id.as_str()).collect();
    assert!(ids.contains(&"core/grep-hostile-reexport"), "missing glob reexport: {ids:?}");
    assert!(ids.contains(&"js/default-export-grep-hostility"), "missing default export: {ids:?}");
    assert!(ids.contains(&"js/ts-escape-hatch"), "missing ts escape hatch: {ids:?}");
    assert!(ids.contains(&"js/swallowed-catch"), "missing swallowed catch: {ids:?}");
    assert!(ids.contains(&"js/dynamic-sql-interpolation"), "missing dynamic sql: {ids:?}");
    assert!(ids.contains(&"js/dynamic-code-or-eval"), "missing eval: {ids:?}");
    assert!(ids.contains(&"js/unhandled-json-parse"), "missing json parse: {ids:?}");
    assert!(ids.contains(&"js/loose-tsconfig"), "missing loose tsconfig: {ids:?}");

    // Verify ACTUAL graph resolution: `src/barrel.ts` resolves BOTH `./service.js -> src/service.ts`
    // AND `@acme/core -> packages/core/src/index.ts` => context_cone_files == 2!
    let barrel_hotspot = report
        .hotspots
        .iter()
        .find(|h| h.file == "src/barrel.ts")
        .expect("barrel.ts in hotspots");
    assert_eq!(
        barrel_hotspot.context_cone_files, 2,
        "expected barrel.ts to resolve ./service.ts and @acme/core, got: {barrel_hotspot:#?}"
    );

    // Test file must NOT emit production diagnostics.
    assert!(
        report
            .diagnostics
            .iter()
            .all(|d| d.file != "test/service.test.mjs"),
        "test file should be exempt: {:#?}",
        report.diagnostics
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn js_sql_dataflow_jsonc_tsconfig_and_precision_controls() {
    let dir = make_temp_js(
        "js_precision",
        &[
            (
                "agentlint.toml",
                r#"
[thresholds]
min_clone_ast_nodes = 8

[invariants]
forbid_external_deps = true

[[invariants.boundary]]
name = "no-legacy-pkg"
from = ["src/**"]
forbid_packages = ["legacy"]
reason = "Do not import legacy."
"#,
            ),
            (
                "package.json",
                r#"{"name":"app","dependencies":{"@ws/shared":"^1.0.0"}}"#,
            ),
            (
                "packages/shared/package.json",
                r#"{"name":"@ws/shared"}"#,
            ),
            (
                "tsconfig.base.json",
                r#"{
                  // Base strict config with trailing comma!
                  "compilerOptions": {
                    "strict": true,
                    "noUncheckedIndexedAccess": true,
                  }
                }"#,
            ),
            (
                "tsconfig.json",
                r#"{
                  /* Extends base config */
                  "extends": "./tsconfig.base.json",
                  "compilerOptions": { "target": "ES2022", }
                }"#,
            ),
            (
                ".eslintrc.json",
                r#"{
                  // Disabled rule must NOT trigger warning!
                  "rules": { "max-lines-per-function": ["off", 20], }
                }"#,
            ),
            (
                "src/sql_dataflow.ts",
                r#"
const RECORD_COLS = "id, title";

export function safeSql(db: { prepare: (s: string) => unknown }, ids: string[]) {
  const qs = ids.map(() => "?").join(", ");
  return db.prepare(`SELECT ${RECORD_COLS} FROM docs WHERE id IN (${qs})`);
}

// Even though parameter is literally named `placeholders`, it is an untrusted param -> MUST flag!
export function unsafeParamNamedPlaceholders(
  db: { query: (arg: { text: string }) => unknown },
  placeholders: string
) {
  return db.query({ text: `SELECT * FROM docs WHERE id IN (${placeholders})` });
}

export function stringLiteralTsIgnoreAndDeferredTry(raw: string) {
  const doc = "// @ts-ignore inside string literal must NOT fire";
  try {
    setTimeout(() => {
      // Deferred callback runs OUTSIDE try -> MUST fire js/unhandled-json-parse!
      JSON.parse(raw);
    }, 0);
  } catch (err) {
    console.error(err);
  }
  return doc;
}
"#,
            ),
            (
                "src/urls_a.mts",
                r#"
export function endpointA() {
  const u = "https://alpha.example.com/v1";
  const b = u + "/items";
  const c = b + "/detail";
  return c;
}
"#,
            ),
            (
                "src/urls_b.cts",
                r#"
export function endpointB() {
  const u = "https://beta.example.com/v2";
  const b = u + "/items";
  const c = b + "/detail";
  return c;
}
"#,
            ),
            (
                "src/bypass.ts",
                "import 'legacy/sub/deep';\nexport { x } from 'legacy';\nexport const p = import('legacy/dyn');\n",
            ),
        ],
    );

    let mut engine = Engine::new();
    engine.register_plugin(Box::new(JsPlugin::new()));
    let report = engine
        .run(&dir, &RunOptions::default())
        .expect("run js precision");

    // 1. npm/Yarn classic sibling `@ws/shared: "^1.0.0"` is internal -> ZERO external-dep-forbidden!
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "invariant/external-dep-forbidden"),
        "workspace sibling flagged as external: {:#?}",
        report.diagnostics
    );

    // 2. JSONC tsconfig inheriting strict + noUncheckedIndexedAccess -> ZERO js/loose-tsconfig!
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "js/loose-tsconfig"),
        "inherited strict tsconfig flagged: {:#?}",
        report.diagnostics
    );

    // 3. Disabled ESLint rule (`"off"`) -> ZERO js/hostile-eslint-config!
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "js/hostile-eslint-config"),
        "off eslint rule flagged: {:#?}",
        report.diagnostics
    );

    // 4. SQL dataflow: `safeSql` (line 6) NOT flagged; `unsafeParamNamedPlaceholders` (line 14) IS flagged!
    let sql_hits: Vec<usize> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "js/dynamic-sql-interpolation")
        .map(|d| d.line)
        .collect();
    assert_eq!(sql_hits, vec![14], "expected only line 14 SQL hit, got: {sql_hits:?}");

    // 5. `@ts-ignore` inside string literal -> ZERO js/ts-escape-hatch!
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "js/ts-escape-hatch"),
        "string literal @ts-ignore wrongly flagged: {:#?}",
        report.diagnostics
    );

    // 6. Deferred callback `JSON.parse(raw)` inside `try` -> MUST fire js/unhandled-json-parse!
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "js/unhandled-json-parse" && d.file == "src/sql_dataflow.ts"),
        "deferred JSON.parse inside callback missed!"
    );

    // 7. Distinct URL strings in `.mts` / `.cts` -> ZERO duplicate-invariant-helper!
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "core/duplicate-invariant-helper"),
        "different URL strings wrongly treated as clones: {:#?}",
        report.diagnostics
    );

    // 8. Subpath import, re-export, and dynamic `import('legacy/dyn')` ALL hit boundary (3 findings)!
    let boundary_lines: Vec<usize> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "invariant/dependency-boundary" && d.file == "src/bypass.ts")
        .map(|d| d.line)
        .collect();
    assert_eq!(boundary_lines, vec![1, 2, 3], "expected all 3 legacy imports caught: {boundary_lines:?}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn selective_barrel_reexports_shrink_cones_while_wildcards_and_namespaces_stay_conservative() {
    let dir = make_temp_js(
        "js_selective_barrels",
        &[
            (
                "agentlint.toml",
                "[thresholds]\nmax_context_cone_files = 2\nmax_context_cone_tokens = 100000\n",
            ),
            (
                "package.json",
                r#"{"name": "app", "private": true, "type": "module"}"#,
            ),
            ("src/a.ts", "export const A = 1;\n"),
            ("src/b.ts", "export const B = 2;\n"),
            ("src/c.ts", "export const C = 3;\n"),
            ("src/d.ts", "export const D = 4;\n"),
            // Chained explicit barrel: barrel2 re-exports A as Alpha; barrel1 re-exports Alpha + B + C + D
            ("src/barrel2.ts", "export { A as Alpha } from './a';\n"),
            (
                "src/barrel1.ts",
                concat!(
                    "export { Alpha } from './barrel2';\n",
                    "export { B } from './b';\n",
                    "export { C } from './c';\n",
                    "export { D } from './d';\n",
                ),
            ),
            // Wildcard barrel MUST still pull everything conservatively!
            (
                "src/wildcard_barrel.ts",
                "export * from './a';\nexport * from './b';\nexport * from './c';\nexport * from './d';\n",
            ),
            // Selective caller only pulls `a.ts` (1 file <= 2 -> CLEAN!)
            (
                "src/selective_caller.ts",
                "import { Alpha } from './barrel1';\nexport const x = Alpha;\n",
            ),
            // Namespace caller (`import * as all`) pulls ALL 4 re-exports -> MUST exceed cone budget!
            (
                "src/namespace_caller.ts",
                "import * as all from './barrel1';\nexport const y = all.Alpha;\n",
            ),
            // Caller of wildcard barrel pulls ALL 4 -> MUST exceed cone budget!
            (
                "src/wildcard_caller.ts",
                "import { A } from './wildcard_barrel';\nexport const z = A;\n",
            ),
            // Auto-generated schema file with `any` skips `js/ts-escape-hatch`, but NOT `eval()`!
            (
                "src/gen_schema.ts",
                "/** Automatically generated — DO NOT EDIT */\nexport type X = any;\nexport const bad = eval('1');\n",
            ),
        ],
    );

    let mut engine = Engine::new();
    engine.register_plugin(Box::new(JsPlugin::new()));
    let report = engine.run(&dir, &RunOptions::default()).expect("run");

    let cone_diags: Vec<&str> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "core/context-cone-bloat")
        .map(|d| d.file.as_str())
        .collect();

    // 1. Pure explicit barrel `barrel1.ts` and its selective caller are CLEAN!
    assert!(
        !cone_diags.contains(&"src/barrel1.ts"),
        "pure explicit barrel should not trigger cone bloat: {cone_diags:?}"
    );
    assert!(
        !cone_diags.contains(&"src/selective_caller.ts"),
        "selective named import pulled unrelated barrel modules: {cone_diags:?}"
    );

    // 2. Namespace import (`import * as all`) and wildcard barrel (`export *`) STILL trigger bloat!
    assert!(
        cone_diags.contains(&"src/namespace_caller.ts"),
        "namespace import of barrel should stay conservative: {cone_diags:?}"
    );
    assert!(
        cone_diags.contains(&"src/wildcard_barrel.ts"),
        "wildcard barrel must still trigger cone bloat: {cone_diags:?}"
    );

    // 3. Generated file skips `js/ts-escape-hatch` (`any`) while still catching `js/dynamic-code-or-eval`!
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "js/ts-escape-hatch" && d.file == "src/gen_schema.ts")
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "js/dynamic-code-or-eval" && d.file == "src/gen_schema.ts")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn fragmented_micro_module_exempts_package_json_subpath_exports_and_high_fan_in_contracts() {
    let dir = make_temp_js(
        "js_fragmented_micro_module",
        &[
            (
                "package.json",
                r#"{
  "name": "@acme/sdk",
  "type": "module",
  "exports": {
    ".": "./dist/esm/index.js",
    "./stdio": {
      "import": { "types": "./dist/esm/stdio.d.mts", "default": "./dist/esm/stdio.mjs" },
      "require": { "types": "./dist/cjs/stdio.d.cts", "default": "./dist/cjs/stdio.cjs" }
    }
  }
}"#,
            ),
            ("src/index.ts", "export { runStdio } from './stdio.js';\nexport { runApp } from './app.js';\n"),
            // Public package.json `./stdio` export target: tiny & only 1 internal importer, MUST BE EXEMPT!
            ("src/stdio.ts", "export function runStdio(): number { return 1; }\n"),
            // Tiny single-caller internal micro-helper: MUST BE FLAGGED!
            ("src/tinyHelper.ts", "export function helperOne(x: number): number { return x + 1; }\n"),
            // Tiny shared contract imported by 3 callers: MUST BE EXEMPT!
            ("src/sharedContract.ts", "export interface SharedId { readonly id: string; }\n"),
            (
                "src/app.ts",
                "import { helperOne } from './tinyHelper.js';\nimport type { SharedId } from './sharedContract.js';\nexport function runApp(s: SharedId): number { return helperOne(s.id.length); }\n",
            ),
            ("src/caller2.ts", "import type { SharedId } from './sharedContract.js';\nexport const c2 = (s: SharedId) => s.id;\n"),
            ("src/caller3.ts", "import type { SharedId } from './sharedContract.js';\nexport const c3 = (s: SharedId) => s.id;\n"),
        ],
    );

    let mut engine = Engine::new();
    engine.register_plugin(Box::new(JsPlugin::new()));
    let report = engine.run(&dir, &RunOptions::default()).expect("run");

    let micro_files: Vec<&str> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "core/fragmented-micro-module")
        .map(|d| d.file.as_str())
        .collect();

    assert!(
        micro_files.contains(&"src/tinyHelper.ts"),
        "expected tiny single-caller internal helper to be flagged: {micro_files:?}"
    );
    assert!(
        !micro_files.contains(&"src/stdio.ts"),
        "package.json exports subpath target must be exempt: {micro_files:?}"
    );
    assert!(
        !micro_files.contains(&"src/sharedContract.ts"),
        "shared contract with fan_in >= 3 must be exempt: {micro_files:?}"
    );
    assert!(
        !micro_files.contains(&"src/index.ts"),
        "pure explicit barrel / package root must be exempt: {micro_files:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dynamic_sql_allows_static_condition_arrays_with_bind_indices_and_catches_unsafe_pushes() {
    let dir = make_temp_js(
        "js_sql_condition_array",
        &[
            ("package.json", r#"{"name": "db-app", "type": "module"}"#),
            (
                "src/repo.ts",
                r#"
export async function safeSearch(db: { query: (sql: string, params: unknown[]) => Promise<void> }, tenantId: string, status?: string, q?: string) {
  const params: unknown[] = [tenantId];
  const conditions = ['tenant_id = $1'];
  if (status) {
    params.push(status);
    conditions.push(`status = $${params.length}`);
  }
  if (q) {
    params.push(`%${q}%`);
    conditions.push(`title ILIKE $${params.length}`);
  }
  await db.query(`SELECT id, title FROM tasks WHERE ${conditions.join(' AND ')} ORDER BY id ASC`, params);
}

export async function unsafeSearch(db: { query: (sql: string, params: unknown[]) => Promise<void> }, tenantId: string, rawCol: string) {
  const conditions = ['tenant_id = $1'];
  conditions.push(`${rawCol} = $2`);
  await db.query(`SELECT id FROM tasks WHERE ${conditions.join(' AND ')}`, [tenantId, 1]);
}
"#,
            ),
        ],
    );

    let mut engine = Engine::new();
    engine.register_plugin(Box::new(JsPlugin::new()));
    let report = engine.run(&dir, &RunOptions::default()).expect("run");

    let sql_diags: Vec<&str> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "js/dynamic-sql-interpolation")
        .filter_map(|d| d.evidence.as_deref())
        .collect();

    assert_eq!(
        sql_diags,
        vec!["in_fn=unsafeSearch"],
        "expected safeSearch clean and unsafeSearch flagged, got: {sql_diags:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}
