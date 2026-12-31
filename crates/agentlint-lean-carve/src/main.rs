#![forbid(unsafe_code)]

use agentlint_core::report::write_stdout_safe as write_stdout;
use agentlint_lean_carve::debarrel::{DebarrelOptions, run_debarrel};
use agentlint_lean_carve::encapsulate::{
    TheoremExportSpec, generate_module_facade, modulize_cone,
};
use agentlint_lean_carve::lakefile::{sanitize_lakefile_toml, verify_slice};
use agentlint_lean_carve::locate_mathlib_root;
use agentlint_lean_carve::mathlib_index::MathlibIndex;
use agentlint_lean_carve::repo_graph::{RepoLeanGraph, RepoPlanReport};
use clap::{Parser, Subcommand, ValueEnum};
use serde::Serialize;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, Parser)]
#[command(
    name = "agentlint-lean-carve",
    version,
    about = "Companion Lean 4 megarepo reducer, Mathlib de-barreler, module firewall generator, and laptop slice verifier"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum OutputFormat {
    Human,
    Json,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Scan a Lean 4 repository and plan smallest-first laptop-verifiable slices + top module cut-set hubs.
    Plan {
        /// Lean repository root directory.
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Optional module/path prefix filter (e.g. `GaussianModel.Foundations`).
        #[arg(long)]
        root: Option<String>,
        /// Maximum number of recommended standalone slices to display.
        #[arg(long, default_value_t = 20)]
        top_slices: usize,
        /// Maximum number of top unencapsulated cut-set hubs to display.
        #[arg(long, default_value_t = 20)]
        top_hubs: usize,
        /// Minimum local cone file count for listed standalone slices.
        #[arg(long, default_value_t = 20)]
        min_cone: usize,
        /// Output format (`human` or `json`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Human)]
        format: OutputFormat,
    },
    /// Strip hostile `-jN` thread flags from `lakefile.toml` and optionally add standalone `[[lean_lib]]` targets.
    SanitizeLakefile {
        /// Lean repository root directory containing `lakefile.toml`.
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Add standalone `[[lean_lib]]` targets as `TargetName=Root.Module.Path` (repeatable).
        #[arg(long = "add-target")]
        add_targets: Vec<String>,
        /// Apply edits atomically to `lakefile.toml` (dry-run by default).
        #[arg(long)]
        apply: bool,
        /// Output format (`human` or `json`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Human)]
        format: OutputFormat,
    },
    /// Replace bare `import Mathlib` with minimal antichain Mathlib imports, optionally verifying via `lake build`.
    Debarrel {
        /// Lean repository root directory.
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Target Lean module whose transitive local cone will be de-barreled (omit to target whole repo).
        #[arg(long)]
        target: Option<String>,
        /// Lake build target name to compile when `--verify` is set (defaults to `--target`).
        #[arg(long)]
        lake_target: Option<String>,
        /// Explicit path to Mathlib checkout (defaults to `<repo>/.lake/packages/mathlib`).
        #[arg(long)]
        mathlib: Option<PathBuf>,
        /// Write rewritten `.lean` files atomically (dry-run by default).
        #[arg(long)]
        apply: bool,
        /// Run compiler-guided `lake build` repair loop until the slice compiles cleanly (requires `--apply`).
        #[arg(long)]
        verify: bool,
        /// Also rewrite deprecated Mathlib imports (e.g. `Mathlib.Data.Real.Basic`) in the slice.
        #[arg(long)]
        fix_deprecations: bool,
        /// Concurrent Lean build workers (`LEAN_NUM_THREADS`).
        #[arg(long, default_value_t = 3)]
        threads: usize,
        /// Maximum compiler-guided repair rounds when `--verify` is set.
        #[arg(long, default_value_t = 12)]
        max_rounds: usize,
        /// Output format (`human` or `json`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Human)]
        format: OutputFormat,
    },
    /// Migrate all classical (non-`module`) local files in a target cone to Lean 4.22+/4.34 `module` files.
    Modulize {
        /// Lean repository root directory.
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Root Lean module whose transitive build cone will be migrated to `module`.
        #[arg(long)]
        target: String,
        /// Lake target to build when `--verify` is set (defaults to `--target`).
        #[arg(long)]
        lake_target: Option<String>,
        /// Optional Mathlib checkout path for auto-repairing hidden private-import deps under `--verify`.
        #[arg(long)]
        mathlib: Option<PathBuf>,
        /// Write converted `.lean` files atomically (dry-run by default).
        #[arg(long)]
        apply: bool,
        /// Verify the migrated cone builds cleanly with `lake build` (auto-repairs exposed Mathlib deps).
        #[arg(long)]
        verify: bool,
        /// Concurrent Lean build workers (`LEAN_NUM_THREADS`).
        #[arg(long, default_value_t = 3)]
        threads: usize,
        /// Maximum auto-repair rounds when `--verify` is set.
        #[arg(long, default_value_t = 6)]
        max_rounds: usize,
        /// Output format (`human` or `json`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Human)]
        format: OutputFormat,
    },
    /// Generate a Lean 4.22+/4.34 `module` facade exporting theorem signatures publicly while privately importing the heavy proof cone.
    Encapsulate {
        /// Lean repository root directory.
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Heavy proof hub module to import privately.
        #[arg(long)]
        source: String,
        /// New facade module path to generate (e.g. `GaussianModel.Foundations.RiemannHypothesis`).
        #[arg(long)]
        facade: String,
        /// Minimal statement-type module(s) to re-export via `public import` (repeatable).
        #[arg(long = "public-import")]
        public_imports: Vec<String>,
        /// Theorem export specification `PublicName=SourceExpr::TypeSignature` (repeatable).
        #[arg(long = "export")]
        exports: Vec<String>,
        /// Write the facade file atomically (dry-run by default).
        #[arg(long)]
        apply: bool,
        /// Compile the generated facade with `lake build` (requires `--apply`).
        #[arg(long)]
        verify: bool,
        /// Concurrent Lean build workers (`LEAN_NUM_THREADS`).
        #[arg(long, default_value_t = 3)]
        threads: usize,
        /// Output format (`human` or `json`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Human)]
        format: OutputFormat,
    },
    /// Build a standalone slice, kernel-verify `#check` + `#print axioms` (fail-closed), write a JSON receipt, and optionally evict `.lake/build` artifacts.
    VerifySlice {
        /// Lean repository root directory.
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Lake build target name (e.g. `RiemannHypothesis`).
        #[arg(long)]
        lake_target: String,
        /// Root Lean module to import during kernel audit.
        #[arg(long)]
        module: String,
        /// Fully qualified theorem name to audit (e.g. `GaussianFoundations.Main.riemann`).
        #[arg(long)]
        theorem: String,
        /// Optional expected Lean type to assert via `#check (theorem : expected_type)`.
        #[arg(long)]
        expected_type: Option<String>,
        /// Optional Mathlib directory to include exact transitive Mathlib count in the receipt.
        #[arg(long)]
        mathlib: Option<PathBuf>,
        /// Concurrent Lean build workers (`LEAN_NUM_THREADS`).
        #[arg(long, default_value_t = 3)]
        threads: usize,
        /// Evict this slice's local `.lake/build` artifacts after verification succeeds (streaming laptop mode).
        #[arg(long)]
        evict_build: bool,
        /// Path to write the atomic JSON verification receipt.
        #[arg(long)]
        receipt: Option<PathBuf>,
        /// Output format (`human` or `json`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Human)]
        format: OutputFormat,
    },
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(err) => {
            let is_help_or_ver = matches!(
                err.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            );
            let _ = err.print();
            return if is_help_or_ver {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
    };

    match dispatch(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("agentlint-lean-carve error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(cmd: Command) -> Result<(), String> {
    match cmd {
        Command::Plan {
            repo,
            root,
            top_slices,
            top_hubs,
            min_cone,
            format,
        } => {
            let graph = RepoLeanGraph::load(&repo)?;
            let report = graph.build_plan(top_slices, top_hubs, min_cone, root.as_deref());
            match format {
                OutputFormat::Json => write_json(&report),
                OutputFormat::Human => write_stdout(&render_plan_human(&report)),
            }
        }
        Command::SanitizeLakefile {
            repo,
            add_targets,
            apply,
            format,
        } => {
            let mut parsed_targets = Vec::with_capacity(add_targets.len());
            for raw in &add_targets {
                let Some((name, mod_path)) = raw.split_once('=') else {
                    return Err(format!(
                        "invalid `--add-target` value `{raw}` (expected `TargetName=Root.Module.Path`)"
                    ));
                };
                parsed_targets.push((name.trim().to_string(), mod_path.trim().to_string()));
            }
            let report = sanitize_lakefile_toml(&repo, &parsed_targets, apply)?;
            match format {
                OutputFormat::Json => write_json(&report),
                OutputFormat::Human => write_stdout(&format!(
                    "lakefile.toml ({}): removed_thread_flags={:?}, added_targets={:?}, changed={}, applied={}\n",
                    report.path,
                    report.removed_thread_flags,
                    report.added_targets,
                    report.changed,
                    report.applied
                )),
            }
        }
        Command::Debarrel {
            repo,
            target,
            lake_target,
            mathlib,
            apply,
            verify,
            fix_deprecations,
            threads,
            max_rounds,
            format,
        } => {
            let graph = RepoLeanGraph::load(&repo)?;
            let ml_root = locate_mathlib_root(&repo, mathlib.as_deref())?;
            let ml_index = MathlibIndex::build(&ml_root)?;
            let opts = DebarrelOptions {
                target_module: target,
                lake_target,
                apply,
                verify,
                fix_deprecations,
                threads,
                max_rounds,
            };
            let report = run_debarrel(&graph, &ml_index, &opts)?;
            match format {
                OutputFormat::Json => write_json(&report)?,
                OutputFormat::Human => {
                    let mut buf = format!(
                        "debarrel ({} scope files): bare Mathlib {} -> {}, modified {} file(s) (applied={}, verified={}, rounds={})\nTransitive Mathlib modules in slice: {} / {}\n",
                        report.scope_files,
                        report.bare_mathlib_before,
                        report.bare_mathlib_after,
                        report.files_modified,
                        report.applied,
                        report.verified,
                        report.verify_rounds,
                        report.transitive_mathlib_after,
                        report.total_mathlib_modules,
                    );
                    if !report.stuck_files.is_empty() {
                        buf.push_str(&format!(
                            "Remaining stuck files ({}):\n",
                            report.stuck_files.len()
                        ));
                        for s in &report.stuck_files {
                            buf.push_str(&format!(
                                "  - {} ({} errs): {}\n",
                                s.rel_path, s.error_count, s.first_error
                            ));
                        }
                    }
                    write_stdout(&buf)?;
                }
            }
            if opts.verify && !report.verified {
                return Err(format!(
                    "debarrel verification did not converge ({} stuck file(s))",
                    report.stuck_files.len()
                ));
            }
            Ok(())
        }
        Command::Modulize {
            repo,
            target,
            lake_target,
            mathlib,
            apply,
            verify,
            threads,
            max_rounds,
            format,
        } => {
            let graph = RepoLeanGraph::load(&repo)?;
            let report = modulize_cone(
                &graph,
                &target,
                apply,
                verify,
                lake_target.as_deref(),
                mathlib.as_deref(),
                threads,
                max_rounds,
            )?;
            match format {
                OutputFormat::Json => write_json(&report),
                OutputFormat::Human => write_stdout(&format!(
                    "modulize `{}`: cone={} files, already_module={}, converted={}, repaired={}, rounds={}, applied={}, verified={}\n",
                    report.target_module,
                    report.cone_files,
                    report.already_modules,
                    report.converted_files.len(),
                    report.repaired_files.len(),
                    report.verify_rounds,
                    report.applied,
                    report.verified
                )),
            }
        }
        Command::Encapsulate {
            repo,
            source,
            facade,
            public_imports,
            exports,
            apply,
            verify,
            threads,
            format,
        } => {
            let graph = RepoLeanGraph::load(&repo)?;
            let mut specs = Vec::with_capacity(exports.len());
            for raw in &exports {
                let Some((lhs, ty)) = raw.split_once("::") else {
                    return Err(format!(
                        "invalid `--export` spec `{raw}` (expected `PublicName=SourceExpr::TypeSignature`)"
                    ));
                };
                let Some((pub_name, src_expr)) = lhs.split_once('=') else {
                    return Err(format!(
                        "invalid `--export` spec `{raw}` (expected `PublicName=SourceExpr::TypeSignature`)"
                    ));
                };
                specs.push(TheoremExportSpec {
                    public_name: pub_name.trim().to_string(),
                    source_expr: src_expr.trim().to_string(),
                    type_signature: ty.trim().to_string(),
                });
            }
            let report = generate_module_facade(
                &graph,
                &source,
                &facade,
                &public_imports,
                &specs,
                apply,
                verify,
                threads,
            )?;
            match format {
                OutputFormat::Json => write_json(&report),
                OutputFormat::Human => write_stdout(&format!(
                    "encapsulate `{}` -> `{}` ({}): public_imports={:?}, private_import={}, non_module_in_cone={}, applied={}, verified={}\n",
                    report.source_module,
                    report.facade_module,
                    report.facade_rel_path,
                    report.public_imports,
                    report.private_import,
                    report.source_cone_requires_modulize,
                    report.applied,
                    report.verified
                )),
            }
        }
        Command::VerifySlice {
            repo,
            lake_target,
            module,
            theorem,
            expected_type,
            mathlib,
            threads,
            evict_build,
            receipt,
            format,
        } => {
            let graph = RepoLeanGraph::load(&repo)?;
            let ml_index = match locate_mathlib_root(&repo, mathlib.as_deref()) {
                Ok(p) => MathlibIndex::build(&p).ok(),
                Err(_) => None,
            };
            let rec = verify_slice(
                &graph,
                &lake_target,
                &module,
                &theorem,
                expected_type.as_deref(),
                threads,
                evict_build,
                receipt.as_deref(),
                ml_index.as_ref(),
            )?;
            match format {
                OutputFormat::Json => write_json(&rec),
                OutputFormat::Human => write_stdout(&format!(
                    "VERIFIED `{}` ({}): build={:.2}s, audit={:.2}s, cone={} files, bare_mathlib={}, transitive_mathlib={:?}, axioms={:?}, evicted_files={}\n",
                    rec.theorem,
                    rec.lake_target,
                    rec.build_elapsed_secs,
                    rec.audit_elapsed_secs,
                    rec.local_cone_files,
                    rec.bare_mathlib_files,
                    rec.transitive_mathlib_modules,
                    rec.axioms,
                    rec.evicted_build_files,
                )),
            }
        }
    }
}

fn render_plan_human(report: &RepoPlanReport) -> String {
    let mut out = format!(
        "agentlint-lean-carve plan — {}\n  Lean files: {} ({} lines) | module: {}, non-module: {}\n  Bare `import Mathlib`: {} | Heartbeat-inflated files: {}\n",
        report.root,
        report.total_lean_files,
        report.total_lines,
        report.module_files,
        report.non_module_files,
        report.bare_mathlib_files,
        report.heartbeat_inflation_files,
    );
    if !report.hostile_lakefile_flags.is_empty() {
        out.push_str("\nHostile Lake Manifest Flags:\n");
        for flag in &report.hostile_lakefile_flags {
            out.push_str(&format!("  - {flag}\n"));
        }
    }
    out.push_str("\nSmallest-First Standalone Slices:\n");
    out.push_str(&format!(
        "  {:<56} {:>7} {:>6} {:>7} {:>8}\n",
        "Target Module", "Files", "BareML", "NonMod", "EstMB"
    ));
    for s in &report.recommended_slices {
        out.push_str(&format!(
            "  {:<56} {:>7} {:>6} {:>7} {:>8.1}\n",
            s.target_module,
            s.local_cone_files,
            s.bare_mathlib_files,
            s.non_module_files,
            s.estimated_olean_mb,
        ));
    }
    out.push_str("\nTop Encapsulation Cut-Set Hubs (Highest Downstream RAM Impact):\n");
    out.push_str(&format!(
        "  {:<56} {:>8} {:>6} {:>6} {:>6}\n",
        "Hub Module", "PubCone", "FanIn", "Imps", "Mod?"
    ));
    for h in &report.top_cut_set_hubs {
        out.push_str(&format!(
            "  {:<56} {:>8} {:>6} {:>6} {:>6}\n",
            h.module,
            h.public_cone_files,
            h.direct_importers,
            h.direct_local_imports,
            if h.is_module { "yes" } else { "no" },
        ));
    }
    out
}

fn write_json<T: Serialize>(value: &T) -> Result<(), String> {
    let s = serde_json::to_string_pretty(value)
        .map_err(|e| format!("JSON serialization failed: {e}"))?;
    write_stdout(&format!("{s}\n"))
}
