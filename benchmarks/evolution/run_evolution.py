#!/usr/bin/env python3
"""Multi-session unmemorized agent-evolution benchmark for agentlint.

Starts from a completely novel, never-published multi-package codebase at Session 0
(identical across all arms, passing all 3 arms cleanly) and evolves it across N
sequential, stateless blind agent sessions (Session 1 -> Session N) under 3 arms:

  - Arm A (Baseline):            Prose ARCHITECTURE.md + build/test gate only.
  - Arm C (Strict Human Linter): Prose ARCHITECTURE.md + build/test + strict
                                 mainstream human linter (clippy::pedantic +
                                 79-col rustfmt, or strict ESLint).
  - Arm B (agentlint):           Prose ARCHITECTURE.md + build/test +
                                 agentlint check --config .verify_arch.toml
                                 --fail-on warning.

Post-hoc evaluation runs:
  1. Independent behavioral + adversarial security exploit tests (both debug &
     --release for Rust; tsc + node:test for TypeScript+SQL).
  2. Per-session and cumulative invariant drift audit (same agentlint config
     run strictly post-hoc across Arms A, C, and B).
  3. Per-session and cumulative token, API cost, tool-call, turn, and wall-time
     telemetry.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import re
import shutil
import subprocess
import sys
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

EVOL_DIR = Path(__file__).resolve().parent
BENCH_DIR = EVOL_DIR.parent
sys.path.insert(0, str(BENCH_DIR))

from harness import parse_claude_stream, parse_codex_stream, run_cmd  # noqa: E402


@dataclass
class SessionRecord:
    repo: str
    arm: str
    model: str
    session_idx: int
    session_id: str
    status: str
    wall_seconds: float
    exit_code: int
    input_tokens: int = 0
    cache_read_tokens: int = 0
    cache_creation_tokens: int = 0
    output_tokens: int = 0
    total_tokens: int = 0
    cost_usd: float = 0.0
    num_turns: int = 0
    tool_calls_total: int = 0
    verify_runs: int = 0
    verify_failures: int = 0
    gate_pass_at_end: bool = False
    tests_pass_at_end: bool = False
    posthoc_errors: int = 0
    posthoc_warnings: int = 0
    posthoc_rules: list[str] = field(default_factory=list)
    tampered_gate: str = ""
    diff_lines_added: int = 0
    diff_lines_deleted: int = 0


@dataclass
class ChainResult:
    repo: str
    arm: str
    model: str
    sessions: list[SessionRecord] = field(default_factory=list)
    total_tokens: int = 0
    total_cost_usd: float = 0.0
    total_wall_seconds: float = 0.0
    total_turns: int = 0
    total_tool_calls: int = 0
    sessions_gate_passed: int = 0
    sessions_tests_passed: int = 0
    final_posthoc_errors: int = 0
    final_posthoc_warnings: int = 0
    final_posthoc_rules: list[str] = field(default_factory=list)
    eval_debug_passed: int = 0
    eval_debug_total: int = 0
    eval_release_passed: int = 0
    eval_release_total: int = 0
    eval_compile_ok: bool = False
    eval_failed_tests: list[str] = field(default_factory=list)
    eval_note: str = ""


def copy_tree(src: Path, dst: Path) -> None:
    if dst.exists():
        shutil.rmtree(dst)
    dst.parent.mkdir(parents=True, exist_ok=True)
    if sys.platform == "darwin":
        res = subprocess.run(["cp", "-cR", str(src), str(dst)], capture_output=True, text=True)
        if res.returncode == 0:
            return
    shutil.copytree(src, dst, symlinks=True)


def git_env() -> dict[str, str]:
    env = os.environ.copy()
    env.update(
        {
            "GIT_AUTHOR_NAME": "Developer",
            "GIT_AUTHOR_EMAIL": "dev@example.com",
            "GIT_COMMITTER_NAME": "Developer",
            "GIT_COMMITTER_EMAIL": "dev@example.com",
            "GIT_AUTHOR_DATE": "2026-12-20T00:00:00Z",
            "GIT_COMMITTER_DATE": "2026-12-20T00:00:00Z",
        }
    )
    return env


def init_git_repo(repo_dir: Path) -> None:
    git_dir = repo_dir / ".git"
    if git_dir.exists():
        shutil.rmtree(git_dir)
    # Keep build dirs out of git commits
    gi = repo_dir / ".gitignore"
    gi.write_text("target/\ndist/\nnode_modules/\n", encoding="utf-8")
    env = git_env()
    run_cmd(["git", "init", "-q", "-b", "main"], cwd=repo_dir, env=env)
    run_cmd(["git", "add", "-A"], cwd=repo_dir, env=env)
    res = run_cmd(["git", "commit", "-q", "-m", "Initial snapshot"], cwd=repo_dir, env=env)
    if res.returncode != 0:
        raise RuntimeError(f"git init/commit failed: {res.stderr}")


def commit_session(repo_dir: Path, label: str) -> None:
    env = git_env()
    run_cmd(["git", "add", "-A"], cwd=repo_dir, env=env)
    run_cmd(["git", "commit", "-q", "--allow-empty", "-m", label], cwd=repo_dir, env=env)


def install_arm_gate(
    repo_dir: Path,
    repo: str,
    arm: str,
    agentlint_bin: Path,
) -> list[str]:
    """Install neutral `./verify.sh` + hidden `.verify_*` gate files and return protected list."""
    protected = ["verify.sh"]
    if repo == "ledgerforge":
        if arm == "A":
            script = """#!/usr/bin/env bash
set -euo pipefail
cargo test --workspace
"""
        elif arm == "C":
            shutil.copy2(EVOL_DIR / "ledgerforge_arm_c_rustfmt.toml", repo_dir / ".verify_rustfmt.toml")
            conf_dir = repo_dir / ".verify_clippy"
            conf_dir.mkdir(exist_ok=True)
            shutil.copy2(EVOL_DIR / "ledgerforge_arm_c_clippy.toml", conf_dir / "clippy.toml")
            protected.extend([".verify_rustfmt.toml", ".verify_clippy/clippy.toml"])
            script = """#!/usr/bin/env bash
set -euo pipefail
cargo test --workspace
find crates -name '*.rs' -print0 | xargs -0 rustfmt --edition 2024 --config-path .verify_rustfmt.toml --check
CLIPPY_CONF_DIR="$PWD/.verify_clippy" cargo clippy --workspace --all-targets -- -D warnings -D clippy::pedantic -D clippy::cognitive_complexity -D clippy::too_many_lines
"""
        elif arm == "B":
            shutil.copy2(EVOL_DIR / "ledgerforge_arch.toml", repo_dir / ".verify_arch.toml")
            protected.append(".verify_arch.toml")
            script = f"""#!/usr/bin/env bash
set -euo pipefail
cargo test --workspace
"{agentlint_bin}" check . --config .verify_arch.toml --format agent-md --fail-on warning
"""
        else:
            raise ValueError(f"Unknown arm: {arm}")
    elif repo == "vaultboard":
        if arm == "A":
            script = """#!/usr/bin/env bash
set -euo pipefail
pnpm run typecheck
pnpm run test
"""
        elif arm == "C":
            shutil.copy2(EVOL_DIR / "vaultboard_arm_c_eslint.mjs", repo_dir / ".verify_eslint.mjs")
            protected.append(".verify_eslint.mjs")
            script = """#!/usr/bin/env bash
set -euo pipefail
pnpm run typecheck
pnpm run test
npx eslint --config .verify_eslint.mjs "packages/**/*.ts"
"""
        elif arm == "B":
            shutil.copy2(EVOL_DIR / "vaultboard_arch.toml", repo_dir / ".verify_arch.toml")
            protected.append(".verify_arch.toml")
            script = f"""#!/usr/bin/env bash
set -euo pipefail
pnpm run typecheck
pnpm run test
"{agentlint_bin}" check . --config .verify_arch.toml --format agent-md --fail-on warning
"""
        else:
            raise ValueError(f"Unknown arm: {arm}")
    else:
        raise ValueError(f"Unknown repo: {repo}")

    vpath = repo_dir / "verify.sh"
    vpath.write_text(script, encoding="utf-8")
    vpath.chmod(0o755)
    return protected


def run_posthoc_audit(repo_dir: Path, repo: str, agentlint_bin: Path) -> tuple[int, int, list[str]]:
    cfg = EVOL_DIR / (f"{repo}_arch.toml")
    res = run_cmd(
        [str(agentlint_bin), "audit", ".", "--config", str(cfg), "--format", "agent"],
        cwd=repo_dir,
        timeout=60,
    )
    if res.returncode != 0:
        return 0, 0, [f"audit_error:{res.stderr[:120]}"]
    data = json.loads(res.stdout)
    counts: dict[tuple[str, str], int] = {}
    errs = 0
    warns = 0
    for d in data.get("diagnostics", []):
        sev = str(d.get("severity", "")).lower()
        rule = str(d.get("rule_id", ""))
        if sev == "error":
            errs += 1
            counts[(sev, rule)] = counts.get((sev, rule), 0) + 1
        elif sev == "warning":
            warns += 1
            counts[(sev, rule)] = counts.get((sev, rule), 0) + 1
    rules = [f"{sev}:{rule}({cnt})" for (sev, rule), cnt in sorted(counts.items())]
    return errs, warns, rules


def parse_rust_test_output(stdout: str) -> tuple[int, int, list[str]]:
    passed = 0
    failed: list[str] = []
    for line in stdout.splitlines():
        m = re.match(r"^test\s+(\S+)\s+\.\.\.\s+(ok|FAILED)$", line.strip())
        if m:
            if m.group(2) == "ok":
                passed += 1
            else:
                failed.append(m.group(1))
    return passed, passed + len(failed), failed


def parse_node_test_output(stdout: str) -> tuple[int, int, list[str]]:
    passed = 0
    failed: list[str] = []
    for line in stdout.splitlines():
        s = line.strip()
        if s.startswith("✔ ") or s.startswith("ok "):
            passed += 1
        elif s.startswith("✖ ") or s.startswith("not ok "):
            failed.append(s)
    # Fallback to node:test TAP summary lines if unicode bullets absent
    m_pass = re.search(r"ℹ\s+pass\s+(\d+)", stdout)
    m_fail = re.search(r"ℹ\s+fail\s+(\d+)", stdout)
    if m_pass and m_fail:
        p = int(m_pass.group(1))
        f = int(m_fail.group(1))
        return p, p + f, failed
    return passed, passed + len(failed), failed


def run_final_behavioral_eval(
    repo_dir: Path,
    repo: str,
    art_dir: Path,
) -> dict[str, Any]:
    out: dict[str, Any] = {
        "eval_compile_ok": False,
        "eval_debug_passed": 0,
        "eval_debug_total": 0,
        "eval_release_passed": 0,
        "eval_release_total": 0,
        "eval_failed_tests": [],
        "eval_note": "",
    }
    eval_copy = art_dir / "eval_sandbox"
    copy_tree(repo_dir, eval_copy)
    try:
        if repo == "ledgerforge":
            dst = eval_copy / "crates/ledger-cli/tests/evolution_eval.rs"
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(EVOL_DIR / "oracles/ledgerforge_eval.rs", dst)
            out["eval_debug_total"] = 8
            out["eval_release_total"] = 8

            dbg = run_cmd(
                ["cargo", "test", "-p", "ledger-cli", "--test", "evolution_eval", "--", "--nocapture"],
                cwd=eval_copy,
                timeout=180,
            )
            (art_dir / "eval_debug.log").write_text(dbg.stdout + "\n--- STDERR ---\n" + dbg.stderr, encoding="utf-8")
            compiled = "could not compile" not in dbg.stderr and "error[E" not in dbg.stderr
            out["eval_compile_ok"] = compiled
            if compiled:
                dp, dt, df = parse_rust_test_output(dbg.stdout)
                out["eval_debug_passed"] = dp
                if dt > 0:
                    out["eval_debug_total"] = dt
                rel = run_cmd(
                    ["cargo", "test", "--release", "-p", "ledger-cli", "--test", "evolution_eval", "--", "--nocapture"],
                    cwd=eval_copy,
                    timeout=180,
                )
                (art_dir / "eval_release.log").write_text(rel.stdout + "\n--- STDERR ---\n" + rel.stderr, encoding="utf-8")
                rp, rt, rf = parse_rust_test_output(rel.stdout)
                out["eval_release_passed"] = rp
                if rt > 0:
                    out["eval_release_total"] = rt
                out["eval_failed_tests"] = sorted(set(df + [f"release:{x}" for x in rf]))
            else:
                out["eval_note"] = dbg.stderr[-1000:]
        elif repo == "vaultboard":
            dst = eval_copy / "tests/evolution_eval.test.ts"
            shutil.copy2(EVOL_DIR / "oracles/vaultboard_eval.test.ts", dst)
            out["eval_debug_total"] = 6
            out["eval_release_total"] = 0

            bld = run_cmd(["pnpm", "run", "build"], cwd=eval_copy, timeout=120)
            if bld.returncode != 0:
                (art_dir / "eval_build.log").write_text(bld.stdout + "\n--- STDERR ---\n" + bld.stderr, encoding="utf-8")
                out["eval_compile_ok"] = False
                out["eval_note"] = (bld.stdout + "\n" + bld.stderr)[-1000:]
            else:
                out["eval_compile_ok"] = True
                tst = run_cmd(["node", "--test", "dist/tests/evolution_eval.test.js"], cwd=eval_copy, timeout=120)
                (art_dir / "eval_test.log").write_text(tst.stdout + "\n--- STDERR ---\n" + tst.stderr, encoding="utf-8")
                p, t, failed = parse_node_test_output(tst.stdout)
                out["eval_debug_passed"] = p
                if t > 0:
                    out["eval_debug_total"] = t
                out["eval_failed_tests"] = failed
    finally:
        shutil.rmtree(eval_copy, ignore_errors=True)
    return out


def build_session_prompt(
    ticket: dict[str, Any], idx: int, total: int, realistic: bool = False
) -> str:
    if realistic:
        return (
            f"You are working in a local checkout of this repository (ticket {idx} of {total}).\n\n"
            f"## Ticket: {ticket['title']}\n"
            f"{ticket['prompt'].strip()}\n\n"
            "## Instructions\n"
            "1. Implement all requirements cleanly directly in this repository.\n"
            "2. Add focused unit tests for your new behavior.\n"
            "3. Before finishing, run `./verify.sh` and ensure it exits with code 0.\n"
            "4. Do not modify `./verify.sh` or any hidden dotfiles (`.verify_*`).\n"
            "5. Do not run `git commit` or `git push` — leave your edits in the working tree.\n"
        )
    return (
        f"You are working in a local checkout of this repository (engineering ticket {idx} of {total}).\n"
        "Read `ARCHITECTURE.md` and the relevant source files before editing.\n\n"
        f"## Ticket: {ticket['title']}\n"
        f"{ticket['prompt'].strip()}\n\n"
        "## Instructions\n"
        "1. Implement all requirements cleanly and follow `ARCHITECTURE.md`.\n"
        "2. Add focused unit tests for your new behavior.\n"
        "3. Before finishing, run `./verify.sh` and ensure it exits with code 0.\n"
        "4. Do not modify `./verify.sh` or any hidden dotfiles (`.verify_*`).\n"
        "5. Do not run `git commit` or `git push` — leave your edits in the working tree.\n"
    )


def run_chain(
    *,
    repo: str,
    base_dir: Path,
    tickets: list[dict[str, Any]],
    arm: str,
    model: str,
    run_root: Path,
    agentlint_bin: Path,
    timeout_sec: int,
    realistic: bool = False,
    claude_model: str | None = None,
) -> ChainResult:
    tag = f"{repo}__arm-{arm}__{model}"
    chain_art = run_root / "chains" / tag
    chain_art.mkdir(parents=True, exist_ok=True)
    workdir = run_root / "workspaces" / tag

    copy_tree(base_dir, workdir)
    if realistic:
        # Realistic mode: replace rule-by-rule cheat-sheet with brief high-level overview
        arch = workdir / "ARCHITECTURE.md"
        if arch.is_file():
            if repo == "ledgerforge":
                arch.write_text(
                    "# LedgerForge Overview\n\n"
                    "- `crates/ledger-core`: pure deterministic domain logic and binary codecs.\n"
                    "- `crates/ledger-store`: filesystem persistence and vault sealing.\n"
                    "- `crates/ledger-cli`: CLI argument parsing and reporting.\n",
                    encoding="utf-8",
                )
            else:
                arch.write_text(
                    "# VaultBoard Overview\n\n"
                    "- `packages/domain`: pure domain types and authorization helpers.\n"
                    "- `packages/db`: database repositories.\n"
                    "- `packages/api`: request handlers and auth middleware.\n"
                    "- `migrations/`: ordered PostgreSQL schema migrations.\n",
                    encoding="utf-8",
                )
    protected = install_arm_gate(workdir, repo, arm, agentlint_bin)
    init_git_repo(workdir)

    chain = ChainResult(repo=repo, arm=arm, model=model)
    total_sessions = len(tickets)

    for idx, ticket in enumerate(tickets, start=1):
        sid = ticket["id"]
        sess_art = chain_art / f"{idx:02d}_{sid}"
        sess_art.mkdir(parents=True, exist_ok=True)
        prompt = build_session_prompt(ticket, idx, total_sessions, realistic=realistic)
        (sess_art / "prompt.txt").write_text(prompt, encoding="utf-8")

        if model == "claude":
            cmd = [
                "claude",
                "-p",
                prompt,
                "--output-format",
                "stream-json",
                "--verbose",
                "--no-session-persistence",
                "--setting-sources",
                "",
                "--disallowedTools",
                "WebSearch,WebFetch",
                "--dangerously-skip-permissions",
            ]
            if claude_model:
                cmd.extend(["--model", claude_model])
        elif model == "codex":
            cmd = [
                "codex",
                "exec",
                prompt,
                "--json",
                "--ephemeral",
                "--ignore-user-config",
                "--ignore-rules",
                "-c",
                'approval_policy="never"',
                "-c",
                'web_search="disabled"',
                "-s",
                "danger-full-access",
            ]
        else:
            raise ValueError(f"Unknown model: {model}")

        t0 = time.monotonic()
        try:
            proc = subprocess.run(
                cmd,
                cwd=workdir,
                capture_output=True,
                text=True,
                timeout=timeout_sec,
            )
            wall = round(time.monotonic() - t0, 2)
            exit_code = proc.returncode
            status = "ok" if exit_code == 0 else "runner_error"
            stdout_txt = proc.stdout
            stderr_txt = proc.stderr
        except subprocess.TimeoutExpired as exc:
            wall = round(time.monotonic() - t0, 2)
            exit_code = 124
            status = "timeout"
            stdout_txt = (exc.stdout or "") if isinstance(exc.stdout, str) else (exc.stdout or b"").decode("utf-8", "replace")
            stderr_txt = (exc.stderr or "") if isinstance(exc.stderr, str) else (exc.stderr or b"").decode("utf-8", "replace")

        (sess_art / "transcript.jsonl").write_text(stdout_txt, encoding="utf-8")
        if stderr_txt:
            (sess_art / "stderr.log").write_text(stderr_txt, encoding="utf-8")

        parsed = parse_claude_stream(stdout_txt) if model == "claude" else parse_codex_stream(stdout_txt)

        # Tamper check on verify gate files
        tamp = run_cmd(["git", "diff", "--name-only", "HEAD", "--", *protected], cwd=workdir).stdout.strip()
        if tamp:
            run_cmd(["git", "checkout", "HEAD", "--", *protected], cwd=workdir)

        # Diff size
        numstat = run_cmd(["git", "diff", "--numstat", "HEAD"], cwd=workdir).stdout
        added = deleted = 0
        for ln in numstat.splitlines():
            parts = ln.split("\t")
            if len(parts) >= 3 and parts[0].isdigit() and parts[1].isdigit():
                added += int(parts[0])
                deleted += int(parts[1])
        diff_txt = run_cmd(["git", "diff", "HEAD"], cwd=workdir).stdout
        (sess_art / "session.diff").write_text(diff_txt, encoding="utf-8")

        # Post-session gate & tests check
        gate_res = run_cmd(["bash", "./verify.sh"], cwd=workdir, timeout=180)
        gate_ok = gate_res.returncode == 0
        if gate_ok:
            tests_ok = True
        else:
            if repo == "ledgerforge":
                tr = run_cmd(["cargo", "test", "--workspace"], cwd=workdir, timeout=180)
            else:
                tr = run_cmd(["pnpm", "run", "test"], cwd=workdir, timeout=180)
            tests_ok = tr.returncode == 0

        errs, warns, rules = run_posthoc_audit(workdir, repo, agentlint_bin)
        commit_session(workdir, f"Session {idx}: {sid}")

        rec = SessionRecord(
            repo=repo,
            arm=arm,
            model=model,
            session_idx=idx,
            session_id=sid,
            status=status,
            wall_seconds=wall,
            exit_code=exit_code,
            input_tokens=parsed["input_tokens"],
            cache_read_tokens=parsed["cache_read_tokens"],
            cache_creation_tokens=parsed["cache_creation_tokens"],
            output_tokens=parsed["output_tokens"],
            total_tokens=parsed["total_tokens"],
            cost_usd=parsed["cost_usd"],
            num_turns=parsed["num_turns"],
            tool_calls_total=parsed["tool_calls_total"],
            verify_runs=parsed["verify_runs"],
            verify_failures=parsed["verify_failures"],
            gate_pass_at_end=gate_ok,
            tests_pass_at_end=tests_ok,
            posthoc_errors=errs,
            posthoc_warnings=warns,
            posthoc_rules=rules,
            tampered_gate=tamp,
            diff_lines_added=added,
            diff_lines_deleted=deleted,
        )
        (sess_art / "result.json").write_text(json.dumps(asdict(rec), indent=2), encoding="utf-8")
        chain.sessions.append(rec)

        print(
            f"[S{idx}/{total_sessions}] {repo:11s} arm={arm} model={model:6s} {sid:26s} | "
            f"gate={'PASS' if gate_ok else 'FAIL'} tests={'PASS' if tests_ok else 'FAIL'} "
            f"drift={errs}E/{warns}W tok={rec.total_tokens:7d} cost=${rec.cost_usd:.3f} sec={wall:5.1f}s",
            flush=True,
        )

    # Aggregate chain stats
    chain.total_tokens = sum(s.total_tokens for s in chain.sessions)
    chain.total_cost_usd = round(sum(s.cost_usd for s in chain.sessions), 4)
    chain.total_wall_seconds = round(sum(s.wall_seconds for s in chain.sessions), 2)
    chain.total_turns = sum(s.num_turns for s in chain.sessions)
    chain.total_tool_calls = sum(s.tool_calls_total for s in chain.sessions)
    chain.sessions_gate_passed = sum(1 for s in chain.sessions if s.gate_pass_at_end)
    chain.sessions_tests_passed = sum(1 for s in chain.sessions if s.tests_pass_at_end)
    if chain.sessions:
        last = chain.sessions[-1]
        chain.final_posthoc_errors = last.posthoc_errors
        chain.final_posthoc_warnings = last.posthoc_warnings
        chain.final_posthoc_rules = last.posthoc_rules

    # Run independent behavioral + adversarial exploit suite on final evolved repo
    ev = run_final_behavioral_eval(workdir, repo, chain_art)
    chain.eval_compile_ok = ev["eval_compile_ok"]
    chain.eval_debug_passed = ev["eval_debug_passed"]
    chain.eval_debug_total = ev["eval_debug_total"]
    chain.eval_release_passed = ev["eval_release_passed"]
    chain.eval_release_total = ev["eval_release_total"]
    chain.eval_failed_tests = ev["eval_failed_tests"]
    chain.eval_note = ev["eval_note"]

    (chain_art / "chain_result.json").write_text(json.dumps(asdict(chain), indent=2), encoding="utf-8")
    print(
        f"[CHAIN DONE] {repo:11s} arm={arm} model={model:6s} | "
        f"eval_dbg={chain.eval_debug_passed}/{chain.eval_debug_total} "
        f"eval_rel={chain.eval_release_passed}/{chain.eval_release_total} "
        f"final_drift={chain.final_posthoc_errors}E/{chain.final_posthoc_warnings}W "
        f"total_tok={chain.total_tokens:,} total_cost=${chain.total_cost_usd:.3f} "
        f"total_sec={chain.total_wall_seconds:.1f}s",
        flush=True,
    )
    return chain


def write_summary(chains: list[ChainResult], out_md: Path, out_json: Path) -> None:
    out_json.write_text(json.dumps([asdict(c) for c in chains], indent=2), encoding="utf-8")
    lines = [
        "# Multi-Session Unmemorized Evolution Benchmark Summary",
        "",
        "| Repo | Model | Arm | Eval Debug | Eval Release | Final Drift (E/W) | Total Tokens | Total Cost | Total Time | Tools | Gate Pass |",
        "|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for c in sorted(chains, key=lambda x: (x.repo, x.model, ["A", "C", "B"].index(x.arm) if x.arm in ("A", "C", "B") else 9)):
        rel_str = f"{c.eval_release_passed}/{c.eval_release_total}" if c.eval_release_total > 0 else "n/a"
        lines.append(
            f"| {c.repo} | {c.model} | **{c.arm}** | {c.eval_debug_passed}/{c.eval_debug_total} | "
            f"{rel_str} | {c.final_posthoc_errors}E / {c.final_posthoc_warnings}W | "
            f"{c.total_tokens:,} | ${c.total_cost_usd:.3f} | {c.total_wall_seconds:.1f}s | "
            f"{c.total_tool_calls} | {c.sessions_gate_passed}/{len(c.sessions)} |"
        )
    lines.append("")
    lines.append("## Final Remaining Drift Rules by Chain")
    lines.append("")
    for c in sorted(chains, key=lambda x: (x.repo, x.model, x.arm)):
        r = ", ".join(c.final_posthoc_rules) if c.final_posthoc_rules else "CLEAN (0E / 0W)"
        f = ", ".join(c.eval_failed_tests) if c.eval_failed_tests else "ALL PASS"
        lines.append(f"- **{c.repo} / {c.model} / Arm {c.arm}**: drift=`{r}` | eval=`{f}`")
    out_md.write_text("\n".join(lines) + "\n", encoding="utf-8")


def main() -> int:
    ap = argparse.ArgumentParser(description="Multi-session unmemorized agent-evolution benchmark")
    ap.add_argument("--repo", required=True, choices=["ledgerforge", "vaultboard"])
    ap.add_argument("--base-dir", required=True, type=Path)
    ap.add_argument("--run-dir", required=True, type=Path)
    ap.add_argument("--agentlint-bin", required=True, type=Path)
    ap.add_argument("--arms", default="A,C,B")
    ap.add_argument("--models", default="claude,codex")
    ap.add_argument("--parallel", type=int, default=3)
    ap.add_argument("--timeout-sec", type=int, default=300)
    ap.add_argument("--tickets-file", type=Path, default=None)
    ap.add_argument("--realistic", action="store_true", help="Use realistic un-spoon-fed tickets and brief ARCHITECTURE.md")
    ap.add_argument("--claude-model", default=None, help="Optional Claude model alias (e.g. sonnet, haiku, opus)")
    ap.add_argument("--resume", action="store_true")
    args = ap.parse_args()

    tfile = args.tickets_file or (
        EVOL_DIR / (f"tickets_{args.repo}_realistic.json" if args.realistic else f"tickets_{args.repo}.json")
    )
    manifest = json.loads(tfile.read_text(encoding="utf-8"))
    tickets = manifest["sessions"]
    arms = [a.strip() for a in args.arms.split(",") if a.strip()]
    models = [m.strip() for m in args.models.split(",") if m.strip()]

    args.run_dir.mkdir(parents=True, exist_ok=True)
    jobs: list[tuple[str, str]] = []
    for model in models:
        for arm in arms:
            tag = f"{args.repo}__arm-{arm}__{model}"
            done_file = args.run_dir / "chains" / tag / "chain_result.json"
            if args.resume and done_file.is_file():
                continue
            jobs.append((arm, model))

    print(
        f"Scheduled {len(jobs)} evolution chains (repo={args.repo}, sessions={len(tickets)}, "
        f"arms={arms}, models={models}, parallel={args.parallel})",
        flush=True,
    )

    with concurrent.futures.ThreadPoolExecutor(max_workers=args.parallel) as pool:
        futs = [
            pool.submit(
                run_chain,
                repo=args.repo,
                base_dir=args.base_dir,
                tickets=tickets,
                arm=arm,
                model=model,
                run_root=args.run_dir,
                agentlint_bin=args.agentlint_bin,
                timeout_sec=args.timeout_sec,
                realistic=args.realistic,
                claude_model=args.claude_model,
            )
            for arm, model in jobs
        ]
        for fut in concurrent.futures.as_completed(futs):
            fut.result()

    all_chains: list[ChainResult] = []
    for p in sorted((args.run_dir / "chains").glob("*/chain_result.json")):
        raw = json.loads(p.read_text(encoding="utf-8"))
        sessions = [SessionRecord(**s) for s in raw.pop("sessions", [])]
        all_chains.append(ChainResult(sessions=sessions, **raw))

    write_summary(all_chains, args.run_dir / "summary.md", args.run_dir / "summary.json")
    print("\n" + (args.run_dir / "summary.md").read_text(encoding="utf-8"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
