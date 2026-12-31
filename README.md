# `agentlint`

**A fast, pluggable, multi-language linter built for agentic programming, invariant modeling, and context physics — not human formatting aesthetics.**

[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

---

## Why `agentlint` exists

Traditional linters (`clippy::pedantic`, Prettier/ESLint style rules, 79-column line wraps, micro-function caps) were designed for human eyes and manual keyboard ergonomics. On an agent-maintained codebase — or when migrating a human-engineered codebase to AI coding agents — those rules are often **actively counterproductive**:

- **Formatting & style churn wastes agent turns** and introduces risky refactors of working hot paths.
- **"Human-clean" indirection hurts agents:** wildcard barrel re-exports (`pub use foo::*`, `export *`), 1:1 single-implementation traits/interfaces, and hyper-fragmented micro-files shatter **locality of behavior** and blow out context windows.
- **Traditional linters miss the invariant failures agents actually introduce:**
  - Fail-open `_ =>` / `other =>` wildcards on internal AST/state/verdict enums silently ignoring newly added variants.
  - Struct pattern `..` eliding newly added fields inside checkpoint serializers or canonical hashers.
  - `let _ = ...`, `.ok();`, empty `if let Err(_)`, empty JS `catch {}`, or `.catch(() => {})` swallowing persistence, lock, or ledger errors.
  - `if !g.is_finite() { *g *= 0.0; }` float sanitizers (`NaN * 0.0` remains `NaN`).
  - `debug_assert!`-only invariants inside `Result`-returning functions vanishing in `--release` builds.
  - Uncapped deserialization allocations (`with_capacity(n)`, `reserve(n)`, `vec![0; n]`) and TOCTOU stat-then-read (`metadata()` + `fs::read`).
  - Symlink-following `fs::read_dir` + `path.is_dir()` loops and TOCTOU `path.exists()` + `fs::write` dangling-symlink bugs.
  - Unwired non-public production helpers that pass unit tests or hide behind `#[allow(dead_code)]`.
  - Dynamic SQL string interpolation, missing Postgres Row Level Security (or later `DISABLE ROW LEVEL SECURITY`), permissive write RLS policies, and unguarded `DELETE`/`UPDATE` (including inside `WITH` CTEs).
  - Copy-pasted canonical helpers silently drifting across stateless agent sessions.

`agentlint` replaces human-ergonomics linting with **four agent-native pillars**:

1. **Invariant & Soundness** — Compiler-enforced exhaustiveness, field-exhaustive codecs, fail-closed error handling, bounded deserialization, durability syncs, symlink/TOCTOU safety, TypeScript soundness, SQL migration & RLS invariants, and structural clone detection.
2. **Declared Invariants (`agentlint.toml`)** — Zero-code declarative enforcement of architectural boundaries, single-owner authority, mandatory call-site pairings, required file headers, and custom literal/regex rules.
3. **Agent Cognition & Context Physics** — Module token bands (not 80-column line wraps), root-cause context-cone bottlenecks, fan-in god hubs, 1-hop grep-ability (no glob re-exports or arbitrary `export default` renaming), and single-impl abstraction tax.
4. **Human-Linter Hostility Audit** — Audits `Cargo.toml` `[workspace.lints.rust]`, `clippy.toml`, `rustfmt.toml`, JSONC `tsconfig.json` (following `extends`), and `.eslintrc` for rules that actively sabotage coding agents.

---

## Real-World Benchmarks (Single-Pass, Lock-Free)

`agentlint` never executes target code, never runs build scripts, never follows symlinks, and never touches `target/` or acquires Cargo locks — making it safe inside live post-edit agent hooks and parallel multi-agent swarms.

Measured on Apple Silicon (release build `0.1.0`, cold run across full workspaces):

| Repository | Languages | Files | Lines | Prod Tokens | Time | Notable Findings |
| :--- | :--- | ---: | ---: | ---: | ---: | :--- |
| `agentlint` (self-dogfood) | Rust / JS | 61 | 26,972 | 232k | **50 ms** | **0 errors, 0 warnings, 0 info** |
| `express` | JS | 148 | 22,676 | 44k | **18 ms** | 1 monolith (`lib/response.js`, 1,076 lines), 0 errors |
| `fastify` | JS / TS | 305 | 85,427 | 149k | **36 ms** | 5 monoliths, 4 cone hubs (`fastify.js`, `ConeFiles=32`) |
| `hono` | TS / JS | 418 | 98,623 | 299k | **53 ms** | 532 TS escape hatches, 21 swallowed catches, 12 cone hubs |
| `zod` | TS / JS | 530 | 107,753 | 691k | **59 ms** | 48 wildcard re-exports, 13 monoliths, 35 swallowed catches |
| `alacritty` | Rust | 88 | 33,891 | 279k | **70 ms** | 2 cone hubs (`input/mod.rs`, `ConeFiles=72`), 7 monoliths |
| `ripgrep` | Rust | 105 | 58,530 | 384k | **75 ms** | Hostile `rustfmt.toml` (`max_width = 79`), 49k-token `flags/defs.rs` |
| `helix` | Rust / JS / SQL | 269 | 109,685 | 848k | **191 ms** | 35 glob re-exports, 23 monoliths, 7 cone hubs, 1 symlink-unsafe walk |
| `typst` | Rust / JS | 423 | 170,911 | 1.62M | **231 ms** | 140 wildcard barrel re-exports, 58 monoliths, 12 cone hubs |
| `RustPython` | Rust / JS | 647 | 540,979 | 6.02M | **751 ms** | 161 monoliths, 68 structural clones, 244 enum wildcards |
| `constantterm/gln` | Lean 4 | **129,497** | **18,202,147** | **503.3M** | **26.5 s** | 5.27 GB RSS on 16 GB laptop; 19,965 bare `import Mathlib`, 10,891 heartbeat inflations, 2,103 unencapsulated hubs, 131 flat assembly files, 46,553 clones |

---

## Empirical Agent Benchmark (324 Blinded Runs Across 4 Repos & 3 Models)

To test whether agent-native linting actually helps — and whether mainstream strict human linters help or hurt — we ran **three blinded controlled studies** totaling **324 agent runs** across Claude Opus 5.6, Claude Sonnet 4.6, and Codex CLI (full harnesses, tasks, starter repos, and held-out/exploit oracles in [`benchmarks/`](benchmarks/README.md)):

1. **Strict Human Linters vs Baseline (128 OSS trials on `typescript-sdk` + `delta`, `n = 32` matched pairs):**
   - **Arm C (Strict Human Linter) vs Arm A (Baseline):** **+19.5% tokens** (`p = 0.0004`), **+12.7% API cost** (`p = 0.0002`), **+21.5% wall time** (`p = 0.0005`), zero accuracy gain (`30/32` vs `31/32`), and the only silent invariant regression in the 128-trial study.
   - **Verify-gate tax (`B2` vs `B1`, `n = 32`):** **−0.3% tokens (`p = 0.98`), −0.2% cost (`p = 0.96`)** — zero overhead.
2. **Post-Cutoff TypeScript Monorepo (`typescript-sdk` v2, 64 matched trials with calibrated v0.2 defaults, Opus + Codex):**
   - Removing 62 `export *` wildcard barrels, fixing 86 swallowed catches, and keeping cohesive single-read modules (`<20k` tokens) intact (`274 → 250` prod files) beat **both** Baseline Arm A and Strict Human Linter Arm C across both models:
   - **`agentlint` Geometry (`B1`) vs Baseline (`A`):** **−8.5% tokens**, **−2.8% wall time**, identical `15/16` held-out pass (Codex: **−14.5% tokens, −7.4% cost**; Claude: **−4.5% tokens**).
   - **`agentlint` Full (`B2`) vs Baseline (`A`):** **−6.1% tokens**, **−1.0% cost**, **−10.4% wall time** (Codex: **−13.6% tokens, −6.4% cost, −7.5% time**; Claude: **−1.1% tokens, −12.8% time**).
   - **`agentlint` Full (`B2`) vs Strict Human Linter (`C`):** **−25.5% tokens (`p = 0.0027`)**, **−13.4% cost (`p = 0.0076`)**, **−36.4% wall time (`p < 0.0001`)**.
   - *(Control discovery on 7-year-old `dandavison/delta`: transcripts revealed Claude calling memorized upstream paths like `cat src/handlers/diff_header_diff.rs` on Turn 1 before running `ls` — showing why retroactively reshuffling famous pretraining-memorized repos fights model priors, and why `core/fragmented-micro-module` defaults to advisory `Info`.)*
3. **Unmemorized Multi-Session Agent Evolution ([`benchmarks/evolution/`](benchmarks/evolution/), 132 stateless sessions across novel `ledgerforge` [Rust] + `vaultboard` [TS + Postgres SQL]):**
   - On realistic un-spoon-fed product tickets (66 stateless sessions across Claude Sonnet + Codex, identical `ARCHITECTURE.md` across Arms A, C, B), **`agentlint` (Arm B) beat BOTH Baseline Arm A and Strict Human Linter Arm C on every metric simultaneously**:
     - **Zero invariant drift (`0E / 0W` across 4/4 chains)** vs **missed `#![forbid(unsafe_code)]` header on newly created `risk.rs`** in both Arm A and Arm C Codex.
     - **−5.7% API cost vs A** (`$4.38` vs `$4.65`, **−4.8% vs C**), **−5.9% wall time vs A** (`1,418s` vs `1,508s`, **−4.4% vs C**), **−0.1% tokens vs A** (**−6.6% vs C**), and fewest tool calls (`139` vs `140` / `150`). On Claude Sonnet `vaultboard`: **−24.6% tokens, −14.7% cost, −45.5% time, −47.1% tool calls vs Arm A** (`6/6` evals).

---

## Installation

Requires Rust **1.100+** (edition 2024). Install directly from GitHub:

```bash
cargo install --git https://github.com/lukeivers/agentlint agentlint-cli --locked
```

Or build/install the Lean 4 megarepo companion tool (`agentlint-lean-carve`):

```bash
cargo install --git https://github.com/lukeivers/agentlint agentlint-lean-carve --locked
```

Or build from a local checkout:

```bash
cargo install --path crates/agentlint-cli --locked
cargo install --path crates/agentlint-lean-carve --locked
```

Or build without installing globally:

```bash
cargo build --workspace --release --locked
./target/release/agentlint --help
```

---

## Quick Start

```bash
# 1. Zero-config architectural & invariant audit on any repository (or a single file!)
agentlint audit .
agentlint audit src/lib.rs

# 2. Fast CI / post-edit agent hook check (exits 2 on findings >= --fail-on, 1 on operational/CLI error)
agentlint check . --format agent-md --fail-on error

# 3. Scope diagnostics to one path or language (aliases supported: rs, ts, typescript, javascript, lean4)
agentlint check . --only crates/my-core --lang rust --format agent --fail-on warning

# 4. Adopt incrementally on an existing human codebase via ratchet baselines
agentlint check . --write-baseline .agentlint-baseline.json
agentlint check . --baseline .agentlint-baseline.json --fail-on warning

# 5. Select or ignore specific rules/prefixes on the CLI
agentlint check . --select "rust/*" --ignore "rust/hostile-rustfmt-config"

# 6. Generate a starter agentlint.toml tailored to detected workspace packages
agentlint init . --write

# 7. Inspect all 62 registered rules or explain any specific rule
agentlint rules
agentlint explain rust/wildcard-match-workspace-enum
```

### Standard Linter Ergonomics
- **`.gitignore` & `.agentlintignore` awareness** by default (disable with `--no-ignore`); symlinks are never followed.
- **Per-path overrides (`[[overrides]]`)** and **config inheritance (`extends = "../base.toml"`)** with cycle detection.
- **Justified inline suppressions**: `// agentlint-ignore[rule-id]: <reason>` or `// agentlint-ignore-file[rule-id]: <reason>` (also `--` in SQL/Lean, `/- ... -/` in Lean, and `/* ... */` block comments). Bare suppressions without a reason fail with `core/unjustified-suppression`; stale directives emit `core/unused-suppression`; repo-declared invariants (`invariant/*`) cannot be silenced inline unless `invariants.allow_inline_ignore = true`.
- **Fail-closed gates**: unknown config keys (`deny_unknown_fields`), malformed globs/regexes, unknown rule IDs, unknown `--lang` values, bad `--only` paths, and syntax/UTF-8 parse errors (`core/parse-error`) all fail explicitly instead of silently returning clean.

### Output Formats
- `--format human` — Terminal scorecard grouped by pillar, top rules, and ranked agent-friction hotspots.
- `--format agent` — Structured JSON report with `why_agents_care` and `remediation` fields for automated agent loops.
- `--format agent-md` — Compact Markdown bullet checklist optimized for agent post-edit hooks.
- `--format sarif` — SARIF 2.1.0 JSON with RFC 3986 percent-encoded URIs, `originalUriBaseIds`, and `tool.driver.rules` metadata.

### Exit Codes (`check`)
- `0` — Clean (no findings at or above `--fail-on`).
- `2` — Findings detected at or above `--fail-on` (`error`, `warning`, or `info`).
- `1` — Operational or CLI usage error (invalid flags, bad config, unreadable path, unknown language/rule).

---

## Declarative Invariants & Custom Rules (`agentlint.toml`)

Turn prose rules in `AGENTS.md` / `CLAUDE.md` into deterministic, zero-code checks:

```toml
# Optional shared base configuration
# extends = "../agentlint.base.toml"

[workspace]
exclude = ["target/**", ".git/**", "**/node_modules/**", ".lake/**", "**/.lake/**", "**/dist/**", "**/build/**"]

[thresholds]
min_prod_tokens = 900
warn_prod_tokens = 14000
max_prod_tokens = 20000
max_prod_lines = 2000
max_context_cone_files = 32
max_context_cone_tokens = 80000
max_fan_in = 16
min_clone_ast_nodes = 40
max_file_bytes = 16777216

[rules]
# Override any rule or wildcard prefix: "off" | "info" | "warning" | "error"
# "rust/wildcard-match-workspace-enum" = "error"

[[overrides]]
files = ["src/pages/**/*.tsx"]
rules = { "js/default-export-grep-hostility" = "off" }

[invariants]
forbid_home_paths = true
forbid_external_deps = false
allow_inline_ignore = false

[[invariants.required_header]]
glob = "crates/**/*.rs"
line = 1
contains = "#![forbid(unsafe_code)]"
reason = "Every Rust source file must forbid unsafe code on line 1."

[[invariants.boundary]]
name = "core-layer-isolation"
from = ["crates/my-core/**"]
forbid_packages = ["my-legacy-crate"]
reason = "Core domain layer must not depend on legacy crates."

[[invariants.authority]]
name = "single-token-minter"
symbol = "VerifiedCommit"
allow_in = ["crates/store/src/bridge.rs"]
reason = "Only the verified bridge may mint or reference VerifiedCommit."

[[invariants.mandatory_pair]]
name = "rehydrate-after-load"
trigger = "from_bytes"
require_in_file = ["rehydrate_key_cache"]
scope = ["crates/eval/**", "crates/runtime/**"]
reason = "Every restored model must rehydrate its key cache before inference."

[[invariants.forbidden_pattern]]
name = "no-math-random"
id = "custom/no-math-random"
glob = "src/**/*.{js,ts}"
regex = "Math\\.random\\s*\\("
severity = "error"
remediation = "Use crypto.randomBytes / crypto.getRandomValues for security-sensitive values."
reason = "Math.random() is not cryptographically secure."
```

See [`examples/`](examples/) for complete starter configs for human-to-agent migration and strict agent-native repositories.

---

## Rule Catalog (62 Built-In Rules)

Run `agentlint rules --json` or `agentlint explain <rule-id>` for exact machine-readable metadata.

### Core (11 Language-Agnostic Rules)
| Rule ID | Pillar | Default | What it catches |
| :--- | :--- | :--- | :--- |
| `core/parse-error` | Invariant | `error` | Syntax error, invalid UTF-8, or oversized file exceeding `max_file_bytes` (fails closed). |
| `core/module-token-monolith` | Cognition | `warning` / `error` | Production file exceeds agent single-read ceiling (`>20k` tokens or `>2,000` lines, excluding inline tests). |
| `core/fragmented-micro-module` | Cognition | `info` | Advisory check for tiny low-reuse internal micro-modules (`<900` tokens, `1-2` same-package importers) or split inherent `impl` shards (non-blocking by default to avoid churn on existing repos). |
| `core/context-cone-bloat` | Cognition | `warning` | Root-cause hub whose transitive internal import cone exceeds file/token budget. |
| `core/god-hub-fan-in` | Cognition | `info` | Non-contract implementation module imported directly by too many files. |
| `core/grep-hostile-reexport` | Cognition | `warning` | Wildcard barrel re-export (`pub use x::*`, `export *`) obscuring canonical symbol locations. |
| `core/single-impl-abstraction` | Cognition | `info` | Private workspace trait/interface with 1 production impl on a workspace type and 0 polymorphic uses. |
| `core/duplicate-invariant-helper` | Invariant | `warning` / `info` | Structurally identical non-trivial function duplicated across files. |
| `core/dead-safety-helper` | Invariant | `error` / `warning` | Non-public production function with 0 production callers/refs (test-only or `#[allow(dead_code)]`). |
| `core/unjustified-suppression` | Invariant | `error` | `agentlint-ignore[...]` missing `: <reason>`, naming an unknown rule, or targeting a locked declared invariant. |
| `core/unused-suppression` | Cognition | `warning` | Inline `agentlint-ignore[...]` directive that matched no diagnostic. |

### Declared Invariants (7 Rules)
`invariant/home-path-leak`, `invariant/external-dep-forbidden`, `invariant/required-header`, `invariant/dependency-boundary`, `invariant/single-owner-authority`, `invariant/mandatory-pair`, `invariant/forbidden-pattern` (plus user-defined custom IDs).

### Rust Plugin (`agentlint-lang-rust`, 15 Rules)
| Rule ID | Pillar | Default | What it catches |
| :--- | :--- | :--- | :--- |
| `rust/wildcard-match-workspace-enum` | Invariant | `error` / `warning` / `info` | `_ =>` / `other =>` catch-all on a workspace non-`#[non_exhaustive]` enum (including `Self::` inside impls). |
| `rust/codec-field-elision` | Invariant | `error` | Struct pattern `..` inside serialization/deserialization/hashing/equality code or trait impls. |
| `rust/swallowed-critical-result` | Invariant | `error` | `let _ =`, `let _: T =`, `.ok();`, `if let Err(_) = {}`, or catch-all `Err(_) => {} / () / continue / Default::default()` discarding critical calls. |
| `rust/nan-mul-zero-sanitizer` | Invariant | `error` | Polarity-aware non-finite float guard multiplying the checked place by `0.0` or comparing `== NAN`. |
| `rust/unbounded-deser-alloc` | Invariant | `warning` | Uncapped `with_capacity(n)` / `reserve(n)` / `vec![0; n]` in byte-reading functions, or TOCTOU `metadata()` + `fs::read`. |
| `rust/atomic-write-hygiene` | Invariant | `warning` | `fs::rename` without `sync_all`/`sync_dir`, or `remove_dir_all` in non-test production code. |
| `rust/symlink-unsafe-dir-walk` | Invariant | `warning` | `fs::read_dir` loop calling `path.is_dir()` (follows symlinks) instead of `entry.file_type()` / `symlink_metadata()`. |
| `rust/toctou-exists-then-write` | Invariant | `warning` | `path.exists()` guard before `fs::write`/`File::create` (TOCTOU + dangling symlink) instead of `File::create_new`. |
| `rust/release-vanishing-invariant` | Invariant | `info` | `debug_assert!` inside a `Result`-returning production function (vanishes in `--release`). |
| `rust/narrowing-cast-or-wrapping` | Invariant | `warning` / `info` | `wrapping_{add,sub,mul}` outside bitwise/LCG PRNG/cursor code, or range-unchecked `as u8`/`as u16` in `Result` functions. |
| `rust/silent-cap-or-starvation` | Invariant | `warning` | Caller-supplied budget parameter silently clamped downward via `.min(CONST)`. |
| `rust/hot-loop-sort-work` | Cognition | `warning` | `.clone()`, `format!`, or heap allocations inside `.sort_by(...)` comparators. |
| `rust/hostile-clippy-config` | Hostile Config | `warning` | `clippy::pedantic`/`nursery` set to `deny`/`forbid`, or `too-many-lines-threshold < 80`. |
| `rust/hostile-rustfmt-config` | Hostile Config | `info` | Narrow `max_width < 80` in `rustfmt.toml`. |
| `rust/missing-workspace-safety-lints` | Hostile Config | `info` | Missing `[workspace.lints.rust]` baseline in workspace `Cargo.toml`. |

### JavaScript / TypeScript Plugin (`agentlint-lang-js`, 8 Rules)
| Rule ID | Pillar | Default | What it catches |
| :--- | :--- | :--- | :--- |
| `js/swallowed-catch` | Invariant | `error` | Empty `catch {}` block or no-op `.catch(() => {})` promise rejection handler. |
| `js/ts-escape-hatch` | Invariant | `error` / `info` | `any`, `as unknown as`, and `@ts-ignore` / `@ts-nocheck` (in parsed AST comments, never string literals). |
| `js/dynamic-code-or-eval` | Invariant | `error` | `eval(...)` or `new Function(...)`. |
| `js/dynamic-sql-interpolation` | Invariant | `warning` | Unproven dynamic template/concatenation inside `.prepare`/`.query`/`.execute`/`.exec`/`.raw`/`$queryRawUnsafe` (uses scoped AST dataflow to exempt proven static SQL & `?`-placeholder generators). |
| `js/unhandled-json-parse` | Invariant | `info` | `JSON.parse(...)` outside an active `try` block (reset across nested callbacks). |
| `js/default-export-grep-hostility` | Cognition | `info` | `export default` outside known framework bundler configs. |
| `js/loose-tsconfig` | Hostile Config | `warning` / `info` | `tsconfig.json` (JSONC + `extends`-aware) omitting `strict: true` or `noUncheckedIndexedAccess: true`. |
| `js/hostile-eslint-config` | Hostile Config | `warning` | Active ESLint `max-lines-per-function < 60` rule. |

### SQL Plugin (`agentlint-lang-sql`, 5 Rules)
| Rule ID | Pillar | Default | What it catches |
| :--- | :--- | :--- | :--- |
| `sql/table-missing-rls` | Invariant | `warning` | Table in an RLS-enabled Postgres migration tree lacking active `ROW LEVEL SECURITY` (ordered cross-file `ENABLE`/`DISABLE` replay). |
| `sql/permissive-rls-policy` | Invariant | `error` | Permissive write RLS policy with unconditional `USING (true)` / `WITH CHECK (true)` for non-admin roles. |
| `sql/unguarded-mutation` | Invariant | `error` | `DELETE` or `UPDATE` without `WHERE` (including inside `WITH` CTEs). |
| `sql/plaintext-secret-column` | Invariant | `warning` | Text column named like a credential (`password`/`secret`/`token`/`api_key`) without hash/encrypted qualifier. |
| `sql/select-star-in-view` | Invariant | `warning` | `CREATE VIEW` using `SELECT *` instead of explicit projected columns. |

### Lean 4 Plugin (`agentlint-lang-lean`, 16 Rules)
| Rule ID | Pillar | Default | What it catches |
| :--- | :--- | :--- | :--- |
| `lean/proof-escape-hatch` | Invariant | `error` | `sorry` or `admit` proof escape hatches in production Lean files (lexically exact; ignores comments, strings, guillemets `«sorry»`, and field projections). |
| `lean/custom-axiom` | Invariant | `error` | Custom `axiom` declarations in production Lean files. |
| `lean/kernel-bypass` | Invariant | `error` | `native_decide`, `Lean.ofReduceBool`, `Lean.trustCompiler`, `@[implemented_by ...]`, `@[extern ...]`, or `unsafe` declarations. |
| `lean/partial-definition` | Invariant | `warning` | `partial def` bypassing Lean's termination checker and creating opaque definitions. |
| `lean/mega-barrel-import` | Cognition | `warning` | Root mega-barrel imports (`import Mathlib`, `Batteries`, `Aesop`, `Init`, `Std`) instead of targeted submodules. |
| `lean/unscoped-set-option` | Cognition / Invariant | `warning` / `error` | File-wide `set_option` without `in` (elevated to `error` when disabling safety linters, `sorryAsError`, or enabling `autoImplicit`; style/section-var linters remain `warning`). |
| `lean/unscoped-open` | Cognition | `info` | File-wide `open` / `open scoped` without `in` leaking namespace symbols across the file. |
| `lean/global-attribute-mutation` | Cognition | `warning` | Unscoped `attribute [simp]` / `[ext]` / `[instance]` (without `local`/`scoped` or `in`) globally mutating existing symbols. |
| `lean/non-terminal-simp` | Invariant | `warning` | Non-terminal bare `simp` / `simp [...]` (not `simp only [...]` or `simp?`) followed by another tactic in the same proof sequence. |
| `lean/monolithic-tactic-block` | Cognition | `warning` | Single `by` tactic proof block exceeding 80 lines or 600 tokens without helper lemma decomposition. |
| `lean/heartbeat-budget-inflation` | Cognition | `warning` | Inflated elaboration budgets (`maxHeartbeats` > 400k or 0, `synthInstance.maxHeartbeats` > 100k or 0, `maxRecDepth` > 2000) in Lean files or Lake manifests. |
| `lean/import-fanout-assembly` | Cognition | `warning` | Flat mega-assembly file directly importing more than 40 modules in one file. |
| `lean/missing-module-encapsulation` | Cognition | `warning` / `info` | High-cone classical non-`module` Lean hub leaking `.olean` proof bodies transitively (or `module` file marking all local imports `public import` with zero bare private `import`s). |
| `lean/missing-auto-implicit-off` | Hostile Config | `warning` | Lake project (`lakefile.toml` table or array-of-tables, or `lakefile.lean`) omitting `autoImplicit = false` (or `-DautoImplicit=false`). |
| `lean/lakefile-hostile-options` | Hostile Config | `warning` / `error` | Lake manifest explicitly re-enabling `autoImplicit = true` (`error`), disabling `linter.all = false`, or hardcoding nested `-j<N>` thread flags in `weakLeanArgs`/`moreLeanArgs`. |
| `lean/unpinned-toolchain` | Hostile Config | `warning` | Lake project missing `lean-toolchain` or tracking an unpinned channel (`stable`, `nightly`, `master`/`main`). |

---

## Companion Tool: `agentlint-lean-carve` (Lean 4 Megarepo Reducer)

While `agentlint` stays strictly read-only, **`agentlint-lean-carve`** is a companion CLI in this workspace that automates carving huge Lean 4 / Mathlib repositories down to laptop-verifiable slices without needing a 1 TB RAM build server:

```bash
# 1. Scan 130k+ Lean files in ~11s (<500 MiB RAM), rank cut-set hubs & smallest-first slices
agentlint-lean-carve plan /path/to/lean-repo --min-cone 20 --top-slices 20 --top-hubs 20

# 2. Strip hostile nested `-jN` thread flags from lakefile.toml and add standalone [[lean_lib]] targets
agentlint-lean-carve sanitize-lakefile /path/to/lean-repo \
  --add-target RiemannHypothesis=GaussianModel.Foundations.RiemannHypothesisAndCodes --apply

# 3. Replace bare `import Mathlib` with minimal antichain Mathlib imports + compiler-guided repair loop
agentlint-lean-carve debarrel /path/to/lean-repo \
  --target PCurvature.KatzTheorems.RationalEigenvalues \
  --apply --verify --fix-deprecations --threads 3 --max-rounds 8

# 4. Migrate a slice's build cone bottom-up to Lean 4.22+/4.34 `module` files
agentlint-lean-carve modulize /path/to/lean-repo \
  --target PCurvature.KatzTheorems.RationalEigenvalues --apply --verify --threads 3

# 5. Generate a thin Lean 4 `module` firewall facade (public statement types + bare private proof import)
agentlint-lean-carve encapsulate /path/to/lean-repo \
  --source MyRepo.HeavyProof \
  --facade MyRepo.Public \
  --public-import MyRepo.Statement \
  --export "main_thm=MyRepo.main_thm::MyStatement" --apply --verify

# 6. Build, kernel-verify `#check` + `#print axioms` (fail-closed), write JSON receipt, optionally evict `.olean`s
agentlint-lean-carve verify-slice /path/to/lean-repo \
  --lake-target RiemannHypothesis \
  --module GaussianModel.Foundations.RiemannHypothesisAndCodes \
  --theorem GaussianFoundations.Main.riemann \
  --expected-type _root_.RiemannHypothesis \
  --receipt rh_receipt.json --threads 3
```

### Verified Lean 4.34 Megarepo Results (`constantterm/gln`, 16 GB Apple Silicon Laptop)
- **`plan`**: Scanned all **129,497 `.lean` files / 18,202,632 lines** in **10.78 s** using **461 MiB peak memory footprint (506 MiB RSS, 0 swaps)** to compute exact cut-set hubs and smallest-first standalone slices.
- **`debarrel --apply --verify`**: Hands-free on an untouched 17-file `PCurvature.KatzTheorems.RationalEigenvalues` slice (`bare Mathlib 2 → 0`, 6 files updated across 5 compiler-guided rounds, transitive Mathlib imports cut **8,529 → 3,906 (−54.2%)**, exit `0` in `4m49s`).
- **`modulize --apply --verify`**: Migrated all 17 classical files in that slice bottom-up into Lean 4.34 `module` files, automatically catching and repairing a hidden Mathlib private-import dependency in 2 rounds (`exit 0` in `53s`).
- **`encapsulate --apply --verify`**: Generated a Lean 4.34 `module` firewall facade (`PCurvature.KatzTheorems.Kronecker.Public`) exposing `kronecker` publicly while hiding its proof cone behind a bare private `import`; cut downstream `module` load time **5.65 s → 1.75 s (3.2× faster)**, max RSS **1.85 GiB → 1.12 GiB (−39.3%)** (and **3.0× less RSS / 4.4× faster** than a classical non-`module` consumer at `3.35 GiB / 7.76 s`), while `#print axioms` stayed kernel-sound (`[propext, Classical.choice, Quot.sound]`, `1.96 s`).
- **`verify-slice`**: Verified the de-barreled 649-file `_root_.RiemannHypothesis` cone (`32 → 0` bare `import Mathlib`, mean transitive Mathlib modules/file cut **8,529 → 2,939 (−65.5%)**, `0` warnings, axioms strictly `[propext, Classical.choice, Quot.sound]`, kernel audit in **4.2 s / 635 MiB peak footprint**).

---

## Pluggable Multi-Language Architecture

`agentlint` is built from day one for mixed-language repositories:

```text
crates/
├── agentlint-core/        # Language-agnostic IR, unified walker, parallel workspace graph, suppressions, baselines, invariants, reporters
├── agentlint-lang-rust/   # Pluggable Rust 2024 module (single-pass syn AST + dataflow + inline #[cfg(test)] isolation)
├── agentlint-lang-js/     # Pluggable JS/TS module (oxc_parser ESM/CJS/JSX/TSX/MTS/CTS + JSONC config audit)
├── agentlint-lang-sql/    # Pluggable SQL module (statement/trigger/dollar-quote splitter + sqlparser PG/SQLite AST)
├── agentlint-lang-lean/   # Pluggable Lean 4 module (pure-Rust lexer, indentation/scope parser, tactic analyzer, Lake config audit)
├── agentlint-lean-carve/  # Companion Lean 4 megarepo reducer (`plan`, `sanitize-lakefile`, `debarrel`, `modulize`, `encapsulate`, `verify-slice`)
└── agentlint-cli/         # Unified `agentlint` binary registering all active language plugins
```

Adding a new language (`agentlint-lang-python`, `agentlint-lang-go`, `agentlint-lang-c`, ...) requires implementing one trait — `agentlint_core::plugin::LanguagePlugin` — and registering it in `agentlint-cli`. See [CONTRIBUTING.md](CONTRIBUTING.md) for the exact plugin checklist.

---

## License

Dual-licensed under either:

- MIT License ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option.
