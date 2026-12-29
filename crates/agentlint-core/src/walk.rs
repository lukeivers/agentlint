#![forbid(unsafe_code)]

use globset::{GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use std::path::{Component, Path, PathBuf};

/// Compiles a single glob with `literal_separator(true)` so `*` never crosses `/`
/// while `**` matches across directories (standard `.gitignore` / Ruff / ESLint semantics).
pub fn compile_strict_glob(pattern: &str) -> Result<GlobMatcher, String> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| format!("invalid glob `{pattern}`: {e}"))
}

/// Compiles a `GlobSet` with `literal_separator(true)` consistently across config, walker,
/// and invariant rules.
pub fn build_strict_globset(patterns: &[String]) -> Result<GlobSet, String> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let glob = GlobBuilder::new(pat)
            .literal_separator(true)
            .build()
            .map_err(|e| format!("invalid glob `{pat}`: {e}"))?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|e| format!("failed to build globset: {e}"))
}

/// Converts a workspace-relative path to a normalized POSIX-style string without corrupting
/// literal backslashes in Unix filenames, failing closed on non-UTF-8 paths.
pub fn rel_path_utf8(root: &Path, abs_path: &Path) -> Result<String, String> {
    let rel = abs_path.strip_prefix(root).map_err(|_| {
        format!(
            "path `{}` escapes workspace root `{}`",
            abs_path.display(),
            root.display()
        )
    })?;
    let mut segs = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(os) => {
                let s = os.to_str().ok_or_else(|| {
                    format!(
                        "non-UTF-8 path encountered in workspace: `{}`",
                        abs_path.display()
                    )
                })?;
                segs.push(s);
            }
            Component::CurDir => {}
            other => {
                return Err(format!(
                    "unexpected relative path component `{other:?}` in `{}`",
                    abs_path.display()
                ));
            }
        }
    }
    Ok(segs.join("/"))
}

/// Discovered file entry from the unified workspace walker.
#[derive(Debug, Clone)]
pub struct WalkedFile {
    pub abs_path: PathBuf,
    pub rel_path: String,
    pub file_name: String,
}

/// Single canonical workspace file walker shared by both source extraction and plugin
/// package discovery:
/// - Never follows symlinks (`follow_links(false)` + skips symlink entries).
/// - Respects `.gitignore`, `.git/info/exclude`, and `.agentlintignore` unless `no_ignore` is true.
/// - Applies `workspace.exclude` globs uniformly to both source files and package manifests.
/// - Only skips `target` directories when they are Cargo build roots (sibling of `Cargo.toml`),
///   never source modules like `src/target/`.
/// - Surfaces every filesystem traversal and non-UTF-8 error instead of discarding them.
pub fn walk_workspace(
    root: &Path,
    exclude: &GlobSet,
    no_ignore: bool,
) -> Result<Vec<WalkedFile>, String> {
    let mut builder = WalkBuilder::new(root);
    builder
        .follow_links(false)
        .hidden(false)
        .parents(false)
        .git_global(false)
        .git_ignore(!no_ignore)
        .git_exclude(!no_ignore)
        .ignore(!no_ignore)
        .require_git(false);

    if !no_ignore {
        builder.add_custom_ignore_filename(".agentlintignore");
    }

    let root_owned = root.to_path_buf();
    let exclude_owned = exclude.clone();

    builder.filter_entry(move |ent| {
        if ent.depth() == 0 {
            return true;
        }
        let ft = match ent.file_type() {
            Some(ft) => ft,
            None => return false,
        };
        // Never traverse symlinked files or directories.
        if ft.is_symlink() {
            return false;
        }
        if ft.is_dir() {
            let name = ent.file_name().to_str().unwrap_or("");
            if matches!(name, ".git" | "node_modules" | ".lake" | "__pycache__") {
                return false;
            }
            // Only skip `target` if it sits beside a Cargo.toml (Cargo build dir, not `src/target/`).
            if name == "target"
                && ent
                    .path()
                    .parent()
                    .is_some_and(|p| p.join("Cargo.toml").is_file())
            {
                return false;
            }
        }
        if let Ok(rel) = rel_path_utf8(&root_owned, ent.path()) {
            if exclude_owned.is_match(&rel) {
                return false;
            }
            if ft.is_dir() && exclude_owned.is_match(format!("{rel}/")) {
                return false;
            }
        }
        true
    });

    let mut out = Vec::new();
    for entry_res in builder.build() {
        let entry = entry_res.map_err(|e| format!("workspace traversal error: {e}"))?;
        if entry.depth() == 0 {
            continue;
        }
        let Some(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        let abs_path = entry.into_path();
        let rel_path = rel_path_utf8(root, &abs_path)?;
        if exclude.is_match(&rel_path) {
            continue;
        }
        let file_name = abs_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("non-UTF-8 filename: `{}`", abs_path.display()))?
            .to_string();
        out.push(WalkedFile {
            abs_path,
            rel_path,
            file_name,
        });
    }

    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(out)
}
