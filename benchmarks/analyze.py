#!/usr/bin/env python3
"""Paired statistical analyzer for the 4-arm agentlint benchmark.

Zero third-party dependencies (pure Python 3.13):
  - Exact two-sided McNemar's test (exact binomial on discordant pairs) for binary
    outcomes (heldout_pass, existing_tests_pass, silent_invariant_regression).
  - Exact / tie-corrected two-sided Wilcoxon signed-rank test + deterministic
    bootstrap 95% CI on paired differences for continuous metrics (total_tokens,
    cost_usd, wall_seconds, num_turns, tool_calls_total, files_opened_before_first_edit).
"""

from __future__ import annotations

import argparse
import json
import math
import random
import statistics
from collections import defaultdict
from pathlib import Path
from typing import Any


def exact_mcnemar_p(b: int, c: int) -> float:
    """Exact two-sided McNemar's test p-value from discordant pair counts (b, c)."""
    n = b + c
    if n == 0:
        return 1.0
    k = min(b, c)
    tail = sum(math.comb(n, i) for i in range(k + 1)) / (2**n)
    return min(1.0, 2.0 * tail)


def wilcoxon_signed_rank_p(diffs: list[float]) -> float:
    """Two-sided Wilcoxon signed-rank test (exact for n <= 16 non-zero pairs,
    tie-corrected normal approximation for larger n)."""
    nz = [d for d in diffs if abs(d) > 1e-12]
    n = len(nz)
    if n == 0:
        return 1.0
    # Compute midranks of |d|
    indexed = sorted(enumerate(nz), key=lambda x: abs(x[1]))
    ranks = [0.0] * n
    tie_sizes: list[int] = []
    i = 0
    while i < n:
        j = i
        while j + 1 < n and abs(abs(indexed[j + 1][1]) - abs(indexed[i][1])) <= 1e-12:
            j += 1
        avg_rank = 0.5 * ((i + 1) + (j + 1))
        for k in range(i, j + 1):
            ranks[indexed[k][0]] = avg_rank
        if j > i:
            tie_sizes.append(j - i + 1)
        i = j + 1

    w_pos = sum(ranks[idx] for idx, val in enumerate(nz) if val > 0)
    w_neg = sum(ranks[idx] for idx, val in enumerate(nz) if val < 0)
    w_obs = min(w_pos, w_neg)

    if n <= 16:
        # Exact enumeration over 2^n sign assignments
        total = 1 << n
        extreme = 0
        for mask in range(total):
            wp = 0.0
            for bit in range(n):
                if (mask >> bit) & 1:
                    wp += ranks[bit]
            wn = (n * (n + 1) / 2.0) - wp
            if min(wp, wn) <= w_obs + 1e-12:
                extreme += 1
        return min(1.0, extreme / total)

    mean_w = n * (n + 1) / 4.0
    tie_corr = sum(t * (t * t - 1) for t in tie_sizes) / 48.0
    var_w = (n * (n + 1) * (2 * n + 1) / 24.0) - tie_corr
    if var_w <= 0:
        return 1.0
    z = (abs(w_obs - mean_w) - 0.5) / math.sqrt(var_w)
    return min(1.0, math.erfc(max(0.0, z) / math.sqrt(2.0)))


def bootstrap_ci(vals: list[float], seed: int = 42, n_boot: int = 4000) -> tuple[float, float]:
    if not vals:
        return (0.0, 0.0)
    if len(vals) == 1:
        return (vals[0], vals[0])
    rng = random.Random(seed)
    n = len(vals)
    means = sorted(sum(vals[rng.randrange(n)] for _ in range(n)) / n for _ in range(n_boot))
    lo = means[int(0.025 * n_boot)]
    hi = means[int(0.975 * n_boot)]
    return (lo, hi)


def fmt_pct(num: int, den: int) -> str:
    return f"{(100.0 * num / den):.1f}% ({num}/{den})" if den else "n/a"


def summarize_group(rows: list[dict[str, Any]]) -> dict[str, Any]:
    n = len(rows)
    if n == 0:
        return {}
    return {
        "n": n,
        "heldout_pass": sum(1 for r in rows if r["heldout_pass"]),
        "existing_pass": sum(1 for r in rows if r["existing_tests_pass"]),
        "gate_pass": sum(1 for r in rows if r["verify_gate_pass_at_end"]),
        "silent_inv_reg": sum(1 for r in rows if r["silent_invariant_regression"]),
        "timeouts": sum(1 for r in rows if r["status"] == "timeout"),
        "median_tokens": round(statistics.median(r["total_tokens"] for r in rows), 1),
        "mean_tokens": round(statistics.mean(r["total_tokens"] for r in rows), 1),
        "median_cost_usd": round(statistics.median(r["cost_usd"] for r in rows), 4),
        "mean_cost_usd": round(statistics.mean(r["cost_usd"] for r in rows), 4),
        "median_sec": round(statistics.median(r["wall_seconds"] for r in rows), 1),
        "mean_sec": round(statistics.mean(r["wall_seconds"] for r in rows), 1),
        "median_turns": round(statistics.median(r["num_turns"] for r in rows), 1),
        "median_tools": round(statistics.median(r["tool_calls_total"] for r in rows), 1),
        "median_reads_pre_edit": round(statistics.median(r["read_calls_before_first_edit"] for r in rows), 1),
        "total_new_inv_violations": sum(r["new_agentlint_errors"] + r["new_agentlint_warnings"] for r in rows),
    }


def paired_comparison(
    rows: list[dict[str, Any]],
    arm_left: str,
    arm_right: str,
) -> dict[str, Any]:
    """Compare `arm_right` minus `arm_left` across matched (repo, task_id, model, trial) pairs."""
    by_key: dict[tuple[str, str, str, int], dict[str, dict[str, Any]]] = defaultdict(dict)
    for r in rows:
        by_key[(r["repo"], r["task_id"], r["model"], r["trial"])][r["arm"]] = r

    pairs = [(v[arm_left], v[arm_right]) for v in by_key.values() if arm_left in v and arm_right in v]
    if not pairs:
        return {"n_pairs": 0}

    # Binary McNemar: b = left pass & right fail; c = left fail & right pass
    b_pass = sum(1 for a, b in pairs if a["heldout_pass"] and not b["heldout_pass"])
    c_pass = sum(1 for a, b in pairs if not a["heldout_pass"] and b["heldout_pass"])

    b_inv = sum(1 for a, b in pairs if a["silent_invariant_regression"] and not b["silent_invariant_regression"])
    c_inv = sum(1 for a, b in pairs if not a["silent_invariant_regression"] and b["silent_invariant_regression"])

    metrics = {}
    for m in ("total_tokens", "cost_usd", "wall_seconds", "num_turns", "tool_calls_total", "read_calls_before_first_edit"):
        diffs = [float(b[m]) - float(a[m]) for a, b in pairs]
        base_mean = statistics.mean(float(a[m]) for a, _ in pairs)
        delta_mean = statistics.mean(diffs)
        pct = (100.0 * delta_mean / base_mean) if abs(base_mean) > 1e-12 else 0.0
        lo, hi = bootstrap_ci(diffs)
        metrics[m] = {
            "mean_left": round(base_mean, 4),
            "mean_right": round(statistics.mean(float(b[m]) for _, b in pairs), 4),
            "mean_delta": round(delta_mean, 4),
            "median_delta": round(statistics.median(diffs), 4),
            "pct_change": round(pct, 1),
            "ci95": [round(lo, 4), round(hi, 4)],
            "wilcoxon_p": round(wilcoxon_signed_rank_p(diffs), 4),
        }

    return {
        "pair": f"{arm_right} vs {arm_left}",
        "n_pairs": len(pairs),
        "heldout_pass": {
            "left_pass": sum(1 for a, _ in pairs if a["heldout_pass"]),
            "right_pass": sum(1 for _, b in pairs if b["heldout_pass"]),
            "right_only_wins": c_pass,
            "left_only_wins": b_pass,
            "mcnemar_p": round(exact_mcnemar_p(b_pass, c_pass), 4),
        },
        "silent_invariant_regression": {
            "left_reg": sum(1 for a, _ in pairs if a["silent_invariant_regression"]),
            "right_reg": sum(1 for _, b in pairs if b["silent_invariant_regression"]),
            "right_eliminated": b_inv,
            "right_introduced": c_inv,
            "mcnemar_p": round(exact_mcnemar_p(b_inv, c_inv), 4),
        },
        "metrics": metrics,
    }


def render_markdown(rows: list[dict[str, Any]], summary: dict[str, Any]) -> str:
    lines: list[str] = ["# AgentLint 4-Arm Paired Empirical Benchmark Results\n"]
    lines.append(f"Total graded trial runs: **{len(rows)}**\n")

    lines.append("## 1. Overall Results by Arm\n")
    lines.append(
        "| Arm | N | Held-Out Pass | Existing Tests | Gate Pass | Silent Inv. Regr. | "
        "Mean Tokens | Mean Cost | Mean Time | Med Turns | Med Tools |"
    )
    lines.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for arm in ("A", "C", "B1", "B2"):
        s = summary["by_arm"].get(arm)
        if not s:
            continue
        lines.append(
            f"| **{arm}** | {s['n']} | {fmt_pct(s['heldout_pass'], s['n'])} | "
            f"{fmt_pct(s['existing_pass'], s['n'])} | {fmt_pct(s['gate_pass'], s['n'])} | "
            f"{fmt_pct(s['silent_inv_reg'], s['n'])} | {s['mean_tokens']:,.0f} | "
            f"${s['mean_cost_usd']:.3f} | {s['mean_sec']:.1f}s | {s['median_turns']:.1f} | {s['median_tools']:.1f} |"
        )

    lines.append("\n## 2. Breakdown by Repo & Model\n")
    lines.append("| Repo | Model | Arm | N | Held-Out Pass | Silent Inv. Regr. | Mean Tokens | Mean Cost | Mean Time |")
    lines.append("|---|---|---|---:|---:|---:|---:|---:|---:|")
    for key, s in sorted(summary["by_repo_model_arm"].items()):
        repo, model, arm = key.split("|")
        lines.append(
            f"| {repo} | {model} | {arm} | {s['n']} | {fmt_pct(s['heldout_pass'], s['n'])} | "
            f"{fmt_pct(s['silent_inv_reg'], s['n'])} | {s['mean_tokens']:,.0f} | "
            f"${s['mean_cost_usd']:.3f} | {s['mean_sec']:.1f}s |"
        )

    lines.append("\n## 3. Paired Statistical Contrasts (Matched Task × Model × Trial)\n")
    lines.append("| Contrast | Pairs | Held-Out Δ (McNemar p) | Silent Inv. Regr. Δ (McNemar p) | Tokens Δ (Wilcoxon p) | Cost Δ (Wilcoxon p) | Time Δ (Wilcoxon p) |")
    lines.append("|---|---:|---|---|---|---|---|")
    for comp in summary["paired_contrasts"]:
        if comp.get("n_pairs", 0) == 0:
            continue
        hp = comp["heldout_pass"]
        ir = comp["silent_invariant_regression"]
        tm = comp["metrics"]["total_tokens"]
        cm = comp["metrics"]["cost_usd"]
        wm = comp["metrics"]["wall_seconds"]
        lines.append(
            f"| **{comp['pair']}** | {comp['n_pairs']} | "
            f"{hp['right_pass']}/{comp['n_pairs']} vs {hp['left_pass']}/{comp['n_pairs']} (p={hp['mcnemar_p']:.4f}) | "
            f"{ir['right_reg']} vs {ir['left_reg']} (p={ir['mcnemar_p']:.4f}) | "
            f"{tm['pct_change']:+.1f}% (p={tm['wilcoxon_p']:.4f}) | "
            f"{cm['pct_change']:+.1f}% (p={cm['wilcoxon_p']:.4f}) | "
            f"{wm['pct_change']:+.1f}% (p={wm['wilcoxon_p']:.4f}) |"
        )

    lines.append("\n## 4. Per-Task Outcomes\n")
    lines.append("| Repo | Task | Track | Model | A | C | B1 | B2 |")
    lines.append("|---|---|---|---|---|---|---|---|")
    grid: dict[tuple[str, str, str, str], dict[str, dict[str, Any]]] = defaultdict(dict)
    for r in rows:
        grid[(r["repo"], r["task_id"], r["track"], r["model"])][r["arm"]] = r
    for (repo, tid, track, model), arm_map in sorted(grid.items()):
        cells = []
        for arm in ("A", "C", "B1", "B2"):
            r = arm_map.get(arm)
            if not r:
                cells.append("—")
            else:
                mark = "PASS" if r["heldout_pass"] else "FAIL"
                inv = f" ⚠️+{r['new_agentlint_errors']}E/{r['new_agentlint_warnings']}W" if r["silent_invariant_regression"] else ""
                cells.append(f"{mark} ({r['wall_seconds']:.0f}s, ${r['cost_usd']:.2f}){inv}")
        lines.append(f"| {repo} | `{tid}` | {track} | {model} | {' | '.join(cells)} |")

    return "\n".join(lines) + "\n"


def main() -> int:
    ap = argparse.ArgumentParser(description="Analyze 4-arm agentlint benchmark results")
    ap.add_argument("inputs", nargs="+", type=Path, help="One or more results.jsonl files")
    ap.add_argument("--out-json", type=Path, required=True)
    ap.add_argument("--out-md", type=Path, required=True)
    args = ap.parse_args()

    rows: list[dict[str, Any]] = []
    for p in args.inputs:
        for line in p.read_text(encoding="utf-8").splitlines():
            if line.strip():
                rows.append(json.loads(line))

    by_arm = {arm: summarize_group([r for r in rows if r["arm"] == arm]) for arm in ("A", "C", "B1", "B2")}
    by_rma_groups: dict[str, list[dict[str, Any]]] = defaultdict(list)
    by_track_arm: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for r in rows:
        by_rma_groups[f"{r['repo']}|{r['model']}|{r['arm']}"].append(r)
        by_track_arm[f"{r['track']}|{r['arm']}"].append(r)

    contrasts = [
        paired_comparison(rows, "A", "C"),
        paired_comparison(rows, "A", "B1"),
        paired_comparison(rows, "A", "B2"),
        paired_comparison(rows, "C", "B2"),
        paired_comparison(rows, "B1", "B2"),
    ]

    summary = {
        "total_trials": len(rows),
        "by_arm": by_arm,
        "by_repo_model_arm": {k: summarize_group(v) for k, v in sorted(by_rma_groups.items())},
        "by_track_arm": {k: summarize_group(v) for k, v in sorted(by_track_arm.items())},
        "paired_contrasts": contrasts,
    }

    args.out_json.write_text(json.dumps(summary, indent=2), encoding="utf-8")
    md = render_markdown(rows, summary)
    args.out_md.write_text(md, encoding="utf-8")
    print(md)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
