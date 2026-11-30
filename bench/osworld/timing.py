#!/usr/bin/env python3
"""Where an OSWorld agent's time goes, from the transcripts and step logs a run stored.

    python3 timing.py RUN [RUN ...] [--md OUT.md] [--json OUT.json]
    python3 timing.py --compare RUN_A RUN_B [--md OUT.md] [--json OUT.json]

RUN is a run id under results/ or a path to a run directory. Standard library only.

Per task, from `transcript.jsonl` (Claude Code stream-json; assistant and user events carry
wall-clock `timestamp`s), `steps.jsonl` (one line per executed action with its wall-clock `t`)
and `result.json`:

- agent_s       the whole `claude -p` process, as run.py timed it.
- cli_s         agent_s minus the session's own `duration_ms`: CLI start-up and shut-down.
- model_s       model latency: every gap that ends in an assistant event (tool result -> next
                assistant message, plus session start -> first message, which also holds the
                MCP server's start-up).
- first_s       session start -> first assistant event (part of model_s).
- tool_s        tool execution: every gap that ends in a tool result (assistant tool call -> result).
- wait_s        fixed waits the model asked for: the `ms` of every `wait` call, including the
                `wait` steps inside `batch`, plus a batch's `pause_ms` between its steps (part of
                tool_s; `wait_for` and `settle` end on a condition and are not counted).
- turns         model responses (assistant events grouped by message id; one response can
                carry several tool calls).
- screenshots   screenshots the model asked for: `screenshot` calls (also inside `batch`) plus
                calls with `observe: "screenshot"`.
- actions       executed GUI actions (steps.jsonl lines with `counted`).
- after_last_s  last executed action -> end of the session (verification and wrap-up).
- before_first_s  session start -> first executed action (orientation and planning).

The session start is the last event's timestamp minus `duration_ms` from the stream's `result`
event (which Claude Code emits right after the final message), so model_s + tool_s = the
session's duration. A session without a result event (killed on timeout) uses agent_s instead.
"""
from __future__ import annotations

import argparse
import datetime as dt
import json
import math
import statistics
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
TOOL_PREFIX = "mcp__guest__"

# Fields summed per domain and overall, in report order.
TIME_FIELDS = ("agent_s", "cli_s", "model_s", "tool_s", "wait_s", "after_last_s", "before_first_s")
COUNT_FIELDS = ("turns", "tool_calls", "actions", "screenshots", "waits")


def run_dir(arg: str) -> Path:
    p = Path(arg)
    if p.is_dir():
        return p
    p = HERE / "results" / arg
    if p.is_dir():
        return p
    sys.exit(f"no run directory {arg!r} (looked for it as a path and under {HERE / 'results'})")


def _ts(event: dict) -> float | None:
    raw = event.get("timestamp")
    if not raw:
        return None
    return dt.datetime.fromisoformat(raw.replace("Z", "+00:00")).timestamp()


def tool_uses(event: dict):
    for block in (event.get("message") or {}).get("content") or []:
        if isinstance(block, dict) and block.get("type") == "tool_use":
            yield block


def inner_steps(name: str, args: dict):
    """(tool, args) for a call and, for a batch, each of its steps."""
    yield name, args
    if name == "batch":
        for step in args.get("actions") or args.get("steps") or []:
            if isinstance(step, dict):
                yield str(step.get("tool", "")), step


def count_requests(name: str, args: dict) -> dict:
    """Fixed waits and screenshots one tool call asks for."""
    out = {"wait_ms": 0.0, "waits": 0, "screenshots": 0}
    if name == "batch":  # `pause_ms` sleeps between consecutive steps
        steps = args.get("actions") or args.get("steps") or []
        try:
            out["wait_ms"] += float(args.get("pause_ms") or 0) * max(0, len(steps) - 1)
        except (TypeError, ValueError):
            pass
    for tool, a in inner_steps(name, args):
        if tool == "wait":
            ms = a.get("ms")
            if ms is None and a.get("seconds") is not None:
                ms = float(a["seconds"]) * 1000
            try:
                out["wait_ms"] += float(ms or 0)
            except (TypeError, ValueError):
                pass
            out["waits"] += 1
        elif tool == "screenshot":
            out["screenshots"] += 1
        if tool != "screenshot" and a.get("observe") == "screenshot":
            out["screenshots"] += 1
    return out


def analyse_task(task_dir: Path) -> dict | None:
    """Timing for one stored task, or None when it has no transcript or result."""
    try:
        result = json.loads((task_dir / "result.json").read_text())
        lines = (task_dir / "transcript.jsonl").read_text().splitlines()
    except FileNotFoundError:
        return None
    events = []
    for line in lines:
        try:
            events.append(json.loads(line))
        except json.JSONDecodeError:
            continue
    final = next((e for e in reversed(events) if e.get("type") == "result"), None)
    stamped = [(t, e) for e in events if e.get("type") in ("assistant", "user") and (t := _ts(e)) is not None]
    agent_s = result.get("agent_seconds")
    row = {
        "domain": result.get("domain"), "id": result.get("id"), "status": result.get("status"),
        "score": result.get("score"), "marker": result.get("marker"), "model": result.get("model"),
        "timed_out": bool(result.get("timed_out")), "agent_s": agent_s,
        "harness_s": (round(result["wall_seconds"] - agent_s, 1)
                      if result.get("wall_seconds") is not None and agent_s is not None else None),
    }
    if not stamped:
        return {**row, "turns": 0, "tool_calls": 0, "actions": 0, "screenshots": 0, "waits": 0,
                "model_s": None, "tool_s": None, "wait_s": 0.0, "cli_s": None, "first_s": None,
                "after_last_s": None, "before_first_s": None, "api_s": None}

    last_t = stamped[-1][0]
    if final and final.get("duration_ms") is not None:
        session_s = final["duration_ms"] / 1000
        start = last_t - session_s
        row["cli_s"] = round(agent_s - session_s, 2) if agent_s is not None else None
        row["api_s"] = round((final.get("duration_api_ms") or 0) / 1000, 2)
    else:  # killed before it could report: the whole process is the best bound there is
        start = last_t - (agent_s or (last_t - stamped[0][0]))
        session_s = last_t - start
        row["cli_s"] = None
        row["api_s"] = None
        row["no_result_event"] = True

    model = tool = 0.0
    prev = start
    messages: set = set()
    names: dict[str, str] = {}             # tool_use id -> tool name
    by_tool: dict[str, float] = {}         # tool time attributed to the call whose result ended the gap
    waits = {"wait_ms": 0.0, "waits": 0, "screenshots": 0}
    calls = 0
    for t, e in stamped:
        gap = max(0.0, t - prev)
        if e["type"] == "assistant":
            model += gap
            msg = e.get("message") or {}
            messages.add(msg.get("id") or e.get("request_id") or e.get("uuid"))
            for block in tool_uses(e):
                calls += 1
                name = str(block.get("name", "")).removeprefix(TOOL_PREFIX)
                names[block.get("id")] = name
                for k, v in count_requests(name, block.get("input") or {}).items():
                    waits[k] += v
        else:
            tool += gap
            content = (e.get("message") or {}).get("content")
            ids = [b.get("tool_use_id") for b in content if isinstance(b, dict)] if isinstance(content, list) else []
            name = names.get(ids[0], "?") if ids else "?"
            by_tool[name] = by_tool.get(name, 0.0) + gap
        prev = max(prev, t)

    steps = []
    try:
        for line in (task_dir / "steps.jsonl").read_text().splitlines():
            try:
                rec = json.loads(line)
            except json.JSONDecodeError:
                continue
            if rec.get("counted"):
                steps.append(float(rec["t"]))
    except FileNotFoundError:
        pass

    first_assistant = next(t for t, e in stamped if e["type"] == "assistant") if any(
        e["type"] == "assistant" for _, e in stamped) else None
    row.update({
        "session_s": round(session_s, 2),
        "turns": len(messages), "tool_calls": calls, "actions": len(steps),
        "screenshots": waits["screenshots"], "waits": waits["waits"],
        "model_s": round(model, 2), "tool_s": round(tool, 2),
        "tool_s_by_tool": {k: round(v, 2) for k, v in sorted(by_tool.items(), key=lambda kv: -kv[1])}, "wait_s": round(waits["wait_ms"] / 1000, 2),
        "first_s": round(first_assistant - start, 2) if first_assistant is not None else None,
        "after_last_s": round(last_t - max(steps), 2) if steps else None,
        "before_first_s": round(min(steps) - start, 2) if steps else None,
    })
    return row


def load_run(path: Path, include_errors: bool = False) -> list[dict]:
    rows = []
    for task_dir in sorted(p.parent for p in path.glob("tasks/*/*/result.json")):
        row = analyse_task(task_dir)
        if row is None:
            continue
        if row["status"] != "completed" and not include_errors:
            continue
        rows.append(row)
    return rows


# --- aggregation -----------------------------------------------------------------------------------

def _vals(rows, key):
    return [r[key] for r in rows if r.get(key) is not None]


def aggregate(rows: list[dict]) -> dict:
    if not rows:
        return {"n": 0}
    agg: dict = {"n": len(rows), "score": round(sum(r.get("score") or 0 for r in rows), 2)}
    for k in TIME_FIELDS + COUNT_FIELDS + ("api_s", "harness_s", "first_s"):
        v = _vals(rows, k)
        agg[k] = {"sum": round(sum(v), 1), "mean": round(sum(v) / len(v), 2) if v else None,
                  "median": round(statistics.median(v), 2) if v else None}
    turns = agg["turns"]["sum"]
    agg["model_s_per_turn"] = round(agg["model_s"]["sum"] / turns, 2) if turns else None
    total = agg["agent_s"]["sum"] or 0
    agg["share"] = {k: round(agg[k]["sum"] / total, 3) if total else None
                    for k in ("cli_s", "model_s", "tool_s", "wait_s", "after_last_s")}
    agg["tool_minus_wait_s"] = round(agg["tool_s"]["sum"] - agg["wait_s"]["sum"], 1)
    by_tool: dict[str, float] = {}
    for r in rows:
        for k, v in (r.get("tool_s_by_tool") or {}).items():
            by_tool[k] = by_tool.get(k, 0.0) + v
    agg["tool_s_by_tool"] = {k: round(v, 1) for k, v in sorted(by_tool.items(), key=lambda kv: -kv[1])}
    return agg


def summarize(rows: list[dict]) -> dict:
    domains = sorted({r["domain"] for r in rows})
    return {"overall": aggregate(rows),
            "by_domain": {d: aggregate([r for r in rows if r["domain"] == d]) for d in domains}}


# --- markdown ------------------------------------------------------------------------------------

def _f(x, nd=1):
    if x is None:
        return "—"
    if isinstance(x, float):
        return f"{x:.{nd}f}"
    return str(x)


def _pct(x):
    return "—" if x is None else f"{x:.0%}"


def where_time_goes(name: str, agg: dict) -> list[str]:
    """A ranked plain-language summary of one run's overall aggregate."""
    if not agg.get("n"):
        return []
    n = agg["n"]
    total = agg["agent_s"]["sum"]
    parts = [
        ("model latency", agg["model_s"]["sum"],
         f"{agg['turns']['sum'] / n:.1f} turns per task at {agg['model_s_per_turn']:.1f} s per turn"),
        ("fixed `wait` steps the model requested", agg["wait_s"]["sum"],
         f"{agg['waits']['sum'] / n:.1f} waits per task, mean {agg['wait_s']['mean']:.1f} s"),
        ("tool execution other than fixed waits", agg["tool_minus_wait_s"],
         f"{agg['tool_calls']['sum'] / n:.1f} tool calls, {agg['actions']['sum'] / n:.1f} actions and "
         f"{agg['screenshots']['sum'] / n:.1f} screenshots per task"),
        ("CLI start-up and shut-down", agg["cli_s"]["sum"], f"mean {_f(agg['cli_s']['mean'])} s per task"),
    ]
    parts.sort(key=lambda p: -(p[1] or 0))
    out = [f"**{name}** — {n} tasks, mean agent time {agg['agent_s']['mean']:.1f} s "
           f"(median {agg['agent_s']['median']:.1f} s):", ""]
    for i, (label, secs, detail) in enumerate(parts, 1):
        out.append(f"{i}. {label}: {secs / n:.1f} s per task, {secs / total:.0%} of agent time ({detail})")
    if agg.get("tool_s_by_tool"):
        top = list(agg["tool_s_by_tool"].items())[:5]
        out.append("- tool time by tool (fixed waits included where they ran): "
                   + ", ".join(f"`{k}` {v / n:.1f} s" for k, v in top) + " per task")
    if agg["after_last_s"]["mean"] is not None:
        out.append(f"- across those, time after the last action (verification and wrap-up): "
                   f"{agg['after_last_s']['mean']:.1f} s per task ({_pct(agg['share']['after_last_s'])}); "
                   f"before the first action: {agg['before_first_s']['mean']:.1f} s")
    if agg["harness_s"]["mean"] is not None:
        out.append(f"- outside the agent, per task: {agg['harness_s']['mean']:.0f} s of harness time "
                   f"(reset, --ready-wait, --settle, evaluation)")
    out.append("")
    return out


def domain_table(summary: dict) -> list[str]:
    lines = ["| domain | tasks | score | agent s mean (median) | turns | model s | s/turn | tool s | "
             "of which fixed waits | screenshots | actions | after last action s | CLI s |",
             "|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
    rows = list(summary["by_domain"].items()) + [("**all**", summary["overall"])]
    for d, a in rows:
        if not a.get("n"):
            continue
        lines.append(
            f"| {d} | {a['n']} | {a['score']:g} | {a['agent_s']['mean']:.1f} ({a['agent_s']['median']:.1f}) | "
            f"{a['turns']['mean']:.1f} | {a['model_s']['mean']:.1f} | {_f(a['model_s_per_turn'], 2)} | "
            f"{a['tool_s']['mean']:.1f} | {a['wait_s']['mean']:.1f} | {a['screenshots']['mean']:.1f} | "
            f"{a['actions']['mean']:.1f} | {_f(a['after_last_s']['mean'])} | {_f(a['cli_s']['mean'])} |")
    lines.append("")
    lines.append("Means per task. model + tool + CLI = agent time; fixed waits are part of tool time; time "
                 "after the last action overlaps model and tool time.")
    lines.append("")
    return lines


def task_table(rows: list[dict]) -> list[str]:
    lines = ["| domain | task | score | agent s | turns | model s | tool s | waits s | shots | actions | "
             "after last s |", "|---|---|---|---|---|---|---|---|---|---|---|"]
    for r in sorted(rows, key=lambda r: (r["domain"], r["id"])):
        lines.append(f"| {r['domain']} | `{r['id'][:8]}` | {_f(r.get('score'), 0)} | {_f(r['agent_s'])} | "
                     f"{r['turns']} | {_f(r['model_s'])} | {_f(r['tool_s'])} | {_f(r['wait_s'])} | "
                     f"{r['screenshots']} | {r['actions']} | {_f(r['after_last_s'])} |")
    lines.append("")
    return lines


def report_md(runs: list[tuple[str, list[dict], dict]]) -> str:
    out = ["# Agent timing", "",
           "Generated by `timing.py` from stored transcripts and step logs; see its docstring for the "
           "definitions. Only tasks that reached evaluation are counted.", "",
           "## Where the time goes", ""]
    for name, _, s in runs:
        out += where_time_goes(name, s["overall"])
    for name, rows, s in runs:
        if not rows:
            out += [f"## `{name}`", "", "No task reached evaluation.", ""]
            continue
        models = sorted({r.get("model") or "?" for r in rows})
        out += [f"## `{name}`", "", f"Model: {', '.join(models)}.", ""]
        out += domain_table(s)
        out += ["<details><summary>Per task</summary>", ""] + task_table(rows) + ["</details>", ""]
    return "\n".join(out)


# --- comparison ----------------------------------------------------------------------------------

def geomean(xs: list[float]) -> float | None:
    xs = [x for x in xs if x and x > 0]
    return math.exp(sum(math.log(x) for x in xs) / len(xs)) if xs else None


def compare(a_name: str, a_rows: list[dict], b_name: str, b_rows: list[dict]) -> dict:
    a = {(r["domain"], r["id"]): r for r in a_rows}
    b = {(r["domain"], r["id"]): r for r in b_rows}
    shared = sorted(set(a) & set(b))
    tasks = []
    for key in shared:
        ra, rb = a[key], b[key]
        tasks.append({
            "domain": key[0], "id": key[1],
            "a_agent_s": ra["agent_s"], "b_agent_s": rb["agent_s"],
            "speedup": round(ra["agent_s"] / rb["agent_s"], 2) if ra["agent_s"] and rb["agent_s"] else None,
            "a_turns": ra["turns"], "b_turns": rb["turns"],
            "a_wait_s": ra["wait_s"], "b_wait_s": rb["wait_s"],
            "a_model_s": ra["model_s"], "b_model_s": rb["model_s"],
            "a_tool_s": ra["tool_s"], "b_tool_s": rb["tool_s"],
            "a_score": ra.get("score"), "b_score": rb.get("score"),
        })

    def side(rows):
        return aggregate(rows) if rows else {"n": 0}
    sa = side([a[k] for k in shared])
    sb = side([b[k] for k in shared])
    overall = {"tasks": len(shared)}
    if shared:
        overall.update({
            "a_agent_s_sum": sa["agent_s"]["sum"], "b_agent_s_sum": sb["agent_s"]["sum"],
            "speedup_total": round(sa["agent_s"]["sum"] / sb["agent_s"]["sum"], 2) if sb["agent_s"]["sum"] else None,
            "speedup_geomean": round(geomean([t["speedup"] for t in tasks if t["speedup"]]) or 0, 2),
            "speedup_median": round(statistics.median([t["speedup"] for t in tasks if t["speedup"]]), 2)
            if any(t["speedup"] for t in tasks) else None,
            "a_score": sa["score"], "b_score": sb["score"],
            "score_regressions": [t["id"] for t in tasks if (t["a_score"] or 0) > (t["b_score"] or 0)],
            "score_gains": [t["id"] for t in tasks if (t["b_score"] or 0) > (t["a_score"] or 0)],
        })
        for k in ("model_s", "tool_s", "wait_s", "cli_s", "after_last_s"):
            overall[f"a_{k}_mean"] = sa[k]["mean"]
            overall[f"b_{k}_mean"] = sb[k]["mean"]
        for k in ("turns", "actions", "screenshots", "waits"):
            overall[f"a_{k}_mean"] = sa[k]["mean"]
            overall[f"b_{k}_mean"] = sb[k]["mean"]
    domains = sorted({t["domain"] for t in tasks})
    by_domain = {}
    for d in domains:
        ts = [t for t in tasks if t["domain"] == d]
        sa_d = sum(t["a_agent_s"] for t in ts)
        sb_d = sum(t["b_agent_s"] for t in ts)
        by_domain[d] = {"tasks": len(ts), "a_agent_s_sum": round(sa_d, 1), "b_agent_s_sum": round(sb_d, 1),
                        "speedup_total": round(sa_d / sb_d, 2) if sb_d else None,
                        "a_score": sum(t["a_score"] or 0 for t in ts), "b_score": sum(t["b_score"] or 0 for t in ts)}
    return {"a": a_name, "b": b_name, "overall": overall, "by_domain": by_domain, "tasks": tasks,
            "only_in_a": [f"{d}/{i}" for d, i in sorted(set(a) - set(b))],
            "only_in_b": [f"{d}/{i}" for d, i in sorted(set(b) - set(a))]}


def compare_md(c: dict) -> str:
    o = c["overall"]
    out = [f"# `{c['a']}` vs `{c['b']}`", "",
           f"{o['tasks']} tasks in both runs (speed-up = A time / B time; > 1 means B is faster).", ""]
    if not o["tasks"]:
        return "\n".join(out + ["No shared tasks.", ""])
    out += [f"- agent time, total: {o['a_agent_s_sum']:.0f} s -> {o['b_agent_s_sum']:.0f} s, "
            f"**{o['speedup_total']}x**; per task geometric mean {o['speedup_geomean']}x, median {o['speedup_median']}x",
            f"- score: {o['a_score']:g} -> {o['b_score']:g}"
            + (f"; regressions: {', '.join('`' + i[:8] + '`' for i in o['score_regressions'])}"
               if o["score_regressions"] else "")
            + (f"; gains: {', '.join('`' + i[:8] + '`' for i in o['score_gains'])}" if o["score_gains"] else ""),
            "", "| per task, mean | A | B |", "|---|---|---|"]
    for k, label in (("turns", "model turns"), ("model_s", "model s"), ("tool_s", "tool s"),
                     ("wait_s", "fixed waits s"), ("cli_s", "CLI s"), ("after_last_s", "after last action s"),
                     ("actions", "actions"), ("screenshots", "screenshots"), ("waits", "wait calls")):
        out.append(f"| {label} | {_f(o.get(f'a_{k}_mean'))} | {_f(o.get(f'b_{k}_mean'))} |")
    out += ["", "| domain | tasks | A s | B s | speed-up | score A | score B |", "|---|---|---|---|---|---|---|"]
    for d, v in c["by_domain"].items():
        out.append(f"| {d} | {v['tasks']} | {v['a_agent_s_sum']:.0f} | {v['b_agent_s_sum']:.0f} | "
                   f"{_f(v['speedup_total'], 2)} | {v['a_score']:g} | {v['b_score']:g} |")
    out += ["", "| domain | task | A s | B s | speed-up | turns A/B | waits s A/B | score A/B |",
            "|---|---|---|---|---|---|---|---|"]
    for t in c["tasks"]:
        out.append(f"| {t['domain']} | `{t['id'][:8]}` | {_f(t['a_agent_s'])} | {_f(t['b_agent_s'])} | "
                   f"{_f(t['speedup'], 2)} | {t['a_turns']}/{t['b_turns']} | {_f(t['a_wait_s'])}/{_f(t['b_wait_s'])} | "
                   f"{_f(t['a_score'], 0)}/{_f(t['b_score'], 0)} |")
    if c["only_in_a"] or c["only_in_b"]:
        out += ["", f"Not compared: {len(c['only_in_a'])} tasks only in A, {len(c['only_in_b'])} only in B."]
    out.append("")
    return "\n".join(out)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("runs", nargs="*", help="run ids under results/ or run directories")
    ap.add_argument("--compare", nargs=2, metavar=("RUN_A", "RUN_B"), help="speed-up of B over A on shared tasks")
    ap.add_argument("--md", help="write the markdown report here (default: print it)")
    ap.add_argument("--json", help="write the numbers here as JSON")
    ap.add_argument("--include-errors", action="store_true", help="also count tasks that did not reach evaluation")
    args = ap.parse_args()

    if args.compare:
        (an, ad), (bn, bd) = [(x, run_dir(x)) for x in args.compare]
        c = compare(ad.name, load_run(ad, args.include_errors), bd.name, load_run(bd, args.include_errors))
        md, data = compare_md(c), c
    elif args.runs:
        runs = []
        for x in args.runs:
            d = run_dir(x)
            rows = load_run(d, args.include_errors)
            runs.append((d.name, rows, summarize(rows)))
        md = report_md(runs)
        data = {name: {**s, "tasks": rows} for name, rows, s in runs}
    else:
        ap.error("pass one or more runs, or --compare RUN_A RUN_B")
    if args.md:
        Path(args.md).parent.mkdir(parents=True, exist_ok=True)
        Path(args.md).write_text(md)
    else:
        print(md)
    if args.json:
        Path(args.json).parent.mkdir(parents=True, exist_ok=True)
        Path(args.json).write_text(json.dumps(data, indent=1) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
