#![forbid(unsafe_code)]

mod extract;
mod extract_imports;
mod packages;
mod rules;
mod rules_config;

use agentlint_core::diagnostic::{Diagnostic, RuleMeta};
use agentlint_core::graph::WorkspaceContext;
use agentlint_core::ir::{FileFacts, PackageManifest};
use agentlint_core::plugin::LanguagePlugin;
use agentlint_core::walk::WalkedFile;
use std::path::Path;

pub struct JsPlugin;

impl JsPlugin {
    pub fn new() -> Self {
        Self
    }
}

impl Default for JsPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguagePlugin for JsPlugin {
    fn id(&self) -> &'static str {
        "js"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["ts", "typescript", "javascript", "tsx", "jsx"]
    }

    fn display_name(&self) -> &'static str {
        "JavaScript / TypeScript"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["js", "mjs", "cjs", "jsx", "ts", "tsx", "mts", "cts"]
    }

    fn rules(&self) -> Vec<RuleMeta> {
        let mut r = rules::js_rule_metas();
        r.extend(rules_config::config_rule_metas());
        r
    }

    fn discover_packages(
        &self,
        root: &Path,
        walked_files: &[WalkedFile],
    ) -> Result<Vec<PackageManifest>, String> {
        packages::discover_js_packages(root, walked_files)
    }

    fn extract_file(
        &self,
        _root: &Path,
        rel_path: &str,
        source: &str,
        package: Option<&str>,
        is_test_file: bool,
    ) -> FileFacts {
        extract::extract_js_file(rel_path, source, package, is_test_file)
    }

    fn run_rules(&self, _ctx: &WorkspaceContext<'_>, _file: &FileFacts) -> Vec<Diagnostic> {
        Vec::new()
    }

    fn audit_configs(&self, root: &Path, ctx: &WorkspaceContext<'_>) -> Vec<Diagnostic> {
        rules_config::audit_js_configs(root, ctx)
    }
}
