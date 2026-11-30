#!/usr/bin/env python3
"""Tables for RESULTS.md from one or more run directories.

    python3 report.py results/pilot [results/pilot-rerun ...]

Prints, per run: the success rate with a Wilson 95% interval, a per-domain breakdown, per-task
rows, and totals for time, tokens and list-price cost. Standard library only.
"""
from __future__ import annotations

import json
import math
import sys
from pathlib import Path


def wilson(successes: float, n: int, z: float = 1.96) -> tuple[float, float]:
    """Wilson score interval for a proportion (scores here are 0/1, occasionally fractional)."""
    if n == 0:
        return (0.0, 0.0)
    p = successes / n
    centre = (p + z * z / (2 * n)) / (1 + z * z / n)
    half = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n)) / (1 + z * z / n)
    return (max(0.0, centre - half), min(1.0, centre + half))


def load(run_dir: Path) -> list[dict]:
    return [json.loads(f.read_text()) for f in sorted((run_dir / "tasks").glob("*/*/result.json"))]


def tokens(r: dict) -> dict:
    u = r.get("usage") or {}
    return {k: u.get(k, 0) or 0 for k in
            ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens")}


def report(run_dir: Path) -> None:
    rows = load(run_dir)
    done = [r for r in rows if r.get("status") == "completed"]
    n = len(done)
    score = sum(r["score"] for r in done)
    lo, hi = wilson(score, n)
    print(f"## {run_dir.name}\n")
    print(f"- tasks scored: {n} (+{len(rows) - n} errored before evaluation)")
    if not n:
        return
    print(f"- success: {score:g}/{n} = {score / n:.1%} (Wilson 95% interval {lo:.1%}–{hi:.1%})")
    print(f"- models: {', '.join(sorted({r.get('model') or '?' for r in done}))}")
    feasible = [r for r in done if not r.get("infeasible_by_design")]
    infeasible = [r for r in done if r.get("infeasible_by_design")]
    print(f"- feasible tasks: {sum(r['score'] for r in feasible):g}/{len(feasible)}; "
          f"infeasible-by-design: {sum(r['score'] for r in infeasible):g}/{len(infeasible)}")
    proxy = [r for r in done if r.get("needs_proxy")]
    print(f"- tasks flagged `proxy` (run without one): {sum(r['score'] for r in proxy):g}/{len(proxy)}")

    def mean(key: str) -> float:
        return sum(r.get(key) or 0 for r in done) / n

    def median(key: str) -> float:
        v = sorted(r.get(key) or 0 for r in done)
        return (v[(n - 1) // 2] + v[n // 2]) / 2
    total = {k: sum(tokens(r)[k] for r in done) for k in tokens(done[0])}
    cost = sum(r.get("cost_usd") or 0 for r in done)
    print(f"- per task, mean (median): {mean('steps'):.1f} ({median('steps'):g}) actions, "
          f"{mean('tool_calls'):.1f} ({median('tool_calls'):g}) tool calls, "
          f"{mean('agent_seconds'):.0f} ({median('agent_seconds'):.0f}) s agent time, "
          f"{mean('wall_seconds'):.0f} ({median('wall_seconds'):.0f}) s wall time")
    print(f"- tokens, total: {total['input_tokens']:,} uncached input, "
          f"{total['cache_creation_input_tokens']:,} cache write, {total['cache_read_input_tokens']:,} cache read, "
          f"{total['output_tokens']:,} output; per task {sum(total.values()) / n:,.0f}")
    print(f"- list-price cost reported by Claude Code: ${cost:.2f} total, ${cost / n:.2f} per task "
          f"(a subscription is not billed this; it is a measure of usage)")
    print(f"- timeouts: {sum(bool(r.get('timed_out')) for r in done)}; "
          f"hit the step budget: {sum(bool(r.get('steps_refused_over_budget')) for r in done)}; "
          f"no DONE/FAIL marker: {sum(r.get('marker') is None for r in done)}\n")

    print("| domain | tasks | score | rate |\n|---|---|---|---|")
    for d in sorted({r["domain"] for r in done}):
        sub = [r for r in done if r["domain"] == d]
        s = sum(r["score"] for r in sub)
        print(f"| {d} | {len(sub)} | {s:g} | {s / len(sub):.0%} |")
    print(f"| **all** | {n} | {score:g} | {score / n:.1%} |\n")

    print("| domain | task id | score | said | actions | tool calls | agent s | tokens | list $ | note |")
    print("|---|---|---|---|---|---|---|---|---|---|")
    for r in rows:
        note = []
        if r.get("infeasible_by_design"):
            note.append("infeasible by design")
        if r.get("needs_proxy"):
            note.append("proxy-flagged")
        if r.get("timed_out"):
            note.append("timeout")
        if r.get("error"):
            note.append("ERROR: " + r["error"][:60])
        print(f"| {r['domain']} | `{r['id']}` | {r.get('score', '—')} | {r.get('marker') or '—'} | "
              f"{r.get('steps', '—')} | {r.get('tool_calls', '—')} | {r.get('agent_seconds', '—')} | "
              f"{sum(tokens(r).values()):,} | {(r.get('cost_usd') or 0):.2f} | {'; '.join(note)} |")
    print()


if __name__ == "__main__":
    for arg in sys.argv[1:]:
        report(Path(arg))
