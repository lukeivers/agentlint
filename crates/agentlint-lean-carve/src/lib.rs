#![forbid(unsafe_code)]

pub mod debarrel;
pub mod encapsulate;
pub mod lakefile;
pub mod mathlib_index;
pub mod repo_graph;

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Validates a relative path component or module-derived path to prevent directory traversal
/// (`..`, root prefixes, or embedded NUL bytes) before joining with a repository root.
pub fn safe_join_relative(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() || rel.contains('\0') {
        return Err(format!("invalid empty or NUL-containing path `{rel}`"));
    }
    let rel_path = Path::new(rel);
    for comp in rel_path.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "refusing path traversal or absolute segment in `{rel}`"
                ));
            }
        }
    }
    Ok(root.join(rel_path))
}

/// Validates a Lean dotted module name (e.g., `GaussianModel.Foundations.RiemannHypothesis`).
pub fn validate_module_name(mod_name: &str) -> Result<Vec<String>, String> {
    let trimmed = mod_name.trim();
    if trimmed.is_empty() {
        return Err("module name must not be empty".into());
    }
    let mut segs = Vec::new();
    for seg in trimmed.split('.') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.contains('/')
            || seg.contains('\\')
            || seg.contains('\0')
            || !seg
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '\'' || c == '₀' || c == '₁' || c == '₂')
        {
            return Err(format!("invalid Lean module name `{mod_name}`"));
        }
        segs.push(seg.to_string());
    }
    Ok(segs)
}

/// Converts a validated Lean module name (`A.B.C`) to a safe relative `.lean` path (`A/B/C.lean`).
pub fn module_to_rel_path(mod_name: &str) -> Result<String, String> {
    let segs = validate_module_name(mod_name)?;
    Ok(format!("{}.lean", segs.join("/")))
}

/// Symlink-safe atomic file writer: refuses symlinks at destination, writes to a unique sibling
/// temp file (`create_new`), flushes with `sync_all`, re-verifies no symlink race, and renames.
pub fn write_atomic_no_symlink(target: &Path, content: &str) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(target)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "refusing to write through symlink `{}`",
            target.display()
        ));
    }

    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() && !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create parent directory `{}`: {e}",
                parent.display()
            )
        })?;
    }

    let fname = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("carve.out");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();

    let mut tmp_path = None;
    let mut tmp_file = None;
    for attempt in 0u32..32 {
        let cand = parent.join(format!(".{fname}.carve.{pid}.{nanos}.{attempt}"));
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

/// Discovers the Mathlib source root (`<repo>/.lake/packages/mathlib`) unless overridden.
pub fn locate_mathlib_root(repo_root: &Path, explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if p.join("Mathlib").is_dir() {
            return Ok(p.to_path_buf());
        }
        if p.file_name().and_then(|n| n.to_str()) == Some("Mathlib") && p.is_dir() {
            return Ok(p.parent().unwrap_or(p).to_path_buf());
        }
        return Err(format!(
            "explicit `--mathlib` path `{}` does not contain a `Mathlib/` directory",
            p.display()
        ));
    }
    let default_pkg = repo_root.join(".lake/packages/mathlib");
    if default_pkg.join("Mathlib").is_dir() {
        return Ok(default_pkg);
    }
    if repo_root.join("Mathlib").is_dir() {
        return Ok(repo_root.to_path_buf());
    }
    Err(format!(
        "could not locate Mathlib under `{}` (expected `.lake/packages/mathlib/Mathlib` or pass `--mathlib <dir>`)",
        repo_root.display()
    ))
}

/// Updates nested Lean block-comment depth (`/- ... -/`) while scanning a line.
pub fn update_lean_block_comment_depth(trimmed: &str, depth: &mut usize) {
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'/' && bytes[i + 1] == b'-' {
            *depth += 1;
            i += 2;
        } else if bytes[i] == b'-' && bytes[i + 1] == b'/' && *depth > 0 {
            *depth -= 1;
            i += 2;
        } else {
            i += 1;
        }
    }
}
