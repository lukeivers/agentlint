#![forbid(unsafe_code)]

pub mod lakefile_lean;
pub mod lexer;
pub mod packages;
pub mod parser;
mod parser_decl;
pub mod rules;
pub mod rules_config;
pub mod syntax;
pub mod tactics;

use agentlint_core::diagnostic::{Diagnostic, RuleMeta};
use agentlint_core::graph::WorkspaceContext;
use agentlint_core::ir::{
    EnumFact, FileFacts, FunctionFact, ImplFact, ImportFact, PackageManifest, StructFact,
    SymbolRefFact, TraitFact, TraitUseFact, TraitUseKind, estimate_tokens, is_generated_source,
};
use agentlint_core::plugin::LanguagePlugin;
use agentlint_core::walk::WalkedFile;
use lexer::lex_lean;
use packages::{LakePackageInfo, discover_lake_packages, resolve_lean_file_layout};
use parser::parse_lean;
use rules::{lean_source_rule_metas, run_lean_graph_rules, run_lean_source_rules};
use rules_config::{audit_lean_configs, lean_config_rule_metas};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use syntax::DeclKind;

pub struct LeanPlugin {
    lake_cache: RwLock<HashMap<PathBuf, Vec<LakePackageInfo>>>,
}

impl LeanPlugin {
    pub fn new() -> Self {
        Self {
            lake_cache: RwLock::new(HashMap::new()),
        }
    }
}

impl Default for LeanPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguagePlugin for LeanPlugin {
    fn id(&self) -> &'static str {
        "lean"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["lean4"]
    }

    fn display_name(&self) -> &'static str {
        "Lean 4"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["lean"]
    }

    fn rules(&self) -> Vec<RuleMeta> {
        let mut r = lean_source_rule_metas();
        r.extend(lean_config_rule_metas());
        r
    }

    fn discover_packages(
        &self,
        root: &Path,
        walked_files: &[WalkedFile],
    ) -> Result<Vec<PackageManifest>, String> {
        let (infos, manifests) = discover_lake_packages(root, walked_files)?;
        let mut guard = self
            .lake_cache
            .write()
            .unwrap_or_else(|e| e.into_inner());
        guard.insert(root.to_path_buf(), infos);
        Ok(manifests)
    }

    fn extract_file(
        &self,
        root: &Path,
        rel_path: &str,
        source: &str,
        package: Option<&str>,
        is_test_file: bool,
    ) -> FileFacts {
        let (module_segments, is_lib_root, mut is_entrypoint) = {
            let guard = self.lake_cache.read().unwrap_or_else(|e| e.into_inner());
            let pkgs = guard.get(root).map(Vec::as_slice).unwrap_or(&[]);
            resolve_lean_file_layout(rel_path, pkgs)
        };

        let total_lines = source.lines().count();
        let total_tokens = estimate_tokens(source);
        let first_line = source.lines().next().unwrap_or("").to_string();
        let is_generated = is_generated_source(source, "lean");

        let lexed = lex_lean(source);
        let parse_error = if lexed.errors.is_empty() {
            None
        } else {
            Some(
                lexed
                    .errors
                    .iter()
                    .map(|e| format!("line {}:{}: {}", e.line, e.col, e.message))
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        };

        let parsed = parse_lean(source, &lexed.tokens);
        if parsed.defines_main {
            is_entrypoint = true;
        }

        let pending_diagnostics =
            run_lean_source_rules(rel_path, &parsed, is_test_file, is_generated);

        let mut functions = Vec::new();
        let mut structs = Vec::new();
        let mut enums = Vec::new();
        let mut traits = Vec::new();
        let mut impls = Vec::new();

        for decl in &parsed.decls {
            let is_public = !decl.modifiers.is_private;
            match decl.kind {
                DeclKind::Theorem
                | DeclKind::Lemma
                | DeclKind::Def
                | DeclKind::Abbrev
                | DeclKind::Opaque
                | DeclKind::Axiom => {
                    let slice = &source[decl.start_byte..decl.end_byte.min(source.len())];
                    functions.push(FunctionFact {
                        name: decl.name.clone(),
                        qualified_name: decl.qualified_name.clone(),
                        is_public,
                        in_test: is_test_file,
                        returns_result: false,
                        has_allow_dead_code: false,
                        line: decl.line,
                        end_line: decl.end_line,
                        ast_nodes: decl.body_ast_nodes,
                        tokens: estimate_tokens(slice),
                        body_hash: decl.body_hash,
                    });
                }
                DeclKind::Structure => {
                    structs.push(StructFact {
                        name: decl.name.clone(),
                        fields: decl.fields_or_ctors.clone(),
                        is_public,
                        line: decl.line,
                        in_test: is_test_file,
                    });
                }
                DeclKind::Inductive => {
                    enums.push(EnumFact {
                        name: decl.name.clone(),
                        variants: decl.fields_or_ctors.clone(),
                        is_public,
                        is_non_exhaustive: false,
                        line: decl.line,
                        in_test: is_test_file,
                    });
                }
                DeclKind::Class => {
                    traits.push(TraitFact {
                        name: decl.name.clone(),
                        is_public,
                        method_count: decl.fields_or_ctors.len(),
                        line: decl.line,
                        in_test: is_test_file,
                    });
                }
                DeclKind::Instance => {
                    if let Some(target) = &decl.target_type {
                        impls.push(ImplFact {
                            trait_name: decl.class_name.clone(),
                            target_type: target.clone(),
                            line: decl.line,
                            in_test: is_test_file,
                        });
                    }
                }
                DeclKind::Example | DeclKind::Macro | DeclKind::Syntax | DeclKind::Elab => {}
            }
        }

        let trait_uses = parsed
            .trait_uses
            .into_iter()
            .map(|t| TraitUseFact {
                trait_name: t,
                kind: TraitUseKind::GenericBound,
                in_test: is_test_file,
            })
            .collect();

        let is_lean_module = parsed.has_module_header;
        let imports = parsed
            .imports
            .into_iter()
            .map(|imp| ImportFact {
                target_package: imp.segments.first().cloned(),
                raw_path: imp.raw_path,
                target_segments: imp.segments,
                imported_symbols: Vec::new(),
                is_wildcard: false,
                is_reexport: false,
                // In Lean 4.22+ `module` files, bare `import Foo` is private by default;
                // only `public import Foo` re-exports into the public `.olean` interface.
                is_private_import: (is_lean_module && !imp.is_public) || imp.is_private,
                line: imp.line,
                in_test: is_test_file,
            })
            .collect();

        // Populate `symbol_refs` only (avoiding duplicating every Lean identifier into `calls`;
        // core `dead-safety-helper`, `authority`, and `mandatory_pair` all inspect `symbol_refs`).
        let symbol_refs: Vec<SymbolRefFact> = parsed
            .symbol_refs
            .into_iter()
            .map(|sref| SymbolRefFact {
                name: sref.name,
                full_path: sref.full_path,
                in_test: is_test_file,
                line: sref.line,
            })
            .collect();

        FileFacts {
            rel_path: rel_path.to_string(),
            package: package.map(str::to_string),
            module_segments,
            language: "lean".into(),
            is_test_file,
            is_generated,
            is_entrypoint,
            is_lib_root,
            is_lean_module,
            total_lines,
            prod_lines: if is_test_file { 0 } else { total_lines },
            total_tokens,
            prod_tokens: if is_test_file { 0 } else { total_tokens },
            test_tokens: if is_test_file { total_tokens } else { 0 },
            first_line,
            inline_suppressions: Vec::new(),
            test_line_ranges: Vec::new(),
            enums,
            structs,
            traits,
            impls,
            trait_uses,
            functions,
            imports,
            reexports: Vec::new(),
            calls: Vec::new(),
            symbol_refs,
            wildcard_matches: Vec::new(),
            swallowed_calls: Vec::new(),
            custom_facts: Vec::new(),
            pending_diagnostics,
            parse_error,
        }
    }

    fn run_rules(&self, ctx: &WorkspaceContext<'_>, file: &FileFacts) -> Vec<Diagnostic> {
        run_lean_graph_rules(ctx, file)
    }

    fn audit_configs(&self, root: &Path, ctx: &WorkspaceContext<'_>) -> Vec<Diagnostic> {
        let guard = self.lake_cache.read().unwrap_or_else(|e| e.into_inner());
        let cached = guard.get(root).map(Vec::as_slice);
        audit_lean_configs(root, ctx, cached)
    }
}
