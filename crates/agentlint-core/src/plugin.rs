#![forbid(unsafe_code)]

use crate::diagnostic::{Diagnostic, RuleMeta};
use crate::graph::WorkspaceContext;
use crate::ir::{FileFacts, PackageManifest};
use crate::walk::WalkedFile;
use std::path::Path;

/// Pluggable language adapter trait.
///
/// Every language module (Rust, JS/TS, SQL, Python, C, Lean, Go, ...) implements this
/// trait to project source files into the shared `FileFacts` IR and contribute
/// language-specific invariant & hostile-config rules.
pub trait LanguagePlugin: Send + Sync {
    /// Canonical short identifier, e.g. `"rust"`, `"js"`, `"sql"`.
    fn id(&self) -> &'static str;

    /// Accepted CLI aliases for `--lang`, e.g. `&["ts", "typescript", "javascript"]`.
    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }

    /// Human-readable display name, e.g. `"Rust"`.
    fn display_name(&self) -> &'static str;

    /// File extensions owned by this plugin (without leading dot), e.g. `&["rs"]`.
    fn extensions(&self) -> &'static [&'static str];

    /// Metadata for every rule this plugin can emit.
    fn rules(&self) -> Vec<RuleMeta>;

    /// Discover language packages/crates/projects from the engine's unified walked file list
    /// (guaranteeing identical symlink, `.gitignore`, and `workspace.exclude` semantics).
    fn discover_packages(
        &self,
        root: &Path,
        walked_files: &[WalkedFile],
    ) -> Result<Vec<PackageManifest>, String>;

    /// Pass 1: parse a single source file into the language-agnostic `FileFacts` IR.
    fn extract_file(
        &self,
        root: &Path,
        rel_path: &str,
        source: &str,
        package: Option<&str>,
        is_test_file: bool,
    ) -> FileFacts;

    /// Pass 2: run language-specific rules with full read-only access to the workspace graph.
    fn run_rules(&self, ctx: &WorkspaceContext<'_>, file: &FileFacts) -> Vec<Diagnostic>;

    /// Pass 2: audit existing human-oriented linter/compiler configs for agent hostility.
    fn audit_configs(&self, root: &Path, ctx: &WorkspaceContext<'_>) -> Vec<Diagnostic>;
}
