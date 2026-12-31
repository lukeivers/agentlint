#![forbid(unsafe_code)]

use agentlint_lean_carve::debarrel::{
    DebarrelOptions, parse_deprecated_import_warning, parse_lean_build_diagnostics,
    rewrite_file_imports, run_debarrel, suggest_imports_from_errors,
};
use agentlint_lean_carve::encapsulate::{
    TheoremExportSpec, convert_classical_source_to_module, generate_module_facade, modulize_cone,
    privatize_module_imports,
};
use agentlint_lean_carve::lakefile::{parse_and_validate_axioms, sanitize_lakefile_toml};
use agentlint_lean_carve::mathlib_index::MathlibIndex;
use agentlint_lean_carve::repo_graph::RepoLeanGraph;
use agentlint_lean_carve::{module_to_rel_path, safe_join_relative};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn make_temp_ws(tag: &str, files: &[(&str, &str)]) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("agentlint_carve_test_{tag}_{pid}_{n}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp ws");
    for &(rel, content) in files {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&p, content).expect("write fixture");
    }
    dir
}

#[test]
fn mathlib_index_handles_antichains_deprecations_and_instance_pairs() {
    let dir = make_temp_ws(
        "mathlib_idx",
        &[
            (
                "Mathlib/Basic/Real/Basic.lean",
                "module\n@[expose] public section\nstructure Real where\n  val : Nat\n",
            ),
            (
                "Mathlib/Data/Real/Basic.lean",
                "module\npublic import Mathlib.Basic.Real.Basic\ndeprecated_module \"Use Basic.Real.Basic\" (since := \"2026-01-01\")\n",
            ),
            (
                "Mathlib/Data/Sym/Sym2.lean",
                "module\n@[expose] public section\nstructure Sym2 (α : Type) where\n  pair : α\n",
            ),
            (
                "Mathlib/Data/Finset/Sym.lean",
                "module\npublic import Mathlib.Data.Sym.Sym2\n@[expose] public section\ninstance instFintypeSym2 (α : Type) : Fintype (Sym2 α) := sorry\n",
            ),
            (
                "Mathlib/Algebra/Order/Monoid/Prod.lean",
                "module\n@[expose] public section\n-- unicode padding: αβγδεζηθικλμνξοπρστυφχψω ↦ ∀ ∃ ‖ • ₀ ₁ ₂ ⟩ ⟨ → ← ×ₗ αβγδεζηθικλμνξοπρστυφχψω ↦ ∀ ∃ ‖ • ₀ ₁ ₂ ⟩ ⟨ → ← αβγδεζηθικλμνξοπρστυφχψω ↦ ∀ ∃ ‖ • ₀ ₁ ₂ ⟩ ⟨ → ← αβγδεζηθικλμνξοπρστυφχψω\ninstance instOrderedLex (α β : Type) (x₁ x₂ : α ×ₗ β) : IsOrderedMonoid (α ×ₗ β) := by\n  -- αβγδεζηθικλμνξοπρστυφχψω ↦ ∀ ∃ ‖ • ₀ ₁ ₂ ⟩ ⟨ → ← ×ₗ αβγδεζηθικλμνξοπρστυφχψω ↦ ∀ ∃ ‖ • ₀ ₁ ₂ ⟩ ⟨ → ←\n  sorry\n",
            ),
            (
                "Mathlib/Analysis/Special.lean",
                "module\npublic import Mathlib.Basic.Real.Basic\npublic import Mathlib.Data.Finset.Sym\n@[expose] public section\nnamespace SpecialNs\ntheorem special_fact : True := trivial\nend SpecialNs\n",
            ),
            (
                "Mathlib/Analysis/PrivateUser.lean",
                "module\nimport Mathlib.Data.Sym.Sym2\n@[expose] public section\ntheorem uses_sym2_privately : True := trivial\n",
            ),
        ],
    );

    let idx = MathlibIndex::build(&dir).expect("build mathlib index");
    assert_eq!(idx.modules.len(), 7);

    // Deprecated module resolves to its replacement automatically.
    let depr_id = idx.mod_to_id["Mathlib.Data.Real.Basic"];
    let real_id = idx.mod_to_id["Mathlib.Basic.Real.Basic"];
    assert_eq!(
        idx.deprecated_replacements.get(&depr_id).map(Vec::as_slice),
        Some(&[real_id][..])
    );

    // Antichain minimization collapses `Data.Real.Basic` + `Data.Sym.Sym2` + `Analysis.Special`
    // into strictly `[Analysis.Special]` since Special PUBLICLY imports both!
    let sym2_id = idx.mod_to_id["Mathlib.Data.Sym.Sym2"];
    let special_id = idx.mod_to_id["Mathlib.Analysis.Special"];
    let min = idx.minimize_antichain([depr_id, sym2_id, special_id]);
    assert_eq!(min, vec![special_id]);

    // Bare private `import` inside a Mathlib `module` does NOT publicly re-export `Sym2`,
    // so `minimize_antichain` must keep BOTH `[PrivateUser, Sym2]` for Lean 4.34 `module` consumers!
    let priv_user_id = idx.mod_to_id["Mathlib.Analysis.PrivateUser"];
    assert!(idx.reaches(priv_user_id, sym2_id));
    assert!(!idx.reaches_public(priv_user_id, sym2_id));
    let min_priv = idx.minimize_antichain([priv_user_id, sym2_id]);
    assert_eq!(min_priv, vec![priv_user_id, sym2_id]);

    // Live instance index resolves `(Fintype, Sym2)` -> `Mathlib.Data.Finset.Sym`
    let fintype_sym2 = idx.resolve_instance("Fintype", &["Sym2".into(), "Fin".into()], 2);
    assert_eq!(
        fintype_sym2.first().map(|&i| idx.modules[i].as_str()),
        Some("Mathlib.Data.Finset.Sym")
    );

    // Additive dual lookup resolves `IsOrderedAddMonoid` on `Lex` -> `Mathlib.Algebra.Order.Monoid.Prod`
    let lex_ord = idx.resolve_instance("IsOrderedAddMonoid", &["Lex".into(), "Real".into()], 2);
    assert_eq!(
        lex_ord.first().map(|&i| idx.modules[i].as_str()),
        Some("Mathlib.Algebra.Order.Monoid.Prod")
    );

    // Namespace + qualified symbol resolution works cleanly.
    let resolved = idx.resolve_symbol("special_fact", &["SpecialNs".into()], 2);
    assert_eq!(resolved, vec![special_id]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn repo_graph_honors_lean4_private_by_default_modules_and_plans_slices() {
    let mut files: Vec<(String, String)> = vec![
        (
            "lakefile.toml".into(),
            "name = \"Demo\"\nweakLeanArgs = [\"-j4\"]\n[[lean_lib]]\nname = \"Demo\"\n".into(),
        ),
        ("lean-toolchain".into(), "leanprover/lean4:v4.34.1\n".into()),
    ];

    let mut classical_hub_imps = String::new();
    let mut private_mod_imps = String::from("module\n\n");
    for i in 0..14 {
        let m = format!("Demo.Leaf{i:02}");
        files.push((
            format!("Demo/Leaf{i:02}.lean"),
            if i == 0 {
                "import Mathlib\ndef l0 : Nat := 0\n".into()
            } else {
                format!("def l{i} : Nat := {i}\n")
            },
        ));
        classical_hub_imps.push_str(&format!("import {m}\n"));
        // Lean 4.22+/4.34 bare `import` inside `module` is private by default!
        private_mod_imps.push_str(&format!("import {m}\n"));
    }

    files.push((
        "Demo/ClassicalHub.lean".into(),
        format!("{classical_hub_imps}\ndef chub : Nat := l0\n"),
    ));
    files.push((
        "Demo/CallerA.lean".into(),
        "import Demo.ClassicalHub\ndef ca : Nat := chub\n".into(),
    ));
    files.push((
        "Demo/CallerB.lean".into(),
        "import Demo.ClassicalHub\ndef cb : Nat := chub\n".into(),
    ));
    files.push((
        "Demo/EncapHub.lean".into(),
        format!("{private_mod_imps}\npublic theorem ok : True := trivial\n"),
    ));
    files.push((
        "Demo/DownstreamEncap.lean".into(),
        "module\npublic import Demo.EncapHub\npublic theorem ok2 : True := ok\n".into(),
    ));

    let borrowed: Vec<(&str, &str)> = files.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let dir = make_temp_ws("repo_plan", &borrowed);

    let graph = RepoLeanGraph::load(&dir).expect("load repo graph");
    // DownstreamEncap sees only [EncapHub, DownstreamEncap] under module privacy (2 files),
    // NOT the 14 leaves privately imported by EncapHub!
    let pub_cone = graph
        .cone_of("Demo.DownstreamEncap", true)
        .expect("public cone");
    assert_eq!(pub_cone.len(), 2, "private bare imports must stop transitive exposure");

    // Full build cone still includes all 14 leaves + EncapHub + DownstreamEncap = 16 files.
    let build_cone = graph
        .cone_of("Demo.DownstreamEncap", false)
        .expect("build cone");
    assert_eq!(build_cone.len(), 16);

    let plan = graph.build_plan(10, 10, 2, None);
    assert_eq!(plan.bare_mathlib_files, 1);
    assert!(
        plan.hostile_lakefile_flags.iter().any(|f| f.contains("-j4")),
        "expected hostile -j4 flag in plan: {:?}",
        plan.hostile_lakefile_flags
    );
    assert!(
        plan.top_cut_set_hubs
            .iter()
            .any(|h| h.module == "Demo.ClassicalHub" && h.public_cone_files == 15),
        "expected Demo.ClassicalHub as top cut-set hub: {:?}",
        plan.top_cut_set_hubs
    );
    assert!(
        !plan
            .top_cut_set_hubs
            .iter()
            .any(|h| h.module == "Demo.EncapHub"),
        "properly encapsulated module with bare private imports must not be flagged as unencapsulated hub"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sanitize_lakefile_strips_thread_flags_adds_targets_and_fails_closed() {
    let dir = make_temp_ws(
        "lakefile_san",
        &[(
            "lakefile.toml",
            r#"name = "Mega"
weakLeanArgs = ["-j4"]

[[lean_lib]]
name = "Core"
weakLeanArgs = ["--tstack=400000", "-j8"]
"#,
        )],
    );

    // Dry-run does not modify disk.
    let dry = sanitize_lakefile_toml(
        &dir,
        &[("RH".into(), "Mega.RiemannHypothesis".into())],
        false,
    )
    .expect("dry sanitize");
    assert!(dry.changed && !dry.applied);
    assert_eq!(dry.removed_thread_flags, vec!["-j4", "-j8"]);
    assert_eq!(dry.added_targets, vec!["RH=Mega.RiemannHypothesis"]);
    assert!(
        fs::read_to_string(dir.join("lakefile.toml"))
            .unwrap()
            .contains("-j4")
    );

    // Apply writes valid TOML preserving `--tstack=400000` and adding `RH`.
    let applied = sanitize_lakefile_toml(
        &dir,
        &[("RH".into(), "Mega.RiemannHypothesis".into())],
        true,
    )
    .expect("apply sanitize");
    assert!(applied.changed && applied.applied);
    let updated = fs::read_to_string(dir.join("lakefile.toml")).unwrap();
    assert!(!updated.contains("-j4"));
    assert!(!updated.contains("-j8"));
    assert!(updated.contains("--tstack=400000"));
    assert!(updated.contains("name = \"RH\""));
    assert!(updated.contains("globs = [\"Mega.RiemannHypothesis\"]"));

    // Idempotent second run.
    let again = sanitize_lakefile_toml(
        &dir,
        &[("RH".into(), "Mega.RiemannHypothesis".into())],
        true,
    )
    .expect("idempotent sanitize");
    assert!(!again.changed && !again.applied);

    // Malformed TOML fails closed.
    let bad = make_temp_ws("bad_toml", &[("lakefile.toml", "name = [unclosed\n")]);
    assert!(sanitize_lakefile_toml(&bad, &[], false).is_err());

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&bad);
}

#[test]
fn debarrel_static_and_error_parser_work_end_to_end() {
    let dir = make_temp_ws(
        "debarrel_e2e",
        &[
            ("lakefile.toml", "name = \"Mini\"\n[[lean_lib]]\nname = \"Mini\"\n"),
            (
                ".lake/packages/mathlib/Mathlib/Basic/Real/Basic.lean",
                "module\n@[expose] public section\ndef real_magic : Nat := 1\n",
            ),
            (
                ".lake/packages/mathlib/Mathlib/Data/Finset/Sym.lean",
                "module\n@[expose] public section\ninstance instFintypeSym2 (α : Type) : Fintype (Sym2 α) := sorry\n",
            ),
            (
                "Mini/Leaf.lean",
                "-- leading comment\nimport Mathlib\n\ntheorem t : real_magic = 1 := rfl\n",
            ),
            (
                "Mini/Main.lean",
                "import Mini.Leaf\ntheorem main_t : real_magic = 1 := t\n",
            ),
        ],
    );

    let graph = RepoLeanGraph::load(&dir).expect("load graph");
    let ml = MathlibIndex::build(&dir.join(".lake/packages/mathlib")).expect("mathlib idx");
    let opts = DebarrelOptions {
        target_module: Some("Mini.Main".into()),
        lake_target: None,
        apply: true,
        verify: false,
        fix_deprecations: true,
        threads: 2,
        max_rounds: 3,
    };

    let rep = run_debarrel(&graph, &ml, &opts).expect("run debarrel");
    assert_eq!(rep.bare_mathlib_before, 1);
    assert_eq!(rep.bare_mathlib_after, 0);
    assert_eq!(rep.files_modified, 1);
    let leaf_after = fs::read_to_string(dir.join("Mini/Leaf.lean")).unwrap();
    assert!(!leaf_after.contains("import Mathlib\n"));
    assert!(leaf_after.contains("import Mathlib.Basic.Real.Basic\n"));
    assert!(leaf_after.starts_with("-- leading comment\n"));

    // Test Lean build diagnostic parser + deprecation parser + instance repair suggestion.
    let sample_log = r#"warning: Mini/Leaf.lean:2:0: 'Mathlib.Data.Real.Basic' has been deprecated: please replace this import by

import Mathlib.Basic.Real.Basic
error: Mini/Leaf.lean:4:10: failed to synthesize instance of type class
  Fintype (Sym2 (Fin p))

Hint: Type class instance resolution failures can be inspected with `set_option trace.Meta.synthInstance true`.
"#;
    let diags = parse_lean_build_diagnostics(sample_log);
    assert_eq!(diags.len(), 2);
    assert!(diags[0].is_warning);
    let depr = parse_deprecated_import_warning(&diags[0].message).expect("parse deprecation");
    assert_eq!(depr.0, "Mathlib.Data.Real.Basic");
    assert_eq!(depr.1, vec!["Mathlib.Basic.Real.Basic"]);

    let suggested = suggest_imports_from_errors(&leaf_after, &diags[1..2], &ml);
    assert!(
        suggested.iter().any(|&id| ml.modules[id] == "Mathlib.Data.Finset.Sym"),
        "expected Sym2 Fintype instance suggestion, got {:?}",
        suggested.iter().map(|&id| &ml.modules[id]).collect::<Vec<_>>()
    );

    // Header rewrite preserves `module` files (both public and bare-private Mathlib imports)
    // and handles blank lines / comments between imports without leaving stale `import Mathlib`.
    let mod_src = "module\npublic import Mini.Leaf\n\n-- external\npublic import Mathlib\n\ndef x := 1\n";
    let mod_rewritten = rewrite_file_imports(mod_src, &["Mathlib.Basic.Real.Basic".into()], true);
    assert!(!mod_rewritten.contains("import Mathlib\n"));
    assert!(mod_rewritten.contains("public import Mini.Leaf\npublic import Mathlib.Basic.Real.Basic\n"));

    let priv_mod_src = "module\nimport Mathlib\n\npublic theorem t : True := trivial\n";
    let priv_rewritten =
        rewrite_file_imports(priv_mod_src, &["Mathlib.Basic.Real.Basic".into()], true);
    assert!(
        priv_rewritten.contains("module\nimport Mathlib.Basic.Real.Basic\n"),
        "bare private import Mathlib inside module should remain bare private: {priv_rewritten}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn modulize_encapsulate_and_axiom_validation_are_sound_and_fail_closed() {
    let classical = "/- Header doc -/\nimport Foo.Bar\n\n-- Mathlib\nimport Mathlib.Basic.Real.Basic\n\n/-! Module doc -/\nnamespace X\ndef a := 1\nend X\n";
    let migrated = convert_classical_source_to_module(classical);
    assert!(
        migrated.starts_with("/- Header doc -/\nmodule\n\npublic import Foo.Bar\n\n-- Mathlib\npublic import Mathlib.Basic.Real.Basic\n\n@[expose] public section\n\n/-! Module doc -/\n"),
        "unexpected migrated header:\n{migrated}"
    );
    // Idempotent on already-modulized file.
    assert_eq!(convert_classical_source_to_module(&migrated), migrated);

    // Module docstring at line 1 with zero imports must stay after `@[expose] public section`.
    let doc_first = "/-! Top doc -/\ndef only_body := 1\n";
    let doc_migrated = convert_classical_source_to_module(doc_first);
    assert!(
        doc_migrated.starts_with("module\n\n@[expose] public section\n\n/-! Top doc -/\n"),
        "module docstring must not precede `module`: {doc_migrated}"
    );

    // Privatize drops `public ` from non-whitelisted imports.
    let keep: HashSet<String> = ["Mathlib.Basic.Real.Basic".to_string()].into_iter().collect();
    let priv_src = privatize_module_imports(&migrated, &keep).expect("privatize");
    assert!(priv_src.contains("\nimport Foo.Bar\n"));
    assert!(priv_src.contains("\npublic import Mathlib.Basic.Real.Basic\n"));

    // End-to-end modulize + facade generation on a mini workspace.
    let dir = make_temp_ws(
        "mod_encap",
        &[
            ("lakefile.toml", "name = \"Enc\"\n[[lean_lib]]\nname = \"Enc\"\n"),
            ("Enc/Base.lean", "theorem base_ok : True := trivial\n"),
            ("Enc/Proof.lean", "import Enc.Base\ntheorem main_ok : True := base_ok\n"),
        ],
    );
    let graph = RepoLeanGraph::load(&dir).expect("load");
    let mrep = modulize_cone(&graph, "Enc.Proof", true, false, None, None, 2, 4).expect("modulize");
    assert_eq!(mrep.cone_files, 2);
    assert_eq!(mrep.converted_files.len(), 2);

    let graph2 = RepoLeanGraph::load(&dir).expect("reload");
    let erep = generate_module_facade(
        &graph2,
        "Enc.Proof",
        "Enc.Public",
        &[],
        &[TheoremExportSpec {
            public_name: "exported_ok".into(),
            source_expr: "main_ok".into(),
            type_signature: "True".into(),
        }],
        true,
        false,
        2,
    )
    .expect("encapsulate");
    assert_eq!(erep.source_cone_requires_modulize, 0);
    let facade_src = fs::read_to_string(dir.join("Enc/Public.lean")).unwrap();
    assert!(facade_src.starts_with("module\n\nimport Enc.Proof\n\npublic theorem exported_ok : True :=\n  main_ok\n"));

    // Fail-closed axiom validation.
    let (ax1, ok1) = parse_and_validate_axioms(
        "'Foo.bar' depends on axioms: [propext, Classical.choice, Quot.sound]\n",
        "Foo.bar",
    )
    .expect("std axioms");
    assert!(ok1 && ax1.len() == 3);

    let (ax2, ok2) =
        parse_and_validate_axioms("'Foo.baz' does not depend on any axioms\n", "Foo.baz")
            .expect("zero axioms");
    assert!(ok2 && ax2.is_empty());

    let (ax3, ok3) = parse_and_validate_axioms(
        "'Foo.bad' depends on axioms: [propext, sorryAx]\n",
        "Foo.bad",
    )
    .expect("sorryAx parsed");
    assert!(!ok3 && ax3.contains(&"sorryAx".to_string()));

    assert!(parse_and_validate_axioms("no axiom line here\n", "Foo.missing").is_err());

    // Path traversal rejection.
    assert!(safe_join_relative(&dir, "../escape.lean").is_err());
    assert!(module_to_rel_path("../Evil").is_err());

    let _ = fs::remove_dir_all(&dir);
}
