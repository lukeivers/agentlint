#!/usr/bin/env python3
"""Mainstream strict human-oriented TypeScript lint gate (Arm C), fairly
diff-scoped to ONLY lines/spans modified or added by the agent since the
sandbox's initial commit.

Rules enforced (using ESLint plugins already installed in the repo):
- max-len (80 chars)
- max-lines-per-function (50 lines)
- cyclomatic complexity <= 10
- max-depth <= 3
- simple-import-sort/imports & exports
- unicorn/prefer-ternary, unicorn/no-negated-condition
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

HUNK_RE = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")


def changed_ts_line_ranges(repo: Path) -> dict[str, set[int]]:
    out = subprocess.check_output(
        ["git", "status", "--porcelain=v1", "-uall"],
        cwd=repo,
        text=True,
    )
    exts = (".ts", ".tsx", ".mts", ".cts")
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
        if not path.endswith(exts) or path.endswith(".d.ts") or not (repo / path).is_file():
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
                        result[cur_file].add(max(1, start))

    return {k: v for k, v in result.items() if v}


SCOPE_LEVEL_RULES = {
    "max-lines-per-function",
    "complexity",
    "max-depth",
}


def baseline_rule_counts_from_head(
    repo: Path,
    eslint_bin: Path,
    cfg: Path,
    rel: str,
) -> dict[str, int]:
    """Run ESLint on the git HEAD version of `rel` via --stdin so pre-existing
    function/block-level legacy debt never ambushes an agent editing that file."""
    show = subprocess.run(
        ["git", "show", f"HEAD:{rel}"],
        cwd=repo,
        capture_output=True,
        text=True,
    )
    if show.returncode != 0:
        return {}
    res = subprocess.run(
        [
            str(eslint_bin),
            "--no-config-lookup",
            "--config",
            str(cfg),
            "--format",
            "json",
            "--stdin",
            "--stdin-filename",
            str(repo / rel),
        ],
        cwd=repo,
        input=show.stdout,
        capture_output=True,
        text=True,
    )
    if not res.stdout.strip().startswith("["):
        return {}
    counts: dict[str, int] = {}
    for entry in json.loads(res.stdout):
        for msg in entry.get("messages", []):
            rule = msg.get("ruleId") or "parse-error"
            counts[rule] = counts.get(rule, 0) + 1
    return counts


def main() -> int:
    repo = Path.cwd()
    changed = changed_ts_line_ranges(repo)
    if not changed:
        return 0

    cfg = repo / ".verify_eslint.mjs"
    if not cfg.is_file():
        cfg = repo / ".arm_c_eslint.mjs"
    eslint_bin = repo / "common" / "eslint-config" / "node_modules" / ".bin" / "eslint"
    if not eslint_bin.is_file():
        eslint_bin = repo / "node_modules" / ".bin" / "eslint"

    cmd = [
        str(eslint_bin),
        "--no-config-lookup",
        "--config",
        str(cfg),
        "--format",
        "json",
        *sorted(changed.keys()),
    ]
    res = subprocess.run(cmd, cwd=repo, capture_output=True, text=True)
    if not res.stdout.strip().startswith("["):
        sys.stderr.write("=== Strict Human ESLint Invocation Error ===\n")
        sys.stderr.write(res.stdout[-2000:])
        sys.stderr.write(res.stderr[-2000:])
        return 1

    data = json.loads(res.stdout)
    violations: list[str] = []
    for entry in data:
        fpath = Path(entry.get("filePath", ""))
        try:
            rel = str(fpath.relative_to(repo))
        except ValueError:
            rel = str(fpath)
        touched = changed.get(rel, set())
        all_msgs = entry.get("messages", [])
        # Count total occurrences of scope-level rules in current file vs HEAD
        cur_scope_counts: dict[str, int] = {}
        overlapping_scope: dict[str, list[str]] = {}
        for msg in all_msgs:
            rule = msg.get("ruleId") or "parse-error"
            ls = int(msg.get("line") or 1)
            le = int(msg.get("endLine") or ls)
            span = set(range(ls, le + 1))
            formatted = f"{rel}:{ls}:{msg.get('column', 1)} [{rule}] {msg.get('message')}"
            if msg.get("fatal"):
                violations.append(formatted)
            elif rule in SCOPE_LEVEL_RULES:
                cur_scope_counts[rule] = cur_scope_counts.get(rule, 0) + 1
                if span & touched:
                    overlapping_scope.setdefault(rule, []).append(formatted)
            elif span & touched:
                violations.append(formatted)

        if overlapping_scope:
            head_counts = baseline_rule_counts_from_head(repo, eslint_bin, cfg, rel)
            for rule, items in overlapping_scope.items():
                net_new = cur_scope_counts.get(rule, 0) - head_counts.get(rule, 0)
                if net_new > 0:
                    violations.extend(items[:net_new])

    if violations:
        sys.stderr.write(
            f"=== Strict Human ESLint Gate Failed ({len(violations)} violations on modified/new code) ===\n"
        )
        for v in violations[:40]:
            sys.stderr.write(f"  {v}\n")
        if len(violations) > 40:
            sys.stderr.write(f"  ... and {len(violations) - 40} more\n")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
