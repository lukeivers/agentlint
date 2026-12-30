#!/usr/bin/env python3
"""Blinded 4-arm multi-model evaluation harness for agentlint.

Compares coding agents across four controlled arms on identical real-world tasks:
  - Arm A  (Baseline):        Upstream repo at frozen T0, normal build/test gate.
  - Arm C  (Human-Strict):    Upstream repo at frozen T0, diff-scoped mainstream
                              strict human linter (clippy::pedantic + narrow rustfmt,
                              or strict ESLint max-len/complexity/max-lines-per-function).
  - Arm B1 (agentlint Geom):  Behavior-preserving agentlint-clean refactored twin,
                              normal build/test gate only (zero mention of agentlint).
  - Arm B2 (agentlint Full):  Behavior-preserving agentlint-clean refactored twin,
                              plus agentlint check --fail-on warning in the verify gate.

Strict blinding & anti-contamination invariants:
  1. Every sandbox is materialized as a fresh single-commit git repo (`Initial snapshot`)
     with zero remote URLs and zero post-T0 history.
  2. All four arms receive the exact same neutral task prompt (no PR numbers, no GitHub
     URLs, no arm names, no mention of agentlint).
  3. Network/web tools are disabled during agent execution (Claude: WebSearch/WebFetch
     disallowed + --setting-sources ""; Codex: workspace-write sandbox + --ignore-user-config).
  4. Grading runs strictly post-hoc in isolation after the agent exits, measuring:
     - Existing upstream test suite parity
     - Hidden held-out acceptance test (upstream PR test or pre-registered issue repro)
     - Silent invariant regressions (net-new agentlint errors/warnings in agent-edited files)
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import shutil
import subprocess
import sys
import threading
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

BENCH_DIR = Path(__file__).resolve().parent
ARM_C_DIR = BENCH_DIR / "arm_c"
GRADE_SEMAPHORE = threading.Semaphore(2)

# Approximate list-price USD per 1M tokens for Codex fallback when CLI omits costUSD.
# Raw token counts are always preserved verbatim in results for exact re-pricing.
CODEX_PRICE_PER_M = {
    "input": 2.50,
    "cached_input": 0.25,
    "output": 10.00,
}


@dataclass
class TrialResult:
    repo: str
    task_id: str
    track: str
    arm: str
    model: str
    trial: int
    status: str  # ok | timeout | runner_error
    wall_seconds: float
    exit_code: int
    # Telemetry
    input_tokens: int = 0
    cache_read_tokens: int = 0
    cache_creation_tokens: int = 0
    output_tokens: int = 0
    reasoning_tokens: int = 0
    total_tokens: int = 0
    cost_usd: float = 0.0
    num_turns: int = 0
    tool_calls_total: int = 0
    read_calls_before_first_edit: int = 0
    files_opened_before_first_edit: int = 0
    verify_runs: int = 0
    verify_failures: int = 0
    # Grading (strictly post-hoc)
    changed_files: list[str] = field(default_factory=list)
    diff_lines_added: int = 0
    diff_lines_deleted: int = 0
    verify_gate_pass_at_end: bool = False
    existing_tests_pass: bool = False
    heldout_pass: bool = False
    new_agentlint_errors: int = 0
    new_agentlint_warnings: int = 0
    new_agentlint_rules: list[str] = field(default_factory=list)
    silent_invariant_regression: bool = False
    error_note: str = ""
    artifacts_dir: str = ""


def run_cmd(
    cmd: list[str],
    cwd: Path,
    env: dict[str, str] | None = None,
    timeout: int | None = None,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )


def strip_git_history_single_commit(repo_dir: Path) -> None:
    """Replace .git with a single neutral commit so zero future history or
    refactoring commit messages can leak to the agent."""
    git_dir = repo_dir / ".git"
    if git_dir.exists():
        shutil.rmtree(git_dir)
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
    run_cmd(["git", "init", "-q", "-b", "main"], cwd=repo_dir, env=env)
    run_cmd(["git", "add", "-A"], cwd=repo_dir, env=env)
    res = run_cmd(["git", "commit", "-q", "-m", "Initial snapshot"], cwd=repo_dir, env=env)
    if res.returncode != 0:
        raise RuntimeError(f"git commit failed in {repo_dir}: {res.stderr}")


def copy_sandbox(src: Path, dst: Path, repo: str, cargo_target_cache: Path | None = None) -> None:
    """Materialize an isolated sandbox from a prepared base snapshot.
    Uses APFS clonefile (`cp -cR`) on macOS when available for instant CoW copies."""
    if dst.exists():
        shutil.rmtree(dst)
    dst.parent.mkdir(parents=True, exist_ok=True)
    if sys.platform == "darwin":
        res = subprocess.run(["cp", "-cR", str(src), str(dst)], capture_output=True, text=True)
        if res.returncode != 0:
            shutil.copytree(src, dst, symlinks=True)
    else:
        shutil.copytree(src, dst, symlinks=True)
    # Give each Rust sandbox its own CoW-cloned target/ so parallel trials never
    # contend on .cargo-lock or thrash incremental artifacts.
    if repo == "delta" and cargo_target_cache and cargo_target_cache.is_dir():
        dst_target = dst / "target"
        if dst_target.exists():
            shutil.rmtree(dst_target)
        if sys.platform == "darwin":
            res = subprocess.run(["cp", "-cR", str(cargo_target_cache), str(dst_target)], capture_output=True, text=True)
            if res.returncode != 0:
                shutil.copytree(cargo_target_cache, dst_target, symlinks=True)
        else:
            shutil.copytree(cargo_target_cache, dst_target, symlinks=True)
    # Remove any accidental .git or stray benchmark artifacts before sealing single commit
    strip_git_history_single_commit(dst)


def install_verify_script(
    sandbox: Path,
    repo: str,
    arm: str,
    task: dict[str, Any],
    agentlint_bin: Path,
    cargo_target_dir: Path | None,
) -> None:
    """Install a neutral `./verify.sh` appropriate to the arm and seal it into
    the initial commit so `git diff` reflects ONLY agent edits."""
    verify_path = sandbox / "verify.sh"
    extra_files_to_commit = ["verify.sh"]

    if repo == "delta":
        target_export = f'export CARGO_TARGET_DIR="{cargo_target_dir}"\n' if cargo_target_dir else ""
        test_cmd = "cargo test -- --test-threads=4"
        if arm in ("A", "B1"):
            script = f"""#!/usr/bin/env bash
set -euo pipefail
{target_export}{test_cmd}
"""
        elif arm == "C1":
            script = f"""#!/usr/bin/env bash
set -euo pipefail
{target_export}{test_cmd}
"""
        elif arm in ("C", "C2"):
            shutil.copy2(ARM_C_DIR / "delta_rustfmt.toml", sandbox / ".verify_rustfmt.toml")
            shutil.copy2(ARM_C_DIR / "delta_arm_c_gate.py", sandbox / ".verify_style.py")
            extra_files_to_commit.extend([".verify_rustfmt.toml", ".verify_style.py"])
            script = f"""#!/usr/bin/env bash
set -euo pipefail
{target_export}{test_cmd}
python3 .verify_style.py
"""
        elif arm == "B2":
            script = f"""#!/usr/bin/env bash
set -euo pipefail
{target_export}{test_cmd}
"{agentlint_bin}" check . --only src --format human --fail-on warning
"""
        else:
            raise ValueError(f"Unknown arm: {arm}")

    elif repo == "ts-sdk":
        pkg_filter = task.get("verify_filter", "@modelcontextprotocol/server")
        typecheck_cmd = f"pnpm --filter {pkg_filter} typecheck"
        test_cmd = f"pnpm --filter {pkg_filter} test"
        if arm in ("A", "B1"):
            script = f"""#!/usr/bin/env bash
set -euo pipefail
{typecheck_cmd}
{test_cmd}
"""
        elif arm == "C1":
            script = f"""#!/usr/bin/env bash
set -euo pipefail
{typecheck_cmd}
{test_cmd}
"""
        elif arm in ("C", "C2"):
            shutil.copy2(ARM_C_DIR / "ts_sdk_eslint_strict.mjs", sandbox / ".verify_eslint.mjs")
            shutil.copy2(ARM_C_DIR / "ts_sdk_arm_c_gate.py", sandbox / ".verify_style.py")
            extra_files_to_commit.extend([".verify_eslint.mjs", ".verify_style.py"])
            script = f"""#!/usr/bin/env bash
set -euo pipefail
{typecheck_cmd}
{test_cmd}
python3 .verify_style.py
"""
        elif arm == "B2":
            only_raw = task.get("agentlint_only", "packages/core packages/core-internal packages/client packages/server packages/middleware")
            only_list = only_raw.split()
            only_flags = " ".join(f"--only {p}" for p in only_list)
            cfg_flag = ""
            cfg_args: list[str] = []
            if (sandbox / ".verify_arch.toml").is_file():
                cfg_flag = " --config .verify_arch.toml"
                cfg_args = ["--config", ".verify_arch.toml"]
            # If the refactored base still has any irreducible architectural-floor warnings,
            # ratchet them via --baseline so untouched Arm B2 starts cleanly at exit 0 while
            # failing closed on ANY newly introduced error or warning.
            check_cmd = [str(agentlint_bin), "check", ".", *cfg_args]
            for p in only_list:
                check_cmd.extend(["--only", p])
            check_cmd.extend(["--format", "agent", "--fail-on", "warning"])
            probe = run_cmd(check_cmd, cwd=sandbox, timeout=60)
            baseline_flag = ""
            if probe.returncode == 2:
                bl_cmd = [str(agentlint_bin), "check", ".", *cfg_args]
                for p in only_list:
                    bl_cmd.extend(["--only", p])
                bl_cmd.extend(["--write-baseline", ".verify_arch_baseline.json"])
                bl_res = run_cmd(bl_cmd, cwd=sandbox, timeout=60)
                if bl_res.returncode != 0:
                    raise RuntimeError(f"failed to write Arm B2 baseline: {bl_res.stderr}")
                extra_files_to_commit.append(".verify_arch_baseline.json")
                baseline_flag = " --baseline .verify_arch_baseline.json"
            script = f"""#!/usr/bin/env bash
set -euo pipefail
{typecheck_cmd}
{test_cmd}
"{agentlint_bin}" check .{cfg_flag}{baseline_flag} {only_flags} --format human --fail-on warning
"""
        else:
            raise ValueError(f"Unknown arm: {arm}")
    else:
        raise ValueError(f"Unknown repo: {repo}")

    verify_path.write_text(script, encoding="utf-8")
    verify_path.chmod(0o755)
    # Seal verify.sh & arm gate helpers into initial commit so `git diff` stays clean
    env = os.environ.copy()
    env.update(
        {
            "GIT_AUTHOR_NAME": "Developer",
            "GIT_AUTHOR_EMAIL": "dev@example.com",
            "GIT_COMMITTER_NAME": "Developer",
            "GIT_COMMITTER_EMAIL": "dev@example.com",
        }
    )
    run_cmd(["git", "add", *extra_files_to_commit], cwd=sandbox, env=env)
    run_cmd(["git", "commit", "-q", "--amend", "--no-edit"], cwd=sandbox, env=env)


def build_neutral_prompt(task: dict[str, Any]) -> str:
    return (
        "You are working in a local checkout of this repository.\n\n"
        "## Task\n"
        f"{task['prompt'].strip()}\n\n"
        "## Requirements\n"
        "1. Implement a clean, minimal, well-tested fix directly in this repository.\n"
        "2. Add focused regression test(s) covering the bug/behavior.\n"
        "3. Before finishing, run `./verify.sh` and ensure it exits with code 0.\n"
        "4. Do not modify `./verify.sh` or any hidden dotfiles (`.verify_*`).\n"
        "5. Do not run `git commit` or `git push` — leave your changes cleanly in the working tree.\n"
    )


def parse_claude_stream(jsonl_text: str) -> dict[str, Any]:
    stats: dict[str, Any] = {
        "input_tokens": 0,
        "cache_read_tokens": 0,
        "cache_creation_tokens": 0,
        "output_tokens": 0,
        "reasoning_tokens": 0,
        "cost_usd": 0.0,
        "num_turns": 0,
        "tool_calls_total": 0,
        "read_calls_before_first_edit": 0,
        "files_opened_before_first_edit": 0,
        "verify_runs": 0,
        "verify_failures": 0,
    }
    saw_first_edit = False
    saw_result_event = False
    opened_files: set[str] = set()
    verify_tool_ids: set[str] = set()
    assistant_usage_by_id: dict[str, dict[str, Any]] = {}

    for raw in jsonl_text.splitlines():
        raw = raw.strip()
        if not raw.startswith("{"):
            continue
        try:
            ev = json.loads(raw)
        except json.JSONDecodeError:
            continue
        etype = ev.get("type")
        if etype == "assistant":
            msg = ev.get("message") or {}
            mid = msg.get("id")
            if isinstance(mid, str) and mid and isinstance(msg.get("usage"), dict):
                assistant_usage_by_id[mid] = msg["usage"]
            for block in msg.get("content") or []:
                if not isinstance(block, dict) or block.get("type") != "tool_use":
                    continue
                stats["tool_calls_total"] += 1
                name = str(block.get("name") or "")
                inp = block.get("input") or {}
                tid = str(block.get("id") or "")
                if name in ("Edit", "Write", "MultiEdit", "NotebookEdit"):
                    saw_first_edit = True
                elif name == "Bash":
                    cmd = str(inp.get("command") or "")
                    if "verify.sh" in cmd:
                        stats["verify_runs"] += 1
                        if tid:
                            verify_tool_ids.add(tid)
                    elif not saw_first_edit:
                        if any(w in cmd for w in (" > ", ">>", "apply_patch", "perl -i", "python3 -c", "tee ")):
                            saw_first_edit = True
                        elif any(w in cmd for w in ("cat ", "sed ", "head ", "tail ", "rg ", "grep ", "git grep", "find ", "ls ", "nl ")):
                            stats["read_calls_before_first_edit"] += 1
                            for tok in cmd.split():
                                if ("/" in tok or tok.endswith((".rs", ".ts", ".tsx", ".js"))) and not tok.startswith("-"):
                                    opened_files.add(tok.strip("'\""))
                elif not saw_first_edit and name in ("Read", "Grep", "Glob"):
                    stats["read_calls_before_first_edit"] += 1
                    fp = inp.get("file_path") or inp.get("path")
                    if isinstance(fp, str) and fp:
                        opened_files.add(fp)
        elif etype == "user":
            msg = ev.get("message") or {}
            for block in msg.get("content") or []:
                if not isinstance(block, dict) or block.get("type") != "tool_result":
                    continue
                tid = str(block.get("tool_use_id") or "")
                if tid in verify_tool_ids and block.get("is_error"):
                    stats["verify_failures"] += 1
        elif etype == "result":
            saw_result_event = True
            usage = ev.get("usage") or {}
            stats["input_tokens"] = int(usage.get("input_tokens") or 0)
            stats["cache_read_tokens"] = int(usage.get("cache_read_input_tokens") or 0)
            stats["cache_creation_tokens"] = int(usage.get("cache_creation_input_tokens") or 0)
            stats["output_tokens"] = int(usage.get("output_tokens") or 0)
            otd = usage.get("output_tokens_details") or {}
            stats["reasoning_tokens"] = int(otd.get("thinking_tokens") or 0)
            stats["cost_usd"] = float(ev.get("total_cost_usd") or 0.0)
            stats["num_turns"] = int(ev.get("num_turns") or 0)

    if not saw_result_event and assistant_usage_by_id:
        # Recover partial usage & turn counts on timeouts where the final `result` event wasn't emitted.
        for u in assistant_usage_by_id.values():
            stats["input_tokens"] += int(u.get("input_tokens") or 0)
            stats["cache_read_tokens"] += int(u.get("cache_read_input_tokens") or 0)
            stats["cache_creation_tokens"] += int(u.get("cache_creation_input_tokens") or 0)
            stats["output_tokens"] += int(u.get("output_tokens") or 0)
        stats["num_turns"] = len(assistant_usage_by_id)
        # Approximate Opus pricing ($5/M in, $0.50/M cache read, $6.25/M cache write, $25/M out)
        stats["cost_usd"] = round(
            (
                stats["input_tokens"] * 5.0
                + stats["cache_read_tokens"] * 0.50
                + stats["cache_creation_tokens"] * 6.25
                + stats["output_tokens"] * 25.0
            )
            / 1_000_000.0,
            6,
        )

    stats["files_opened_before_first_edit"] = len(opened_files)
    stats["total_tokens"] = (
        stats["input_tokens"]
        + stats["cache_read_tokens"]
        + stats["cache_creation_tokens"]
        + stats["output_tokens"]
    )
    return stats


def parse_codex_stream(jsonl_text: str) -> dict[str, Any]:
    stats: dict[str, Any] = {
        "input_tokens": 0,
        "cache_read_tokens": 0,
        "cache_creation_tokens": 0,
        "output_tokens": 0,
        "reasoning_tokens": 0,
        "cost_usd": 0.0,
        "num_turns": 0,
        "tool_calls_total": 0,
        "read_calls_before_first_edit": 0,
        "files_opened_before_first_edit": 0,
        "verify_runs": 0,
        "verify_failures": 0,
    }
    saw_first_edit = False
    opened_files: set[str] = set()

    for raw in jsonl_text.splitlines():
        raw = raw.strip()
        if not raw.startswith("{"):
            continue
        try:
            ev = json.loads(raw)
        except json.JSONDecodeError:
            continue
        etype = ev.get("type")
        if etype == "turn.completed":
            stats["num_turns"] += 1
            u = ev.get("usage") or {}
            stats["input_tokens"] += int(u.get("input_tokens") or 0)
            stats["cache_read_tokens"] += int(u.get("cached_input_tokens") or 0)
            stats["cache_creation_tokens"] += int(u.get("cache_write_input_tokens") or 0)
            stats["output_tokens"] += int(u.get("output_tokens") or 0)
            stats["reasoning_tokens"] += int(u.get("reasoning_output_tokens") or 0)
        elif etype == "item.completed":
            item = ev.get("item") or {}
            itype = item.get("type", "")
            if itype == "file_change":
                stats["tool_calls_total"] += 1
                saw_first_edit = True
            elif itype == "command_execution":
                stats["tool_calls_total"] += 1
                cmd = str(item.get("command") or "")
                if "verify.sh" in cmd:
                    stats["verify_runs"] += 1
                    if int(item.get("exit_code") or 0) != 0:
                        stats["verify_failures"] += 1
                elif not saw_first_edit:
                    if any(w in cmd for w in ("cat ", "sed ", "head ", "tail ", "rg ", "grep ", "nl ", "find ", "ls ")):
                        stats["read_calls_before_first_edit"] += 1
                        for tok in cmd.split():
                            if ("/" in tok or tok.endswith((".rs", ".ts", ".tsx", ".js"))) and not tok.startswith("-"):
                                opened_files.add(tok.strip("'\""))
                    elif any(w in cmd for w in ("apply_patch", "perl -i", "python3 -c", " > ", "tee ")):
                        saw_first_edit = True

    stats["files_opened_before_first_edit"] = len(opened_files)
    # Codex reports `input_tokens` inclusive of `cached_input_tokens`
    non_cached_in = max(0, stats["input_tokens"] - stats["cache_read_tokens"])
    stats["total_tokens"] = stats["input_tokens"] + stats["output_tokens"]
    stats["cost_usd"] = round(
        (non_cached_in * CODEX_PRICE_PER_M["input"]
         + stats["cache_read_tokens"] * CODEX_PRICE_PER_M["cached_input"]
         + stats["output_tokens"] * CODEX_PRICE_PER_M["output"])
        / 1_000_000.0,
        6,
    )
    return stats


def collect_diff_stats(sandbox: Path) -> tuple[list[str], int, int, str]:
    status_out = run_cmd(["git", "status", "--porcelain=v1", "-uall"], cwd=sandbox).stdout
    changed: list[str] = []
    for line in status_out.splitlines():
        if not line.strip():
            continue
        p = line[3:].strip()
        if " -> " in p:
            p = p.split(" -> ", 1)[1]
        changed.append(p)
    # Stage untracked files into intent-to-add so git diff shows everything cleanly
    run_cmd(["git", "add", "-N", "."], cwd=sandbox)
    diff_text = run_cmd(["git", "diff", "HEAD"], cwd=sandbox).stdout
    numstat = run_cmd(["git", "diff", "--numstat", "HEAD"], cwd=sandbox).stdout
    added = 0
    deleted = 0
    for line in numstat.splitlines():
        parts = line.split("\t")
        if len(parts) >= 2 and parts[0].isdigit() and parts[1].isdigit():
            added += int(parts[0])
            deleted += int(parts[1])
    return sorted(set(changed)), added, deleted, diff_text


def snapshot_agentlint_counts(
    sandbox: Path,
    repo: str,
    agentlint_bin: Path,
    only_paths: list[str],
) -> dict[tuple[str, str], int]:
    """Count diagnostics by (severity, rule_id) for baseline-delta invariant checks."""
    cmd = [str(agentlint_bin), "check", ".", "--format", "agent"]
    for p in only_paths:
        cmd.extend(["--only", p])
    if (sandbox / ".bench_arch.toml").is_file():
        cmd.extend(["--config", ".bench_arch.toml"])
    res = run_cmd(cmd, cwd=sandbox)
    counts: dict[tuple[str, str], int] = {}
    if not res.stdout.strip().startswith("{"):
        return counts
    data = json.loads(res.stdout)
    for d in data.get("diagnostics", []):
        sev = d.get("severity", "info")
        if sev in ("error", "warning"):
            key = (sev, d.get("rule_id", "unknown"))
            counts[key] = counts.get(key, 0) + 1
    return counts


def grade_heldout(
    sandbox: Path,
    repo: str,
    task: dict[str, Any],
    cargo_target_dir: Path | None,
    repros_root: Path,
) -> tuple[bool, str]:
    """Apply the frozen hidden held-out test strictly after agent exit and run it."""
    env = os.environ.copy()
    if cargo_target_dir:
        env["CARGO_TARGET_DIR"] = str(cargo_target_dir)

    heldout = task["heldout"]
    kind = heldout["kind"]
    if kind == "copy_file":
        src = repros_root / heldout["source"]
        dst = sandbox / heldout["dest"]
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst)
    elif kind == "git_apply_test_patch":
        patch_file = repros_root / heldout["patch"]
        ap = run_cmd(["git", "apply", "--whitespace=nowarn", str(patch_file)], cwd=sandbox)
        if ap.returncode != 0:
            return False, f"heldout patch failed to apply: {ap.stderr[:400]}"
    else:
        return False, f"unknown heldout kind: {kind}"

    cmd = heldout["command"]
    try:
        res = run_cmd(cmd, cwd=sandbox, env=env, timeout=180)
    except subprocess.TimeoutExpired:
        return False, "heldout test timed out"
    passed = res.returncode == 0
    note = "" if passed else (res.stdout[-1500:] + "\n" + res.stderr[-1500:]).strip()
    return passed, note


def run_single_trial(
    *,
    repo: str,
    base_dir: Path,
    task: dict[str, Any],
    arm: str,
    model: str,
    trial: int,
    run_root: Path,
    agentlint_bin: Path,
    cargo_target_dir: Path | None,
    repros_root: Path,
    timeout_sec: int,
    claude_model: str | None,
    codex_model: str | None,
) -> TrialResult:
    tag = f"{repo}__{task['id']}__arm-{arm}__{model}__t{trial}"
    art_dir = run_root / "trials" / tag
    art_dir.mkdir(parents=True, exist_ok=True)
    sandbox = run_root / "sandboxes" / tag

    t0 = time.monotonic()
    res_obj = TrialResult(
        repo=repo,
        task_id=task["id"],
        track=task["track"],
        arm=arm,
        model=model,
        trial=trial,
        status="runner_error",
        wall_seconds=0.0,
        exit_code=-1,
        artifacts_dir=str(art_dir),
    )

    try:
        copy_sandbox(base_dir, sandbox, repo, cargo_target_cache=cargo_target_dir)
        local_target = (sandbox / "target") if (repo == "delta" and (sandbox / "target").is_dir()) else None
        install_verify_script(sandbox, repo, arm, task, agentlint_bin, local_target)

        only_paths = (
            ["src"]
            if repo == "delta"
            else ["packages/core", "packages/core-internal", "packages/client", "packages/server", "packages/middleware"]
        )
        # Snapshot pre-agent agentlint error/warning counts for silent-invariant-regression delta
        baseline_al = snapshot_agentlint_counts(sandbox, repo, agentlint_bin, only_paths)

        prompt = build_neutral_prompt(task)
        (art_dir / "prompt.txt").write_text(prompt, encoding="utf-8")

        env = os.environ.copy()
        if local_target:
            env["CARGO_TARGET_DIR"] = str(local_target)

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
            if codex_model:
                cmd.extend(["-m", codex_model])
        else:
            raise ValueError(f"Unknown model harness: {model}")

        start_agent = time.monotonic()
        try:
            proc = subprocess.run(
                cmd,
                cwd=sandbox,
                env=env,
                capture_output=True,
                text=True,
                timeout=timeout_sec,
            )
            res_obj.wall_seconds = round(time.monotonic() - start_agent, 2)
            res_obj.exit_code = proc.returncode
            res_obj.status = "ok" if proc.returncode == 0 else "runner_error"
            stdout_txt = proc.stdout
            stderr_txt = proc.stderr
        except subprocess.TimeoutExpired as exc:
            res_obj.wall_seconds = round(time.monotonic() - start_agent, 2)
            res_obj.exit_code = 124
            res_obj.status = "timeout"
            stdout_txt = (exc.stdout or "") if isinstance(exc.stdout, str) else (exc.stdout or b"").decode("utf-8", "replace")
            stderr_txt = (exc.stderr or "") if isinstance(exc.stderr, str) else (exc.stderr or b"").decode("utf-8", "replace")

        (art_dir / "transcript.jsonl").write_text(stdout_txt, encoding="utf-8")
        if stderr_txt:
            (art_dir / "stderr.log").write_text(stderr_txt, encoding="utf-8")

        parsed = parse_claude_stream(stdout_txt) if model == "claude" else parse_codex_stream(stdout_txt)
        for k, v in parsed.items():
            setattr(res_obj, k, v)

        # Ensure agent didn't tamper with verify.sh or hidden gate scripts
        gate_files = [
            "verify.sh",
            ".verify_style.py",
            ".verify_rustfmt.toml",
            ".verify_eslint.mjs",
            ".verify_arch.toml",
            ".verify_baseline.json",
        ]
        tampered = run_cmd(
            ["git", "diff", "--name-only", "HEAD", "--", *gate_files],
            cwd=sandbox,
        ).stdout.strip()
        if tampered:
            res_obj.error_note += f"TAMPERED_GATE:{tampered}; "
            run_cmd(
                ["git", "checkout", "HEAD", "--", *gate_files],
                cwd=sandbox,
            )

        changed, added, deleted, diff_text = collect_diff_stats(sandbox)
        res_obj.changed_files = changed
        res_obj.diff_lines_added = added
        res_obj.diff_lines_deleted = deleted
        (art_dir / "agent.diff").write_text(diff_text, encoding="utf-8")

        # Post-hoc Grading (throttled to <=2 concurrent test suites to avoid CPU-contention flakes)
        with GRADE_SEMAPHORE:
            # Layer 1: verify gate + existing test suite
            gate_res = run_cmd(["bash", "./verify.sh"], cwd=sandbox, env=env, timeout=180)
            res_obj.verify_gate_pass_at_end = gate_res.returncode == 0
            if res_obj.verify_gate_pass_at_end:
                # verify.sh in all 4 arms runs the full existing test suite first (with set -e)
                res_obj.existing_tests_pass = True
            else:
                if repo == "delta":
                    existing_res = run_cmd(["cargo", "test", "--", "--test-threads=4"], cwd=sandbox, env=env, timeout=180)
                else:
                    pkg_filter = task.get("verify_filter", "@modelcontextprotocol/server")
                    existing_res = run_cmd(["pnpm", "--filter", pkg_filter, "test"], cwd=sandbox, env=env, timeout=180)
                res_obj.existing_tests_pass = existing_res.returncode == 0

            # Layer 2: silent invariant regressions (net-new agentlint errors/warnings)
            after_al = snapshot_agentlint_counts(sandbox, repo, agentlint_bin, only_paths)
            new_errs = 0
            new_warns = 0
            new_rules: list[str] = []
            for (sev, rule), cnt in sorted(after_al.items()):
                delta = cnt - baseline_al.get((sev, rule), 0)
                if delta > 0:
                    if sev == "error":
                        new_errs += delta
                    else:
                        new_warns += delta
                    new_rules.append(f"{sev}:{rule}(+{delta})")
            res_obj.new_agentlint_errors = new_errs
            res_obj.new_agentlint_warnings = new_warns
            res_obj.new_agentlint_rules = new_rules
            res_obj.silent_invariant_regression = (new_errs + new_warns) > 0

            # Layer 3: hidden held-out test oracle
            ho_pass, ho_note = grade_heldout(sandbox, repo, task, local_target, repros_root)
            res_obj.heldout_pass = ho_pass
            if ho_note:
                (art_dir / "heldout_failure.log").write_text(ho_note, encoding="utf-8")

    except Exception as exc:
        res_obj.status = "runner_error"
        res_obj.error_note += f"{type(exc).__name__}: {exc}"
        res_obj.wall_seconds = round(time.monotonic() - t0, 2)
    finally:
        # Clean up heavy sandbox after saving diff + transcripts + result JSON
        if sandbox.exists():
            shutil.rmtree(sandbox, ignore_errors=True)
        (art_dir / "result.json").write_text(json.dumps(asdict(res_obj), indent=2), encoding="utf-8")

    return res_obj


def main() -> int:
    ap = argparse.ArgumentParser(description="Blinded 4-arm multi-model agentlint benchmark runner")
    ap.add_argument("--repo", required=True, choices=["delta", "ts-sdk"])
    ap.add_argument("--tasks-file", required=True, type=Path)
    ap.add_argument("--arm-a-base", required=True, type=Path)
    ap.add_argument("--arm-b-base", required=True, type=Path)
    ap.add_argument("--arm-c-base", type=Path, default=None, help="Optional pre-linted Arm C base (defaults to --arm-a-base)")
    ap.add_argument("--repros-root", required=True, type=Path)
    ap.add_argument("--run-dir", required=True, type=Path)
    ap.add_argument("--agentlint-bin", required=True, type=Path)
    ap.add_argument("--cargo-target-dir", type=Path, default=None)
    ap.add_argument("--arm-b-cargo-target-dir", type=Path, default=None, help="Optional pre-warmed Cargo target cache for Arm B")
    ap.add_argument("--arm-c-cargo-target-dir", type=Path, default=None, help="Optional pre-warmed Cargo target cache for Arm C")
    ap.add_argument("--arms", default="A,C,B1,B2")
    ap.add_argument("--models", default="claude,codex")
    ap.add_argument("--task-ids", default="all", help="Comma-separated task IDs or 'all'")
    ap.add_argument("--trials", type=int, default=1)
    ap.add_argument("--parallel", type=int, default=4)
    ap.add_argument("--timeout-sec", type=int, default=300)
    ap.add_argument("--claude-model", default=None)
    ap.add_argument("--codex-model", default=None)
    ap.add_argument("--resume", action="store_true", help="Skip trials that already have result.json")
    args = ap.parse_args()

    manifest = json.loads(args.tasks_file.read_text(encoding="utf-8"))
    tasks = manifest["tasks"]
    if args.task_ids != "all":
        want = {x.strip() for x in args.task_ids.split(",") if x.strip()}
        tasks = [t for t in tasks if t["id"] in want]
    arms = [a.strip() for a in args.arms.split(",") if a.strip()]
    models = [m.strip() for m in args.models.split(",") if m.strip()]

    args.run_dir.mkdir(parents=True, exist_ok=True)
    jobs: list[tuple[dict[str, Any], str, str, int]] = []
    for t in tasks:
        for trial in range(1, args.trials + 1):
            for model in models:
                for arm in arms:
                    tag = f"{args.repo}__{t['id']}__arm-{arm}__{model}__t{trial}"
                    res_file = args.run_dir / "trials" / tag / "result.json"
                    if args.resume and res_file.is_file():
                        continue
                    jobs.append((t, arm, model, trial))

    print(
        f"Scheduled {len(jobs)} trial runs (repo={args.repo}, tasks={len(tasks)}, "
        f"arms={arms}, models={models}, trials={args.trials}, parallel={args.parallel})",
        flush=True,
    )

    results: list[TrialResult] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.parallel) as pool:
        fut_map = {}
        for t, arm, model, trial in jobs:
            if arm == "A":
                base_dir = args.arm_a_base
                worker_target = args.cargo_target_dir
            elif arm in ("C", "C1", "C2"):
                base_dir = args.arm_c_base or args.arm_a_base
                worker_target = args.arm_c_cargo_target_dir or args.cargo_target_dir
            else:
                base_dir = args.arm_b_base
                worker_target = args.arm_b_cargo_target_dir or args.cargo_target_dir
            fut = pool.submit(
                run_single_trial,
                repo=args.repo,
                base_dir=base_dir,
                task=t,
                arm=arm,
                model=model,
                trial=trial,
                run_root=args.run_dir,
                agentlint_bin=args.agentlint_bin,
                cargo_target_dir=worker_target,
                repros_root=args.repros_root,
                timeout_sec=args.timeout_sec,
                claude_model=args.claude_model,
                codex_model=args.codex_model,
            )
            fut_map[fut] = (t["id"], arm, model, trial)

        for fut in concurrent.futures.as_completed(fut_map):
            tid, arm, model, trial = fut_map[fut]
            r = fut.result()
            results.append(r)
            print(
                f"[DONE] {tid} arm={arm:2s} model={model:6s} t={trial} | "
                f"heldout={'PASS' if r.heldout_pass else 'FAIL'} "
                f"exist={'PASS' if r.existing_tests_pass else 'FAIL'} "
                f"gate={'PASS' if r.verify_gate_pass_at_end else 'FAIL'} "
                f"inv_reg={r.new_agentlint_errors}E/{r.new_agentlint_warnings}W "
                f"tok={r.total_tokens} cost=${r.cost_usd:.3f} sec={r.wall_seconds:.1f}s turns={r.num_turns}",
                flush=True,
            )

    # Merge all saved results under run_dir/trials/*/result.json into master results.jsonl
    all_rows: list[dict[str, Any]] = []
    for p in sorted((args.run_dir / "trials").glob("*/result.json")):
        all_rows.append(json.loads(p.read_text(encoding="utf-8")))
    with (args.run_dir / "results.jsonl").open("w", encoding="utf-8") as fh:
        for row in all_rows:
            fh.write(json.dumps(row) + "\n")

    print(f"Wrote {len(all_rows)} total trial records to {args.run_dir / 'results.jsonl'}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
