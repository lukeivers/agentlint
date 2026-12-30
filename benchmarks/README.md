# `agentlint` Controlled 4-Arm Empirical Benchmark

This directory contains the reproducible, blinded 4-arm evaluation harness for measuring whether refactoring human-oriented codebases toward `agentlint`'s agent-native invariants and bounded context cones measurably improves autonomous coding agent outcomes — and whether mainstream strict human-oriented linters help or hurt by comparison.

## Experimental Design (4 Arms × Multi-Model × Multi-Language)

Every `(repo, task, model, trial)` tuple is evaluated across four controlled arms from the same frozen base commit `T0`:

| Arm | Codebase | Blocking Gate (`./verify.sh`) | Isolates |
|---|---|---|---|
| **Arm A (Baseline)** | Upstream repository at `T0` | Existing compiler/typecheck + unit tests | Human-written codebase baseline |
| **Arm C (Human-Strict)** | Pre-linted to 0 warnings on `delta` (`742 → 0` `clippy::pedantic`/`too_many_lines`/`cognitive_complexity` + 80-col `rustfmt`) and baseline-subtracted against `HEAD` on `typescript-sdk` so legacy debt never ambushes the agent | Existing tests + diff-scoped mainstream strict human linter (`rustfmt max_width=80` + `clippy::pedantic`/`cognitive_complexity`/`too_many_lines` for Rust; ESLint `max-len: 80` + `max-lines-per-function: 50` [test-exempt] + `complexity: 10` + `max-depth: 3` + `simple-import-sort` + `unicorn` for TypeScript) | Tests whether human-style linting helps or actively hurts agent cost/speed/correctness without unfair legacy-debt penalties |
| **Arm B1 (`agentlint` Geometry)** | Behavior-preserving `agentlint`-clean refactored twin of `T0` (100% upstream tests pass unchanged; zero `agentlint` config or mention in repo) | Existing compiler/typecheck + unit tests only | Pure codebase-geometry effect (bounded context cones, split monoliths, explicit imports/re-exports, exhaustive matches) |
| **Arm B2 (`agentlint` Full)** | Same behavior-preserving `agentlint`-clean twin of `T0` | Existing tests + `agentlint check --fail-on warning` | Combined codebase geometry + deterministic invariant feedback |

## Target Repositories & Hybrid Task Set

1. **Rust:** [`dandavison/delta`](https://github.com/dandavison/delta) frozen at `T0 = 61dfa32` (2026-12-25)
2. **TypeScript:** [`modelcontextprotocol/typescript-sdk`](https://github.com/modelcontextprotocol/typescript-sdk) frozen at `T0 = 2339173` (2026-12-17)

Each repository uses a **Hybrid Task Set**:
- **Track 1 (Post-Cutoff Merged PRs):** Real bugfixes merged *after* `T0` with upstream-authored held-out acceptance tests (zero grader subjectivity).
- **Track 2 (Live Pending Open Issues):** Real currently-open issues reproduced against both `T0` and upstream `HEAD`, graded by **pre-registered reproducer tests** frozen before any arm runs. Verified winning fixes can be cleanly backported onto upstream `main` (respecting each project's contribution guidelines).

## Blinding & Anti-Contamination Guarantees

- **Single-commit sandboxes:** Every trial runs in a fresh isolated working copy squashed to a single commit (`Initial snapshot`) with no remote URL and no post-`T0` commit history.
- **Identical neutral prompts:** Prompts describe only symptoms, expected behavior, and external reproduction steps — no PR numbers, GitHub URLs, target line numbers, arm identifiers, or mention of `agentlint`.
- **No web/user-config leakage:** Web search/fetch tools are disabled and user-level settings/rules are ignored during headless runs.
- **3-Layer Post-Hoc Grading:** After the agent exits, the harness independently checks:
  1. Upstream existing regression suite parity
  2. Hidden held-out acceptance test (`pass` / `fail`)
  3. Post-hoc `agentlint` delta audit on modified files across **all four arms** to detect *silent invariant regressions* (passing unit tests while introducing swallowed errors, wildcard enum matches, TypeScript escape hatches, or structural bloat).

## Summary of Published 128-Trial Results (32 Matched Task × Model Pairs)

| Arm | N | Held-Out Pass | Silent Inv. Regr. | Mean Tokens | Mean Cost | Mean Time |
|---|---:|---:|---:|---:|---:|---:|
| **A** (Baseline `T0`) | 32 | 96.9% (31/32) | 0.0% (0/32) | 338,300 | $0.377 | 121.1s |
| **C** (Strict Human Linter) | 32 | 93.8% (30/32) | **3.1% (1/32)** | **404,169** | **$0.425** | **147.1s** |
| **B1** (`agentlint` Geometry) | 32 | 93.8% (30/32) | 0.0% (0/32) | 365,995 | $0.389 | **121.0s** |
| **B2** (`agentlint` Full) | 32 | 93.8% (30/32) | 0.0% (0/32) | 364,904 | $0.388 | 125.0s |

- **C vs A:** +19.5% tokens (`p = 0.0004`), +12.7% cost (`p = 0.0002`), +21.5% time (`p = 0.0005`).
- **B2 vs C:** −9.7% tokens (`p = 0.0199`), −8.6% cost (`p = 0.0024`), −15.0% time (`p = 0.0065`).
- **B2 vs B1:** −0.3% tokens (`p = 0.98`), −0.2% cost (`p = 0.96`) — zero verify-gate overhead.

## Usage

```bash
python3 benchmarks/harness.py \
  --repo delta \
  --tasks-file benchmarks/tasks/delta.json \
  --arm-a-base /path/to/delta-arm-a \
  --arm-b-base /path/to/delta-arm-b \
  --arm-c-base /path/to/delta-arm-c \
  --cargo-target-dir /path/to/cargo-target-a \
  --arm-b-cargo-target-dir /path/to/cargo-target-b \
  --arm-c-cargo-target-dir /path/to/cargo-target-c \
  --repros-root benchmarks/tasks/repros \
  --run-dir /path/to/run-out \
  --agentlint-bin ./target/release/agentlint \
  --arms A,C,B1,B2 \
  --models claude,codex \
  --trials 1 \
  --parallel 4

python3 benchmarks/analyze.py \
  /path/to/run-out/results.jsonl \
  --out-json /path/to/run-out/summary.json \
  --out-md /path/to/run-out/RESULTS.md
```
