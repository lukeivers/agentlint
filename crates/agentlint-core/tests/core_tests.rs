#![forbid(unsafe_code)]

use agentlint_core::baseline::BaselineFile;
use agentlint_core::diagnostic::{Diagnostic, Pillar, RuleMeta, Severity};
use agentlint_core::graph::WorkspaceContext;
use agentlint_core::ir::{
    CallFact, FileFacts, ImportFact, PackageManifest, SymbolRefFact, estimate_tokens,
    is_generated_source,
};
use agentlint_core::plugin::LanguagePlugin;
use agentlint_core::walk::WalkedFile;
use agentlint_core::{Engine, RunOptions};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static CORE_TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn make_temp_ws(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let id = CORE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "agentlint_core_test_{name}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    for (rel, content) in files {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create temp dirs");
        }
        fs::write(&p, content).expect("write temp file");
    }
    dir
}

/// Minimal synthetic language plugin exercising `agentlint-core`'s public `LanguagePlugin` API.
/// Supports simple directives in `.toy` files:
/// - `import ./rel.toy`
/// - `call foo`
/// - `ref Bar`
/// - `WARN_HERE` (emits `toy/sample-warn`)
/// - `PARSE_FAIL` (sets `parse_error`)
struct ToyPlugin;

impl LanguagePlugin for ToyPlugin {
    fn id(&self) -> &'static str {
        "toy"
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["tlang"]
    }
    fn display_name(&self) -> &'static str {
        "Toy"
    }
    fn extensions(&self) -> &'static [&'static str] {
        &["toy"]
    }
    fn rules(&self) -> Vec<RuleMeta> {
        vec![RuleMeta {
            id: "toy/sample-warn".into(),
            language: "toy".into(),
            pillar: Pillar::Invariant,
            default_severity: Severity::Warning,
            summary: "Sample toy warning.".into(),
            why_agents_care: "Used to test core engine pipelines.".into(),
        }]
    }
    fn discover_packages(
        &self,
        _root: &Path,
        walked: &[WalkedFile],
    ) -> Result<Vec<PackageManifest>, String> {
        let mut pkgs = Vec::new();
        for wf in walked {
            if wf.file_name == "toy.toml" {
                let root_dir = wf
                    .rel_path
                    .rsplit_once('/')
                    .map(|(dir, _)| dir.to_string())
                    .unwrap_or_default();
                let name = if root_dir.is_empty() {
                    "toy-root".to_string()
                } else {
                    root_dir.replace('/', "-")
                };
                pkgs.push(PackageManifest {
                    name,
                    manifest_path: wf.rel_path.clone(),
                    root_dir,
                    language: "toy".into(),
                    entry_file: None,
                    exported_entries: Vec::new(),
                    internal_deps: Vec::new(),
                    external_deps: Vec::new(),
                });
            }
        }
        Ok(pkgs)
    }
    fn extract_file(
        &self,
        _root: &Path,
        rel_path: &str,
        source: &str,
        package: Option<&str>,
        is_test_file: bool,
    ) -> FileFacts {
        let mut imports = Vec::new();
        let mut calls = Vec::new();
        let mut symbol_refs = Vec::new();
        let mut pending = Vec::new();
        let mut parse_error = None;
        let mut test_line_ranges = Vec::new();

        for (idx, line) in source.lines().enumerate() {
            let line_no = idx + 1;
            let t = line.trim();
            if t == "TEST_LINE" {
                test_line_ranges.push((line_no + 1, line_no + 1));
            }
            if let Some(target) = t.strip_prefix("import ") {
                imports.push(ImportFact {
                    raw_path: target.trim().to_string(),
                    target_package: None,
                    target_segments: Vec::new(),
                    imported_symbols: Vec::new(),
                    is_wildcard: false,
                    is_reexport: false,
                    is_private_import: false,
                    line: line_no,
                    in_test: is_test_file,
                });
            }
            if let Some(name) = t.strip_prefix("call ") {
                let n = name.trim().to_string();
                calls.push(CallFact {
                    callee_name: n.clone(),
                    full_path: n,
                    in_test: is_test_file,
                    enclosing_fn: None,
                    line: line_no,
                });
            }
            if let Some(name) = t.strip_prefix("ref ") {
                let n = name.trim().to_string();
                symbol_refs.push(SymbolRefFact {
                    name: n.clone(),
                    full_path: n,
                    in_test: is_test_file,
                    line: line_no,
                });
            }
            if t.contains("WARN_HERE") && !is_test_file {
                pending.push(Diagnostic {
                    rule_id: "toy/sample-warn".into(),
                    language: "toy".into(),
                    pillar: Pillar::Invariant,
                    severity: Severity::Warning,
                    file: rel_path.to_string(),
                    line: line_no,
                    symbol: Some("WARN_HERE".into()),
                    message: "Found WARN_HERE.".into(),
                    why_agents_care: "Test diagnostic.".into(),
                    remediation: "Remove WARN_HERE.".into(),
                    evidence: None,
                });
            }
            if t.contains("PARSE_FAIL") {
                parse_error = Some("synthetic parse failure".into());
            }
        }

        let lines = source.lines().count();
        let tokens = estimate_tokens(source);
        FileFacts {
            rel_path: rel_path.to_string(),
            package: package.map(str::to_string),
            module_segments: Vec::new(),
            language: "toy".into(),
            is_test_file,
            is_generated: is_generated_source(source, "toy"),
            is_entrypoint: false,
            is_lib_root: false,
            is_lean_module: false,
            total_lines: lines,
            prod_lines: if is_test_file { 0 } else { lines },
            total_tokens: tokens,
            prod_tokens: if is_test_file { 0 } else { tokens },
            test_tokens: if is_test_file { tokens } else { 0 },
            first_line: source.lines().next().unwrap_or("").to_string(),
            inline_suppressions: Vec::new(),
            test_line_ranges,
            enums: Vec::new(),
            structs: Vec::new(),
            traits: Vec::new(),
            impls: Vec::new(),
            trait_uses: Vec::new(),
            functions: Vec::new(),
            imports,
            reexports: Vec::new(),
            calls,
            symbol_refs,
            wildcard_matches: Vec::new(),
            swallowed_calls: Vec::new(),
            custom_facts: Vec::new(),
            pending_diagnostics: pending,
            parse_error,
        }
    }
    fn run_rules(&self, _ctx: &WorkspaceContext<'_>, _file: &FileFacts) -> Vec<Diagnostic> {
        Vec::new()
    }
    fn audit_configs(&self, _root: &Path, _ctx: &WorkspaceContext<'_>) -> Vec<Diagnostic> {
        Vec::new()
    }
}

fn toy_engine() -> Engine {
    let mut e = Engine::new();
    e.register_plugin(Box::new(ToyPlugin));
    e
}

#[test]
fn config_fails_closed_on_unknown_fields_bad_globs_unknown_rules_and_cycles() {
    let e = toy_engine();

    // 1. Typo in config key (`forbid_home_path` missing `s`)
    let dir1 = make_temp_ws(
        "cfg_typo",
        &[
            ("agentlint.toml", "[invariants]\nforbid_home_path = true\n"),
            ("a.toy", "ok\n"),
        ],
    );
    assert!(e.run(&dir1, &RunOptions::default()).is_err());

    // 2. Malformed glob in invariant
    let dir2 = make_temp_ws(
        "cfg_bad_glob",
        &[
            (
                "agentlint.toml",
                "[[invariants.required_header]]\nglob = \"[\"\ncontains = \"x\"\nreason = \"r\"\n",
            ),
            ("a.toy", "ok\n"),
        ],
    );
    assert!(e.run(&dir2, &RunOptions::default()).is_err());

    // 3. Unknown rule ID in `[rules]`
    let dir3 = make_temp_ws(
        "cfg_bad_rule",
        &[
            ("agentlint.toml", "[rules]\n\"toy/nonexistent\" = \"off\"\n"),
            ("a.toy", "ok\n"),
        ],
    );
    assert!(e.run(&dir3, &RunOptions::default()).is_err());

    // 4. Cyclic `extends`
    let dir4 = make_temp_ws(
        "cfg_cycle",
        &[
            ("agentlint.toml", "extends = \"b.toml\"\n"),
            ("b.toml", "extends = \"agentlint.toml\"\n"),
            ("a.toy", "ok\n"),
        ],
    );
    let err = e.run(&dir4, &RunOptions::default()).unwrap_err();
    assert!(err.contains("cyclic"), "expected cycle error, got: {err}");

    let _ = fs::remove_dir_all(&dir1);
    let _ = fs::remove_dir_all(&dir2);
    let _ = fs::remove_dir_all(&dir3);
    let _ = fs::remove_dir_all(&dir4);
}

#[test]
fn inline_suppressions_require_reasons_protect_invariants_and_flag_unused() {
    let dir = make_temp_ws(
        "suppressions",
        &[
            (
                "agentlint.toml",
                r#"
[[invariants.forbidden_pattern]]
name = "no-magic"
id = "custom/no-magic"
glob = "**/*.toy"
regex = "MAGIC_\\d+"
reason = "No magic constants."
"#,
            ),
            (
                "src/a.toy",
                r#"// agentlint-ignore[toy/sample-warn]: intentional fixture line
WARN_HERE
// agentlint-ignore[toy/sample-warn]
WARN_HERE
// agentlint-ignore[toy/sample-warn]: stale comment on clean line
clean_code
// agentlint-ignore[custom/no-magic]: trying to bypass invariant
MAGIC_42
"#,
            ),
        ],
    );

    let report = toy_engine()
        .run(&dir, &RunOptions::default())
        .expect("run");

    // Line 2 was validly suppressed!
    assert_eq!(report.suppressed_count, 1);
    // Line 4 was NOT suppressed (missing reason) -> both toy/sample-warn AND unjustified-suppression!
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "toy/sample-warn" && d.line == 4)
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "core/unjustified-suppression" && d.line == 3)
    );
    // Line 5 was unused!
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "core/unused-suppression" && d.line == 5)
    );
    // Line 8 declared invariant could NOT be suppressed inline (allow_inline_ignore defaults to false)!
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "custom/no-magic" && d.line == 8)
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "core/unjustified-suppression" && d.line == 7)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn overrides_extends_and_ratchet_baseline_handle_line_shifts_and_new_occurrences() {
    let dir = make_temp_ws(
        "overrides_baseline",
        &[
            (
                "base.toml",
                "[rules]\n\"toy/sample-warn\" = \"error\"\n",
            ),
            (
                "agentlint.toml",
                r#"
extends = "base.toml"

[[overrides]]
files = ["legacy/**"]
rules = { "toy/sample-warn" = "off" }
"#,
            ),
            ("legacy/old.toy", "WARN_HERE\n"),
            ("src/live.toy", "WARN_HERE\n"),
        ],
    );

    let report1 = toy_engine().run(&dir, &RunOptions::default()).expect("run1");
    // `legacy/old.toy` suppressed by [[overrides]]; `src/live.toy` escalated to Error via base.toml!
    assert_eq!(report1.diagnostics.len(), 1);
    assert_eq!(report1.diagnostics[0].file, "src/live.toy");
    assert_eq!(report1.diagnostics[0].severity, Severity::Error);

    // Snapshot baseline
    let bl = BaselineFile::from_diagnostics(&report1.diagnostics);
    let bl_path = dir.join(".agentlint-baseline.json");
    fs::write(&bl_path, bl.to_json_pretty().unwrap()).unwrap();

    // Insert blank lines above existing WARN_HERE -> baseline STILL absorbs it (0 new findings)!
    fs::write(dir.join("src/live.toy"), "\n\n\nWARN_HERE\n").unwrap();
    let opts = RunOptions {
        baseline_path: Some(bl_path.clone()),
        ..Default::default()
    };
    let report2 = toy_engine().run(&dir, &opts).expect("run2");
    assert_eq!(report2.diagnostics.len(), 0);
    assert_eq!(report2.baselined_count, 1);

    // Add a SECOND WARN_HERE in the same file -> multiplicity ratchet catches the new one!
    fs::write(dir.join("src/live.toy"), "\n\n\nWARN_HERE\nWARN_HERE\n").unwrap();
    let report3 = toy_engine().run(&dir, &opts).expect("run3");
    assert_eq!(report3.diagnostics.len(), 1);
    assert_eq!(report3.baselined_count, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn only_selectors_normalize_all_path_spellings_and_fail_closed_on_bad_paths() {
    let dir = make_temp_ws(
        "only_paths",
        &[("src/sub/a.toy", "WARN_HERE\n"), ("other/b.toy", "WARN_HERE\n")],
    );
    let e = toy_engine();

    for sel in ["src/sub", "./src/sub", "src/sub/", "src/sub/a.toy"] {
        let r = e
            .run(
                &dir,
                &RunOptions {
                    only_paths: vec![sel.into()],
                    ..Default::default()
                },
            )
            .expect("valid --only");
        assert_eq!(r.diagnostics.len(), 1, "selector `{sel}` should match 1 finding");
        assert_eq!(r.diagnostics[0].file, "src/sub/a.toy");
    }

    // `.` matches everything!
    let all = e
        .run(
            &dir,
            &RunOptions {
                only_paths: vec![".".into()],
                ..Default::default()
            },
        )
        .expect("dot selector");
    assert_eq!(all.diagnostics.len(), 2);

    // Missing path fails closed!
    assert!(
        e.run(
            &dir,
            &RunOptions {
                only_paths: vec!["does/not/exist".into()],
                ..Default::default()
            }
        )
        .is_err()
    );

    // Unknown language fails closed, while valid alias (`tlang`) works!
    assert!(
        e.run(
            &dir,
            &RunOptions {
                only_languages: vec!["boguslang".into()],
                ..Default::default()
            }
        )
        .is_err()
    );
    let via_alias = e
        .run(
            &dir,
            &RunOptions {
                only_languages: vec!["tlang".into()],
                ..Default::default()
            },
        )
        .expect("alias works");
    assert_eq!(via_alias.diagnostics.len(), 2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn parse_errors_utf8_errors_and_oversized_files_fail_closed() {
    let dir = make_temp_ws(
        "parse_fail_closed",
        &[
            ("agentlint.toml", "[thresholds]\nmax_file_bytes = 64\n"),
            ("broken.toy", "PARSE_FAIL\n"),
            ("huge.toy", &"x".repeat(200)),
        ],
    );
    fs::write(dir.join("invalid_utf8.toy"), [0xffu8, 0xfe, 0x00]).unwrap();

    let report = toy_engine().run(&dir, &RunOptions::default()).expect("run");
    let parse_files: Vec<&str> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "core/parse-error")
        .map(|d| d.file.as_str())
        .collect();
    assert!(parse_files.contains(&"broken.toy"), "missing parse error: {parse_files:?}");
    assert!(parse_files.contains(&"huge.toy"), "missing size limit error: {parse_files:?}");
    assert!(parse_files.contains(&"invalid_utf8.toy"), "missing utf8 error: {parse_files:?}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn context_cone_never_drops_warnings_for_under_budget_hubs_or_cycles_and_ignores_tests() {
    // Chain: leaf -> hub -> d1, d2, d3, d4 (hub cone = 4, leaf cone = 5; limit = 4)
    // Plus 2-cycle: cyc1 <-> cyc2 both reaching d1..d4 (cone = 5 each; limit = 4)
    // Plus prod file importing test file -> test target must NOT count!
    let dir = make_temp_ws(
        "cone_attribution",
        &[
            (
                "agentlint.toml",
                "[thresholds]\nmax_context_cone_files = 4\nmax_context_cone_tokens = 999999\n",
            ),
            ("src/d1.toy", "ok\n"),
            ("src/d2.toy", "ok\n"),
            ("src/d3.toy", "ok\n"),
            ("src/d4.toy", "ok\n"),
            (
                "src/hub.toy",
                "import ./d1.toy\nimport ./d2.toy\nimport ./d3.toy\nimport ./d4.toy\n",
            ),
            ("src/leaf.toy", "import ./hub.toy\n"),
            (
                "src/cyc1.toy",
                "import ./cyc2.toy\nimport ./d1.toy\nimport ./d2.toy\nimport ./d3.toy\nimport ./d4.toy\n",
            ),
            (
                "src/cyc2.toy",
                "import ./cyc1.toy\nimport ./d1.toy\nimport ./d2.toy\nimport ./d3.toy\nimport ./d4.toy\n",
            ),
            ("src/prod_to_test.toy", "import ../tests/helper.toy\n"),
            ("tests/helper.toy", "import ../src/hub.toy\n"),
        ],
    );

    let report = toy_engine().run(&dir, &RunOptions::default()).expect("run");
    let cone_files: Vec<&str> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "core/context-cone-bloat")
        .map(|d| d.file.as_str())
        .collect();

    // `leaf.toy` MUST be reported because `hub.toy` (4 files) is NOT over budget!
    assert!(
        cone_files.contains(&"src/leaf.toy"),
        "leaf.toy was wrongly suppressed by under-budget hub: {cone_files:?}"
    );
    // At least one of the cycle members MUST be reported (never mutually suppressed)!
    assert!(
        cone_files.contains(&"src/cyc1.toy") || cone_files.contains(&"src/cyc2.toy"),
        "cycle members mutually suppressed each other: {cone_files:?}"
    );
    // `prod_to_test.toy` must NOT pull `tests/helper.toy` into its production cone!
    assert!(!cone_files.contains(&"src/prod_to_test.toy"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn home_paths_authority_mandatory_pair_and_literal_separator_globs_are_exact() {
    let user_leak = concat!("const P = \"/", "Users", "/alice/secret\";");
    let win_leak = concat!("const W = \"C:\\\\", "Users", "\\\\bob\\\\file\";");
    let dir = make_temp_ws(
        "invariants_exact",
        &[
            (
                "agentlint.toml",
                r##"
[invariants]
forbid_home_paths = true

[[invariants.authority]]
name = "token-owner"
symbol = "Token"
allow_in = ["src/owner.toy"]
reason = "Only owner may reference Token."

[[invariants.mandatory_pair]]
name = "pair-distinct"
trigger = "register_plugin"
require_in_file = ["register"]
reason = "Must call distinct `register`."

[[invariants.forbidden_pattern]]
name = "rust-attr-not-comment"
glob = "*.toy"
literal = "#[allow(dead_code)]"
reason = "Attributes are not comments; single-star glob must not match nested dirs."
"##,
            ),
            (
                "root.toy",
                "#[allow(dead_code)]\n",
            ),
            (
                "src/app.toy",
                &format!(
                    "import '../pages/home/Hero'\n{user_leak}\n{win_leak}\ncall TokenStream\nref Token\ncall register_plugin\n#[allow(dead_code)]\n"
                ),
            ),
            ("src/owner.toy", "ref Token\n"),
        ],
    );

    let report = toy_engine().run(&dir, &RunOptions::default()).expect("run");

    // Home path leaks: ONLY lines 2 & 3 in src/app.toy — NOT `../pages/home/Hero` on line 1!
    let home_lines: Vec<usize> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "invariant/home-path-leak")
        .map(|d| d.line)
        .collect();
    assert_eq!(home_lines, vec![2, 3], "unexpected home leak lines: {home_lines:?}");

    // Authority: catches `ref Token` on line 5 in src/app.toy, does NOT flag `TokenStream` on line 4 or `src/owner.toy`!
    let auth: Vec<(&str, usize)> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "invariant/single-owner-authority")
        .map(|d| (d.file.as_str(), d.line))
        .collect();
    assert_eq!(auth, vec![("src/app.toy", 5)]);

    // Mandatory pair: `register_plugin` MUST NOT satisfy companion `register`!
    let pair: Vec<&str> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "invariant/mandatory-pair")
        .map(|d| d.file.as_str())
        .collect();
    assert_eq!(pair, vec!["src/app.toy"]);

    // Forbidden pattern with `glob = "*.toy"` matches `root.toy` (line 1) and does NOT cross `/` into `src/app.toy`!
    let pat: Vec<&str> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "invariant/forbidden-pattern")
        .map(|d| d.file.as_str())
        .collect();
    assert_eq!(pat, vec!["root.toy"]);

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn walker_skips_symlink_cycles_without_hanging() {
    use std::os::unix::fs::symlink;
    let dir = make_temp_ws("symlink_cycle", &[("src/a.toy", "WARN_HERE\n")]);
    symlink(&dir, dir.join("src/loop_to_root")).expect("create cyclic symlink");

    let report = toy_engine().run(&dir, &RunOptions::default()).expect("completes cleanly");
    assert_eq!(report.total_files, 1);
    assert_eq!(report.diagnostics.len(), 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn generated_file_detection_uses_leading_comment_headers_only_and_still_fails_closed() {
    let big_body = "x\n".repeat(900);
    let gen_src = format!("/*\n * This file is automatically generated.\n * DO NOT EDIT THIS FILE MANUALLY.\n */\n{big_body}");
    let handwritten_with_mid_comment = format!("ok\n// DO NOT EDIT\n{big_body}");
    let gen_with_parse_err = "// @generated by codegen\nPARSE_FAIL\n";
    let not_generated_header = format!("// not @generated\n{big_body}");

    let dir = make_temp_ws(
        "generated_headers",
        &[
            (
                "agentlint.toml",
                "[thresholds]\nmin_prod_tokens = 0\nmax_prod_lines = 800\n",
            ),
            ("src/spec.toy", &gen_src),
            ("src/handwritten.toy", &handwritten_with_mid_comment),
            ("src/broken_gen.toy", gen_with_parse_err),
            ("src/negated.toy", &not_generated_header),
        ],
    );

    let report = toy_engine().run(&dir, &RunOptions::default()).expect("run");

    // 1. Machine-generated file skips monolith structural budget...
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "core/module-token-monolith" && d.file == "src/spec.toy"),
        "generated file should skip monolith budget: {:#?}",
        report.diagnostics
    );
    // 2. ...but a broken generated file STILL fails closed on core/parse-error!
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "core/parse-error" && d.file == "src/broken_gen.toy"),
        "generated file must still fail closed on parse error"
    );
    // 3. Mid-file comment after code (`handwritten.toy`) and negated header (`not @generated`)
    //    MUST NOT be treated as generated!
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "core/module-token-monolith" && d.file == "src/handwritten.toy")
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "core/module-token-monolith" && d.file == "src/negated.toy")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn context_cone_warns_shared_hubs_and_downgrades_single_caller_pipeline_stages_to_info() {
    let dir = make_temp_ws(
        "cone_shared_hub_vs_single_caller",
        &[
            (
                "agentlint.toml",
                "[thresholds]\nmax_context_cone_files = 3\nmax_context_cone_tokens = 999999\n",
            ),
            ("src/d1.toy", "ok\n"),
            ("src/d2.toy", "ok\n"),
            ("src/d3.toy", "ok\n"),
            ("src/d4.toy", "ok\n"),
            // Shared multi-caller hub (imported by caller_a AND caller_b -> domain_fan_in == 2 -> Warning)
            (
                "src/shared_hub.toy",
                "import ./d1.toy\nimport ./d2.toy\nimport ./d3.toy\nimport ./d4.toy\n",
            ),
            ("src/caller_a.toy", "import ./shared_hub.toy\n"),
            ("src/caller_b.toy", "import ./shared_hub.toy\n"),
            // Single-caller pipeline stage (imported ONLY by solo_caller -> domain_fan_in == 1 -> Info)
            (
                "src/solo_stage.toy",
                "import ./d1.toy\nimport ./d2.toy\nimport ./d3.toy\nimport ./d4.toy\n",
            ),
            ("src/solo_caller.toy", "import ./solo_stage.toy\n"),
        ],
    );

    let report = toy_engine().run(&dir, &RunOptions::default()).expect("run");

    let shared = report
        .diagnostics
        .iter()
        .find(|d| d.rule_id == "core/context-cone-bloat" && d.file == "src/shared_hub.toy")
        .expect("expected cone diagnostic on multi-caller shared_hub.toy");
    assert_eq!(shared.severity, Severity::Warning);

    let solo = report
        .diagnostics
        .iter()
        .find(|d| d.rule_id == "core/context-cone-bloat" && d.file == "src/solo_stage.toy")
        .expect("expected cone diagnostic on single-caller solo_stage.toy");
    assert_eq!(solo.severity, Severity::Info);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn fragmented_micro_module_flags_low_reuse_helpers_and_respects_floor_and_fan_in() {
    let big_module = "x\n".repeat(1200);
    let dir = make_temp_ws(
        "fragmented_micro_module_core",
        &[
            ("toy.toml", ""),
            ("src/solo_leaf.toy", "ok\n"),
            ("src/dual_leaf.toy", "ok\n"),
            ("src/shared_contract.toy", "ok\n"),
            ("src/cohesive_module.toy", &big_module),
            (
                "src/owner_a.toy",
                "import ./solo_leaf.toy\nimport ./dual_leaf.toy\nimport ./shared_contract.toy\nimport ./cohesive_module.toy\n",
            ),
            (
                "src/owner_b.toy",
                "import ./dual_leaf.toy\nimport ./shared_contract.toy\n",
            ),
            ("src/owner_c.toy", "import ./shared_contract.toy\n"),
        ],
    );

    let report = toy_engine().run(&dir, &RunOptions::default()).expect("run");
    let flagged: Vec<&str> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "core/fragmented-micro-module")
        .map(|d| d.file.as_str())
        .collect();

    assert!(
        flagged.contains(&"src/solo_leaf.toy"),
        "1-importer tiny file should trigger fragmented-micro-module: {flagged:?}"
    );
    assert!(
        flagged.contains(&"src/dual_leaf.toy"),
        "2-importer tiny file should trigger fragmented-micro-module: {flagged:?}"
    );
    assert!(
        !flagged.contains(&"src/shared_contract.toy"),
        "3-importer shared contract must be exempt: {flagged:?}"
    );
    assert!(
        !flagged.contains(&"src/cohesive_module.toy"),
        "module above min_prod_tokens floor must be exempt: {flagged:?}"
    );

    // Setting `min_prod_tokens = 0` cleanly disables the rule.
    fs::write(
        dir.join("agentlint.toml"),
        "[thresholds]\nmin_prod_tokens = 0\n",
    )
    .expect("write config");
    let disabled = toy_engine().run(&dir, &RunOptions::default()).expect("run disabled");
    assert!(
        !disabled
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "core/fragmented-micro-module"),
        "min_prod_tokens = 0 should disable fragmented-micro-module"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn striped_tarjan_scc_context_cones_are_exact_across_multiple_stripes_and_cycles() {
    // 1,100 files spans > 1 bitset stripe (STRIPE_BITS = 1024), verifying multi-stripe reduction,
    // exact reachability on chains + cycles, and hub inheritance without O(N*E) blowup.
    let mut owned: Vec<(String, String)> = vec![(
        "agentlint.toml".into(),
        "[thresholds]\nmax_context_cone_files = 500\nmax_context_cone_tokens = 9999999\nmin_prod_tokens = 0\n"
            .into(),
    )];
    // Chain of 1,098 nodes: n_0 -> n_1 -> ... -> n_1097, plus a 3-node cycle at the bottom
    for i in 0..1097 {
        owned.push((
            format!("src/n_{i:04}.toy"),
            format!("import ./n_{:04}.toy\ncall step\n", i + 1),
        ));
    }
    owned.push((
        "src/n_1097.toy".into(),
        "import ./cyc_a.toy\ncall step\n".into(),
    ));
    owned.push(("src/cyc_a.toy".into(), "import ./cyc_b.toy\n".into()));
    owned.push(("src/cyc_b.toy".into(), "import ./cyc_a.toy\n".into()));

    let borrowed: Vec<(&str, &str)> = owned.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let dir = make_temp_ws("multi_stripe_scc", &borrowed);

    let report = toy_engine()
        .run(&dir, &RunOptions::default())
        .expect("run multi-stripe SCC test");

    // `n_0000` reaches all 1,099 other files (1,097 chain nodes + 2 cycle nodes) across 2 stripes!
    // Because n_0000 inherits from n_0001 -> ... -> n_0598 (first file with reachable_files = 501),
    // the reported root-cause cone bottleneck must be `src/n_0598.toy` with exactly 501 reachable files!
    let cone_diag = report
        .diagnostics
        .iter()
        .find(|d| d.rule_id == "core/context-cone-bloat")
        .expect("expected root-cause context-cone-bloat diagnostic");
    assert_eq!(cone_diag.file, "src/n_0598.toy", "diag={cone_diag:#?}");
    assert!(
        cone_diag.message.contains("spans 501 files"),
        "expected exact 501 reachable files across multi-stripe DAG+cycle, got: {}",
        cone_diag.message
    );

    let _ = fs::remove_dir_all(&dir);
}
