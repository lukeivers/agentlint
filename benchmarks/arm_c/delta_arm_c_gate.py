#!/usr/bin/env python3
"""Mainstream strict human-oriented Rust lint gate (Arm C), fairly diff-scoped
to ONLY lines modified or added by the agent since the sandbox's initial commit.

Why diff-scoped:
- Avoids unfairly failing the agent on pre-existing untouched legacy code while
  faithfully modeling strict human-style PR CI gates ("Clean as You Code").
- Enforces:
  1. `rustfmt` with `max_width = 80` on changed/added lines.
  2. `cargo clippy` with `-W clippy::pedantic -W clippy::cognitive_complexity
     -W clippy::too_many_lines` on spans intersecting agent-modified lines (or
     newly added files).
"""

from __future__ import annotations

import difflib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

HUNK_RE = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")


def changed_rust_line_ranges(repo: Path) -> dict[str, set[int]]:
    """Return map of relative .rs path -> set of 1-based added/modified line numbers.
    Empty set means whole untracked file is new."""
    out = subprocess.check_output(
        ["git", "status", "--porcelain=v1", "-uall"],
        cwd=repo,
        text=True,
    )
    tracked_mod: list[str] = []
    untracked: list[str] = []
    for line in out.splitlines():
        if not line.strip():
            continue
        status = line[:2]
        if "D" in status:
            continue
        path = line[3:].strip()
        if " -> " in path:
            path = path.split(" -> ", 1)[1]
        if not path.endswith(".rs") or not (repo / path).is_file():
            continue
        if status == "??":
            untracked.append(path)
        else:
            tracked_mod.append(path)

    result: dict[str, set[int]] = {}
    for path in untracked:
        nlines = len((repo / path).read_text(encoding="utf-8", errors="replace").splitlines())
        result[path] = set(range(1, nlines + 1))

    if tracked_mod:
        diff = subprocess.check_output(
            ["git", "diff", "--no-color", "-U0", "HEAD", "--", *tracked_mod],
            cwd=repo,
            text=True,
            errors="replace",
        )
        cur_file: str | None = None
        for dline in diff.splitlines():
            if dline.startswith("+++ b/"):
                cur_file = dline[6:]
                result.setdefault(cur_file, set())
            elif cur_file is not None and dline.startswith("@@ "):
                m = HUNK_RE.match(dline)
                if m:
                    start = int(m.group(1))
                    count = int(m.group(2)) if m.group(2) is not None else 1
                    if count > 0:
                        result[cur_file].update(range(start, start + count))
                    else:
                        # Pure deletion still marks neighbor line
                        result[cur_file].add(max(1, start))

    return {k: v for k, v in result.items() if v}


def check_rustfmt_changed_lines(repo: Path, changed: dict[str, set[int]]) -> list[str]:
    fmt_cfg = repo / ".verify_rustfmt.toml"
    if not fmt_cfg.is_file():
        fmt_cfg = repo / ".arm_c_rustfmt.toml"
    violations: list[str] = []
    for rel, lines in sorted(changed.items()):
        p = repo / rel
        original = p.read_text(encoding="utf-8", errors="replace")
        cmd = ["rustfmt", "--edition", "2021", "--emit", "stdout"]
        if fmt_cfg.is_file():
            cmd.extend(["--config-path", str(fmt_cfg)])
        proc = subprocess.run(cmd, input=original, capture_output=True, text=True)
        if proc.returncode != 0:
            violations.append(f"{rel}:1: rustfmt failed to parse file: {proc.stderr.strip()[:200]}")
            continue
        formatted = proc.stdout
        if formatted == original:
            continue
        orig_lines = original.splitlines()
        fmt_lines = formatted.splitlines()
        sm = difflib.SequenceMatcher(a=orig_lines, b=fmt_lines)
        for tag, i1, i2, _j1, _j2 in sm.get_opcodes():
            if tag == "equal":
                continue
            span = set(range(i1 + 1, max(i1 + 1, i2) + 1))
            if span & lines:
                first_ln = min(span & lines)
                violations.append(
                    f"{rel}:{first_ln}: formatting does not match rustfmt (max_width=80, imports_granularity=Crate)"
                )
                break
    return violations


def main() -> int:
    repo = Path.cwd()
    changed = changed_rust_line_ranges(repo)
    if not changed:
        return 0

    failed = False

    # 1. Diff-scoped rustfmt (max_width = 80)
    fmt_violations = check_rustfmt_changed_lines(repo, changed)
    if fmt_violations:
        failed = True
        sys.stderr.write(
            f"=== Formatting Check Failed ({len(fmt_violations)} modified files violate rustfmt max_width=80) ===\n"
        )
        for v in fmt_violations:
            sys.stderr.write(f"  {v}\n")

    # 2. Diff-scoped cargo clippy::pedantic + cognitive_complexity + too_many_lines
    clippy_cmd = [
        "cargo",
        "clippy",
        "--tests",
        "--message-format=json",
        "--",
        "-W",
        "clippy::pedantic",
        "-W",
        "clippy::cognitive_complexity",
        "-W",
        "clippy::too_many_lines",
    ]
    clippy = subprocess.run(
        clippy_cmd,
        cwd=repo,
        capture_output=True,
        text=True,
        env=os.environ.copy(),
    )
    violations: list[str] = []
    for line in clippy.stdout.splitlines():
        if not line.startswith("{"):
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if msg.get("reason") != "compiler-message":
            continue
        inner = msg.get("message") or {}
        level = inner.get("level")
        if level not in ("warning", "error"):
            continue
        spans = inner.get("spans") or []
        primary = next((s for s in spans if s.get("is_primary")), spans[0] if spans else None)
        if not primary:
            continue
        fname = primary.get("file_name", "")
        if fname not in changed:
            continue
        code = (inner.get("code") or {}).get("code", "rustc")
        if level != "error" and not code.startswith("clippy::"):
            continue
        ls = int(primary.get("line_start") or 1)
        le = int(primary.get("line_end") or ls)
        # Check span overlap with agent-modified lines
        span_lines = set(range(ls, le + 1))
        if level == "error" or (span_lines & changed[fname]):
            violations.append(
                f"{fname}:{ls}:{primary.get('column_start')} [{code}] {inner.get('message')}"
            )

    if clippy.returncode != 0 and not violations:
        failed = True
        sys.stderr.write("=== Clippy Compilation Error ===\n")
        sys.stderr.write(clippy.stderr[-3000:])

    if violations:
        failed = True
        sys.stderr.write(
            f"=== Strict Human Linter Failed ({len(violations)} clippy::pedantic/complexity findings on modified lines) ===\n"
        )
        for v in violations[:40]:
            sys.stderr.write(f"  {v}\n")
        if len(violations) > 40:
            sys.stderr.write(f"  ... and {len(violations) - 40} more\n")

    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
