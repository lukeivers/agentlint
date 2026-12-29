# Contributing to `agentlint`

Contributions — both human-written and agent-assisted — are welcome, provided every change is **verified deterministically**, maintains **high precision (low false positives)**, and passes `agentlint` on itself.

## Core Design Principles

1. **Invariants & agent physics over human aesthetics.** Do not add formatting, naming-style, or line-length rules. Every rule must protect a real correctness invariant, prevent a concrete LLM failure mode, or reduce agent context/navigation friction.
2. **Precision is non-negotiable.** Every new rule MUST include both:
   - Positive behavioral tests proving it catches the exact defect class.
   - Negative precision tests proving clean idioms (unit tests, `Drop::drop`, PRNGs, typed error matches, bounded readers, string literals) do **not** trigger false positives.
3. **Single-pass & lock-free.** `agentlint` must never execute untrusted target code, run build scripts, or acquire build-system locks (`target/`). Keep parsing single-pass and parallel-safe (`Send + Sync`).
4. **Actionable remediation.** Every `Diagnostic` must state *why agents care* and a concrete *remediation* that an AI agent can execute on its next turn.

## Adding a New Language Plugin

`agentlint` separates language-agnostic graph/invariant logic (`agentlint-core`) from language parsers (`agentlint-lang-*`). To add a new language (e.g. TypeScript, Python, C, Go, Lean):

1. Create a new crate `crates/agentlint-lang-<lang>` depending only on `agentlint-core` and your parser (e.g. `tree-sitter-<lang>`, `oxc_parser`, `ruff_python_parser`, etc.).
2. Implement `agentlint_core::plugin::LanguagePlugin`:
   - `id()`, `aliases()`, `display_name()`, `extensions()`
   - `discover_packages(&self, root, walked_files)` — inspect manifests from the engine's unified symlink-safe walked file list (`Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`, `lakefile.toml`, etc.) into `PackageManifest`s.
   - `extract_file(...)` — parse once into `FileFacts` (distinguishing production vs test tokens/lines and inline test line ranges, recording enums/structs/traits/functions/imports/re-exports/calls/symbol_refs, plus single-file `pending_diagnostics`, `wildcard_matches`, `swallowed_calls`, and `custom_facts`).
   - `run_rules(&self, ctx, file)` — resolve cross-file rules against `WorkspaceContext` without re-parsing.
   - `audit_configs(&self, root, ctx)` — flag hostile human-linter configs (e.g. blocking Prettier/ESLint formatting rules, tiny `max-lines-per-function` caps, loose `tsconfig.json` strictness).
3. Copy `LICENSE-MIT` and `LICENSE-APACHE` into your crate directory and register the plugin in `crates/agentlint-cli/src/main.rs` inside `build_engine()`.
4. Add paired positive + negative integration tests and benchmark on at least 2 real open-source repositories in that language.

## Local Verification Gate

Before opening a pull request, run:

```bash
RUSTFLAGS="-D warnings" cargo test --workspace --locked
RUSTFLAGS="-D warnings" cargo build --workspace --release --locked
./target/release/agentlint check . --format human --fail-on info
```

All tests must pass with zero warnings and zero `agentlint` findings.
