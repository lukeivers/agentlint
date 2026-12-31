#![forbid(unsafe_code)]

use agentlint_core::diagnostic::Severity;
use agentlint_core::{Engine, RunOptions};
use agentlint_lang_lean::LeanPlugin;
use agentlint_lang_lean::lexer::{CommentKind, TokenKind, lex_lean};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static LEAN_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn make_temp_ws(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let id = LEAN_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "agentlint_lean_test_{name}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create root dir");
    for (rel, content) in files {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&p, content).expect("write temp file");
    }
    dir
}

fn lean_engine() -> Engine {
    let mut e = Engine::new();
    e.register_plugin(Box::new(LeanPlugin::new()));
    e
}

#[test]
fn lexer_handles_nested_comments_strings_primes_guillemets_and_fails_closed() {
    let src = r##"/- outer /- nested /- deep -/ still outer -/ end -/
/-- doc comment with sorry -/
/-! module doc with native_decide -/
/--/
def f' (x' : Nat) (h'' : x' = x') : String :=
  let c1 := '"'
  let c2 := '\''
  let c3 := '\n'
  let c4 := '\x41'
  let c5 := '\u03b1'
  let s1 := s!"sorry {toString "admit"} {x'}"
  let s2 := r#"-- not a comment sorry "#
  let «sorry» := 1
  let img := g '' s
  let d := (f + g)'
  let α₁ := `sorry
  let ax := ``Lean.ofReduceBool
  s1
"##;
    let res = lex_lean(src);
    assert!(res.errors.is_empty(), "unexpected lex errors: {:?}", res.errors);
    assert_eq!(res.comments.len(), 4);
    assert_eq!(res.comments[0].kind, CommentKind::Block);
    assert_eq!(res.comments[1].kind, CommentKind::DocBlock);
    assert_eq!(res.comments[2].kind, CommentKind::ModDoc);
    assert_eq!(res.comments[3].kind, CommentKind::Block);

    let idents: Vec<&str> = res
        .tokens
        .iter()
        .filter(|t| t.kind == TokenKind::Ident)
        .map(|t| t.text(src))
        .collect();
    assert!(idents.contains(&"f'"));
    assert!(idents.contains(&"x'"));
    assert!(idents.contains(&"h''"));
    assert!(idents.contains(&"α₁"));

    let chars: Vec<&str> = res
        .tokens
        .iter()
        .filter(|t| t.kind == TokenKind::CharLit)
        .map(|t| t.text(src))
        .collect();
    assert_eq!(chars, vec!["'\"'", "'\\''", "'\\n'", "'\\x41'", "'\\u03b1'"]);

    let guils: Vec<&str> = res
        .tokens
        .iter()
        .filter(|t| t.kind == TokenKind::GuillemetIdent)
        .map(|t| t.ident_name(src))
        .collect();
    assert_eq!(guils, vec!["sorry"]);

    // Fail-closed lexical errors
    let bad_comment = lex_lean("/- outer /- inner -/ unclosed");
    assert_eq!(bad_comment.errors.len(), 1);
    let bad_str = lex_lean("def s := \"unterminated");
    assert_eq!(bad_str.errors.len(), 1);
}

#[test]
fn catches_escape_hatches_axioms_kernel_bypasses_and_partial_defs_with_zero_false_positives() {
    let dir = make_temp_ws(
        "soundness_rules",
        &[
            (
                "lakefile.toml",
                "name = \"Demo\"\n[leanOptions]\nautoImplicit = false\n[[lean_lib]]\nname = \"Demo\"\n",
            ),
            ("lean-toolchain", "leanprover/lean4:v4.36.0\n"),
            (
                "Demo/Bad.lean",
                r#"axiom unsound_ax : False

theorem hole_term : True := sorry

theorem hole_tactic : True := by
  admit

theorem bypass_native : 1 + 1 = 2 := by
  native_decide

def bypass_reduce := Lean.ofReduceBool
def bypass_trust := Lean.trustCompiler

@[implemented_by fastAdd]
def specAdd (n : Nat) : Nat := n

@[extern "c_foo"]
opaque extFn : Nat → Nat

unsafe def unsafeFn (x : Nat) : Nat := x

partial def loopFn (n : Nat) : Nat := loopFn (n + 1)
"#,
            ),
            (
                "Demo/Clean.lean",
                r#"/- nested /- sorry admit native_decide axiom unsafe partial def -/ end -/
/-- doc: sorry, axiom, Lean.ofReduceBool, @[extern] -/
/-! module doc: sorry -/

structure Holder where
  «sorry» : Nat
  native_decide : Bool

def safePrimes (x' : Nat) (h'' : x' = x') (admit : Bool) : Bool :=
  let s1 := "sorry admit native_decide"
  let s2 := s!"sorry {if admit then "admit" else "ok"}"
  let «sorry» := x'
  let «unsafe» := «sorry»
  let c := '"'
  let quoted1 := `sorry
  let quoted2 := ``Lean.ofReduceBool
  let quoted3 := `Lean.trustCompiler
  let sub : { n : Nat // n = n } := ⟨x', rfl⟩
  let _ := (s1, s2, «unsafe», c, quoted1, quoted2, quoted3, sub)
  admit

def accessField (r : Holder) : Nat × Bool := (r.sorry, r.native_decide)

theorem exactAdmitVar (admit : True) : True := by
  exact admit

def totalAdd (a b : Nat) : Nat := a + b
"#,
            ),
        ],
    );

    let report = lean_engine()
        .run(&dir, &RunOptions::default())
        .expect("run lean audit");

    let bad_diags: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.file == "Demo/Bad.lean")
        .collect();
    let count_rule = |id: &str| bad_diags.iter().filter(|d| d.rule_id == id).count();
    assert_eq!(count_rule("lean/custom-axiom"), 1, "bad_diags={bad_diags:#?}");
    assert_eq!(count_rule("lean/proof-escape-hatch"), 2, "bad_diags={bad_diags:#?}");
    assert_eq!(count_rule("lean/kernel-bypass"), 6, "bad_diags={bad_diags:#?}");
    assert_eq!(count_rule("lean/partial-definition"), 1, "bad_diags={bad_diags:#?}");

    let clean_diags: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.file == "Demo/Clean.lean")
        .collect();
    assert!(
        clean_diags.is_empty(),
        "expected 0 diagnostics on Clean.lean, got: {clean_diags:#?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn catches_mega_barrel_unscoped_options_opens_and_global_attributes_while_allowing_scoped_forms() {
    let dir = make_temp_ws(
        "locality_rules",
        &[
            (
                "lakefile.toml",
                "name = \"Loc\"\n[leanOptions]\nautoImplicit = false\n[[lean_lib]]\nname = \"Loc\"\n",
            ),
            ("lean-toolchain", "leanprover/lean4:v4.36.0\n"),
            (
                "Loc/Bad.lean",
                r#"import Mathlib
public import Batteries
meta import Aesop
import Init
import Std

set_option maxHeartbeats 400000
set_option linter.unusedVariables false
set_option autoImplicit true
set_option sorryAsError false

open Nat
open scoped BigOperators

attribute [simp] Nat.add_zero
attribute [ext] Prod
attribute [instance] instInhabitedNat
attribute [-simp] Nat.zero_add
"#,
            ),
            (
                "Loc/Clean.lean",
                r#"module

public import Mathlib.Data.Finset.Basic
private import Std.Data.HashMap
meta import Batteries.Data.List.Basic
public meta import Init.Core
import all Loc.Bad

@[expose] public section

set_option maxHeartbeats 400000 in
open Nat in
open scoped
  BigOperators in
@[simp]
theorem my_clean_thm (n : Nat) : n + 0 = n := by
  exact Nat.add_zero n

attribute [local simp] Nat.add_zero
attribute [scoped ext] Prod
attribute [simp] Nat.zero_add in
theorem scoped_attr_use : 0 + 1 = 1 := rfl
attribute [inline] my_clean_thm
"#,
            ),
        ],
    );

    let report = lean_engine()
        .run(&dir, &RunOptions::default())
        .expect("run locality audit");

    let bad: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.file == "Loc/Bad.lean")
        .collect();

    assert_eq!(
        bad.iter()
            .filter(|d| d.rule_id == "lean/mega-barrel-import")
            .count(),
        5,
        "bad={bad:#?}"
    );
    let set_opts: Vec<_> = bad
        .iter()
        .filter(|d| d.rule_id == "lean/unscoped-set-option")
        .collect();
    assert_eq!(set_opts.len(), 4);
    assert_eq!(
        set_opts
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count(),
        3,
        "linter.*, autoImplicit true, and sorryAsError false must elevate to Error"
    );
    assert_eq!(
        set_opts
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count(),
        1
    );
    assert_eq!(
        bad.iter()
            .filter(|d| d.rule_id == "lean/unscoped-open")
            .count(),
        2
    );
    assert_eq!(
        bad.iter()
            .filter(|d| d.rule_id == "lean/global-attribute-mutation")
            .count(),
        4
    );

    let clean: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.file == "Loc/Clean.lean")
        .collect();
    assert!(
        clean.is_empty(),
        "expected 0 diagnostics on Loc/Clean.lean, got: {clean:#?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tactic_analyzer_catches_non_terminal_simp_and_monolithic_blocks_accurately() {
    // Build a 90-line monolithic `by` block using harmless `have` steps
    let mut big_proof = String::from("theorem huge_proof (n : Nat) : n = n := by\n");
    for k in 0..85 {
        big_proof.push_str(&format!("  have h{k} : Nat := {k}\n"));
    }
    big_proof.push_str("  rfl\n");

    let tactic_src = format!(
        r#"theorem bad_seq (a b : Nat) (h : a = b) : a + 0 = b := by
  simp
  exact h

theorem bad_semicolon (a : Nat) : a + 0 = a := by
  simp; rfl

theorem bad_in_bullet (a b : Nat) (h1 : a = a) (h2 : b = b) : a + 0 = a ∧ b + 0 = b := by
  constructor
  · simp [Nat.add_zero]
    exact h1
  · simp

theorem bad_in_induction (n : Nat) : n + 0 = n := by
  induction n with
  | zero => simp
  | succ k ih =>
    simp [ih]
    rfl

theorem clean_terminal_and_only (a b : Nat) (h : a = b) : a + 0 = b := by
  have h0 : a + 0 = a := by
    simp
  simp only [h0]
  simp? [h]
  exact h

theorem clean_comb (b : Bool) : b = b := by
  cases b <;> simp

theorem clean_focus_braces (a : Nat) : a + 0 = a ∧ a = a := by
  constructor
  · simp
  · rfl

{big_proof}
"#
    );

    let dir = make_temp_ws(
        "tactic_rules",
        &[
            (
                "lakefile.toml",
                "name = \"Tac\"\n[leanOptions]\nautoImplicit = false\n[[lean_lib]]\nname = \"Tac\"\n",
            ),
            ("lean-toolchain", "leanprover/lean4:v4.36.0\n"),
            ("Tac/Proofs.lean", &tactic_src),
        ],
    );

    let report = lean_engine()
        .run(&dir, &RunOptions::default())
        .expect("run tactic audit");

    let nts: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "lean/non-terminal-simp")
        .collect();
    assert_eq!(nts.len(), 4, "expected exactly 4 non-terminal simps, got: {nts:#?}");
    assert!(nts.iter().all(|d| {
        matches!(
            d.symbol.as_deref(),
            Some("bad_seq" | "bad_semicolon" | "bad_in_bullet" | "bad_in_induction")
        )
    }));

    let mono: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.rule_id == "lean/monolithic-tactic-block")
        .collect();
    assert_eq!(mono.len(), 1, "expected 1 monolithic tactic block, got: {mono:#?}");
    assert_eq!(mono[0].symbol.as_deref(), Some("huge_proof"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audits_lakefile_toml_lakefile_lean_and_lean_toolchain_configs() {
    // 1. Bad lakefile.toml (no autoImplicit = false) + unpinned nightly toolchain
    let bad_toml = make_temp_ws(
        "cfg_bad_toml",
        &[
            ("lakefile.toml", "name = \"BadToml\"\n[[lean_lib]]\nname = \"BadToml\"\n"),
            ("lean-toolchain", "leanprover/lean4:nightly\n"),
            ("BadToml.lean", "def x : Nat := 1\n"),
        ],
    );
    let r1 = lean_engine().run(&bad_toml, &RunOptions::default()).unwrap();
    assert!(r1.diagnostics.iter().any(|d| d.rule_id == "lean/missing-auto-implicit-off"));
    assert!(r1.diagnostics.iter().any(|d| d.rule_id == "lean/unpinned-toolchain"));

    // 2. Bad lakefile.lean (no autoImplicit) + missing lean-toolchain (and `open Lake DSL` must NOT fire unscoped-open!)
    let bad_lean = make_temp_ws(
        "cfg_bad_lean",
        &[
            (
                "lakefile.lean",
                "import Lake\nopen Lake DSL\npackage «bad_lean» where\nlean_lib «BadLean» where\n",
            ),
            ("BadLean.lean", "def x : Nat := 1\n"),
        ],
    );
    let r2 = lean_engine().run(&bad_lean, &RunOptions::default()).unwrap();
    assert!(r2.diagnostics.iter().any(|d| d.rule_id == "lean/missing-auto-implicit-off"));
    assert!(r2.diagnostics.iter().any(|d| d.rule_id == "lean/unpinned-toolchain"));
    assert!(
        !r2.diagnostics.iter().any(|d| d.rule_id == "lean/unscoped-open"),
        "lakefile.lean `open Lake DSL` must not false-positive as unscoped-open"
    );

    // 3. Clean lakefile.lean with `⟨`autoImplicit, false⟩` and dated nightly toolchain
    let good_lean = make_temp_ws(
        "cfg_good_lean",
        &[
            (
                "lakefile.lean",
                r#"import Lake
open Lake DSL

package «good_lean» where
  leanOptions := #[
    ⟨`autoImplicit, false⟩
  ]

lean_lib «GoodLean» where
"#,
            ),
            ("lean-toolchain", "leanprover/lean4-nightly:nightly-2026-04-01\n"),
            ("GoodLean.lean", "def ok : Nat := 42\n"),
        ],
    );
    let r3 = lean_engine().run(&good_lean, &RunOptions::default()).unwrap();
    assert!(
        r3.diagnostics.is_empty(),
        "expected clean lakefile.lean project, got: {:#?}",
        r3.diagnostics
    );

    // 4. Clean lakefile.toml with `-DautoImplicit=false` via moreLeanArgs
    let good_args = make_temp_ws(
        "cfg_good_args",
        &[
            (
                "lakefile.toml",
                "name = \"GoodArgs\"\nmoreLeanArgs = [\"-DautoImplicit=false\"]\n[[lean_lib]]\nname = \"GoodArgs\"\n",
            ),
            ("lean-toolchain", "leanprover/lean4:v4.36.0\n"),
            ("GoodArgs.lean", "def ok : Nat := 1\n"),
        ],
    );
    let r4 = lean_engine().run(&good_args, &RunOptions::default()).unwrap();
    assert!(
        r4.diagnostics.is_empty(),
        "expected clean moreLeanArgs project, got: {:#?}",
        r4.diagnostics
    );

    let _ = fs::remove_dir_all(&bad_toml);
    let _ = fs::remove_dir_all(&bad_lean);
    let _ = fs::remove_dir_all(&good_lean);
    let _ = fs::remove_dir_all(&good_args);
}

#[test]
fn supports_lean_suppressions_generated_headers_and_fail_closed_parse_errors() {
    let dir = make_temp_ws(
        "suppress_gen_parse",
        &[
            (
                "lakefile.toml",
                "name = \"Sup\"\n[leanOptions]\nautoImplicit = false\n[[lean_lib]]\nname = \"Sup\"\n",
            ),
            ("lean-toolchain", "leanprover/lean4:v4.36.0\n"),
            (
                "Sup/Suppressed.lean",
                r#"-- agentlint-ignore[lean/proof-escape-hatch]: deliberate open benchmark stub
theorem open_stub : True := sorry

/- agentlint-ignore[lean/custom-axiom]: external interface axiom -/
axiom ext_interface : Prop

/-- agentlint-ignore[lean/proof-escape-hatch]: doc comments must NOT suppress -/
theorem unsuppressed_hole : True := sorry
"#,
            ),
            (
                "Sup/Generated.lean",
                "/- /- nested -/ @generated by theorem-gen -/\ntheorem gen_stub : True := sorry\n",
            ),
            (
                "Sup/NotGenerated.lean",
                "def realCode : Nat := 1\n-- @generated too late\ntheorem real_hole : True := sorry\n",
            ),
            ("Sup/Broken.lean", "def bad := /- unterminated comment\n"),
        ],
    );

    let report = lean_engine()
        .run(&dir, &RunOptions::default())
        .expect("run suppression/generated audit");

    assert_eq!(report.suppressed_count, 2, "diags={:#?}", report.diagnostics);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.file == "Sup/Suppressed.lean"
                && d.rule_id == "lean/proof-escape-hatch"
                && d.line == 8),
        "doc comment must NOT suppress sorry on line 8"
    );
    assert!(
        !report.diagnostics.iter().any(|d| d.file == "Sup/Generated.lean"),
        "nested `/- @generated -/` file must be skipped"
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.file == "Sup/NotGenerated.lean" && d.rule_id == "lean/proof-escape-hatch"),
        "`-- @generated` after first real code token must NOT suppress rules"
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.file == "Sup/Broken.lean" && d.rule_id == "core/parse-error"),
        "unterminated block comment must fail closed with core/parse-error"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn multi_package_lean_import_graph_context_cone_boundaries_and_data_table_clone_precision() {
    let dir = make_temp_ws(
        "multi_pkg_graph",
        &[
            (
                "agentlint.toml",
                r#"[thresholds]
min_prod_tokens = 0
max_context_cone_files = 2
max_context_cone_tokens = 60000

[[invariants.boundary]]
name = "app-cannot-import-secret"
from = ["packages/app/**"]
forbid_packages = ["secret-pkg"]
reason = "App must not depend on internal secret package."
"#,
            ),
            (
                "packages/core/lakefile.toml",
                "name = \"core-pkg\"\nsrcDir = \"src\"\n[leanOptions]\nautoImplicit = false\n[[lean_lib]]\nname = \"CoreLib\"\n",
            ),
            ("packages/core/lean-toolchain", "leanprover/lean4:v4.36.0\n"),
            (
                "packages/core/src/CoreLib/Leaf.lean",
                "def leafVal : Nat := 1\ndef tableA : List Nat := [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22]\n",
            ),
            (
                "packages/core/src/CoreLib/Mid.lean",
                "import CoreLib.Leaf\ndef midVal : Nat := leafVal + 1\ndef tableB : List Nat := [91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 112]\n",
            ),
            (
                "packages/core/src/CoreLib/Top.lean",
                "import CoreLib.Mid\ndef topVal : Nat := midVal + 1\n",
            ),
            (
                "packages/secret/lakefile.toml",
                "name = \"secret-pkg\"\n[leanOptions]\nautoImplicit = false\n[[lean_lib]]\nname = \"SecretLib\"\n",
            ),
            ("packages/secret/lean-toolchain", "leanprover/lean4:v4.36.0\n"),
            (
                "packages/secret/SecretLib/Internal.lean",
                "def secretVal : Nat := 7\n",
            ),
            (
                "packages/app/lakefile.lean",
                r#"import Lake
open Lake DSL

package «app-pkg» where
  leanOptions := #[⟨`autoImplicit, false⟩]

require «core-pkg» from "../core"

lean_lib «AppLib» where
"#,
            ),
            ("packages/app/lean-toolchain", "leanprover/lean4:v4.36.0\n"),
            (
                "packages/app/AppLib.lean",
                "import CoreLib.Top\nimport SecretLib.Internal\nimport Mathlib.Data.Nat.Basic\ndef appVal : Nat := topVal + secretVal\n",
            ),
        ],
    );

    let report = lean_engine()
        .run(&dir, &RunOptions::default())
        .expect("run multi-package lean workspace");

    // 1. Exact cross-package import resolution feeds `core/context-cone-bloat` (AppLib -> Top -> Mid -> Leaf + Internal = 4 files > max 2)
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.file == "packages/app/AppLib.lean"
                && d.rule_id == "core/context-cone-bloat"),
        "expected context-cone-bloat on AppLib.lean, got: {:#?}",
        report.diagnostics
    );

    // 2. `[[invariants.boundary]]` catches `import SecretLib.Internal` by resolving its owning package `secret-pkg`!
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.file == "packages/app/AppLib.lean"
                && d.rule_id == "invariant/dependency-boundary"),
        "expected boundary violation on AppLib.lean, got: {:#?}",
        report.diagnostics
    );

    // 3. Distinct numeric data tables (`tableA` vs `tableB`) must NOT false-positive as structural clones!
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "core/duplicate-invariant-helper"),
        "numeric data tables must not trigger duplicate-invariant-helper: {:#?}",
        report.diagnostics
    );

    // 4. Single-file mode on a nested `.lean` file auto-detects `lakefile.toml` root cleanly!
    let single = lean_engine()
        .run(
            &dir.join("packages/core/src/CoreLib/Leaf.lean"),
            &RunOptions::default(),
        )
        .expect("single-file lean mode");
    assert!(
        single.diagnostics.is_empty(),
        "expected clean single-file check, got: {:#?}",
        single.diagnostics
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn catches_megascale_lean_rules_and_enforces_module_private_import_isolation() {
    let mut files: Vec<(String, String)> = vec![
        (
            "lakefile.toml".into(),
            r#"name = "Mega"
weakLeanArgs = ["-j4"]

[[lean_lib]]
name = "SafeArr"
roots = ["Mega"]
leanOptions = [{name = "autoImplicit", value = false}, {name = "maxHeartbeats", value = 4000000}]

[[lean_lib]]
name = "BadSub"
roots = ["BadSub"]
leanOptions = [{name = "autoImplicit", value = true}, {name = "linter.all", value = false}]
"#
            .into(),
        ),
        ("lean-toolchain".into(), "leanprover/lean4:v4.34.1\n".into()),
    ];

    // 105 leaf files to trigger high-cone `missing-module-encapsulation` + `import-fanout-assembly`
    let mut hub_imports = String::new();
    let mut priv_mod_imports = String::from("module\n\n");
    let mut pub_only_mod_imports = String::from("module\n\n");
    for i in 0..105 {
        let mod_name = format!("Mega.Leaf{i:03}");
        files.push((
            format!("Mega/Leaf{i:03}.lean"),
            format!("def leaf_{i} : Nat := {i}\n"),
        ));
        hub_imports.push_str(&format!("import {mod_name}\n"));
        // In Lean 4.22+ `module` files, bare `import` is private by default.
        priv_mod_imports.push_str(&format!("import {mod_name}\n"));
        if i < 12 {
            pub_only_mod_imports.push_str(&format!("public import {mod_name}\n"));
        }
    }

    // Classical non-module flat mega-assembly hub importing 105 leaves
    files.push((
        "Mega/ClassicalHub.lean".into(),
        format!(
            "{hub_imports}\nset_option maxHeartbeats 0 in\nset_option linter.style.haveILetI false\nset_option linter.unusedSectionVars false\ndef hubVal : Nat := leaf_0\n"
        ),
    ));
    // Two downstream callers so ClassicalHub has domain_fan_in >= 2
    files.push((
        "Mega/CallerA.lean".into(),
        "import Mega.ClassicalHub\ndef callerA : Nat := hubVal\n".into(),
    ));
    files.push((
        "Mega/CallerB.lean".into(),
        "import Mega.ClassicalHub\ndef callerB : Nat := hubVal\n".into(),
    ));

    // Properly encapsulated Lean 4 `module` using `private import` -> downstream sees cone of 1!
    files.push((
        "Mega/EncapBoundary.lean".into(),
        format!("{priv_mod_imports}\npublic def boundaryVal : Nat := 1\n"),
    ));
    files.push((
        "Mega/DownstreamOfEncap.lean".into(),
        "import Mega.EncapBoundary\ndef downstreamVal : Nat := boundaryVal\n".into(),
    ));

    // Lean 4 `module` that marks 12 local imports public with 0 private imports -> Info advisory
    files.push((
        "Mega/LeakyModule.lean".into(),
        format!("{pub_only_mod_imports}\npublic def leakyVal : Nat := leaf_0\n"),
    ));

    let borrowed: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();
    let dir = make_temp_ws("megascale", &borrowed);

    let report = lean_engine()
        .run(&dir, &RunOptions::default())
        .expect("run megascale lean test");

    // 1. `lakefile.toml` hostile options & heartbeat inflation detected cleanly:
    //    - `autoImplicit = true` on `BadSub` -> Error
    //    - `linter.all = false` on `BadSub` -> Warning
    //    - `weakLeanArgs = ["-j4"]` -> Warning
    //    - `maxHeartbeats = 4000000` on `SafeArr` -> `lean/heartbeat-budget-inflation`
    assert!(
        report.diagnostics.iter().any(|d| d.file == "lakefile.toml"
            && d.rule_id == "lean/lakefile-hostile-options"
            && d.severity == Severity::Error
            && d.message.contains("autoImplicit = true")),
        "expected autoImplicit=true Error on lakefile.toml: {:#?}",
        report.diagnostics
    );
    assert!(
        report.diagnostics.iter().any(|d| d.file == "lakefile.toml"
            && d.rule_id == "lean/lakefile-hostile-options"
            && d.message.contains("linter.all = false")),
        "expected linter.all=false Warning on lakefile.toml"
    );
    assert!(
        report.diagnostics.iter().any(|d| d.file == "lakefile.toml"
            && d.rule_id == "lean/lakefile-hostile-options"
            && d.message.contains("-j4")),
        "expected nested -j4 thread warning on lakefile.toml"
    );
    assert!(
        report.diagnostics.iter().any(|d| d.file == "lakefile.toml"
            && d.rule_id == "lean/heartbeat-budget-inflation"),
        "expected heartbeat inflation on lakefile.toml"
    );

    // 2. Source-level rules on `ClassicalHub.lean`:
    //    - `set_option maxHeartbeats 0 in` -> `lean/heartbeat-budget-inflation` (even with `in`!)
    //    - `linter.style.haveILetI false` & `linter.unusedSectionVars false` -> Warning (NOT Error!)
    //    - 105 direct imports -> `lean/import-fanout-assembly`
    //    - non-`module` high-cone hub -> `lean/missing-module-encapsulation`
    let hub_diags: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.file == "Mega/ClassicalHub.lean")
        .collect();
    assert!(
        hub_diags
            .iter()
            .any(|d| d.rule_id == "lean/heartbeat-budget-inflation"),
        "expected heartbeat-budget-inflation on ClassicalHub: {hub_diags:#?}"
    );
    assert!(
        hub_diags
            .iter()
            .any(|d| d.rule_id == "lean/import-fanout-assembly"),
        "expected import-fanout-assembly on ClassicalHub: {hub_diags:#?}"
    );
    assert!(
        hub_diags
            .iter()
            .any(|d| d.rule_id == "lean/missing-module-encapsulation"
                && d.severity == Severity::Warning),
        "expected missing-module-encapsulation Warning on ClassicalHub: {hub_diags:#?}"
    );
    let style_opts: Vec<_> = hub_diags
        .iter()
        .filter(|d| d.rule_id == "lean/unscoped-set-option")
        .collect();
    assert_eq!(style_opts.len(), 2);
    assert!(
        style_opts.iter().all(|d| d.severity == Severity::Warning),
        "style/unusedSectionVars unscoped options should be Warning, not Error: {style_opts:#?}"
    );

    // 3. `module` + `private import` encapsulates downstream cone:
    //    `DownstreamOfEncap.lean` imports `EncapBoundary.lean` (which privately imports 105 leaves),
    //    so `DownstreamOfEncap.lean` must NOT trigger `core/context-cone-bloat`!
    assert!(
        !report.diagnostics.iter().any(|d| {
            d.file == "Mega/DownstreamOfEncap.lean" && d.rule_id == "core/context-cone-bloat"
        }),
        "DownstreamOfEncap should be insulated by EncapBoundary's private imports!"
    );

    // 4. `LeakyModule.lean` (a `module` marking all 12 local imports public, 0 private) gets Info!
    assert!(
        report.diagnostics.iter().any(|d| {
            d.file == "Mega/LeakyModule.lean"
                && d.rule_id == "lean/missing-module-encapsulation"
                && d.severity == Severity::Info
        }),
        "LeakyModule should trigger Info missing-module-encapsulation"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn recognizes_lakefile_toml_array_of_tables_auto_implicit_off() {
    let dir = make_temp_ws(
        "arr_opts",
        &[
            (
                "lakefile.toml",
                "name = \"ArrPkg\"\n[[lean_lib]]\nname = \"ArrPkg\"\nleanOptions = [{name = \"autoImplicit\", value = false}]\n",
            ),
            ("lean-toolchain", "leanprover/lean4:v4.34.1\n"),
            ("ArrPkg.lean", "def ok : Nat := 1\n"),
        ],
    );

    let report = lean_engine()
        .run(&dir, &RunOptions::default())
        .expect("run array-of-tables lakefile test");
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "lean/missing-auto-implicit-off"),
        "array-of-tables autoImplicit=false must satisfy missing-auto-implicit-off: {:#?}",
        report.diagnostics
    );

    let _ = fs::remove_dir_all(&dir);
}
