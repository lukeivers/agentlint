#![forbid(unsafe_code)]

use agentlint_core::baseline::BaselineFile;
use agentlint_core::diagnostic::Severity;
use agentlint_core::{Engine, RunOptions};
use agentlint_lang_js::JsPlugin;
use agentlint_lang_lean::LeanPlugin;
use agentlint_lang_rust::RustPlugin;
use agentlint_lang_sql::SqlPlugin;
use clap::{Parser, Subcommand, ValueEnum};
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Parser)]
#[command(
    name = "agentlint",
    version,
    about = "Pluggable multi-language linter oriented around agentic programming, invariants, and context physics"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum OutputFormat {
    Human,
    Agent,
    AgentMd,
    Sarif,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SeverityArg {
    Info,
    Warning,
    Error,
}

impl SeverityArg {
    fn into_severity(self) -> Severity {
        match self {
            Self::Info => Severity::Info,
            Self::Warning => Severity::Warning,
            Self::Error => Severity::Error,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Audit a codebase for agent-hostile architecture, invariant gaps, and hostile human-linter configs.
    Audit {
        /// Repository directory or single file to audit.
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Optional path to agentlint.toml config file.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Output format (`human`, `agent` JSON, `agent-md`, or `sarif`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Human)]
        format: OutputFormat,
        /// Restrict emitted diagnostics to specific file/dir paths (still builds full workspace graph).
        #[arg(long)]
        only: Vec<String>,
        /// Restrict analysis to specific languages (`rust`/`rs`, `js`/`ts`/`typescript`, `sql`, `lean`/`lean4`).
        #[arg(long)]
        lang: Vec<String>,
        /// Run only rules matching these IDs or wildcard prefixes (e.g. `rust/*`, `invariant/*`).
        #[arg(long, value_delimiter = ',')]
        select: Vec<String>,
        /// Ignore rules matching these IDs or wildcard prefixes (e.g. `js/default-export-grep-hostility`).
        #[arg(long, value_delimiter = ',')]
        ignore: Vec<String>,
        /// Ratchet baseline JSON file: suppress pre-existing findings and show only new ones.
        #[arg(long)]
        baseline: Option<PathBuf>,
        /// Snapshot all current findings into a baseline JSON file (atomic write).
        #[arg(long)]
        write_baseline: Option<PathBuf>,
        /// Do not respect `.gitignore` or `.agentlintignore` files during discovery.
        #[arg(long)]
        no_ignore: bool,
        /// Minimum severity to include.
        #[arg(long, value_enum)]
        min_severity: Option<SeverityArg>,
        /// Max diagnostics shown in human/agent-md formats (0 = unlimited).
        #[arg(long, default_value_t = 40)]
        max_diagnostics: usize,
    },
    /// Fast CI / post-edit agent hook check that exits 2 when findings meet `--fail-on` (exit 1 on operational errors).
    Check {
        /// Repository directory or single file to check.
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Optional path to agentlint.toml config file.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Output format (`human`, `agent` JSON, `agent-md`, or `sarif`).
        #[arg(long, value_enum, default_value_t = OutputFormat::AgentMd)]
        format: OutputFormat,
        /// Restrict emitted diagnostics to specific file/dir paths.
        #[arg(long)]
        only: Vec<String>,
        /// Restrict analysis to specific languages (`rust`/`rs`, `js`/`ts`/`typescript`, `sql`, `lean`/`lean4`).
        #[arg(long)]
        lang: Vec<String>,
        /// Run only rules matching these IDs or wildcard prefixes.
        #[arg(long, value_delimiter = ',')]
        select: Vec<String>,
        /// Ignore rules matching these IDs or wildcard prefixes.
        #[arg(long, value_delimiter = ',')]
        ignore: Vec<String>,
        /// Ratchet baseline JSON file: fail only on newly introduced findings.
        #[arg(long)]
        baseline: Option<PathBuf>,
        /// Snapshot all current findings into a baseline JSON file (atomic write).
        #[arg(long)]
        write_baseline: Option<PathBuf>,
        /// Do not respect `.gitignore` or `.agentlintignore` files during discovery.
        #[arg(long)]
        no_ignore: bool,
        /// Minimum severity that causes exit code 2.
        #[arg(long, value_enum, default_value_t = SeverityArg::Error)]
        fail_on: SeverityArg,
        /// Max diagnostics shown in human/agent-md formats (0 = unlimited).
        #[arg(long, default_value_t = 0)]
        max_diagnostics: usize,
    },
    /// Generate a starter `agentlint.toml` tailored to detected workspace languages and packages.
    Init {
        /// Workspace root to inspect.
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Write `agentlint.toml` into the workspace root instead of printing to stdout.
        #[arg(long)]
        write: bool,
        /// Overwrite an existing `agentlint.toml` when combined with `--write` (refuses symlinks).
        #[arg(long)]
        force: bool,
    },
    /// List all registered rules across active language plugins.
    Rules {
        /// Filter rules by language (`core`, `rust`/`rs`, `js`/`ts`, `sql`, `lean`/`lean4`).
        #[arg(long)]
        lang: Option<String>,
        /// Emit rules as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show detailed documentation, rationale, and configuration syntax for a single rule.
    Explain {
        /// Rule identifier (e.g. `rust/wildcard-match-workspace-enum`).
        rule_id: String,
    },
}

fn build_engine() -> Engine {
    let mut engine = Engine::new();
    // Register pluggable language modules here.
    engine.register_plugin(Box::new(RustPlugin::new()));
    engine.register_plugin(Box::new(JsPlugin::new()));
    engine.register_plugin(Box::new(SqlPlugin::new()));
    engine.register_plugin(Box::new(LeanPlugin::new()));
    engine
}

fn main() -> ExitCode {
    // Parse CLI explicitly so usage errors exit 1 (operational error), reserving exit 2 strictly for lint findings!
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

    let engine = build_engine();

    match cli.command {
        Command::Audit {
            path,
            config,
            format,
            only,
            lang,
            select,
            ignore,
            baseline,
            write_baseline,
            no_ignore,
            min_severity,
            max_diagnostics,
        } => {
            let opts = RunOptions {
                config_path: config,
                only_paths: only,
                only_languages: lang,
                select_rules: select,
                ignore_rules: ignore,
                baseline_path: baseline,
                no_ignore,
                min_severity: min_severity.map(SeverityArg::into_severity),
            };
            match engine.run(&path, &opts) {
                Ok(report) => {
                    if let Some(bl_path) = write_baseline {
                        if let Err(e) = write_baseline_file(&bl_path, &report.diagnostics) {
                            eprintln!("agentlint error: {e}");
                            return ExitCode::FAILURE;
                        }
                        if let Err(e) = write_stdout(&format!(
                            "Wrote baseline with {} findings to {}\n",
                            report.diagnostics.len(),
                            bl_path.display()
                        )) {
                            eprintln!("agentlint error: {e}");
                            return ExitCode::FAILURE;
                        }
                        return ExitCode::SUCCESS;
                    }
                    match print_report(&report, format, max_diagnostics) {
                        Ok(()) => ExitCode::SUCCESS,
                        Err(e) => {
                            eprintln!("agentlint error: {e}");
                            ExitCode::FAILURE
                        }
                    }
                }
                Err(e) => {
                    eprintln!("agentlint error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Check {
            path,
            config,
            format,
            only,
            lang,
            select,
            ignore,
            baseline,
            write_baseline,
            no_ignore,
            fail_on,
            max_diagnostics,
        } => {
            let threshold = fail_on.into_severity();
            let opts = RunOptions {
                config_path: config,
                only_paths: only,
                only_languages: lang,
                select_rules: select,
                ignore_rules: ignore,
                baseline_path: baseline,
                no_ignore,
                min_severity: None,
            };
            match engine.run(&path, &opts) {
                Ok(report) => {
                    if let Some(bl_path) = write_baseline {
                        if let Err(e) = write_baseline_file(&bl_path, &report.diagnostics) {
                            eprintln!("agentlint error: {e}");
                            return ExitCode::FAILURE;
                        }
                        if let Err(e) = write_stdout(&format!(
                            "Wrote baseline with {} findings to {}\n",
                            report.diagnostics.len(),
                            bl_path.display()
                        )) {
                            eprintln!("agentlint error: {e}");
                            return ExitCode::FAILURE;
                        }
                        return ExitCode::SUCCESS;
                    }
                    if let Err(e) = print_report(&report, format, max_diagnostics) {
                        eprintln!("agentlint error: {e}");
                        return ExitCode::FAILURE;
                    }
                    let failed = report.diagnostics.iter().any(|d| d.severity >= threshold);
                    if failed {
                        ExitCode::from(2)
                    } else {
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("agentlint error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Init { path, write, force } => match engine.generate_starter_config(&path) {
            Ok(toml_text) => {
                if write {
                    let target = path.join("agentlint.toml");
                    if let Err(e) = write_config_safely(&target, &toml_text, force) {
                        eprintln!("agentlint error: {e}");
                        return ExitCode::FAILURE;
                    }
                    if let Err(e) = write_stdout(&format!("Wrote {}\n", target.display())) {
                        eprintln!("agentlint error: {e}");
                        return ExitCode::FAILURE;
                    }
                } else if let Err(e) = write_stdout(&toml_text) {
                    eprintln!("agentlint error: {e}");
                    return ExitCode::FAILURE;
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("agentlint error: {e}");
                ExitCode::FAILURE
            }
        },
        Command::Rules { lang, json } => {
            let filter_lang = match lang {
                Some(raw) => match engine.resolve_language_id(&raw, true) {
                    Ok(id) => Some(id),
                    Err(e) => {
                        eprintln!("agentlint error: {e}");
                        return ExitCode::FAILURE;
                    }
                },
                None => None,
            };
            let rules: Vec<_> = engine
                .all_rules()
                .into_iter()
                .filter(|r| filter_lang.as_deref().is_none_or(|l| r.language == l))
                .collect();
            if json {
                match serde_json::to_string_pretty(&rules) {
                    Ok(s) => {
                        if let Err(e) = write_stdout(&format!("{s}\n")) {
                            eprintln!("agentlint error: {e}");
                            return ExitCode::FAILURE;
                        }
                    }
                    Err(e) => {
                        eprintln!("agentlint error: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                let mut buf = format!(
                    "{:<38} {:<8} {:<10} {:<24} Summary\n",
                    "Rule ID", "Lang", "Default", "Pillar"
                );
                for r in rules {
                    buf.push_str(&format!(
                        "{:<38} {:<8} {:<10} {:<24} {}\n",
                        r.id,
                        r.language,
                        r.default_severity.as_str(),
                        r.pillar.label(),
                        r.summary
                    ));
                }
                if let Err(e) = write_stdout(&buf) {
                    eprintln!("agentlint error: {e}");
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        Command::Explain { rule_id } => match engine.explain_rule(&rule_id) {
            Ok(meta) => {
                let comment_prefix = if matches!(meta.language.as_str(), "sql" | "lean") {
                    "--"
                } else {
                    "//"
                };
                let text = format!(
                    "Rule:     {}\nLanguage: {}\nPillar:   {}\nDefault:  {}\n\nSummary:\n  {}\n\nWhy Agents Care:\n  {}\n\nConfiguration (`agentlint.toml`):\n  [rules]\n  \"{}\" = \"off\" # or \"info\" | \"warning\" | \"error\"\n\nInline Suppression (requires explicit justification):\n  {} agentlint-ignore[{}]: <specific technical reason>\n",
                    meta.id,
                    meta.language,
                    meta.pillar.label(),
                    meta.default_severity.as_str(),
                    meta.summary,
                    meta.why_agents_care,
                    meta.id,
                    comment_prefix,
                    meta.id
                );
                if let Err(e) = write_stdout(&text) {
                    eprintln!("agentlint error: {e}");
                    return ExitCode::FAILURE;
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("agentlint error: {e}");
                ExitCode::FAILURE
            }
        },
    }
}

/// Atomic, symlink-safe writer for `agentlint.toml`:
/// - Without `--force`, uses `create_new(true)` (`O_CREAT | O_EXCL`) which atomically refuses
///   both existing files AND dangling symlinks.
/// - With `--force`, inspects `symlink_metadata` to refuse symlinks, writes to a sibling temp file,
///   syncs it, and atomically replaces the destination via `fs::rename`.
fn write_config_safely(target: &Path, content: &str, force: bool) -> Result<(), String> {
    if !force {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .map_err(|e| {
                if e.kind() == ErrorKind::AlreadyExists {
                    format!(
                        "`{}` already exists (pass `--force` to overwrite)",
                        target.display()
                    )
                } else {
                    format!("failed to create `{}`: {e}", target.display())
                }
            })?;
        f.write_all(content.as_bytes())
            .map_err(|e| format!("failed to write `{}`: {e}", target.display()))?;
        f.sync_all()
            .map_err(|e| format!("failed to sync `{}`: {e}", target.display()))?;
        return Ok(());
    }

    write_atomic_no_symlink(target, content)
}

fn write_baseline_file(
    target: &Path,
    diagnostics: &[agentlint_core::diagnostic::Diagnostic],
) -> Result<(), String> {
    let bl = BaselineFile::from_diagnostics(diagnostics);
    let json = bl.to_json_pretty()?;
    write_atomic_no_symlink(target, &format!("{json}\n"))
}

fn write_atomic_no_symlink(target: &Path, content: &str) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(target)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "refusing to write through symlink `{}`",
            target.display()
        ));
    }

    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let fname = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("agentlint.out");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();

    let mut tmp_path = None;
    let mut tmp_file = None;
    for attempt in 0u32..16 {
        let cand = parent.join(format!(".{fname}.tmp.{pid}.{nanos}.{attempt}"));
        match OpenOptions::new().write(true).create_new(true).open(&cand) {
            Ok(f) => {
                tmp_path = Some(cand);
                tmp_file = Some(f);
                break;
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "failed to create temp file near `{}`: {e}",
                    target.display()
                ));
            }
        }
    }

    let (tmp_path, mut f) = match (tmp_path, tmp_file) {
        (Some(p), Some(f)) => (p, f),
        _ => {
            return Err(format!(
                "could not allocate unique temp file for `{}`",
                target.display()
            ));
        }
    };

    if let Err(e) = f.write_all(content.as_bytes()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write `{}`: {e}", target.display()));
    }
    if let Err(e) = f.sync_all() {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to sync `{}`: {e}", target.display()));
    }
    drop(f);

    // Re-check symlink immediately before rename to minimize race window.
    if let Ok(meta) = fs::symlink_metadata(target)
        && meta.file_type().is_symlink()
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "refusing to replace symlink `{}`",
            target.display()
        ));
    }

    if let Err(e) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to replace `{}`: {e}", target.display()));
    }
    Ok(())
}

/// BrokenPipe-safe stdout writer so piping into `head` / `jq` never panics with exit 101.
fn write_stdout(text: &str) -> Result<(), String> {
    let mut out = io::stdout().lock();
    match out.write_all(text.as_bytes()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(format!("stdout write failed: {e}")),
    }
}

fn print_report(
    report: &agentlint_core::report::AuditReport,
    format: OutputFormat,
    max_diagnostics: usize,
) -> Result<(), String> {
    match format {
        OutputFormat::Human => {
            let limit = if max_diagnostics == 0 {
                report.diagnostics.len()
            } else {
                max_diagnostics
            };
            write_stdout(&report.render_human(limit))
        }
        OutputFormat::Agent => {
            let json = serde_json::to_string_pretty(report)
                .map_err(|e| format!("JSON serialization failed: {e}"))?;
            write_stdout(&format!("{json}\n"))
        }
        OutputFormat::AgentMd => write_stdout(&report.render_agent_markdown(max_diagnostics)),
        OutputFormat::Sarif => {
            let sarif = report.render_sarif()?;
            write_stdout(&format!("{sarif}\n"))
        }
    }
}
