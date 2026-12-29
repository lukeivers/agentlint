#![forbid(unsafe_code)]

mod deser_bounds;
mod extract;
mod extract_meta;
mod numeric_helpers;
mod packages;
mod rules_ast;
mod rules_config;
mod rules_io_errors;
mod rules_numeric_caps;

use agentlint_core::diagnostic::{Diagnostic, RuleMeta};
use agentlint_core::graph::WorkspaceContext;
use agentlint_core::ir::{FileFacts, PackageManifest};
use agentlint_core::plugin::LanguagePlugin;
use agentlint_core::walk::WalkedFile;
use std::path::Path;

pub struct RustPlugin;

impl RustPlugin {
    pub fn new() -> Self {
        Self
    }
}

impl Default for RustPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguagePlugin for RustPlugin {
    fn id(&self) -> &'static str {
        "rust"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["rs"]
    }

    fn display_name(&self) -> &'static str {
        "Rust"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["rs"]
    }

    fn rules(&self) -> Vec<RuleMeta> {
        let mut r = rules_ast::ast_rule_metas();
        r.extend(rules_io_errors::io_rule_metas());
        r.extend(rules_numeric_caps::numeric_rule_metas());
        r.extend(rules_config::config_rule_metas());
        r
    }

    fn discover_packages(
        &self,
        root: &Path,
        walked_files: &[WalkedFile],
    ) -> Result<Vec<PackageManifest>, String> {
        packages::discover_rust_packages(root, walked_files)
    }

    fn extract_file(
        &self,
        _root: &Path,
        rel_path: &str,
        source: &str,
        package: Option<&str>,
        is_test_file: bool,
    ) -> FileFacts {
        extract::extract_rust_file(rel_path, source, package, is_test_file)
    }

    /// Pass 2: ZERO re-parsing! Resolves Pass-1 wildcard matches and swallowed calls
    /// against the cross-file workspace index in microseconds.
    fn run_rules(&self, ctx: &WorkspaceContext<'_>, file: &FileFacts) -> Vec<Diagnostic> {
        if file.is_test_file {
            return Vec::new();
        }
        let mut out = rules_ast::resolve_wildcard_matches(ctx, file);
        out.extend(rules_io_errors::resolve_swallowed_calls(ctx, file));
        out
    }

    fn audit_configs(&self, root: &Path, ctx: &WorkspaceContext<'_>) -> Vec<Diagnostic> {
        rules_config::audit_rust_configs(root, ctx)
    }
}
