# Changelog

All notable changes to `agentlint` will be documented in this file.

## [Unreleased]

### Added
- **Pluggable Lean 4 module (`agentlint-lang-lean`, 16 rules)**:
  - Pure-Rust Lean 4 lexer (nested `/- ... -/` block comments, `«guillemets»`, strings, line comments) and indentation/scope parser with tactic-block analysis and `lakefile.toml` / `lakefile.lean` / `lean-toolchain` config auditing.
  - 16 Lean 4 invariant, context-physics, and Lake manifest rules: `lean/proof-escape-hatch`, `lean/custom-axiom`, `lean/kernel-bypass`, `lean/partial-definition`, `lean/mega-barrel-import`, `lean/unscoped-set-option`, `lean/unscoped-open`, `lean/global-attribute-mutation`, `lean/non-terminal-simp`, `lean/monolithic-tactic-block`, `lean/heartbeat-budget-inflation`, `lean/import-fanout-assembly`, `lean/missing-module-encapsulation`, `lean/missing-auto-implicit-off`, `lean/lakefile-hostile-options`, and `lean/unpinned-toolchain`.
  - Honors Lean 4.22+/4.34 `module` private-by-default import semantics (bare `import Foo` inside a `module` file is private and stops transitive context-cone propagation; `public import Foo` re-exports transitively).
- **Megascale core graph & walker scaling (`agentlint-core`)**:
  - Replaced $O(V(V+E))$ per-node BFS with exact iterative Tarjan SCC + parallel striped bitset DP (`1024` SCCs/stripe), scaling full workspace analysis to **129,497 Lean 4 files / 18.2M lines / 503M tokens in 26.5s and 5.27 GB RSS** on a 16 GB laptop.
  - Streaming single-pass walker, lock-free hash-bucketed clone detection, and compact token/line accounting.
- **Companion Lean 4 megarepo reducer (`agentlint-lean-carve`)**:
  - Standalone workspace binary (`crates/agentlint-lean-carve`) with 6 subcommands for carving multi-thousand-file Lean 4 repositories down to laptop-verifiable slices:
    - `plan` — Parallel header scanner + exact striped bitset cut-set hub ranking & smallest-first standalone slice planner (scans 129,497 files in ~10.8s / 461 MiB peak footprint).
    - `sanitize-lakefile` — TOML-validated `lakefile.toml` sanitizer removing nested per-process `-j<N>` thread bombs and adding standalone `[[lean_lib]]` targets.
    - `debarrel` — Parallel full-Mathlib indexer (packed reachability bitsets, `deprecated_module` graph, full/short declarations with `to_additive` duals, live `(Class, HeadType)` typeclass `instance` index, tactic/macro index) + static antichain Mathlib de-barreler + compiler-guided `lake build --no-ansi` repair loop.
    - `modulize` — Bottom-up classical-to-Lean-4.22+/4.34 `module` migrator (`module`, `public import`, `@[expose] public section`) preserving comments, blank lines between imports, and module docstrings.
    - `encapsulate` — Generates thin Lean 4 `module` firewall facades exposing only public theorem signatures while keeping heavy proof cones behind bare private `import`s.
    - `verify-slice` — Bounded-thread `lake build` + fail-closed Lean kernel `#check` / `#print axioms` auditor (rejects `sorryAx` and custom axioms), atomic JSON verification receipt writer, and optional streaming `--evict-build` `.olean` eviction.

## [0.1.0] - 2026-12-29

### Added
- **Pluggable multi-language core (`agentlint-core`)**:
  - Shared `FileFacts` IR with code-aware token estimation, inline test-range tracking, and production-vs-test accounting.
  - `LanguagePlugin` trait with CLI aliases (`rs`, `ts`, `typescript`, `javascript`) and unified single-pass `.gitignore` / `.agentlintignore` / symlink-safe workspace discovery (`ignore` crate).
  - Parallel (`rayon`, 16 MiB worker stacks) extraction and generation-indexed BFS context-cone analysis with hub attribution and cycle-safe tie-breaking.
  - Universal rules: `core/parse-error`, `core/module-token-monolith`, `core/context-cone-bloat`, `core/god-hub-fan-in`, `core/grep-hostile-reexport`, `core/single-impl-abstraction`, `core/duplicate-invariant-helper`, `core/dead-safety-helper`, `core/unjustified-suppression`, `core/unused-suppression`.
  - Standard linter primitives: `extends` config inheritance (cycle-checked), `[[overrides]]` per-path rule overrides, wildcard rule selectors (`rust/*`), regex & custom-ID rules in `[[invariants.forbidden_pattern]]`, justified inline suppressions (`agentlint-ignore[rule]: reason`) with locked declared invariants and unused-suppression checks, and line-independent ratchet baselines (`--write-baseline` / `--baseline`).
  - Fail-closed strict config validation (`#[serde(deny_unknown_fields)]`, `literal_separator(true)` globs, unknown rule/language/path rejection).
  - Reporters for `human`, `agent` (JSON), `agent-md`, and `sarif` (SARIF 2.1.0 with RFC 3986 URI encoding and rule metadata).
- **Pluggable Rust 2024 module (`agentlint-lang-rust`)**:
  - Single-pass `syn` 2.0 AST extraction with exact `#[cfg(...)]` test-requirement analysis, inline module `super::` resolution, struct-literal/type-path/higher-order-value tracking, and `[target.<cfg>.dependencies]` / renamed Cargo package resolution.
  - 12 Rust invariant & agent-failure-mode rules including `rust/symlink-unsafe-dir-walk`, `rust/toctou-exists-then-write`, direction-aware `rust/unbounded-deser-alloc`, polarity-aware `rust/nan-mul-zero-sanitizer`, and `Self::` / `other =>` exhaustive enum matching.
  - 3 human-linter hostility rules (`hostile-clippy-config`, `hostile-rustfmt-config`, `missing-workspace-safety-lints`).
- **Pluggable JavaScript / TypeScript module (`agentlint-lang-js`)**:
  - `oxc_parser` AST extraction for `.js`, `.mjs`, `.cjs`, `.jsx`, `.ts`, `.tsx`, `.mts`, `.cts` (ESM, CommonJS `require`, dynamic `import()`, TS `.js` -> `.ts` resolution, and npm/Yarn/pnpm workspace package resolution).
  - Scoped AST local-binding dataflow for `js/dynamic-sql-interpolation` (including node-postgres `{ text }` objects), `js/swallowed-catch`, `js/ts-escape-hatch` (via parsed comments), `js/dynamic-code-or-eval`, `js/unhandled-json-parse` (reset across nested callbacks), and `js/default-export-grep-hostility`.
  - JSONC + `"extends"`-aware `tsconfig.json` (`js/loose-tsconfig`) and ESLint (`js/hostile-eslint-config`) config audits.
- **Pluggable SQL module (`agentlint-lang-sql`)**:
  - Statement-by-statement lexer supporting Postgres `$$...$$` / `$tag$...$tag$` dollar-quoting, `E'...'` escapes, and nested `/* ... */` comments, parsed via `sqlparser` (PostgreSQL & SQLite dialects).
  - 5 SQL schema & migration invariant rules: ordered cross-file `sql/table-missing-rls` (with `ENABLE`/`DISABLE` replay and `public.` normalization), `sql/permissive-rls-policy` (distinguishing `RESTRICTIVE` & privileged backend roles), `sql/unguarded-mutation` (including `WITH` CTE `UPDATE`/`DELETE`), `sql/plaintext-secret-column`, and `sql/select-star-in-view`.
- **Unified CLI (`agentlint-cli`)**: `audit`, `check`, `init` (atomic symlink-safe writes), `rules`, and `explain` subcommands, with `--select`, `--ignore`, `--baseline`, `--write-baseline`, `--no-ignore`, single-file mode, BrokenPipe-safe output, and strict exit codes (0 = clean, 1 = operational/CLI error, 2 = lint findings).
