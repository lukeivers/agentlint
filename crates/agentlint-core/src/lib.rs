#![forbid(unsafe_code)]

pub mod baseline;
pub mod config;
pub mod diagnostic;
pub mod graph;
mod graph_barrels;
mod graph_build;
mod graph_resolve;
pub mod invariants;
mod invariants_match;
pub mod ir;
pub mod plugin;
pub mod report;
pub mod rules;
mod selector;
pub mod suppress;
pub mod walk;

use baseline::BaselineFile;
use config::{AgentLintConfig, RuleLevelOverride, WorkspaceConfig};
use diagnostic::{Diagnostic, RuleMeta, Severity};
use globset::GlobMatcher;
use graph::WorkspaceContext;
use graph_build::build_workspace_graph;
use invariants::PerFileInvariantScanner;
use ir::{FileFacts, PackageManifest};
use plugin::LanguagePlugin;
use rayon::prelude::*;
use report::{AuditReport, HotspotEntry, LanguageStats, pillar_sort_key};
use selector::{
    apply_rule_config, detect_workspace_root, find_owning_package, format_starter_config,
    make_error_file_facts, normalize_only_selectors, validate_rule_keys,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Instant;
use suppress::{apply_inline_suppressions, parse_inline_suppressions};
use walk::{build_strict_globset, compile_strict_glob, rel_path_utf8, walk_workspace};

#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    pub config_path: Option<PathBuf>,
    pub only_paths: Vec<String>,
    pub only_languages: Vec<String>,
    pub select_rules: Vec<String>,
    pub ignore_rules: Vec<String>,
    pub baseline_path: Option<PathBuf>,
    pub no_ignore: bool,
    pub min_severity: Option<Severity>,
}

pub struct Engine {
    plugins: Vec<Box<dyn LanguagePlugin>>,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    pub fn new() -> Self {
        Self {
            plugins: Vec::new(),
        }
    }

    pub fn register_plugin(&mut self, plugin: Box<dyn LanguagePlugin>) {
        self.plugins.push(plugin);
    }

    pub fn all_rules(&self) -> Vec<RuleMeta> {
        let mut all = rules::core_rule_metas();
        all.extend(suppress::suppression_rule_metas());
        all.extend(invariants::invariant_rule_metas());
        for p in &self.plugins {
            all.extend(p.rules());
        }
        all.sort_by(|a, b| a.id.cmp(&b.id));
        all
    }

    pub fn explain_rule(&self, id: &str) -> Result<RuleMeta, String> {
        let all = self.all_rules();
        if let Some(meta) = all.into_iter().find(|r| r.id == id) {
            return Ok(meta);
        }
        let suggestions: Vec<String> = self
            .all_rules()
            .into_iter()
            .filter(|r| r.id.contains(id) || id.contains(&r.language))
            .take(5)
            .map(|r| r.id)
            .collect();
        if suggestions.is_empty() {
            Err(format!(
                "unknown rule `{id}` (run `agentlint rules` to list all registered rules)"
            ))
        } else {
            Err(format!(
                "unknown rule `{id}`. Did you mean one of: {}?",
                suggestions.join(", ")
            ))
        }
    }

    /// Resolves a CLI `--lang` value (including plugin aliases like `ts` / `typescript` -> `js`,
    /// `rs` -> `rust`) or fails closed with the list of valid language identifiers.
    pub fn resolve_language_id(&self, raw: &str, allow_core: bool) -> Result<String, String> {
        let norm = raw.trim().to_ascii_lowercase();
        if allow_core && norm == "core" {
            return Ok("core".into());
        }
        for p in &self.plugins {
            if p.id() == norm || p.aliases().iter().any(|a| a.eq_ignore_ascii_case(&norm)) {
                return Ok(p.id().to_string());
            }
        }
        let mut valid: Vec<String> = Vec::new();
        if allow_core {
            valid.push("core".into());
        }
        for p in &self.plugins {
            if p.aliases().is_empty() {
                valid.push(p.id().to_string());
            } else {
                valid.push(format!("{} (aliases: {})", p.id(), p.aliases().join(", ")));
            }
        }
        Err(format!(
            "unknown language `{raw}`; valid options: {}",
            valid.join("; ")
        ))
    }

    pub fn run(&self, root: &Path, opts: &RunOptions) -> Result<AuditReport, String> {
        let start = Instant::now();
        let canonical_input = root
            .canonicalize()
            .map_err(|e| format!("cannot resolve path `{}`: {e}", root.display()))?;

        // Single-file mode: if the user passed a file (e.g. `agentlint check src/lib.rs`),
        // auto-detect the containing workspace root and convert the file into an `--only` selector.
        let (canonical_root, implicit_only) = if canonical_input.is_file() {
            let ws_root = detect_workspace_root(&canonical_input);
            let rel = rel_path_utf8(&ws_root, &canonical_input)?;
            (ws_root, Some(rel))
        } else if canonical_input.is_dir() {
            (canonical_input, None)
        } else {
            return Err(format!(
                "target path `{}` is neither a regular file nor a directory",
                canonical_input.display()
            ));
        };

        let (config, config_used) =
            AgentLintConfig::load_from_dir(&canonical_root, opts.config_path.as_deref())?;

        // Validate `--lang` strictly before scanning (fail closed on typos!).
        let mut selected_lang_ids: HashSet<String> = HashSet::new();
        for raw_lang in &opts.only_languages {
            let id = self.resolve_language_id(raw_lang, false)?;
            selected_lang_ids.insert(id);
        }

        // Validate every configured rule ID in `[rules]`, `[[overrides]]`, `--select`, and `--ignore`.
        let all_rule_metas = self.all_rules();
        let mut known_rules: HashSet<String> =
            all_rule_metas.iter().map(|r| r.id.clone()).collect();
        known_rules.extend(config.custom_rule_ids());

        validate_rule_keys("[rules]", config.rules.keys().map(String::as_str), &known_rules)?;
        for (idx, ov) in config.overrides.iter().enumerate() {
            validate_rule_keys(
                &format!("overrides[{idx}].rules"),
                ov.rules.keys().map(String::as_str),
                &known_rules,
            )?;
        }
        validate_rule_keys(
            "--select",
            opts.select_rules.iter().map(String::as_str),
            &known_rules,
        )?;
        validate_rule_keys(
            "--ignore",
            opts.ignore_rules.iter().map(String::as_str),
            &known_rules,
        )?;

        // Normalize & validate `--only` selectors against `canonical_root` (fail closed on bad paths!).
        let mut raw_only = opts.only_paths.clone();
        if let Some(f) = implicit_only {
            raw_only.push(f);
        }
        let normalized_only = normalize_only_selectors(&canonical_root, &raw_only)?;

        let exclude_set = build_strict_globset(&config.workspace.exclude)?;
        let test_set = build_strict_globset(&config.workspace.test_globs)?;

        let active_plugins: Vec<&dyn LanguagePlugin> = self
            .plugins
            .iter()
            .map(Box::as_ref)
            .filter(|p| selected_lang_ids.is_empty() || selected_lang_ids.contains(p.id()))
            .collect();

        // Single unified workspace walk shared by package discovery AND source extraction!
        let walked_files = walk_workspace(&canonical_root, &exclude_set, opts.no_ignore)?;

        // Discover packages across all active language plugins from the SAME walked file list.
        let mut packages: Vec<PackageManifest> = Vec::new();
        for plugin in &active_plugins {
            packages.extend(plugin.discover_packages(&canonical_root, &walked_files)?);
        }
        packages.sort_by(|a, b| {
            b.root_dir
                .len()
                .cmp(&a.root_dir.len())
                .then(a.name.cmp(&b.name))
        });

        let mut ext_map: HashMap<&str, usize> = HashMap::new();
        for (idx, plugin) in active_plugins.iter().enumerate() {
            for &ext in plugin.extensions() {
                ext_map.insert(ext, idx);
            }
        }

        let mut source_targets: Vec<(&walk::WalkedFile, usize)> = Vec::new();
        for wf in &walked_files {
            if let Some(ext) = wf.abs_path.extension().and_then(|e| e.to_str())
                && let Some(&plugin_idx) = ext_map.get(ext)
            {
                source_targets.push((wf, plugin_idx));
            }
        }

        // Dedicated Rayon thread pool with 16 MiB stacks to prevent stack overflows on deeply nested ASTs.
        let pool = rayon::ThreadPoolBuilder::new()
            .stack_size(16 * 1024 * 1024)
            .build()
            .map_err(|e| format!("failed to initialize worker pool: {e}"))?;

        let max_file_bytes = config.thresholds.max_file_bytes;
        let per_file_invariants = PerFileInvariantScanner::compile(&config.invariants);
        let preserve_per_line_refs =
            !config.invariants.authority.is_empty() || !config.invariants.mandatory_pair.is_empty();

        // Pass 1: read & extract FileFacts in parallel, evaluate source-text invariants and
        // inline suppressions while source is hot in cache, and compact duplicate per-line refs
        // so raw source text never needs to stay resident across large workspaces.
        let extracted_results: Vec<Result<FileFacts, String>> = pool.install(|| {
            source_targets
                .par_iter()
                .map(|(wf, plugin_idx)| {
                    let plugin = active_plugins[*plugin_idx];
                    let owner_pkg = find_owning_package(&wf.rel_path, plugin.id(), &packages);
                    let is_test_file = test_set.is_match(&wf.rel_path);

                    let meta = fs::metadata(&wf.abs_path).map_err(|e| {
                        format!("failed to stat `{}`: {e}", wf.rel_path)
                    })?;
                    if meta.len() as usize > max_file_bytes {
                        return Ok(make_error_file_facts(
                            &wf.rel_path,
                            plugin.id(),
                            owner_pkg,
                            is_test_file,
                            format!(
                                "file size ({} bytes) exceeds `thresholds.max_file_bytes` ({max_file_bytes} bytes)",
                                meta.len()
                            ),
                        ));
                    }

                    match fs::read_to_string(&wf.abs_path) {
                        Ok(source) => {
                            let mut facts = plugin.extract_file(
                                &canonical_root,
                                &wf.rel_path,
                                &source,
                                owner_pkg,
                                is_test_file,
                            );
                            facts.inline_suppressions =
                                parse_inline_suppressions(&source, &facts.language);
                            if !per_file_invariants.is_empty() {
                                let mut inv_diags = Vec::new();
                                per_file_invariants.scan_file(&facts, &source, &mut inv_diags);
                                facts.pending_diagnostics.extend(inv_diags);
                            }
                            if !preserve_per_line_refs {
                                compact_file_refs(&mut facts);
                            }
                            Ok(facts)
                        }
                        Err(e) if e.kind() == ErrorKind::InvalidData => Ok(make_error_file_facts(
                            &wf.rel_path,
                            plugin.id(),
                            owner_pkg,
                            is_test_file,
                            format!("file is not valid UTF-8: {e}"),
                        )),
                        Err(e) => Err(format!("failed to read `{}`: {e}", wf.rel_path)),
                    }
                })
                .collect()
        });

        let mut files = Vec::with_capacity(extracted_results.len());
        for res in extracted_results {
            files.push(res?);
        }

        // Build cross-file, cross-language graph inside the dedicated worker pool.
        let graph = pool.install(|| {
            build_workspace_graph(
                packages,
                files,
                config.thresholds.min_clone_ast_nodes,
                config.thresholds.max_context_cone_files,
                config.thresholds.max_context_cone_tokens,
            )
        });
        let ctx = WorkspaceContext {
            config: &config,
            graph: &graph,
        };

        // Pass 2: run core rules + declared invariants + plugin rules + config audits.
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        diagnostics.extend(rules::run_core_rules(&ctx));
        diagnostics.extend(invariants::run_declared_invariants(&ctx));

        let plugin_by_id: HashMap<&str, &dyn LanguagePlugin> = active_plugins
            .iter()
            .copied()
            .map(|p| (p.id(), p))
            .collect();

        let per_file_diags: Vec<Diagnostic> = pool.install(|| {
            graph
                .files
                .par_iter()
                .flat_map_iter(|file| {
                    let mut diags = file.pending_diagnostics.clone();
                    if let Some(plugin) = plugin_by_id.get(file.language.as_str()) {
                        diags.extend(plugin.run_rules(&ctx, file));
                    }
                    diags
                })
                .collect()
        });
        diagnostics.extend(per_file_diags);

        for plugin in &active_plugins {
            diagnostics.extend(plugin.audit_configs(&canonical_root, &ctx));
        }

        // Precompile `[[overrides]]` file matchers.
        let compiled_overrides: Vec<(Vec<GlobMatcher>, &BTreeMap<String, RuleLevelOverride>)> =
            config
                .overrides
                .iter()
                .map(|ov| {
                    let matchers: Result<Vec<_>, _> =
                        ov.files.iter().map(|g| compile_strict_glob(g)).collect();
                    matchers.map(|m| (m, &ov.rules))
                })
                .collect::<Result<Vec<_>, _>>()?;

        // Step A: Apply `[rules]`, `[[overrides]]`, `--select`, and `--ignore`.
        let configured_diags: Vec<Diagnostic> = diagnostics
            .into_iter()
            .filter_map(|d| {
                apply_rule_config(
                    d,
                    &config.rules,
                    &compiled_overrides,
                    &opts.select_rules,
                    &opts.ignore_rules,
                )
            })
            .collect();

        // Step B: Apply inline `agentlint-ignore[...]: <reason>` suppressions with anti-abuse & unused checks.
        let sup = apply_inline_suppressions(
            &graph.files,
            configured_diags,
            config.invariants.allow_inline_ignore,
            &known_rules,
        );
        let mut active_diags = sup.kept;
        for sd in sup.suppression_diagnostics {
            if let Some(configured) = apply_rule_config(
                sd,
                &config.rules,
                &compiled_overrides,
                &opts.select_rules,
                &opts.ignore_rules,
            ) {
                active_diags.push(configured);
            }
        }

        // Step C: Apply optional ratchet `--baseline`.
        let (post_baseline, baselined_count) = if let Some(bpath) = &opts.baseline_path {
            let bl = BaselineFile::load(bpath)?;
            bl.filter_new(active_diags)
        } else {
            (active_diags, 0)
        };

        // Step D: Apply `--min-severity` and normalized `--only` path selectors.
        let mut final_diags: Vec<Diagnostic> = post_baseline
            .into_iter()
            .filter(|d| {
                if let Some(min_sev) = opts.min_severity
                    && d.severity < min_sev
                {
                    return false;
                }
                if let Some(ref only_set) = normalized_only
                    && !only_set
                        .iter()
                        .any(|p| d.file == *p || d.file.starts_with(&format!("{p}/")))
                {
                    return false;
                }
                true
            })
            .collect();

        final_diags.sort_by(|a, b| {
            b.severity
                .cmp(&a.severity)
                .then(pillar_sort_key(a.pillar).cmp(&pillar_sort_key(b.pillar)))
                .then(a.file.cmp(&b.file))
                .then(a.line.cmp(&b.line))
                .then(a.rule_id.cmp(&b.rule_id))
        });

        // Compute aggregate stats & hotspots.
        let mut languages: BTreeMap<String, LanguageStats> = BTreeMap::new();
        let mut total_prod_tokens = 0usize;
        for f in &graph.files {
            let entry = languages.entry(f.language.clone()).or_insert(LanguageStats {
                files: 0,
                prod_files: 0,
                test_files: 0,
                total_lines: 0,
                prod_tokens: 0,
                test_tokens: 0,
            });
            entry.files += 1;
            if f.is_test_file {
                entry.test_files += 1;
            } else {
                entry.prod_files += 1;
            }
            entry.total_lines += f.total_lines;
            entry.prod_tokens += f.prod_tokens;
            entry.test_tokens += f.test_tokens;
            total_prod_tokens += f.prod_tokens;
        }

        let mut error_count = 0usize;
        let mut warning_count = 0usize;
        let mut info_count = 0usize;
        let mut by_pillar: BTreeMap<String, usize> = BTreeMap::new();
        let mut by_rule: BTreeMap<String, usize> = BTreeMap::new();
        let mut per_file_counts: HashMap<String, (usize, usize, usize)> = HashMap::new();

        for d in &final_diags {
            match d.severity {
                Severity::Error => error_count += 1,
                Severity::Warning => warning_count += 1,
                Severity::Info => info_count += 1,
            }
            *by_pillar.entry(d.pillar.label().to_string()).or_insert(0) += 1;
            *by_rule.entry(d.rule_id.clone()).or_insert(0) += 1;
            let c = per_file_counts.entry(d.file.clone()).or_insert((0, 0, 0));
            match d.severity {
                Severity::Error => c.0 += 1,
                Severity::Warning => c.1 += 1,
                Severity::Info => c.2 += 1,
            }
        }

        let mut hotspots: Vec<HotspotEntry> = per_file_counts
            .into_iter()
            .map(|(file, (errors, warnings, infos))| {
                let prod_tokens = graph
                    .file_by_path
                    .get(&file)
                    .map(|&idx| graph.files[idx].prod_tokens)
                    .unwrap_or(0);
                let cone = graph.context_cones.get(&file);
                HotspotEntry {
                    file,
                    errors,
                    warnings,
                    infos,
                    prod_tokens,
                    context_cone_files: cone.map(|c| c.reachable_files).unwrap_or(0),
                    context_cone_tokens: cone.map(|c| c.total_prod_tokens).unwrap_or(0),
                }
            })
            .collect();
        hotspots.sort_by(|a, b| {
            let score_a = a.errors * 10 + a.warnings * 3 + a.infos;
            let score_b = b.errors * 10 + b.warnings * 3 + b.infos;
            score_b
                .cmp(&score_a)
                .then(b.prod_tokens.cmp(&a.prod_tokens))
                .then(a.file.cmp(&b.file))
        });

        Ok(AuditReport {
            root: canonical_root.to_string_lossy().to_string(),
            config_used,
            elapsed_ms: start.elapsed().as_millis() as u64,
            languages,
            total_files: graph.files.len(),
            total_prod_tokens,
            error_count,
            warning_count,
            info_count,
            suppressed_count: sup.suppressed_count,
            baselined_count,
            by_pillar,
            by_rule,
            hotspots,
            diagnostics: final_diags,
            rule_metas: all_rule_metas,
        })
    }

    pub fn generate_starter_config(&self, root: &Path) -> Result<String, String> {
        let canonical_root = root
            .canonicalize()
            .map_err(|e| format!("cannot resolve path `{}`: {e}", root.display()))?;
        if !canonical_root.is_dir() {
            return Err(format!(
                "`{}` is not a directory",
                canonical_root.display()
            ));
        }

        let defaults = WorkspaceConfig::default();
        let exclude_set = build_strict_globset(&defaults.exclude)?;
        let walked_files = walk_workspace(&canonical_root, &exclude_set, false)?;

        let mut pkgs = Vec::new();
        for p in &self.plugins {
            pkgs.extend(p.discover_packages(&canonical_root, &walked_files)?);
        }
        pkgs.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(format_starter_config(&defaults, &pkgs))
    }
}

/// Deduplicates per-file call and symbol references when no line-level `authority` or
/// `mandatory_pair` invariant requires keeping every individual call line, cutting peak memory
/// dramatically on large codebases while preserving exact `dead-safety-helper` reachability.
fn compact_file_refs(facts: &mut FileFacts) {
    if !facts.calls.is_empty() {
        let mut seen: HashSet<(bool, String, String)> = HashSet::with_capacity(facts.calls.len());
        facts.calls.retain(|c| {
            seen.insert((c.in_test, c.callee_name.clone(), c.full_path.clone()))
        });
        facts.calls.shrink_to_fit();
    }
    if !facts.symbol_refs.is_empty() {
        let mut seen: HashSet<(bool, String, String)> =
            HashSet::with_capacity(facts.symbol_refs.len());
        facts.symbol_refs.retain(|r| {
            seen.insert((r.in_test, r.name.clone(), r.full_path.clone()))
        });
        facts.symbol_refs.shrink_to_fit();
    }
}
