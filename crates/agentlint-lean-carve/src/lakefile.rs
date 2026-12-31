#![forbid(unsafe_code)]

use crate::mathlib_index::MathlibIndex;
use crate::repo_graph::RepoLeanGraph;
use crate::{safe_join_relative, validate_module_name, write_atomic_no_symlink};
use regex::Regex;
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Standard Lean 4 axioms permitted for sound theorem verification.
pub const STANDARD_AXIOMS: &[&str] = &["propext", "Classical.choice", "Quot.sound"];

#[derive(Debug, Clone, Serialize)]
pub struct LakefileSanitizeReport {
    pub path: String,
    pub removed_thread_flags: Vec<String>,
    pub added_targets: Vec<String>,
    pub changed: bool,
    pub applied: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SliceVerificationReceipt {
    pub timestamp_unix: u64,
    pub repo_root: String,
    pub lake_target: String,
    pub module: String,
    pub theorem: String,
    pub expected_type: Option<String>,
    pub lean_toolchain: Option<String>,
    pub build_elapsed_secs: f64,
    pub audit_elapsed_secs: f64,
    pub local_cone_files: usize,
    pub bare_mathlib_files: usize,
    pub transitive_mathlib_modules: Option<usize>,
    pub axioms: Vec<String>,
    pub standard_axioms_only: bool,
    pub evicted_build_files: usize,
}

/// Sanitizes `lakefile.toml` by stripping hostile per-process `-j<N>` thread flags from
/// `weakLeanArgs` / `moreLeanArgs` and appending any requested standalone `[[lean_lib]]` targets.
/// Fails closed if the input or rewritten output is not valid TOML.
pub fn sanitize_lakefile_toml(
    repo_root: &Path,
    add_targets: &[(String, String)],
    apply: bool,
) -> Result<LakefileSanitizeReport, String> {
    let path = repo_root.join("lakefile.toml");
    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;

    let parsed: toml::Value = toml::from_str(&raw)
        .map_err(|e| format!("`{}` is not valid TOML: {e}", path.display()))?;

    let existing_libs: HashSet<String> = parsed
        .get("lean_lib")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.get("name").and_then(|n| n.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    for (name, root_mod) in add_targets {
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(format!("invalid Lake library target name `{name}`"));
        }
        validate_module_name(root_mod)?;
    }

    static THREAD_FLAG_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""-j\d+""#).expect("valid regex"));

    let mut removed_thread_flags = Vec::new();
    let mut out_lines: Vec<String> = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        let is_args_line = (trimmed.starts_with("weakLeanArgs") || trimmed.starts_with("moreLeanArgs"))
            && trimmed.contains('=')
            && THREAD_FLAG_RE.is_match(trimmed);
        if is_args_line {
            let mut line_flags = Vec::new();
            for m in THREAD_FLAG_RE.find_iter(trimmed) {
                line_flags.push(m.as_str().trim_matches('"').to_string());
            }
            removed_thread_flags.extend(line_flags.iter().cloned());

            // Parse the array cleanly via TOML to preserve any non-`-jN` args (e.g. `--tstack=...`).
            if let Ok(tbl) = toml::from_str::<toml::Table>(trimmed)
                && let Some((key, toml::Value::Array(items))) = tbl.into_iter().next()
            {
                let kept: Vec<String> = items
                    .into_iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .filter(|arg| !is_thread_flag(arg))
                    .collect();
                if kept.is_empty() {
                    out_lines.push(format!(
                        "# Removed nested per-process thread flag(s) from `{key}`; control concurrency via LEAN_NUM_THREADS."
                    ));
                } else {
                    let rendered = kept
                        .iter()
                        .map(|s| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
                        .collect::<Vec<_>>()
                        .join(", ");
                    out_lines.push(format!("{key} = [{rendered}]"));
                }
                continue;
            }
        }
        out_lines.push(line.to_string());
    }

    let mut added_targets = Vec::new();
    for (name, root_mod) in add_targets {
        if existing_libs.contains(name) {
            continue;
        }
        if out_lines.last().is_some_and(|l| !l.trim().is_empty()) {
            out_lines.push(String::new());
        }
        out_lines.push("[[lean_lib]]".into());
        out_lines.push(format!("name = \"{name}\""));
        out_lines.push("roots = []".into());
        out_lines.push(format!("globs = [\"{root_mod}\"]"));
        out_lines.push("leanOptions = [{name = \"autoImplicit\", value = false}]".into());
        added_targets.push(format!("{name}={root_mod}"));
    }

    let mut rewritten = out_lines.join("\n");
    if raw.ends_with('\n') || !rewritten.ends_with('\n') {
        rewritten.push('\n');
    }

    // Fail closed if rewritten manifest is not valid TOML.
    toml::from_str::<toml::Value>(&rewritten)
        .map_err(|e| format!("sanitized `lakefile.toml` failed TOML validation: {e}"))?;

    let changed = rewritten != raw;
    if changed && apply {
        write_atomic_no_symlink(&path, &rewritten)?;
    }

    Ok(LakefileSanitizeReport {
        path: path.display().to_string(),
        removed_thread_flags,
        added_targets,
        changed,
        applied: apply && changed,
    })
}

fn is_thread_flag(arg: &str) -> bool {
    let Some(rest) = arg.strip_prefix("-j") else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
}

/// Builds a standalone Lake target under bounded `LEAN_NUM_THREADS`, runs an exact Lean kernel
/// `#check` + `#print axioms` audit, fails closed on any non-standard axiom (`sorryAx`, custom
/// axioms), optionally evicts the slice's local `.lake/build` `.olean`s, and writes a JSON receipt.
#[allow(clippy::too_many_arguments)]
pub fn verify_slice(
    repo: &RepoLeanGraph,
    lake_target: &str,
    module_name: &str,
    theorem_name: &str,
    expected_type: Option<&str>,
    threads: usize,
    evict_build: bool,
    receipt_path: Option<&Path>,
    mathlib: Option<&MathlibIndex>,
) -> Result<SliceVerificationReceipt, String> {
    validate_module_name(module_name)?;
    validate_module_name(theorem_name)?;
    if let Some(ty) = expected_type
        && (ty.contains('\n') || ty.contains('\r') || ty.contains('#'))
    {
        return Err("`--expected-type` must be a single-line Lean type expression without commands".into());
    }

    let cone = repo.cone_of(module_name, false)?;
    let bare_ml = cone
        .iter()
        .filter(|&&id| repo.nodes[id].has_bare_mathlib)
        .count();

    let transitive_ml = mathlib.map(|ml| {
        if bare_ml > 0 {
            ml.modules.len()
        } else {
            let seeds: HashSet<&str> = cone
                .iter()
                .flat_map(|&id| repo.nodes[id].direct_mathlib_imports.iter().map(String::as_str))
                .collect();
            ml.union_cone_size(seeds)
        }
    });

    // 1. Build target via Lake with bounded threads.
    let build_t0 = Instant::now();
    let build_out = Command::new("lake")
        .args(["build", "--no-ansi", lake_target])
        .current_dir(&repo.root)
        .env("LEAN_NUM_THREADS", threads.max(1).to_string())
        .output()
        .map_err(|e| format!("failed to run `lake build {lake_target}`: {e}"))?;
    let build_elapsed = build_t0.elapsed().as_secs_f64();

    if !build_out.status.success() {
        let stderr = String::from_utf8_lossy(&build_out.stderr);
        let stdout = String::from_utf8_lossy(&build_out.stdout);
        return Err(format!(
            "`lake build {lake_target}` failed (exit {:?}):\n{}\n{}",
            build_out.status.code(),
            stdout,
            stderr
        ));
    }

    // 2. Kernel typecheck + `#print axioms` audit directly via `lean --stdin`.
    // When the target is a Lean 4 `module` file, auditing inside a `module` consumer preserves
    // exact transitive `#print axioms` soundness (catching `sorryAx` and custom axioms across
    // bare private imports) while avoiding loading private `.olean.private` proof cones.
    let target_is_module = repo
        .mod_to_id
        .get(module_name)
        .is_some_and(|&id| repo.nodes[id].is_module);
    let lean_path = collect_lean_path(&repo.root)?;
    let lean_bin = resolve_lean_binary(&repo.root);
    let mut audit_script = if target_is_module {
        format!("module\npublic import {module_name}\n")
    } else {
        format!("import {module_name}\n")
    };
    if let Some(ty) = expected_type {
        audit_script.push_str(&format!("#check ({theorem_name} : {ty})\n"));
    } else {
        audit_script.push_str(&format!("#check @{theorem_name}\n"));
    }
    audit_script.push_str(&format!("#print axioms {theorem_name}\n"));

    let audit_t0 = Instant::now();
    let mut child = Command::new(&lean_bin)
        .arg("--stdin")
        .current_dir(&repo.root)
        .env("LEAN_PATH", &lean_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn `{}`: {e}", lean_bin.display()))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(audit_script.as_bytes())
            .map_err(|e| format!("failed writing audit script to lean stdin: {e}"))?;
    }
    let audit_out = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for lean audit: {e}"))?;
    let audit_elapsed = audit_t0.elapsed().as_secs_f64();

    let audit_stdout = String::from_utf8_lossy(&audit_out.stdout).into_owned();
    let audit_stderr = String::from_utf8_lossy(&audit_out.stderr).into_owned();
    if !audit_out.status.success() {
        return Err(format!(
            "Lean kernel audit failed for `{theorem_name}`:\n{audit_stdout}\n{audit_stderr}"
        ));
    }

    let (axioms, standard_only) = parse_and_validate_axioms(&audit_stdout, theorem_name)?;
    if !standard_only {
        return Err(format!(
            "FAIL-CLOSED: `{theorem_name}` depends on non-standard axiom(s): {:?}",
            axioms
        ));
    }

    // 3. Optional streaming eviction of this slice's local build outputs to preserve laptop disk.
    let evicted = if evict_build {
        evict_slice_build_artifacts(&repo.root, repo, &cone)?
    } else {
        0
    };

    let toolchain = fs::read_to_string(repo.root.join("lean-toolchain"))
        .ok()
        .map(|s| s.trim().to_string());
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let receipt = SliceVerificationReceipt {
        timestamp_unix: ts,
        repo_root: repo.root.display().to_string(),
        lake_target: lake_target.to_string(),
        module: module_name.to_string(),
        theorem: theorem_name.to_string(),
        expected_type: expected_type.map(str::to_string),
        lean_toolchain: toolchain,
        build_elapsed_secs: (build_elapsed * 100.0).round() / 100.0,
        audit_elapsed_secs: (audit_elapsed * 100.0).round() / 100.0,
        local_cone_files: cone.len(),
        bare_mathlib_files: bare_ml,
        transitive_mathlib_modules: transitive_ml,
        axioms,
        standard_axioms_only: standard_only,
        evicted_build_files: evicted,
    };

    if let Some(rp) = receipt_path {
        let json = serde_json::to_string_pretty(&receipt)
            .map_err(|e| format!("failed to serialize verification receipt: {e}"))?;
        write_atomic_no_symlink(rp, &format!("{json}\n"))?;
    }

    Ok(receipt)
}

/// Parses `#print axioms` output and fails closed if missing or if any non-standard axiom appears.
pub fn parse_and_validate_axioms(
    stdout: &str,
    theorem_name: &str,
) -> Result<(Vec<String>, bool), String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.contains("does not depend on any axioms") {
            return Ok((Vec::new(), true));
        }
        if let Some(idx) = trimmed.find("depends on axioms:") {
            let rest = trimmed[idx + "depends on axioms:".len()..].trim();
            let inner = rest
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .ok_or_else(|| format!("malformed `#print axioms` line: `{trimmed}`"))?;
            let axioms: Vec<String> = inner
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let standard_only = axioms
                .iter()
                .all(|ax| STANDARD_AXIOMS.contains(&ax.as_str()));
            return Ok((axioms, standard_only));
        }
    }
    Err(format!(
        "could not find `#print axioms` output for `{theorem_name}` in Lean output:\n{stdout}"
    ))
}

fn collect_lean_path(repo_root: &Path) -> Result<String, String> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let pkg_dir = repo_root.join(".lake/packages");
    let pkg_dir_ok = fs::symlink_metadata(&pkg_dir)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_dir());
    if pkg_dir_ok && let Ok(entries) = fs::read_dir(&pkg_dir) {
        let mut pkg_paths: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|ft| !ft.is_symlink() && ft.is_dir()))
            .map(|e| e.path().join(".lake/build/lib/lean"))
            .filter(|p| {
                fs::symlink_metadata(p)
                    .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_dir())
            })
            .collect();
        pkg_paths.sort();
        dirs.extend(pkg_paths);
    }
    let local_lib = repo_root.join(".lake/build/lib/lean");
    if local_lib.is_dir() {
        dirs.push(local_lib);
    }
    if dirs.is_empty() {
        return Err(format!(
            "no compiled `.lake/build/lib/lean` directories found under `{}`",
            repo_root.display()
        ));
    }
    let sep = if cfg!(windows) { ";" } else { ":" };
    Ok(dirs
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(sep))
}

fn resolve_lean_binary(repo_root: &Path) -> PathBuf {
    if let Ok(tc) = fs::read_to_string(repo_root.join("lean-toolchain")) {
        let trimmed = tc.trim();
        let dir_name = trimmed.replace('/', "--").replace(':', "---");
        if let Ok(home) = std::env::var("HOME") {
            let cand = PathBuf::from(home)
                .join(".elan/toolchains")
                .join(dir_name)
                .join("bin/lean");
            if cand.is_file() {
                return cand;
            }
        }
    }
    PathBuf::from("lean")
}

fn evict_slice_build_artifacts(
    repo_root: &Path,
    repo: &RepoLeanGraph,
    cone: &[usize],
) -> Result<usize, String> {
    let mut removed = 0usize;
    let lib_root = repo_root.join(".lake/build/lib/lean");
    let ir_root = repo_root.join(".lake/build/ir");

    for &id in cone {
        let mod_rel = repo.nodes[id].mod_name.replace('.', "/");
        for ext in [
            "olean",
            "olean.private",
            "olean.server",
            "ilean",
            "olean.hash",
            "ilean.hash",
            "trace",
        ] {
            if let Ok(p) = safe_join_relative(&lib_root, &format!("{mod_rel}.{ext}"))
                && fs::symlink_metadata(&p)
                    .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_file())
                && fs::remove_file(&p).is_ok()
            {
                removed += 1;
            }
        }
        for ext in ["c", "c.hash", "setup.json", "trace"] {
            if let Ok(p) = safe_join_relative(&ir_root, &format!("{mod_rel}.{ext}"))
                && fs::symlink_metadata(&p)
                    .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_file())
                && fs::remove_file(&p).is_ok()
            {
                removed += 1;
            }
        }
    }
    Ok(removed)
}
