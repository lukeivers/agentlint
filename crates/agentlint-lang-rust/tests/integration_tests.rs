#![forbid(unsafe_code)]

use agentlint_core::{Engine, RunOptions};
use agentlint_lang_rust::RustPlugin;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn make_temp_workspace(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "agentlint_test_{name}_{}_{}",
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

fn run_engine(dir: &PathBuf) -> agentlint_core::report::AuditReport {
    let mut engine = Engine::new();
    engine.register_plugin(Box::new(RustPlugin::new()));
    engine
        .run(dir, &RunOptions::default())
        .expect("engine run succeeds")
}

#[test]
fn catches_wildcard_match_on_workspace_enum_but_ignores_std_and_non_exhaustive() {
    let dir = make_temp_workspace(
        "wildcard_enum",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "src/lib.rs",
                r#"#![forbid(unsafe_code)]

pub enum Term {
    Var(u32),
    Lam(Box<Term>),
    App(Box<Term>, Box<Term>),
}

#[non_exhaustive]
pub enum Externalish {
    A,
    B,
}

pub fn norm(t: &Term) -> u32 {
    match t {
        Term::Var(v) => *v,
        _ => 0,
    }
}

pub fn handle_ext(e: &Externalish) -> u32 {
    match e {
        Externalish::A => 1,
        _ => 2,
    }
}

pub fn handle_byte(b: u8) -> u32 {
    match b {
        b'a' => 1,
        _ => 0,
    }
}
"#,
            ),
        ],
    );

    let report = run_engine(&dir);
    let hits: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "rust/wildcard-match-workspace-enum")
        .collect();
    assert_eq!(hits.len(), 1, "expected exactly 1 hit, got: {hits:#?}");
    assert_eq!(hits[0].symbol.as_deref(), Some("Term"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn catches_codec_elision_nan_mul_zero_swallowed_result_and_release_debug_assert() {
    let dir = make_temp_workspace(
        "safety_suite",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"ledger\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "src/ledger.rs",
                r#"#![forbid(unsafe_code)]
use std::fs;

pub struct Checkpoint {
    pub epoch: u64,
    pub balance: u128,
}

pub fn encode_checkpoint(cp: &Checkpoint) -> u64 {
    let Checkpoint { epoch, .. } = cp;
    *epoch
}

pub fn sanitize_grad(g: &mut f32) {
    if !g.is_finite() {
        *g *= 0.0;
    }
}

pub fn save_state(path: &str, tmp: &str) -> std::io::Result<()> {
    let f = fs::File::create(tmp)?;
    let _ = f.sync_all();
    fs::rename(tmp, path)?;
    debug_assert!(1 == 1);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_code_is_exempt() {
        let _ = fs::remove_dir_all("/tmp/nonexistent");
        debug_assert!(true);
    }
}
"#,
            ),
        ],
    );

    let report = run_engine(&dir);
    let ids: Vec<&str> = report.diagnostics.iter().map(|d| d.rule_id.as_str()).collect();
    assert!(ids.contains(&"rust/codec-field-elision"), "missing codec elision: {ids:?}");
    assert!(ids.contains(&"rust/nan-mul-zero-sanitizer"), "missing nan*0: {ids:?}");
    assert!(ids.contains(&"rust/swallowed-critical-result"), "missing swallowed result: {ids:?}");
    assert!(ids.contains(&"rust/release-vanishing-invariant"), "missing debug_assert: {ids:?}");

    // Ensure inline #[cfg(test)] remove_dir_all did NOT trigger atomic-write-hygiene.
    let remove_hits: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "rust/atomic-write-hygiene" && d.message.contains("remove_dir_all"))
        .collect();
    assert!(remove_hits.is_empty(), "test remove_dir_all should be ignored: {remove_hits:#?}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn catches_declared_invariants_and_dead_safety_helper_and_clones() {
    let dir = make_temp_workspace(
        "declared_invariants",
        &[
            (
                "Cargo.toml",
                "[workspace]\nresolver = \"2\"\nmembers = [\"crates/a\", \"crates/b\"]\n",
            ),
            (
                "agentlint.toml",
                r##"
[thresholds]
min_clone_ast_nodes = 15

[invariants]
forbid_home_paths = true

[[invariants.required_header]]
glob = "crates/**/*.rs"
line = 1
contains = "#![forbid(unsafe_code)]"
reason = "No unsafe."

[[invariants.boundary]]
name = "a-no-b"
from = ["crates/a/**"]
forbid_packages = ["b"]
reason = "Crate a cannot depend on b."

[[invariants.authority]]
name = "sealed-token"
symbol = "SecretToken"
allow_in = ["crates/b/src/auth.rs"]
reason = "Only auth.rs may mint SecretToken."

[[invariants.mandatory_pair]]
name = "rehydrate-load"
trigger = "from_bytes"
require_in_file = ["rehydrate_cache"]
reason = "Must rehydrate cache after from_bytes."
"##,
            ),
            (
                "crates/a/Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nb = { path = \"../b\" }\n",
            ),
            (
                "crates/a/src/lib.rs",
                r#"// missing forbid unsafe on line 1!
use b::SecretToken;

pub fn load_thing(bytes: &[u8]) {
    let _t = SecretToken::mint();
    let _x = from_bytes(bytes);
}

fn from_bytes(_b: &[u8]) -> u64 { 0 }

pub fn claim_hash(x: u64, y: u64) -> u64 {
    let mut acc = x.saturating_add(17);
    for i in 0..8 {
        acc = acc.saturating_add(y ^ i);
    }
    acc
}

fn clear_stale_lock() -> bool { true }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_tests_call_recovery() {
        assert!(clear_stale_lock());
    }
}
"#,
            ),
            (
                "crates/b/Cargo.toml",
                "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "crates/b/src/lib.rs",
                r#"#![forbid(unsafe_code)]
pub mod auth;
pub use auth::*;

pub fn claim_hash_copy(x: u64, y: u64) -> u64 {
    let mut acc = x.saturating_add(17);
    for i in 0..8 {
        acc = acc.saturating_add(y ^ i);
    }
    acc
}
"#,
            ),
            (
                "crates/b/src/auth.rs",
                "#![forbid(unsafe_code)]\npub struct SecretToken;\nimpl SecretToken { pub fn mint() -> Self { Self } }\n",
            ),
        ],
    );

    let report = run_engine(&dir);
    let ids: Vec<&str> = report.diagnostics.iter().map(|d| d.rule_id.as_str()).collect();
    assert!(ids.contains(&"invariant/required-header"), "missing required-header: {ids:?}");
    assert!(ids.contains(&"invariant/dependency-boundary"), "missing boundary: {ids:?}");
    assert!(ids.contains(&"invariant/single-owner-authority"), "missing authority: {ids:?}");
    assert!(ids.contains(&"invariant/mandatory-pair"), "missing mandatory-pair: {ids:?}");
    assert!(ids.contains(&"core/dead-safety-helper"), "missing dead-safety-helper: {ids:?}");
    assert!(ids.contains(&"core/grep-hostile-reexport"), "missing glob reexport: {ids:?}");
    assert!(ids.contains(&"core/duplicate-invariant-helper"), "missing clone detector: {ids:?}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn hostile_clippy_and_rustfmt_configs_are_flagged() {
    let dir = make_temp_workspace(
        "hostile_configs",
        &[
            (
                "Cargo.toml",
                r#"[package]
name = "human_app"
version = "0.1.0"
edition = "2024"

[lints.clippy]
pedantic = "deny"
"#,
            ),
            ("clippy.toml", "too-many-lines-threshold = 30\n"),
            ("rustfmt.toml", "max_width = 72\n"),
            ("src/lib.rs", "#![forbid(unsafe_code)]\npub fn ok() -> u32 { 1 }\n"),
        ],
    );

    let report = run_engine(&dir);
    let ids: Vec<&str> = report.diagnostics.iter().map(|d| d.rule_id.as_str()).collect();
    assert!(ids.contains(&"rust/hostile-clippy-config"), "missing hostile clippy: {ids:?}");
    assert!(ids.contains(&"rust/hostile-rustfmt-config"), "missing hostile rustfmt: {ids:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn precision_guards_prevent_false_positives_on_drop_prng_capped_deser_and_typed_err() {
    let dir = make_temp_workspace(
        "precision_guards",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"clean_store\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "src/lock.rs",
                r#"#![forbid(unsafe_code)]
use std::fs;
use std::path::PathBuf;

pub enum LockErr {
    AlreadyExists,
    Io(String),
}

pub struct Guard(PathBuf);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn publish_lock() -> Result<(), LockErr> {
    Ok(())
}

pub fn acquire() -> Result<(), LockErr> {
    match publish_lock() {
        Ok(()) => return Ok(()),
        Err(LockErr::AlreadyExists) => {}
        Err(LockErr::Io(e)) => return Err(LockErr::Io(e)),
    }
    Ok(())
}

pub fn next_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    state.wrapping_mul(0xbf58_476d_1ce4_e5b9)
}

pub fn decode_checked(src: &[u8]) -> Result<Vec<u8>, &'static str> {
    const MAX_CAP: usize = 1024;
    if src.len() < 4 {
        return Err("short");
    }
    let n = u32::from_le_bytes([src[0], src[1], src[2], src[3]]) as usize;
    if n > MAX_CAP {
        return Err("too big");
    }
    let mut out = Vec::with_capacity(n);
    out.extend_from_slice(&src[4..]);
    Ok(out)
}

pub fn nan_positive_guard_and_unrelated_var(loss: f32, lr: &mut f32, g: &mut f32) {
    if !loss.is_finite() {
        *lr *= 0.0;
    }
    if g.is_finite() {
        *g *= 0.0;
    }
}

fn private_callback(x: u32) -> u32 {
    x + 1
}

pub fn uses_higher_order_callback(xs: &[u32]) -> Vec<u32> {
    xs.iter().copied().map(private_callback).collect()
}

pub fn propagate_with_try() -> Result<(), LockErr> {
    let _ = publish_lock()?;
    let mut v = vec![1u32, 2];
    let _ = v.pop();
    Ok(())
}

pub fn string_literals_do_not_trigger_nan_rule(s: &str) -> bool {
    if s.contains("is_finite") {
        return s.contains("* 0.0");
    }
    false
}
"#,
            ),
            (
                "src/other.rs",
                "#![forbid(unsafe_code)]\npub struct Stack;\nimpl Stack { pub fn pop(&mut self) -> Result<u32, ()> { Ok(1) } }\n",
            ),
        ],
    );

    let report = run_engine(&dir);
    let unexpected: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| {
            matches!(
                d.rule_id.as_str(),
                "rust/swallowed-critical-result"
                    | "rust/narrowing-cast-or-wrapping"
                    | "rust/unbounded-deser-alloc"
                    | "rust/nan-mul-zero-sanitizer"
                    | "core/dead-safety-helper"
            )
        })
        .collect();
    assert!(
        unexpected.is_empty(),
        "expected 0 false positives on clean code, got: {unexpected:#?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adversarial_regression_suite_for_cfg_bounds_swallows_nan_self_wildcard_and_meta_rules() {
    let dir = make_temp_workspace(
        "adversarial_rust",
        &[
            (
                "Cargo.toml",
                "[workspace]\nresolver = \"2\"\nmembers = [\"crates/app\", \"crates/legacy\"]\n[workspace.lints.rust]\nunsafe_code = \"forbid\"\n",
            ),
            (
                "agentlint.toml",
                r#"
[[invariants.boundary]]
name = "no-legacy-renamed-or-target"
from = ["crates/app/src/**"]
forbid_packages = ["legacy"]
reason = "App must not depend on legacy even under target cfg or alias."

[[invariants.authority]]
name = "only-vault-mints"
symbol = "VerifiedCommit"
allow_in = ["crates/legacy/**"]
reason = "Only vault may construct VerifiedCommit."
"#,
            ),
            (
                "crates/legacy/Cargo.toml",
                "[package]\nname = \"legacy\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "crates/legacy/src/lib.rs",
                "#![forbid(unsafe_code)]\npub struct VerifiedCommit { pub id: u64 }\n",
            ),
            (
                "crates/app/Cargo.toml",
                r#"[package]
name = "app"
version = "0.1.0"
edition = "2024"

[target.'cfg(unix)'.dependencies]
alias_leg = { package = "legacy", path = "../legacy" }
"#,
            ),
            (
                "crates/app/src/config.rs",
                "#![forbid(unsafe_code)]\npub const LIMIT: usize = 8;\n",
            ),
            (
                "crates/app/src/main.rs",
                "#![forbid(unsafe_code)]\nfn main() {}\n",
            ),
            (
                "crates/app/src/lib.rs",
                r#"#![forbid(unsafe_code)]
mod config;
use config::LIMIT;
use std::fs;
use std::path::Path;

pub enum State {
    Init,
    Running,
    Done,
}

impl State {
    pub fn label(&self) -> u32 {
        match self {
            Self::Init => 1,
            other => 0,
        }
    }
}

// `cfg(feature = "latest")` and `cfg(any(test, feature = "x"))` are PRODUCTION code — MUST NOT be skipped!
#[cfg(feature = "latest")]
pub fn latest_nan(x: &mut f32) {
    if x.is_finite() {
        *x = 1.0;
    } else {
        *x *= 0.0;
    }
}

#[cfg(any(test, feature = "x"))]
pub fn swallow_variants(f: &fs::File) {
    f.sync_all().ok();
    let _: std::io::Result<()> = f.sync_data();
    match f.sync_all() {
        Ok(()) => {}
        Err(_) => (),
    }
    if let Err(_) = f.sync_all() {}
}

// Lower-bound guard (`n < 1`) does NOT upper-bound `n`! Also test `vec![0u8; n]` and `reserve(n)`!
pub fn decode_unbounded_cases(src: &[u8]) -> Result<Vec<u8>, &'static str> {
    if src.len() < 4 {
        return Err("short");
    }
    let n = u32::from_le_bytes([src[0], src[1], src[2], src[3]]) as usize;
    if n < 1 {
        return Err("zero");
    }
    let mut a = Vec::with_capacity(n);
    a.reserve(n);
    let b = vec![0u8; n];
    Ok(if b.len() > LIMIT { a } else { b })
}

// Meta-rules from our own adversarial reviews: symlink-unsafe walk & TOCTOU exists-then-write!
pub fn bad_walk(dir: &Path) {
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                bad_walk(&p);
            }
        }
    }
}

pub fn bad_no_overwrite(target: &Path) -> std::io::Result<()> {
    if target.exists() {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "exists"));
    }
    fs::write(target, "hi")
}

// Struct-literal authority bypass MUST be caught!
pub fn mint_bypass() -> alias_leg::VerifiedCommit {
    alias_leg::VerifiedCommit { id: 1 }
}

// `#[tokio::test]` outside `#[cfg(test)]` MUST be treated as test code!
#[tokio::test]
async fn async_test_is_exempt() {
    let _ = fs::remove_dir_all("/tmp/none");
}
"#,
            ),
        ],
    );

    let report = run_engine(&dir);

    // 1. Local crate-root `use config::LIMIT` resolved -> `crates/app/src/lib.rs` cone >= 1!
    let lib_hs = report
        .hotspots
        .iter()
        .find(|h| h.file == "crates/app/src/lib.rs")
        .expect("lib.rs hotspot");
    assert!(
        lib_hs.context_cone_files >= 1,
        "local Rust `use config::LIMIT` failed to resolve! hotspot={lib_hs:#?}"
    );

    // 2. Target-cfg renamed Cargo dep caught by boundary!
    assert!(
        report.diagnostics.iter().any(|d| {
            d.rule_id == "invariant/dependency-boundary"
                && d.file == "crates/app/Cargo.toml"
                && d.symbol.as_deref() == Some("legacy")
        }),
        "target-cfg renamed dependency missed: {:#?}",
        report.diagnostics
    );

    // 3. Struct literal `VerifiedCommit { id: 1 }` caught by single-owner-authority!
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "invariant/single-owner-authority" && d.symbol.as_deref() == Some("VerifiedCommit")),
        "struct literal authority bypass missed!"
    );

    // 4. `Self::Init` + `other => 0` caught as `rust/wildcard-match-workspace-enum` on `State`!
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "rust/wildcard-match-workspace-enum" && d.symbol.as_deref() == Some("State")),
        "Self:: wildcard match missed!"
    );

    // 5. `#[cfg(feature = "latest")]` else-branch NaN * 0.0 caught!
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "rust/nan-mul-zero-sanitizer"),
        "cfg(feature=latest) else-branch NaN bug missed!"
    );

    // 6. All 4 swallow forms inside `cfg(any(test, feature = "x"))` caught!
    let swallow_count = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "rust/swallowed-critical-result")
        .count();
    assert_eq!(
        swallow_count, 4,
        "expected all 4 swallow forms (.ok();, let _: T, Err(_) => (), if let Err(_) = {{}}), got {swallow_count}"
    );

    // 7. Lower-bound-only guard did NOT suppress `with_capacity(n)`, `reserve(n)`, `vec![0u8; n]` (all 3 caught)!
    let deser_count = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "rust/unbounded-deser-alloc")
        .count();
    assert_eq!(deser_count, 3, "expected 3 unbounded allocs, got {deser_count}");

    // 8. New meta-rules from our adversarial self-audit fired!
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "rust/symlink-unsafe-dir-walk")
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "rust/toctou-exists-then-write")
    );

    // 9. `#[tokio::test]` remove_dir_all was properly exempted!
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "rust/atomic-write-hygiene" && d.message.contains("remove_dir_all"))
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rust_binary_root_selective_pub_use_and_non_cargo_demo_files_are_scoped_cleanly() {
    let dir = make_temp_workspace(
        "rust_binary_and_selective_barrel",
        &[
            (
                "agentlint.toml",
                "[thresholds]\nmax_context_cone_files = 2\nmax_context_cone_tokens = 100000\n",
            ),
            (
                "Cargo.toml",
                "[package]\nname = \"mybin\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[[bin]]\nname = \"mybin\"\npath = \"src/main.rs\"\n",
            ),
            ("src/types.rs", "pub struct Small(pub u32);\n"),
            ("src/heavy1.rs", "pub fn h1() -> u32 { 1 }\n"),
            ("src/heavy2.rs", "pub fn h2() -> u32 { 2 }\n"),
            ("src/heavy3.rs", "pub fn h3() -> u32 { 3 }\n"),
            // Pure explicit `pub use` barrel mod.rs
            (
                "src/facade/mod.rs",
                "pub use crate::types::Small;\npub use crate::heavy1::h1;\npub use crate::heavy2::h2;\npub use crate::heavy3::h3;\n",
            ),
            // Selective caller only imports `Small` via `facade::Small` -> 1 file (<= 2 -> CLEAN!)
            (
                "src/caller.rs",
                "use crate::facade::Small;\npub fn make() -> Small { Small(1) }\n",
            ),
            // Top-level subcommand called ONLY by src/main.rs (domain_fan_in == 0 -> Info, NOT Warning!)
            (
                "src/cmd.rs",
                "use crate::heavy1::h1;\nuse crate::heavy2::h2;\nuse crate::heavy3::h3;\npub fn run() -> u32 { h1() + h2() + h3() }\n",
            ),
            // Binary entrypoint wires everything together -> exempt!
            (
                "src/main.rs",
                "mod types;\nmod heavy1;\nmod heavy2;\nmod heavy3;\nmod facade;\nmod caller;\nmod cmd;\nuse crate::caller::make;\nuse crate::cmd::run;\nfn main() { let _ = (make(), run()); }\n",
            ),
            // Unrelated demo snippet under `etc/` must NOT attach phantom edges to `src/main.rs`!
            (
                "etc/demo/main.rs",
                "use crate::something;\nfn main() {}\n",
            ),
        ],
    );

    let report = run_engine(&dir);

    // 1. `src/main.rs` is exempt (zero domain_fan_in because `etc/demo/main.rs` is NOT part of `mybin`).
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "core/context-cone-bloat" && d.file == "src/main.rs"),
        "src/main.rs wrongly flagged for cone bloat: {:#?}",
        report.diagnostics
    );

    // 2. `src/caller.rs` using selective `crate::facade::Small` only pulls `src/types.rs` (CLEAN!).
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "core/context-cone-bloat" && d.file == "src/caller.rs"),
        "selective Rust pub use pulled unrelated heavy modules: {:#?}",
        report.diagnostics
    );

    // 3. `src/cmd.rs` (domain_fan_in == 0, called only from `src/main.rs`) reports `Info`, NOT `Warning`!
    let cmd_diag = report
        .diagnostics
        .iter()
        .find(|d| d.rule_id == "core/context-cone-bloat" && d.file == "src/cmd.rs")
        .expect("expected Info cone diagnostic on top-level subcommand src/cmd.rs");
    assert_eq!(cmd_diag.severity, agentlint_core::diagnostic::Severity::Info);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rust_fragmented_micro_module_catches_inline_macro_paths_and_split_inherent_impls() {
    let dir = make_temp_workspace(
        "rust_micro_modules",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"microdemo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "src/main.rs",
                "mod features;\nmod handlers;\nmod machine;\nmod utils;\nfn main() { let _ = crate::utils::tiny_inline::fix(); let _ = features::all(); }\n",
            ),
            (
                "src/machine.rs",
                "pub struct Machine { pub state: u32 }\nimpl Machine { pub fn new() -> Self { Self { state: 0 } } }\n",
            ),
            // Pure mod.rs directory index: MUST BE EXEMPT!
            ("src/handlers/mod.rs", "pub mod split_shard;\n"),
            // Tiny split inherent `impl Machine` shard: MUST BE FLAGGED (Case B)!
            (
                "src/handlers/split_shard.rs",
                "use crate::machine::Machine;\nimpl Machine { pub fn step(&mut self) { self.state += 1; } }\n",
            ),
            // Tiny child feature called inside `vec![...]`: MUST BE FLAGGED via macro path extraction!
            (
                "src/features/mod.rs",
                "pub mod tiny_feat;\npub fn all() -> Vec<u32> { vec![tiny_feat::make()] }\n",
            ),
            ("src/features/tiny_feat.rs", "pub fn make() -> u32 { 42 }\n"),
            // Pure mod.rs directory index + tiny helper called via inline `crate::utils::tiny_inline::fix()`!
            ("src/utils/mod.rs", "pub mod tiny_inline;\n"),
            ("src/utils/tiny_inline.rs", "pub fn fix() -> u32 { 7 }\n"),
        ],
    );

    let report = run_engine(&dir);
    let micro_files: Vec<&str> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "core/fragmented-micro-module")
        .map(|d| d.file.as_str())
        .collect();

    assert!(
        micro_files.contains(&"src/handlers/split_shard.rs"),
        "expected split inherent impl shard to be flagged: {micro_files:?}"
    );
    assert!(
        micro_files.contains(&"src/features/tiny_feat.rs"),
        "expected macro-called child micro-module to be flagged: {micro_files:?}"
    );
    assert!(
        micro_files.contains(&"src/utils/tiny_inline.rs"),
        "expected inline crate:: path micro-module to be flagged: {micro_files:?}"
    );
    assert!(
        !micro_files.contains(&"src/handlers/mod.rs") && !micro_files.contains(&"src/utils/mod.rs"),
        "pure mod.rs directory indices must be exempt: {micro_files:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}
