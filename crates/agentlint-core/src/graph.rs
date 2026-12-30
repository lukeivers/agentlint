#![forbid(unsafe_code)]

use crate::config::AgentLintConfig;
use crate::ir::{EnumFact, FileFacts, PackageManifest};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct EnumLocation {
    pub file: String,
    pub language: String,
    pub package: Option<String>,
    pub fact: EnumFact,
}

#[derive(Debug, Clone)]
pub struct TraitImplLocation {
    pub file: String,
    pub language: String,
    pub target_type: String,
    pub line: usize,
    pub in_test: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ContextCone {
    pub reachable_files: usize,
    pub total_prod_tokens: usize,
    pub max_depth: usize,
    pub sample_chain: Vec<String>,
    /// Upstream hub that independently exceeds the cone budget and carries >= 80% of this file's cone.
    pub inherited_from: Option<String>,
    /// Number of downstream files inheriting cone bloat directly or transitively through this hub.
    pub downstream_inheritors: usize,
}

#[derive(Debug, Clone)]
pub struct CloneMember {
    pub file: String,
    pub package: Option<String>,
    pub fn_name: String,
    pub line: usize,
    pub ast_nodes: usize,
}

#[derive(Debug, Clone)]
pub struct CloneCluster {
    pub body_hash: u64,
    pub members: Vec<CloneMember>,
}

/// Generic method names that commonly return non-Result types in `std`/third-party types
/// and therefore must never match unqualified against `workspace_result_fns`.
pub(crate) const AMBIGUOUS_UNQUALIFIED_METHODS: &[&str] = &[
    "new", "default", "clone", "pop", "push", "get", "set", "insert", "remove", "next", "read",
    "write", "print", "log", "fmt", "send", "recv", "handle", "close", "flush", "drop", "len",
    "clear", "take", "replace", "swap", "parse", "from", "into", "try_into", "check", "run",
    "exec", "eval", "step", "call", "apply", "emit", "load", "save", "open", "create",
];

/// Cross-file, cross-language workspace graph and language-scoped symbol index built after Pass 1.
/// Kept intentionally lightweight (read-only contract) so language plugins only pull this small
/// surface instead of the graph-builder / barrel-resolver implementation.
pub struct WorkspaceGraph {
    pub packages: Vec<PackageManifest>,
    pub files: Vec<FileFacts>,
    pub file_by_path: HashMap<String, usize>,
    /// Exact Lean 4 full dot-separated module path (`["MyLib", "Algebra", "Ring"]`) -> Lean file indices.
    pub lean_module_index: HashMap<Vec<String>, Vec<usize>>,
    /// Keyed by `(language, enum_name)` so TS enums never contaminate Rust enum resolution.
    pub workspace_enums: HashMap<(String, String), Vec<EnumLocation>>,
    /// Keyed by `(language, variant_name)` -> list of enum names in that language.
    pub variant_to_enums: HashMap<(String, String), Vec<String>>,
    /// Keyed by `(language, fn_name)` where 100% of definitions in that language return `Result`.
    pub workspace_result_fns: HashSet<(String, String)>,
    /// Keyed by `(language, trait_name)`.
    pub trait_impls: HashMap<(String, String), Vec<TraitImplLocation>>,
    /// Keyed by `(language, trait_name)`.
    pub trait_poly_uses: HashMap<(String, String), usize>,
    /// Workspace-defined nominal types (structs + enums) keyed by `(language, type_name)`.
    pub workspace_nominal_types: HashSet<(String, String)>,
    /// Production call/ref counts scoped by `(language, package, symbol_name)`.
    pub call_sites_prod_scoped: HashMap<(String, Option<String>, String), usize>,
    /// Test call/ref counts scoped by `(language, package, symbol_name)`.
    pub call_sites_test_scoped: HashMap<(String, Option<String>, String), usize>,
    pub import_edges: BTreeMap<String, BTreeSet<String>>,
    /// Reverse production dependency map: `target_rel_path -> sorted list of workspace files importing it`.
    pub importers: HashMap<String, Vec<String>>,
    pub fan_in: HashMap<String, usize>,
    /// Inbound edges strictly from non-entrypoint production files (excludes binary `main.rs` / `src/bin/*.rs`).
    pub domain_fan_in: HashMap<String, usize>,
    /// Files that are pure explicit named re-export facades (no `export *`/`pub use *`, no local logic/deps).
    pub pure_explicit_barrels: HashSet<String>,
    /// Source files exposed as public package/subpath entrypoints (e.g. `package.json` `exports`/`bin`).
    pub package_exported_files: HashSet<String>,
    pub context_cones: HashMap<String, ContextCone>,
    pub clone_clusters: Vec<CloneCluster>,
}

pub struct WorkspaceContext<'a> {
    pub config: &'a AgentLintConfig,
    pub graph: &'a WorkspaceGraph,
}

impl WorkspaceGraph {
    pub fn is_workspace_enum_in_lang(&self, lang: &str, name: &str) -> bool {
        self.workspace_enums
            .contains_key(&(lang.to_string(), name.to_string()))
    }

    pub fn is_workspace_enum_non_exhaustive_in_lang(
        &self,
        lang: &str,
        package: Option<&str>,
        name: &str,
    ) -> bool {
        let Some(locs) = self
            .workspace_enums
            .get(&(lang.to_string(), name.to_string()))
        else {
            return false;
        };
        if let Some(pkg) = package {
            let same_pkg: Vec<_> = locs
                .iter()
                .filter(|l| l.package.as_deref() == Some(pkg))
                .collect();
            if !same_pkg.is_empty() {
                return same_pkg.iter().any(|l| l.fact.is_non_exhaustive);
            }
        }
        locs.iter().any(|l| l.fact.is_non_exhaustive)
    }

    pub fn is_workspace_nominal_type(&self, lang: &str, type_name: &str) -> bool {
        self.workspace_nominal_types
            .contains(&(lang.to_string(), type_name.to_string()))
    }

    pub fn is_workspace_result_fn(&self, lang: &str, name: &str) -> bool {
        self.workspace_result_fns
            .contains(&(lang.to_string(), name.to_string()))
    }

    pub fn scoped_call_count(
        &self,
        lang: &str,
        package: Option<&str>,
        name: &str,
        qualified_name: &str,
        in_test: bool,
    ) -> usize {
        let map = if in_test {
            &self.call_sites_test_scoped
        } else {
            &self.call_sites_prod_scoped
        };
        let key1 = (lang.to_string(), package.map(str::to_string), name.to_string());
        let base = map.get(&key1).copied().unwrap_or(0);
        if qualified_name != name {
            let key2 = (
                lang.to_string(),
                package.map(str::to_string),
                qualified_name.to_string(),
            );
            base + map.get(&key2).copied().unwrap_or(0)
        } else {
            base
        }
    }
}

pub fn normalize_pkg_ident(name: &str) -> String {
    name.replace('-', "_")
}
