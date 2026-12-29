#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static CLI_TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_agentlint")
}

fn make_temp_dir(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let id = CLI_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "agentlint_cli_test_{name}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create root dir");
    for (rel, content) in files {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create temp dirs");
        }
        fs::write(&p, content).expect("write temp file");
    }
    dir
}

#[test]
fn rules_json_lists_core_and_rust_rules() {
    let out = Command::new(bin())
        .args(["rules", "--json"])
        .output()
        .expect("run agentlint rules --json");
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let parsed: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("valid JSON rules output");
    let arr = parsed.as_array().expect("rules array");
    assert!(arr.len() >= 55, "expected >= 55 registered rules, got {}", arr.len());
    assert!(arr.iter().any(|r| r["language"] == "core"));
    assert!(arr.iter().any(|r| r["language"] == "rust"));
    assert!(arr.iter().any(|r| r["language"] == "lean"));
}

#[test]
fn check_exits_0_on_clean_repo_and_2_on_error_and_emits_valid_sarif() {
    let clean = make_temp_dir(
        "clean",
        &[
            (
                "Cargo.toml",
                "[workspace]\nresolver = \"2\"\nmembers = [\"crates/demo\"]\n[workspace.lints.rust]\nunsafe_code = \"forbid\"\n",
            ),
            (
                "crates/demo/Cargo.toml",
                "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "crates/demo/src/lib.rs",
                "#![forbid(unsafe_code)]\npub fn add(a: u64, b: u64) -> Option<u64> { a.checked_add(b) }\n",
            ),
        ],
    );

    let ok_out = Command::new(bin())
        .args(["check", clean.to_str().unwrap(), "--fail-on", "warning"])
        .output()
        .expect("run check on clean repo");
    assert_eq!(ok_out.status.code(), Some(0));

    let bad = make_temp_dir(
        "bad",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"bad\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "src/lib.rs",
                "#![forbid(unsafe_code)]\npub fn bad_nan(x: &mut f32) { if !x.is_finite() { *x *= 0.0; } }\n",
            ),
        ],
    );

    let fail_out = Command::new(bin())
        .args(["check", bad.to_str().unwrap(), "--fail-on", "error", "--format", "agent"])
        .output()
        .expect("run check on bad repo");
    assert_eq!(fail_out.status.code(), Some(2));
    let json: serde_json::Value =
        serde_json::from_slice(&fail_out.stdout).expect("valid agent JSON");
    assert_eq!(json["error_count"], 1);

    let sarif_out = Command::new(bin())
        .args(["audit", bad.to_str().unwrap(), "--format", "sarif"])
        .output()
        .expect("run audit --format sarif");
    assert!(sarif_out.status.success());
    let sarif: serde_json::Value =
        serde_json::from_slice(&sarif_out.stdout).expect("valid SARIF JSON");
    assert_eq!(sarif["version"], "2.1.0");
    assert!(!sarif["runs"][0]["results"].as_array().unwrap().is_empty());

    let _ = fs::remove_dir_all(&clean);
    let _ = fs::remove_dir_all(&bad);
}

#[test]
fn init_writes_starter_config_and_refuses_overwrite_without_force() {
    let dir = make_temp_dir(
        "init_cmd",
        &[(
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )],
    );

    let first = Command::new(bin())
        .args(["init", dir.to_str().unwrap(), "--write"])
        .output()
        .expect("run init --write");
    assert!(first.status.success());
    assert!(dir.join("agentlint.toml").is_file());

    let second = Command::new(bin())
        .args(["init", dir.to_str().unwrap(), "--write"])
        .output()
        .expect("run init --write without force");
    assert!(!second.status.success(), "should refuse overwrite without --force");

    let third = Command::new(bin())
        .args(["init", dir.to_str().unwrap(), "--write", "--force"])
        .output()
        .expect("run init --write --force");
    assert!(third.status.success());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_usage_errors_exit_1_explain_works_and_baselines_ratchet_cleanly() {
    // 1. Clap usage error MUST exit 1 (NOT 2, which is reserved for lint findings!)
    let bad_arg = Command::new(bin())
        .args(["check", "--fail-on", "typo"])
        .output()
        .expect("run bad arg");
    assert_eq!(bad_arg.status.code(), Some(1));

    // 2. `explain` prints rule docs and fails with exit 1 on unknown rule
    let explain_ok = Command::new(bin())
        .args(["explain", "rust/nan-mul-zero-sanitizer"])
        .output()
        .expect("run explain");
    assert_eq!(explain_ok.status.code(), Some(0));
    let out_s = String::from_utf8_lossy(&explain_ok.stdout);
    assert!(out_s.contains("Why Agents Care"));

    let explain_bad = Command::new(bin())
        .args(["explain", "rust/no-such-rule"])
        .output()
        .expect("run explain bad");
    assert_eq!(explain_bad.status.code(), Some(1));

    // 3. Unknown `--lang` exits 1, while alias `--lang typescript` works!
    let dir = make_temp_dir(
        "cli_features",
        &[
            ("src/a b.ts", "export function f(x: any) { return x; }\n"),
            ("src/clean.ts", "export function ok(x: number) { return x + 1; }\n"),
        ],
    );
    let bad_lang = Command::new(bin())
        .args(["check", dir.to_str().unwrap(), "--lang", "cobol"])
        .output()
        .expect("run bad lang");
    assert_eq!(bad_lang.status.code(), Some(1));

    // Single-file mode (`agentlint check <dir>/src/a b.ts`) + SARIF percent-encoding!
    let sarif_out = Command::new(bin())
        .args([
            "audit",
            dir.join("src/a b.ts").to_str().unwrap(),
            "--lang",
            "typescript",
            "--format",
            "sarif",
        ])
        .output()
        .expect("run single-file sarif");
    assert_eq!(sarif_out.status.code(), Some(0));
    let sarif: serde_json::Value = serde_json::from_slice(&sarif_out.stdout).expect("sarif json");
    let uri = sarif["runs"][0]["results"][0]["locations"][0]["physicalLocation"]["artifactLocation"]
        ["uri"]
        .as_str()
        .unwrap();
    assert!(uri.contains("%20"), "expected percent-encoded space in SARIF URI, got: {uri}");
    assert!(
        !sarif["runs"][0]["tool"]["driver"]["rules"]
            .as_array()
            .unwrap()
            .is_empty(),
        "SARIF rules metadata missing"
    );

    // 4. `--write-baseline` + `--baseline` ratchet!
    let bl = dir.join(".agentlint-baseline.json");
    let write_bl = Command::new(bin())
        .args([
            "check",
            dir.to_str().unwrap(),
            "--write-baseline",
            bl.to_str().unwrap(),
        ])
        .output()
        .expect("write baseline");
    assert_eq!(write_bl.status.code(), Some(0));
    assert!(bl.is_file());

    let check_bl = Command::new(bin())
        .args([
            "check",
            dir.to_str().unwrap(),
            "--baseline",
            bl.to_str().unwrap(),
        ])
        .output()
        .expect("check with baseline");
    assert_eq!(check_bl.status.code(), Some(0), "baselined findings should pass");

    // 5. `--select` / `--ignore` CLI filtering
    let ignored = Command::new(bin())
        .args([
            "check",
            dir.to_str().unwrap(),
            "--ignore",
            "js/ts-escape-hatch",
        ])
        .output()
        .expect("check with --ignore");
    assert_eq!(ignored.status.code(), Some(0));

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn init_refuses_dangling_symlinks_even_with_force() {
    use std::os::unix::fs::symlink;
    let dir = make_temp_dir("symlink_init", &[]);
    let outside = dir.join("should_not_be_created.toml");
    symlink(&outside, dir.join("agentlint.toml")).expect("create dangling symlink");

    let r1 = Command::new(bin())
        .args(["init", dir.to_str().unwrap(), "--write"])
        .output()
        .expect("init --write on dangling symlink");
    assert_eq!(r1.status.code(), Some(1));
    assert!(!outside.exists(), "dangling symlink target must NOT be created!");

    let r2 = Command::new(bin())
        .args(["init", dir.to_str().unwrap(), "--write", "--force"])
        .output()
        .expect("init --write --force on dangling symlink");
    assert_eq!(r2.status.code(), Some(1));
    assert!(!outside.exists(), "--force must also refuse symlinks!");

    let _ = fs::remove_dir_all(&dir);
}
