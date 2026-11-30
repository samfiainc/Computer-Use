#!/usr/bin/env python3
"""Measure the latency of a headless Claude Code driver against an instant stub MCP server.

Each run asks the model to call the stub's `click` tool K times, one call per turn (or all at
once with --parallel cells), and records:

  init_s       process spawn -> `system/init` event (CLI boot + MCP connect)
  first_tool_s process spawn (or, for warm sessions, message written) -> first tools/call at the stub
  turns        stub response flushed -> next tools/call received, per turn (seconds)
  wall_s       spawn -> result event
  usage/cost   from the `result` event

    python3 harness.py --list
    python3 harness.py baseline effort_low --reps 5
    python3 harness.py --report            # summarise results/runs.jsonl into a table

Every run is appended to results/runs.jsonl and its raw stream to results/raw/. The ledger of
list-price cost (sum of `total_cost_usd`) is checked before each run against --budget.
"""
from __future__ import annotations

import argparse
import json
import os
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent
RESULTS = HERE / "results"
RUNS = RESULTS / "runs.jsonl"
RAW = RESULTS / "raw"
CLAUDE = os.environ.get("CLAUDE", "claude")

BASE_SYSTEM = (
    "You are operating a computer for its user through the `stub` tools. There is no one to ask: "
    "never ask questions, decide and act. Follow the user's instructions exactly."
)
PAD_PARAGRAPH = (
    "- When an element is visible in the accessibility tree, act on it by its number rather than by "
    "coordinates; coordinates are a fallback for canvases and custom widgets. After each action, check "
    "the observation that comes back before deciding the next step, and do not repeat an action that "
    "already succeeded. Keep the user's data safe: never delete or overwrite anything the task does not "
    "ask you to change.\n"
)


def system_prompt(pad_bytes: int) -> str:
    text = BASE_SYSTEM + "\n\n"
    while len(text) < pad_bytes:
        text += PAD_PARAGRAPH
    return text


def task_prompt(k: int, parallel: bool, offset: int = 0) -> str:
    xs = ", ".join(str(10 * (offset + i + 1)) for i in range(k))
    if parallel:
        return (f"Latency test. Call the `click` tool {k} times, with y = 50 and x = {xs}. Make all {k} "
                "calls together in your first response, as parallel tool calls, with no text. After the "
                "results come back, reply with just: DONE")
    return (f"Latency test. Call the `click` tool {k} times in sequence, with y = 50 and x = {xs} (in that "
            "order). Make exactly one tool call per response and write no text. After the result of the "
            "last call, reply with just: DONE")


# Baseline = the flags bench/osworld/run.py passes (claude_command), minus run-specific values.
def base_args(model: str, sysprompt: str, mcp_config: Path) -> list[str]:
    return [
        "--system-prompt", sysprompt,
        "--model", model,
        "--tools", "",
        "--mcp-config", str(mcp_config),
        "--strict-mcp-config",
        "--allowedTools", "mcp__stub",
        "--permission-mode", "dontAsk",
        "--setting-sources", "",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--max-turns", "40",
        "--output-format", "stream-json", "--verbose",
    ]


# Observability only: per-message stream events let us split a turn into "tool result -> first
# streamed event" and "first event -> tool call complete". Added to every cell except
# baseline_nopartial, which checks that it costs nothing.
PARTIAL = ["--include-partial-messages"]

# Background work a benchmark driver never needs (env vars from code.claude.com/docs/en/env-vars).
QUIET_ENV = {
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",   # updater, telemetry, error reports, flags
    "DISABLE_AUTOUPDATER": "1",
    "DISABLE_TELEMETRY": "1",
    "DISABLE_ERROR_REPORTING": "1",
    "ENABLE_CLAUDEAI_MCP_SERVERS": "false",          # do not fetch claude.ai connectors
    "CLAUDE_CODE_DISABLE_TERMINAL_TITLE": "1",       # also skips session-title generation (Haiku)
    "CLAUDE_CODE_DISABLE_AUTO_MEMORY": "1",
    "CLAUDE_CODE_DISABLE_CLAUDE_MDS": "1",
    "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS": "1",
    "CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING": "1",
    "CLAUDE_CODE_DISABLE_EXPLORE_PLAN_AGENTS": "1",
    "CLAUDE_CODE_DISABLE_CRON": "1",
    "CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY": "1",
}
FAST = ["--settings", '{"fastMode": true}']

# name -> cell config. Keys: model, args (extra CLI args), env, result (text|image), k,
# pad (system prompt bytes), parallel, warm (tasks per warm stream-json process), prespawn (seconds
# a warm process idles before its first task), clean_env, nopartial, delay_ms (stub tool time).
CELLS: dict[str, dict] = {
    "baseline": {},
    "baseline_nopartial": {"nopartial": True},
    "effort_low": {"args": ["--effort", "low"]},
    "effort_medium": {"args": ["--effort", "medium"]},
    "quiet_env": {"env": QUIET_ENV},
    "clean_env": {"clean_env": True},
    "fast": {"args": FAST},
    "pad_4k": {"pad": 4600},
    "pad_20k": {"pad": 20000},
    "parallel": {"parallel": True},
    "warm": {"warm": 5},
    "prespawn": {"warm": 1, "prespawn": 5},
    # The recommendation: clean env + quiet env + a pre-spawned stream-json process per task.
    "best": {"warm": 1, "prespawn": 5, "clean_env": True, "env": QUIET_ENV},
    "best_parallel": {"warm": 1, "prespawn": 5, "clean_env": True, "env": QUIET_ENV, "parallel": True},
    # Undocumented (found in the binary): drops the server-side advisor tool from each request.
    # Do parallel calls overlap when each tool takes 1 s? (GUI actions must not.)
    "parallel_delay": {"parallel": True, "delay_ms": 1000},
    "no_advisor": {"env": {"CLAUDE_CODE_DISABLE_ADVISOR_TOOL": "1"}},
    "image": {"result": "image", "k": 5},
    "image_fast": {"result": "image", "k": 5, "args": FAST},
    "opus": {"model": "opus"},
    "opus_image": {"model": "opus", "result": "image", "k": 5},
}


def driver_env(clean: bool) -> dict:
    """The environment bench/osworld/run.py gives claude: its own minus ANTHROPIC_*, CLAUDE_CODE_*
    and CU_*, plus MAX_MCP_OUTPUT_TOKENS. run.py's live process also carries CLAUDE_EFFORT=medium,
    CLAUDECODE, CLAUDE_AGENT_SDK_VERSION, AI_AGENT, ... from the session that launched it; we pin
    CLAUDE_EFFORT to that value so the baseline matches. clean=True drops all of those too."""
    env = {k: v for k, v in os.environ.items() if not k.startswith(("ANTHROPIC_", "CLAUDE_CODE_", "CU_"))}
    env["MAX_MCP_OUTPUT_TOKENS"] = "40000"
    if clean:
        env = {k: v for k, v in env.items()
               if not k.startswith(("CLAUDE", "AI_AGENT", "T3CODE_", "__CFBundle"))}
    else:
        env["CLAUDE_EFFORT"] = "medium"
    return env


def load_runs() -> list[dict]:
    if not RUNS.exists():
        return []
    return [json.loads(l) for l in RUNS.read_text().splitlines() if l.strip()]


def spent() -> float:
    return sum(r.get("cost") or 0 for r in load_runs())


class Reader(threading.Thread):
    """Collects stdout lines with their arrival time; signals each result event."""

    def __init__(self, stream, raw_file):
        super().__init__(daemon=True)
        self.stream, self.raw = stream, raw_file
        self.events: list[tuple[float, dict]] = []
        self.results = threading.Semaphore(0)

    def run(self):
        for line in self.stream:
            t = time.time()
            try:
                ev = json.loads(line)
            except json.JSONDecodeError:
                continue
            self.events.append((t, ev))
            self.raw.write(json.dumps({"t": t, "ev": ev}) + "\n")
            if ev.get("type") == "result":
                self.results.release()
        self.results.release()


def summarise(cell: str, rep: int, cfg: dict, t0: float, events, calls, stderr_tail: str) -> dict:
    """Turn one task's events (since t0) and stub calls into a run record."""
    init = next((t for t, e in events if e.get("type") == "system" and e.get("subtype") == "init"), None)
    res = next((e for t, e in events if e.get("type") == "result"), {})
    t_res = next((t for t, e in events if e.get("type") == "result"), None)
    msg_starts = [t for t, e in events if e.get("type") == "stream_event"
                  and e.get("event", {}).get("type") == "message_start"]
    tool_events = [t for t, e in events if e.get("type") == "assistant"
                   and any(c.get("type") == "tool_use" for c in e["message"].get("content", []))]
    turns = [round(calls[i + 1]["t_in"] - calls[i]["t_out"], 3) for i in range(len(calls) - 1)]
    # > 0: call i+1 was sent before call i's result came back (the client overlaps calls).
    overlap = [round(calls[i]["t_out"] - calls[i + 1].get("t_arr", calls[i + 1]["t_in"]), 3)
               for i in range(len(calls) - 1)]
    # Per turn: tool result flushed -> first streamed event (message_start), and -> first delta.
    streams = [(t, e["event"].get("type")) for t, e in events if e.get("type") == "stream_event"]
    turn_ttfe, turn_ttft = [], []
    for i in range(len(calls) - 1):
        lo, hi = calls[i]["t_out"], calls[i + 1]["t_in"]
        ms = next((t for t, k in streams if lo < t < hi and k == "message_start"), None)
        cd = next((t for t, k in streams if lo < t < hi and k == "content_block_delta"), None)
        if ms is not None:
            turn_ttfe.append(round(ms - lo, 3))
        if cd is not None:
            turn_ttft.append(round(cd - lo, 3))
    first_delta = next((t for t, k in streams if k == "content_block_delta"), None)
    usage = res.get("usage", {}) or {}
    rl = [e for _, e in events if e.get("type") == "rate_limit_event"]
    return {
        "cell": cell, "rep": rep, "ts": t0,
        "model": cfg.get("model", "fable"),
        "init_s": round(init - t0, 3) if init else None,
        "first_tool_s": round(calls[0]["t_in"] - t0, 3) if calls else None,
        "first_msg_start_s": round(msg_starts[0] - t0, 3) if msg_starts else None,
        "first_tool_event_s": round(tool_events[0] - t0, 3) if tool_events else None,
        "first_delta_s": round(first_delta - t0, 3) if first_delta else None,
        "turns": turns,
        # Last tool result -> result event: a turn whose answer is a ~5-token "DONE".
        "final_turn_s": round(t_res - calls[-1]["t_out"], 3) if calls and t_res else None,
        "turn_ttfe": turn_ttfe,
        "overlap": overlap,
        "turn_ttft": turn_ttft,
        "n_calls": len(calls),
        "wall_s": round(t_res - t0, 3) if t_res else None,
        "num_turns": res.get("num_turns"),
        "is_error": res.get("is_error"),
        "subtype": res.get("subtype"),
        "result_text": (res.get("result") or "")[:200],
        # total_cost_usd is cumulative over a warm session; the per-result delta is in
        # model_usage_since_last_result.
        "cost": (round(sum(m.get("costUSD", 0) for m in res["model_usage_since_last_result"].values()), 7)
                 if res.get("model_usage_since_last_result") else res.get("total_cost_usd")),
        "session_cost": res.get("total_cost_usd"),
        "input_tokens": usage.get("input_tokens"),
        "cache_read": usage.get("cache_read_input_tokens"),
        "cache_creation": usage.get("cache_creation_input_tokens"),
        "output_tokens": usage.get("output_tokens"),
        "thinking_tokens": (usage.get("output_tokens_details") or {}).get("thinking_tokens"),
        "speed": usage.get("speed"),
        "service_tier": usage.get("service_tier"),
        "fast_mode_state": res.get("fast_mode_state"),
        "fast_mode_disabled_reason": res.get("fast_mode_disabled_reason"),
        "models": sorted((res.get("modelUsage") or {}).keys()),
        "ttft_ms": res.get("ttft_ms"),
        "duration_api_ms": res.get("duration_api_ms"),
        "duration_ms": res.get("duration_ms"),
        "rate_limit": rl[-1].get("rate_limit_info") if rl else None,
        "stderr_tail": stderr_tail,
    }


def run_cell(cell: str, cfg: dict, rep: int) -> list[dict]:
    model = cfg.get("model", "fable")
    k = cfg.get("k", 6)
    parallel = cfg.get("parallel", False)
    warm = cfg.get("warm", 0)
    work = Path(tempfile.mkdtemp(prefix="cu-latency-"))
    stub_log = work / "stub.jsonl"
    mcp = work / "mcp.json"
    mcp.write_text(json.dumps({"mcpServers": {"stub": {
        "command": sys.executable, "args": ["-I", str(HERE / "stub_mcp.py")],
        "env": {"STUB_RESULT": cfg.get("result", "text"), "STUB_LOG": str(stub_log),
                "STUB_IMAGE": str(HERE / "screenshot.jpg"), "STUB_DELAY_MS": str(cfg.get("delay_ms", 0))},
    }}}))
    args = [CLAUDE, "-p"]
    if not warm:
        args.append(task_prompt(k, parallel))
    args += base_args(model, system_prompt(cfg.get("pad", 0)), mcp) + cfg.get("args", [])
    if not cfg.get("nopartial"):
        args += PARTIAL
    if warm:
        args += ["--input-format", "stream-json"]
    env = driver_env(cfg.get("clean_env", False))
    env.update(cfg.get("env", {}))
    RAW.mkdir(parents=True, exist_ok=True)
    raw_path = RAW / f"{cell}-{rep}-{uuid.uuid4().hex[:6]}.jsonl"
    stderr_path = work / "stderr.txt"
    records = []
    with open(raw_path, "w") as raw, open(stderr_path, "w") as err:
        t0 = time.time()
        proc = subprocess.Popen(args, cwd=work, env=env, stdin=subprocess.PIPE if warm else subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=err, text=True, bufsize=1)
        reader = Reader(proc.stdout, raw)
        reader.start()
        tasks = warm or 1
        for task in range(tasks):
            t_task = t0
            ev_start = len(reader.events)
            calls_before = len(read_calls(stub_log))
            if warm:
                # An idle gap between tasks, as a driver would have; before the first task, an
                # optional pre-spawn wait (the process boots and connects MCP while "idle").
                time.sleep(1.0 if task else cfg.get("prespawn", 0))
                t_task = time.time()
                proc.stdin.write(json.dumps({"type": "user", "session_id": "",
                                             "message": {"role": "user",
                                                         "content": task_prompt(k, parallel, offset=task * k)},
                                             "parent_tool_use_id": None}) + "\n")
                proc.stdin.flush()
            if not reader.results.acquire(timeout=240):
                proc.kill()
                break
            events = reader.events[ev_start:] if task else reader.events[:]
            calls = read_calls(stub_log)[calls_before:]
            rec = summarise(cell, rep, cfg, t_task, events, calls, "")
            rec["warm_task"] = task if warm else None
            rec["raw"] = str(raw_path.relative_to(HERE))
            records.append(rec)
            if rec["subtype"] is None:
                break
        if warm:
            proc.stdin.close()
        try:
            proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            proc.kill()
    tail = stderr_path.read_text()[-500:]
    for r in records:
        r["stderr_tail"] = tail
    return records


def read_calls(path: Path) -> list[dict]:
    if not path.exists():
        return []
    return [json.loads(l) for l in path.read_text().splitlines() if l.strip()]


def limited(rec: dict) -> bool:
    text = (rec.get("result_text") or "").lower() + (rec.get("stderr_tail") or "").lower()
    rl = rec.get("rate_limit") or {}
    # As in bench/osworld/run.py: "rejected" while overage is allowed and in use is not a refusal.
    return (rec.get("subtype") != "success" and ("usage limit" in text or "limit reached" in text)
            or (rl.get("status") == "rejected" and not rl.get("isUsingOverage")))


def pct(xs, p):
    xs = sorted(xs)
    if not xs:
        return None
    i = min(len(xs) - 1, max(0, round(p / 100 * (len(xs) - 1))))
    return xs[i]


def report(cells: list[str] | None = None) -> str:
    runs = load_runs()
    order = []
    for r in runs:
        if r["cell"] not in order:
            order.append(r["cell"])
    if cells:
        order = [c for c in order if c in cells]
    lines = ["| cell | runs | init s | first tool s (med / p90) | turn s (med / p90, n) | "
             "turn: wait for 1st stream event s (med) | wall s (med) | out tok / call | cost / run $ | speed |",
             "|---|---|---|---|---|---|---|---|---|---|"]
    for c in order:
        rs = [r for r in runs if r["cell"] == c and r.get("subtype") == "success"]
        if not rs:
            continue
        cold = [r for r in rs if not r.get("warm_task")]
        warm = [r for r in rs if r.get("warm_task")]
        turns = [t for r in rs for t in r["turns"]]
        ttfe = [t for r in rs for t in r.get("turn_ttfe", [])]
        inits = [r["init_s"] for r in cold if r.get("init_s") is not None]
        firsts = [r["first_tool_s"] for r in cold if r.get("first_tool_s") is not None]
        med = lambda xs, f="{:.2f}": f.format(statistics.median(xs)) if xs else "-"
        first = f"{med(firsts)} / {pct(firsts, 90):.2f}" if firsts else "-"
        label = c
        if warm:
            wf = [r["first_tool_s"] for r in warm if r.get("first_tool_s") is not None]
            label = f"{c} (cold / warm tasks)"
            first = f"cold {med(firsts)} / warm {med(wf)} (p90 {pct(wf, 90):.2f}, n {len(wf)})"
        tturn = f"{med(turns)} / {pct(turns, 90):.2f}, {len(turns)}" if turns else "-"
        calls = sum(r["n_calls"] for r in rs) or 1
        lines.append("| {} | {} | {} | {} | {} | {} | {} | {:.0f} | {:.4f} | {} |".format(
            label, len(cold) if not warm else f"{len(cold)}+{len(warm)}", med(inits), first, tturn, med(ttfe),
            med([r["wall_s"] for r in rs if r.get("wall_s")]),
            sum(r["output_tokens"] or 0 for r in rs) / calls,
            statistics.mean(r["cost"] or 0 for r in rs),
            ",".join(sorted({str(r.get("speed")) for r in rs}))))
    lines.append("")
    lines.append(f"Total list-price cost recorded: ${spent():.2f} over {len(runs)} runs.")
    return "\n".join(lines)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cells", nargs="*")
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--budget", type=float, default=8.0)
    ap.add_argument("--list", action="store_true")
    ap.add_argument("--report", action="store_true")
    ap.add_argument("--cell-json", help="define/override a cell: NAME=JSON")
    a = ap.parse_args()
    if a.cell_json:
        name, js = a.cell_json.split("=", 1)
        CELLS[name] = json.loads(js)
    if a.list:
        for k, v in CELLS.items():
            print(k, json.dumps(v))
        return
    if a.report:
        print(report(a.cells or None))
        return
    RESULTS.mkdir(exist_ok=True)
    for rep in range(a.reps):
        for cell in a.cells:   # interleave cells so drift in server load spreads across them
            if spent() >= a.budget:
                sys.exit(f"budget reached: ${spent():.2f}")
            recs = run_cell(cell, CELLS[cell], rep)
            with open(RUNS, "a") as f:
                for r in recs:
                    f.write(json.dumps(r) + "\n")
            for r in recs:
                print(f"{cell} rep{rep} task{r.get('warm_task')}: init {r['init_s']} first {r['first_tool_s']} "
                      f"turns {r['turns']} calls {r['n_calls']} cost {r['cost']} speed {r['speed']} "
                      f"{r['subtype']} | spent ${spent():.2f}", flush=True)
                if limited(r):
                    sys.exit("usage limit reported; stopping")
            if not recs or recs[-1]["subtype"] != "success":
                print("run failed:", recs[-1]["stderr_tail"] if recs else "no records", file=sys.stderr)


if __name__ == "__main__":
    main()
