# Changelog

All notable changes to `agentlint` will be documented in this file.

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
