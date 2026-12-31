#![forbid(unsafe_code)]

use agentlint_lang_lean::lexer::lex_lean;
use agentlint_lang_lean::parser::parse_lean;
use agentlint_lang_lean::syntax::DeclKind;
use ignore::WalkBuilder;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Parallel-built, bitset-accelerated index over a Mathlib source tree.
///
/// Indexes every Mathlib module's import DAG, `deprecated_module` replacements, declarations
/// (full & short names with `to_additive` duals), namespaces, typeclass `instance`s keyed by
/// `(Class, HeadType)` and `Class`, and tactic/macro/syntax definitions.
#[derive(Debug)]
pub struct MathlibIndex {
    pub root: PathBuf,
    pub modules: Vec<String>,
    pub mod_to_id: HashMap<String, usize>,
    pub direct_imports: Vec<Vec<usize>>,
    /// Publicly re-exported direct Mathlib imports (excludes bare private `import` inside `module` files).
    pub public_imports: Vec<Vec<usize>>,
    /// Packed bitset of build-time transitive Mathlib dependencies for each module (`words_per_row` u64s each).
    reach_bits: Vec<u64>,
    /// Packed bitset of publicly visible transitive Mathlib dependencies (used for sound antichain minimization).
    public_reach_bits: Vec<u64>,
    words_per_row: usize,
    /// Deprecated Mathlib module ID -> replacement non-deprecated Mathlib module IDs.
    pub deprecated_replacements: HashMap<usize, Vec<usize>>,
    /// Fully qualified declaration name -> defining Mathlib module IDs.
    pub by_full_decl: HashMap<String, Vec<usize>>,
    /// Unqualified leaf declaration name -> defining Mathlib module IDs.
    pub by_short_decl: HashMap<String, Vec<usize>>,
    /// Namespace path -> defining Mathlib module IDs.
    pub by_namespace: HashMap<String, Vec<usize>>,
    /// `(ClassName, HeadTypeName)` -> defining Mathlib module IDs.
    pub instances_by_pair: HashMap<(String, String), Vec<usize>>,
    /// `ClassName` -> defining Mathlib module IDs.
    pub instances_by_class: HashMap<String, Vec<usize>>,
    /// Tactic / macro / syntax / attribute token -> defining Mathlib module IDs.
    pub tactics: HashMap<String, Vec<usize>>,
}

struct RawMathlibFile {
    mod_name: String,
    imports: Vec<(String, bool)>,
    is_deprecated: bool,
    full_decls: Vec<String>,
    short_decls: Vec<String>,
    namespaces: Vec<String>,
    instance_pairs: Vec<(String, String)>,
    instance_classes: Vec<String>,
    tactic_tokens: Vec<String>,
}

const TO_ADDITIVE_PAIRS: &[(&str, &str)] = &[
    ("Add", "Mul"),
    ("Add", ""),
    ("add", "mul"),
    ("add_", ""),
    ("Sub", "Div"),
    ("sub", "div"),
    ("Zero", "One"),
    ("zero", "one"),
    ("Sum", "Prod"),
    ("sum", "prod"),
    ("nsmul", "pow"),
    ("zsmul", "zpow"),
    ("Neg", "Inv"),
    ("neg", "inv"),
];

const CORE_TACTIC_SEEDS: &[(&str, &str)] = &[
    ("linarith", "Mathlib.Tactic.Linarith"),
    ("nlinarith", "Mathlib.Tactic.Linarith"),
    ("ring", "Mathlib.Tactic.Ring"),
    ("ring1", "Mathlib.Tactic.Ring"),
    ("ring_nf", "Mathlib.Tactic.Ring"),
    ("positivity", "Mathlib.Tactic.Positivity"),
    ("gcongr", "Mathlib.Tactic.GCongr"),
    ("grw", "Mathlib.Tactic.GCongr"),
    ("field_simp", "Mathlib.Tactic.FieldSimp"),
    ("norm_num", "Mathlib.Tactic.NormNum"),
    ("abel", "Mathlib.Tactic.Abel"),
    ("abel1", "Mathlib.Tactic.Abel"),
    ("group", "Mathlib.Tactic.Group"),
    ("fun_prop", "Mathlib.Tactic.FunProp"),
    ("measurability", "Mathlib.MeasureTheory.Tactic"),
    ("finiteness", "Mathlib.MeasureTheory.Tactic"),
    ("continuity", "Mathlib.Topology.Basic"),
    ("borelize", "Mathlib.MeasureTheory.Constructions.BorelSpace.Basic"),
    ("filter_upwards", "Mathlib.Order.Filter.Basic"),
    ("order", "Mathlib.Tactic.Order"),
    ("rify", "Mathlib.Tactic.Rify"),
    ("zify", "Mathlib.Tactic.Zify"),
    ("qify", "Mathlib.Tactic.Qify"),
    ("choose", "Mathlib.Tactic.Choose"),
    ("fin_cases", "Mathlib.Tactic.FinCases"),
    ("interval_cases", "Mathlib.Tactic.IntervalCases"),
    ("push_neg", "Mathlib.Tactic.Push"),
    ("contrapose", "Mathlib.Tactic.Contrapose"),
    ("norm_cast", "Mathlib.Tactic.NormCast"),
    ("push_cast", "Mathlib.Tactic.NormCast"),
    ("exact_mod_cast", "Mathlib.Tactic.NormCast"),
    ("bound", "Mathlib.Tactic.Bound"),
    ("linear_combination", "Mathlib.Tactic.LinearCombination"),
    ("module", "Mathlib.Tactic.Module"),
    ("peel", "Mathlib.Tactic.Peel"),
    ("tauto", "Mathlib.Tactic.Tauto"),
    ("aesop", "Mathlib.Tactic.Common"),
    ("simpa", "Mathlib.Tactic.Common"),
    ("omega", "Mathlib.Tactic.Common"),
    ("rcases", "Mathlib.Tactic.Common"),
    ("obtain", "Mathlib.Tactic.Common"),
    ("ext", "Mathlib.Tactic.Common"),
    ("congr", "Mathlib.Tactic.Common"),
    ("split_ifs", "Mathlib.Tactic.Common"),
    ("by_contra", "Mathlib.Tactic.Common"),
    ("decide", "Mathlib.Tactic.Common"),
];

impl MathlibIndex {
    /// Builds a complete index of all `.lean` files under `<mathlib_root>/Mathlib`.
    pub fn build(mathlib_root: &Path) -> Result<Self, String> {
        let mathlib_dir = mathlib_root.join("Mathlib");
        if !mathlib_dir.is_dir() {
            return Err(format!(
                "Mathlib directory `{}` does not exist",
                mathlib_dir.display()
            ));
        }

        let mut lean_files: Vec<(String, PathBuf)> = Vec::new();
        for entry in WalkBuilder::new(&mathlib_dir)
            .standard_filters(false)
            .hidden(true)
            .build()
            .flatten()
        {
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("lean") {
                continue;
            }
            let Ok(rel) = p.strip_prefix(mathlib_root) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            let Some(no_ext) = rel_str.strip_suffix(".lean") else {
                continue;
            };
            let mod_name = no_ext.replace('/', ".");
            lean_files.push((mod_name, p.to_path_buf()));
        }

        if lean_files.is_empty() {
            return Err(format!(
                "no `.lean` files found under `{}`",
                mathlib_dir.display()
            ));
        }

        lean_files.sort_by(|a, b| a.0.cmp(&b.0));

        let parsed_files: Vec<RawMathlibFile> = lean_files
            .par_iter()
            .filter_map(|(mod_name, path)| {
                let src = fs::read_to_string(path).ok()?;
                Some(extract_mathlib_file(mod_name, &src))
            })
            .collect();

        let n = parsed_files.len();
        let mut modules = Vec::with_capacity(n);
        let mut mod_to_id = HashMap::with_capacity(n);
        for (idx, rf) in parsed_files.iter().enumerate() {
            modules.push(rf.mod_name.clone());
            mod_to_id.insert(rf.mod_name.clone(), idx);
        }

        let mut direct_imports: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut public_imports: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut deprecated_raw: Vec<usize> = Vec::new();
        let mut by_full_decl: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_short_decl: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_namespace: HashMap<String, Vec<usize>> = HashMap::new();
        let mut instances_by_pair: HashMap<(String, String), Vec<usize>> = HashMap::new();
        let mut instances_by_class: HashMap<String, Vec<usize>> = HashMap::new();
        let mut tactics: HashMap<String, Vec<usize>> = HashMap::new();

        for (id, rf) in parsed_files.iter().enumerate() {
            let mut imps = Vec::new();
            let mut pub_imps = Vec::new();
            for (imp, is_pub) in &rf.imports {
                if let Some(&dep_id) = mod_to_id.get(imp)
                    && dep_id != id
                {
                    imps.push(dep_id);
                    if *is_pub {
                        pub_imps.push(dep_id);
                    }
                }
            }
            imps.sort_unstable();
            imps.dedup();
            direct_imports[id] = imps;
            pub_imps.sort_unstable();
            pub_imps.dedup();
            public_imports[id] = pub_imps;

            if rf.is_deprecated {
                deprecated_raw.push(id);
            }
            for d in &rf.full_decls {
                push_unique(&mut by_full_decl, d.clone(), id);
            }
            for s in &rf.short_decls {
                push_unique(&mut by_short_decl, s.clone(), id);
            }
            for ns in &rf.namespaces {
                push_unique(&mut by_namespace, ns.clone(), id);
            }
            for (cls, head) in &rf.instance_pairs {
                push_unique(&mut instances_by_pair, (cls.clone(), head.clone()), id);
            }
            for cls in &rf.instance_classes {
                push_unique(&mut instances_by_class, cls.clone(), id);
            }
            for tac in &rf.tactic_tokens {
                push_unique(&mut tactics, tac.clone(), id);
            }
        }

        // Seed core tactics at position 0 if the corresponding Mathlib module exists in this checkout.
        for &(tok, mod_name) in CORE_TACTIC_SEEDS {
            if let Some(&id) = mod_to_id.get(mod_name) {
                let entry = tactics.entry(tok.to_string()).or_default();
                entry.retain(|&x| x != id);
                entry.insert(0, id);
            }
        }

        // Build exact transitive reachability bitsets for both full build deps and public-only
        // visibility deps (Lean 4.22+/4.34 `module` files only transitively expose `public import`s).
        let (reach_bits, words_per_row) = build_reachability_bitsets(n, &direct_imports);
        let (public_reach_bits, _) = build_reachability_bitsets(n, &public_imports);

        // Resolve deprecated_module replacements recursively to non-deprecated modules.
        let deprecated_set: HashSet<usize> = deprecated_raw.iter().copied().collect();
        let mut deprecated_replacements: HashMap<usize, Vec<usize>> = HashMap::new();
        for &dep_id in &deprecated_raw {
            let mut resolved = Vec::new();
            let mut stack = direct_imports[dep_id].clone();
            let mut seen = HashSet::new();
            seen.insert(dep_id);
            while let Some(cur) = stack.pop() {
                if !seen.insert(cur) {
                    continue;
                }
                if deprecated_set.contains(&cur) {
                    stack.extend_from_slice(&direct_imports[cur]);
                } else {
                    resolved.push(cur);
                }
            }
            if !resolved.is_empty() {
                deprecated_replacements.insert(dep_id, resolved);
            }
        }

        let mut idx = Self {
            root: mathlib_root.to_path_buf(),
            modules,
            mod_to_id,
            direct_imports,
            public_imports,
            reach_bits,
            public_reach_bits,
            words_per_row,
            deprecated_replacements,
            by_full_decl,
            by_short_decl,
            by_namespace,
            instances_by_pair,
            instances_by_class,
            tactics,
        };

        // Rank candidate lists so canonical/smaller/non-deprecated modules always come first.
        idx.sort_candidate_maps();
        Ok(idx)
    }

    /// True if module `a` transitively imports module `b` at build time (`a ->* b`).
    #[inline]
    pub fn reaches(&self, a: usize, b: usize) -> bool {
        if a >= self.modules.len() || b >= self.modules.len() {
            return false;
        }
        let word = self.reach_bits[a * self.words_per_row + (b / 64)];
        ((word >> (b % 64)) & 1) != 0
    }

    /// True if module `a` publicly re-exports module `b` (via `public import` chains only).
    #[inline]
    pub fn reaches_public(&self, a: usize, b: usize) -> bool {
        if a >= self.modules.len() || b >= self.modules.len() {
            return false;
        }
        let word = self.public_reach_bits[a * self.words_per_row + (b / 64)];
        ((word >> (b % 64)) & 1) != 0
    }

    /// Counts how many Mathlib modules are transitively reachable from `id` (including itself).
    pub fn cone_size(&self, id: usize) -> usize {
        if id >= self.modules.len() {
            return 0;
        }
        let start = id * self.words_per_row;
        self.reach_bits[start..start + self.words_per_row]
            .iter()
            .map(|w| w.count_ones() as usize)
            .sum()
    }

    /// Counts total distinct Mathlib modules transitively reachable from a set of module names.
    pub fn union_cone_size<'a>(&self, mod_names: impl IntoIterator<Item = &'a str>) -> usize {
        let mut acc = vec![0u64; self.words_per_row];
        for name in mod_names {
            if let Some(&id) = self.mod_to_id.get(name) {
                let start = id * self.words_per_row;
                for (dst, &src) in acc
                    .iter_mut()
                    .zip(&self.reach_bits[start..start + self.words_per_row])
                {
                    *dst |= src;
                }
            }
        }
        acc.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// Expands any deprecated Mathlib modules into their non-deprecated replacements and
    /// computes the minimal antichain (removing every module transitively implied by another).
    pub fn minimize_antichain(&self, mod_ids: impl IntoIterator<Item = usize>) -> Vec<usize> {
        let mut expanded: Vec<usize> = Vec::new();
        for id in mod_ids {
            if let Some(repls) = self.deprecated_replacements.get(&id) {
                expanded.extend_from_slice(repls);
            } else if id < self.modules.len() {
                expanded.push(id);
            }
        }
        expanded.sort_unstable();
        expanded.dedup();

        let mut kept = Vec::with_capacity(expanded.len());
        for &cand in &expanded {
            // Only drop `cand` if another kept module PUBLICLY re-exports it — bare private
            // `import`s inside Mathlib `module` files are invisible to Lean 4.34 `module` consumers!
            let subsumed = expanded
                .iter()
                .any(|&other| other != cand && self.reaches_public(other, cand));
            if !subsumed {
                kept.push(cand);
            }
        }
        kept.sort_by(|&a, &b| self.modules[a].cmp(&self.modules[b]));
        kept
    }

    /// Resolves a symbol name (qualified or short, honoring `open` namespaces and `to_additive` duals).
    pub fn resolve_symbol(&self, sym: &str, open_namespaces: &[String], limit: usize) -> Vec<usize> {
        let clean = sym.trim_matches(|c: char| c == '`' || c == '\'' || c.is_whitespace());
        if clean.is_empty() {
            return Vec::new();
        }
        let mut variants = vec![clean.to_string()];
        for &(a, b) in TO_ADDITIVE_PAIRS {
            if clean.contains(a) {
                variants.push(clean.replacen(a, b, 1));
            }
        }

        let mut out = Vec::new();
        for cand in &variants {
            if let Some(mods) = self.by_full_decl.get(cand) {
                extend_non_deprecated(self, &mut out, mods, limit);
                if !out.is_empty() {
                    return out;
                }
            }
            for ns in open_namespaces {
                let full = format!("{ns}.{cand}");
                if let Some(mods) = self.by_full_decl.get(&full) {
                    extend_non_deprecated(self, &mut out, mods, limit);
                    if !out.is_empty() {
                        return out;
                    }
                }
            }
            if let Some(mods) = self.by_namespace.get(cand) {
                extend_non_deprecated(self, &mut out, mods, limit);
                if !out.is_empty() {
                    return out;
                }
            }
            let leaf = cand.rsplit('.').next().unwrap_or(cand);
            if let Some(mods) = self.by_short_decl.get(leaf) {
                let cap = if mods.len() <= 4 { limit } else { 1.min(limit) };
                extend_non_deprecated(self, &mut out, mods, cap);
                if !out.is_empty() {
                    return out;
                }
            }
        }
        out
    }

    /// Resolves a failed typeclass synthesis goal (`ClassName` + type head tokens extracted from
    /// the Lean error message) against the live Mathlib `instance` index, including `to_additive` duals.
    pub fn resolve_instance(&self, class_name: &str, type_heads: &[String], limit: usize) -> Vec<usize> {
        let mut class_variants = vec![class_name.to_string()];
        for &(a, b) in TO_ADDITIVE_PAIRS {
            if class_name.contains(a) {
                class_variants.push(class_name.replacen(a, b, 1));
            }
        }

        let mut out = Vec::new();
        for cls in &class_variants {
            for head in type_heads {
                if let Some(mods) = self.instances_by_pair.get(&(cls.clone(), head.clone())) {
                    extend_non_deprecated(self, &mut out, mods, limit);
                }
                for &(a, b) in TO_ADDITIVE_PAIRS {
                    if head.contains(a) {
                        let dual_head = head.replacen(a, b, 1);
                        if let Some(mods) = self.instances_by_pair.get(&(cls.clone(), dual_head)) {
                            extend_non_deprecated(self, &mut out, mods, limit);
                        }
                    }
                }
                if out.len() >= limit {
                    out.truncate(limit);
                    return out;
                }
            }
        }
        if !out.is_empty() {
            return out;
        }
        for cls in &class_variants {
            if let Some(mods) = self.instances_by_class.get(cls) {
                extend_non_deprecated(self, &mut out, mods, limit.min(2));
                if !out.is_empty() {
                    return out;
                }
            }
        }
        out
    }

    fn sort_candidate_maps(&mut self) {
        let sort_key = |id: usize, modules: &[String], depr: &HashMap<usize, Vec<usize>>, bits: &[u64], wpr: usize| {
            let m = &modules[id];
            let is_depr = usize::from(depr.contains_key(&id));
            let is_basic = if m.ends_with(".Basic") {
                0usize
            } else if m.ends_with(".Defs") {
                1
            } else {
                2
            };
            let start = id * wpr;
            let cone: usize = bits[start..start + wpr]
                .iter()
                .map(|w| w.count_ones() as usize)
                .sum();
            (is_depr, is_basic, cone, m.len())
        };

        let modules = &self.modules;
        let depr = &self.deprecated_replacements;
        let bits = &self.reach_bits;
        let wpr = self.words_per_row;

        for list in self.by_full_decl.values_mut() {
            list.sort_by_key(|&id| sort_key(id, modules, depr, bits, wpr));
        }
        for list in self.by_short_decl.values_mut() {
            list.sort_by_key(|&id| sort_key(id, modules, depr, bits, wpr));
        }
        for list in self.by_namespace.values_mut() {
            list.sort_by_key(|&id| sort_key(id, modules, depr, bits, wpr));
        }
        for list in self.instances_by_pair.values_mut() {
            list.sort_by_key(|&id| sort_key(id, modules, depr, bits, wpr));
        }
        for list in self.instances_by_class.values_mut() {
            list.sort_by_key(|&id| sort_key(id, modules, depr, bits, wpr));
        }
    }
}

fn extend_non_deprecated(
    index: &MathlibIndex,
    out: &mut Vec<usize>,
    candidates: &[usize],
    limit: usize,
) {
    for &id in candidates {
        if out.len() >= limit {
            break;
        }
        if let Some(repls) = index.deprecated_replacements.get(&id) {
            for &r in repls {
                if out.len() >= limit {
                    break;
                }
                if !out.contains(&r) {
                    out.push(r);
                }
            }
        } else if !out.contains(&id) {
            out.push(id);
        }
    }
}

fn push_unique<K: Eq + std::hash::Hash>(map: &mut HashMap<K, Vec<usize>>, key: K, id: usize) {
    let entry = map.entry(key).or_default();
    if !entry.contains(&id) {
        entry.push(id);
    }
}

fn extract_mathlib_file(mod_name: &str, source: &str) -> RawMathlibFile {
    let lexed = lex_lean(source);
    let parsed = parse_lean(source, &lexed.tokens);

    let imports: Vec<(String, bool)> = parsed
        .imports
        .iter()
        .map(|imp| {
            let is_priv = (parsed.has_module_header && !imp.is_public) || imp.is_private;
            (imp.raw_path.clone(), !is_priv)
        })
        .collect();

    let is_deprecated = source
        .lines()
        .any(|l| l.trim_start().starts_with("deprecated_module"));

    let mut full_decls = Vec::new();
    let mut short_decls = Vec::new();
    let mut instance_pairs = Vec::new();
    let mut instance_classes = Vec::new();
    let mut tactic_tokens = Vec::new();

    for decl in &parsed.decls {
        if decl.modifiers.is_private {
            continue;
        }
        match decl.kind {
            DeclKind::Theorem
            | DeclKind::Lemma
            | DeclKind::Def
            | DeclKind::Abbrev
            | DeclKind::Opaque
            | DeclKind::Axiom
            | DeclKind::Structure
            | DeclKind::Class
            | DeclKind::Inductive => {
                if !decl.qualified_name.is_empty() {
                    full_decls.push(decl.qualified_name.clone());
                }
                if !decl.name.is_empty() {
                    short_decls.push(decl.name.clone());
                }
                for field in &decl.fields_or_ctors {
                    if !decl.qualified_name.is_empty() {
                        full_decls.push(format!("{}.{field}", decl.qualified_name));
                    }
                    if !decl.name.is_empty() {
                        full_decls.push(format!("{}.{field}", decl.name));
                    }
                }
            }
            DeclKind::Instance => {
                let raw_end = decl
                    .end_byte
                    .min(source.len())
                    .min(decl.start_byte.saturating_add(400));
                let sig_start = source.floor_char_boundary(decl.start_byte.min(source.len()));
                let sig_end = source.floor_char_boundary(raw_end).max(sig_start);
                let sig_slice = &source[sig_start..sig_end];
                extract_instance_keys(
                    sig_slice,
                    decl.class_name.as_deref(),
                    decl.target_type.as_deref(),
                    &mut instance_pairs,
                    &mut instance_classes,
                );
            }
            DeclKind::Syntax | DeclKind::Macro | DeclKind::Elab => {
                let raw_end = decl
                    .end_byte
                    .min(source.len())
                    .min(decl.start_byte.saturating_add(200));
                let sig_start = source.floor_char_boundary(decl.start_byte.min(source.len()));
                let sig_end = source.floor_char_boundary(raw_end).max(sig_start);
                let sig_slice = &source[sig_start..sig_end];
                extract_quoted_tactic_tokens(sig_slice, &mut tactic_tokens);
            }
            DeclKind::Example => {}
        }
    }

    let mut namespaces = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("namespace ") {
            if let Some(ns) = rest.split_whitespace().next()
                && !ns.is_empty()
                && ns.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_')
            {
                namespaces.push(ns.to_string());
            }
        }
    }

    RawMathlibFile {
        mod_name: mod_name.to_string(),
        imports,
        is_deprecated,
        full_decls,
        short_decls,
        namespaces,
        instance_pairs,
        instance_classes,
        tactic_tokens,
    }
}

fn extract_instance_keys(
    sig_slice: &str,
    parsed_class: Option<&str>,
    parsed_target: Option<&str>,
    pairs: &mut Vec<(String, String)>,
    classes: &mut Vec<String>,
) {
    let head = sig_slice
        .split(":=")
        .next()
        .unwrap_or(sig_slice)
        .split(" where")
        .next()
        .unwrap_or(sig_slice);

    let mut cls_leaf = parsed_class
        .map(|c| c.rsplit('.').next().unwrap_or(c).to_string())
        .filter(|s| !s.is_empty());

    // Inspect the return type after the final top-level `:` in the instance header.
    let ret_part = find_return_type_slice(head).unwrap_or("");
    let ret_idents = extract_upper_idents(ret_part);
    if cls_leaf.is_none()
        && let Some(first) = ret_idents.first()
    {
        cls_leaf = Some(first.clone());
    }

    if let Some(cls) = cls_leaf {
        classes.push(cls.clone());
        if let Some(tgt) = parsed_target {
            for t in extract_upper_idents(tgt) {
                if t != cls {
                    pairs.push((cls.clone(), t));
                }
            }
        }
        for tok in ret_idents.iter().skip(1) {
            if tok != &cls {
                pairs.push((cls.clone(), tok.clone()));
            }
        }
        // Detect product/embedding notation (`×`, `×ₗ`, `↪`, `≃`, `→ₗ`, `→L`, `→ₜ*`)
        if ret_part.contains("×ₗ") || ret_part.contains("Lex") {
            pairs.push((cls.clone(), "Lex".into()));
        }
        if ret_part.contains('×') {
            pairs.push((cls.clone(), "Prod".into()));
        }
        if ret_part.contains('↪') {
            pairs.push((cls.clone(), "Embedding".into()));
            pairs.push((cls.clone(), "Block".into()));
        }
        if ret_part.contains("→") {
            pairs.push((cls.clone(), "Pi".into()));
        }
    }
}

fn find_return_type_slice(header: &str) -> Option<&str> {
    let bytes = header.as_bytes();
    let mut depth = 0i32;
    let mut last_colon = None;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = (depth - 1).max(0),
            b':' if depth == 0 => {
                let prev = i.checked_sub(1).and_then(|j| bytes.get(j)).copied();
                let next = bytes.get(i + 1).copied();
                if prev != Some(b':') && next != Some(b':') && next != Some(b'=') {
                    last_colon = Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    last_colon.map(|idx| &header[idx..])
}

pub(crate) fn extract_upper_idents(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '\'' {
            cur.push(ch);
        } else {
            if cur.chars().next().is_some_and(|c| c.is_uppercase()) && !out.contains(&cur) {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.chars().next().is_some_and(|c| c.is_uppercase()) && !out.contains(&cur) {
        out.push(cur);
    }
    out
}

fn extract_quoted_tactic_tokens(sig_slice: &str, out: &mut Vec<String>) {
    let mut rest = sig_slice;
    while let Some(start) = rest.find('"') {
        rest = &rest[start + 1..];
        let Some(end) = rest.find('"') else {
            break;
        };
        let tok = rest[..end].trim();
        if tok.len() >= 3
            && tok
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit())
            && tok.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        {
            out.push(tok.to_string());
        }
        rest = &rest[end + 1..];
    }
}

/// Computes exact transitive reachability bitsets for a directed graph of `n` nodes using
/// iterative post-order DFS + fixed-point propagation over any cycles.
fn build_reachability_bitsets(n: usize, adj: &[Vec<usize>]) -> (Vec<u64>, usize) {
    let words = n.div_ceil(64).max(1);
    let mut bits = vec![0u64; n * words];
    for u in 0..n {
        bits[u * words + (u / 64)] |= 1u64 << (u % 64);
    }

    // Iterative post-order traversal computes topological order bottom-up.
    let mut state = vec![0u8; n];
    let mut post_order = Vec::with_capacity(n);
    let mut has_cycle = false;
    for start in 0..n {
        if state[start] != 0 {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        state[start] = 1;
        while let Some((u, idx)) = stack.last_mut() {
            let u_val = *u;
            if *idx < adj[u_val].len() {
                let v = adj[u_val][*idx];
                *idx += 1;
                if state[v] == 0 {
                    state[v] = 1;
                    stack.push((v, 0));
                } else if state[v] == 1 {
                    has_cycle = true;
                }
            } else {
                state[u_val] = 2;
                post_order.push(u_val);
                stack.pop();
            }
        }
    }

    let max_passes = if has_cycle { n.max(1) } else { 1 };
    for _ in 0..max_passes {
        let mut changed = false;
        for &u in &post_order {
            let u_off = u * words;
            for &v in &adj[u] {
                if v == u {
                    continue;
                }
                let v_off = v * words;
                for w in 0..words {
                    let before = bits[u_off + w];
                    let after = before | bits[v_off + w];
                    if after != before {
                        bits[u_off + w] = after;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    (bits, words)
}
