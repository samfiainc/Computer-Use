#!/usr/bin/env python3
"""Run OSWorld tasks with a headless Claude Code session as the agent.

For each task: OSWorld's own `DesktopEnv` reverts the guest and runs the task's setup; one
`claude -p` session is started whose only tools are the `cu-osworld-mcp` server for that guest;
when it ends, OSWorld's own evaluator scores the guest. Scoring code is never touched.

    .venv/bin/python run.py --run-id pilot --tasks tasks/pilot30.json
    .venv/bin/python run.py --run-id pilot --tasks tasks/pilot30.json            # resumes
    .venv/bin/python run.py --run-id smoke --task os/94d95f96-9699-4208-98ba-3c3119edf9c2
    .venv/bin/python run.py --run-id fast --tasks tasks/speed20.json --profile fast \
        --mcp-bin ../../target/fast/release/cu-osworld-mcp --vnc 127.0.0.1:27900

`--profile fast` uses system_prompt_fast.md and, when it exists, the claude CLI arguments and
environment in ../latency/recommended.json (override with --claude-config). Without the new
flags the runner behaves exactly as before.

Results go to results/<run-id>/: summary.json, summary.md, and tasks/<domain>/<id>/ with
result.json, steps.jsonl (small, committed) plus transcript.jsonl and screenshots/ (ignored).
"""
from __future__ import annotations

import argparse
import contextlib
import base64
import datetime as dt
import json
import logging
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import requests

HERE = Path(__file__).resolve().parent
OSWORLD = HERE / "vendor" / "OSWorld"
REPO = HERE.parent.parent
MCP_BIN = REPO / "target" / "cu-osworld" / "release" / "cu-osworld-mcp"
CLAUDE = shutil.which("claude") or "/opt/homebrew/bin/claude"
EXAMPLES = OSWORLD / "evaluation_examples"
PROFILES = {"default": "system_prompt.md", "v4": "system_prompt_v4.md", "fast": "system_prompt_fast.md",
            # baseline: only the Anthropic-style screenshot-and-pixels `computer` tool
            "computer": "system_prompt_computer.md"}
RECOMMENDED_CLAUDE_CONFIG = REPO / "bench" / "latency" / "recommended.json"
# Extra claude arguments that would loosen the session's isolation or break the transcript parser.
LOCKED_CLAUDE_ARGS = {
    "-p", "--print", "--tools", "--allowedTools", "--allowed-tools", "--disallowedTools", "--disallowed-tools",
    "--mcp-config", "--strict-mcp-config", "--permission-mode", "--setting-sources", "--model",
    "--dangerously-skip-permissions", "--allow-dangerously-skip-permissions", "--add-dir", "--system-prompt",
    "--system-prompt-file", "--append-system-prompt", "--append-system-prompt-file", "--output-format",
    "--input-format", "--plugin-dir", "--agents", "--resume", "--continue", "-c", "-r", "--max-turns",
}
LOCKED_CLAUDE_ENV = ("ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "CLAUDE_CONFIG_DIR")
# `--settings` from a config file may only carry these keys (no permissions, hooks, env, servers).
ALLOWED_SETTINGS_KEYS = {"fastMode", "alwaysThinkingEnabled", "effortLevel"}

sys.path.insert(0, str(HERE))
sys.path.insert(0, str(OSWORLD))

log = logging.getLogger("cu-osworld.run")

RESULT_RE = re.compile(r"^\s*RESULT:\s*(DONE|FAIL)\s*$", re.MULTILINE)
# How Claude Code words a subscription / rate limit in its result text.
LIMIT_RE = re.compile(r"(usage limit|rate limit|limit reached|hit your limit|overloaded|429)", re.IGNORECASE)


class UsageGuard(Exception):
    """Raised to stop the run before it eats into the owner's subscription headroom."""


def load_task(domain: str, task_id: str) -> dict:
    with open(EXAMPLES / "examples" / domain / f"{task_id}.json", encoding="utf-8") as f:
        return json.load(f)


def make_env(args):
    """OSWorld's DesktopEnv on the QEMU guest.

    DesktopEnv only knows its built-in provider names, so the factory is patched to hand back the
    QEMU provider under the name `docker` (the built-in whose contract matches: the provider
    returns `host:server:chromium:vnc:vlc`, and the environment is reverted only once used).
    """
    os.chdir(OSWORLD)  # desktop_env reads evaluation_examples/settings/... relative to the cwd
    import desktop_env.desktop_env as de
    import qemu_vm

    de.create_vm_manager_and_provider = lambda name, region, use_proxy=False: (
        qemu_vm.QemuVMManager(), qemu_vm.QemuProvider(region))
    env = de.DesktopEnv(
        provider_name="docker",
        path_to_vm=str(qemu_vm.OVERLAY),
        action_space="pyautogui",
        cache_dir=str(args.cache_dir),
        screen_size=(1920, 1080),
        headless=True,
        require_a11y_tree=False,   # the agent reads the tree itself, through the MCP server
        os_type="Ubuntu",
        enable_proxy=False,
        client_password="password",
        recording_update="off",    # do not install anything into the guest's control server
    )
    # A guest that was started before this run may hold a previous task's state.
    env.is_environment_used = True
    return env, qemu_vm


def build_system_prompt(max_steps: int, profile: str = "default") -> str:
    return (HERE / PROFILES[profile]).read_text(encoding="utf-8").replace("{max_steps}", str(max_steps))


def load_claude_config(path: Path | None) -> dict:
    """Extra `claude` CLI arguments and environment from a JSON file.

    Accepts `{"args": [...], "env": {...}}` (also `extra_args` / `claude_args` / `cli_args` for the
    list). Arguments that would loosen the session's isolation or change the output format, and
    credentials or endpoints in `env`, are refused.
    """
    if path is None:
        return {"args": [], "env": {}}
    data = json.loads(Path(path).read_text())
    args = next((data[k] for k in ("args", "extra_args", "claude_args", "cli_args") if k in data), [])
    env = data.get("env") or {}
    if not isinstance(args, list) or not all(isinstance(a, str) for a in args):
        raise ValueError(f"{path}: the argument list must be a list of strings")
    if not isinstance(env, dict):
        raise ValueError(f"{path}: env must be an object")
    for i, a in enumerate(args):
        flag, _, inline = a.partition("=")
        if flag in LOCKED_CLAUDE_ARGS:
            raise ValueError(f"{path}: {a!r} is set by the runner (the model by run.py --model) "
                             "and may not be overridden")
        if flag == "--settings":
            value = inline or (args[i + 1] if i + 1 < len(args) else "")
            try:
                keys = set(json.loads(value))
            except (ValueError, TypeError):
                raise ValueError(f"{path}: --settings must be followed by inline JSON, got {value!r}") from None
            if keys - ALLOWED_SETTINGS_KEYS:
                raise ValueError(f"{path}: --settings may only set {sorted(ALLOWED_SETTINGS_KEYS)}, "
                                 f"not {sorted(keys - ALLOWED_SETTINGS_KEYS)}")
    for k in env:
        if k in LOCKED_CLAUDE_ENV:
            raise ValueError(f"{path}: env {k!r} may not be set from a config file")
    return {"args": args, "env": {k: str(v) for k, v in env.items()}}


def claude_command(args, mcp_config: Path, system_prompt: str, instruction: str) -> list[str]:
    return [
        CLAUDE, "-p", instruction,
        "--system-prompt", system_prompt,
        "--model", args.model,
        "--tools", "",                       # no built-in tools at all
        "--mcp-config", str(mcp_config),
        "--strict-mcp-config",               # and no MCP servers but ours
        "--allowedTools", "mcp__guest",
        "--permission-mode", "dontAsk",      # anything not allowed is denied, never prompted
        "--setting-sources", "",             # no user / project / local settings, hooks or plugins
        "--disable-slash-commands",
        "--no-session-persistence",
        "--max-turns", str(args.max_turns),
        "--output-format", "stream-json", "--verbose",
    ] + (["--effort", args.effort] if args.effort else []) + list(getattr(args, "claude_extra", {}).get("args", []))


def mcp_config(args, qemu_vm, step_log: Path) -> dict:
    return {"mcpServers": {"guest": {
        "command": str(getattr(args, "mcp_bin", None) or MCP_BIN),
        "args": ["--url", qemu_vm.server_url()],
        "env": ({"CU_OSWORLD_VNC": args.vnc} if getattr(args, "vnc", None) else {}) | {
            "CU_OSWORLD_MAX_STEPS": str(args.max_steps),
            "CU_OSWORLD_STEP_LOG": str(step_log),
            "CU_MCP_OBSERVE": args.observe,
            "CU_MCP_MAX_DIMENSION": str(args.max_dimension),
            "CU_MCP_TREE_TOKENS": str(args.tree_tokens),
            "CU_MCP_SETTLE_MS": "1500",
            "CU_MCP_DENY": "find_text",      # there is no OCR backend for the guest
            "CU_MCP_OPEN_URL_SCHEMES": "http,https,file",
            "CU_MCP_LOG": "warning",
        } | ({"CU_MCP_PROFILE": "computer"} if getattr(args, "profile", "default") == "computer" else {}),
    }}}


def save_images(event: dict, shots: Path, counter: list[int]) -> None:
    """Move base64 images out of a transcript event into files; leave a reference behind."""
    def walk(node):
        if isinstance(node, dict):
            src = node.get("source")
            if node.get("type") == "image" and isinstance(src, dict) and src.get("type") == "base64":
                counter[0] += 1
                ext = "png" if "png" in src.get("media_type", "") else "jpg"
                name = f"{counter[0]:04d}.{ext}"
                (shots / name).write_bytes(base64.b64decode(src["data"]))
                node["source"] = {"type": "file", "path": f"screenshots/{name}"}
            elif node.get("type") == "image" and isinstance(node.get("data"), str):
                counter[0] += 1
                name = f"{counter[0]:04d}.jpg"
                (shots / name).write_bytes(base64.b64decode(node["data"]))
                node["data"] = f"screenshots/{name}"
            else:
                for v in node.values():
                    walk(v)
        elif isinstance(node, list):
            for v in node:
                walk(v)
    walk(event)


def run_agent(args, qemu_vm, task_dir: Path, instruction: str) -> dict:
    """One Claude Code session. Returns what it said and what it cost."""
    step_log = task_dir / "steps.jsonl"
    step_log.unlink(missing_ok=True)
    shots = task_dir / "screenshots"
    shots.mkdir(exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="cu-osworld-agent-"))   # empty cwd: nothing to read
    config = work / "mcp.json"
    config.write_text(json.dumps(mcp_config(args, qemu_vm, step_log)))
    cmd = claude_command(args, config, build_system_prompt(args.max_steps, args.profile), instruction)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("ANTHROPIC_", "CLAUDE_CODE_", "CU_"))}
    env["MAX_MCP_OUTPUT_TOKENS"] = "40000"
    env.update(getattr(args, "claude_extra", {}).get("env", {}))

    out = {"marker": None, "final_text": "", "tool_calls": 0, "turns": 0, "model": None, "tools": [],
           "usage": {}, "cost_usd": None, "is_error": False, "terminal_reason": None, "limit_hit": False,
           "rate_limit": None, "timed_out": False, "denials": 0, "tool_errors": 0}
    counter = [0]
    t0 = time.time()
    with open(task_dir / "transcript.jsonl", "w", encoding="utf-8") as transcript:
        proc = subprocess.Popen(cmd, cwd=work, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                stderr=open(task_dir / "claude.stderr", "w"), text=True,
                                start_new_session=True)

        def on_alarm(signum, frame):
            out["timed_out"] = True
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        signal.signal(signal.SIGALRM, on_alarm)
        signal.alarm(int(args.timeout))
        try:
            for line in proc.stdout:
                try:
                    event = json.loads(line)
                except json.JSONDecodeError:
                    continue
                kind = event.get("type")
                if kind == "system" and event.get("subtype") == "init":
                    out["model"] = event.get("model")
                    out["tools"] = event.get("tools", [])
                    out["mcp_servers"] = event.get("mcp_servers", [])
                elif kind == "assistant":
                    out["turns"] += 1
                    for block in event.get("message", {}).get("content", []):
                        if block.get("type") == "tool_use":
                            out["tool_calls"] += 1
                        elif block.get("type") == "text":
                            out["final_text"] = block.get("text", "")
                elif kind == "user":
                    content = event.get("message", {}).get("content", [])
                    for block in content if isinstance(content, list) else []:
                        if block.get("type") == "tool_result" and block.get("is_error"):
                            out["tool_errors"] += 1
                elif kind == "rate_limit_event":
                    out["rate_limit"] = event.get("rate_limit_info")
                elif kind == "result":
                    out["final_text"] = event.get("result") or out["final_text"]
                    out["usage"] = event.get("usage", {})
                    out["model_usage"] = event.get("modelUsage", {})
                    out["cost_usd"] = event.get("total_cost_usd")
                    out["is_error"] = bool(event.get("is_error"))
                    out["terminal_reason"] = event.get("terminal_reason") or event.get("subtype")
                    out["denials"] = len(event.get("permission_denials", []))
                    out["api_error_status"] = event.get("api_error_status")
                save_images(event, shots, counter)
                transcript.write(json.dumps(event) + "\n")
        except BaseException:
            # Interrupted: the session is in its own process group and would outlive us.
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            raise
        finally:
            signal.alarm(0)
            try:
                proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGKILL)
    shutil.rmtree(work, ignore_errors=True)
    out["agent_seconds"] = round(time.time() - t0, 1)
    markers = RESULT_RE.findall(out["final_text"] or "")
    out["marker"] = markers[-1] if markers else None
    rl = out["rate_limit"] or {}
    out["limit_hit"] = bool(
        (out["is_error"] and (out.get("api_error_status") == 429 or LIMIT_RE.search(out["final_text"] or "")))
        # "rejected" on a window whose overage is allowed and in use is not a refusal: the session
        # ran, billed as extra usage (the caller decides whether that is acceptable).
        or (rl.get("status") == "rejected" and not rl.get("isUsingOverage")))
    return out


def read_steps(task_dir: Path) -> tuple[int, int]:
    """(counted actions, actions refused for the budget) from the MCP server's step log."""
    counted = refused = 0
    try:
        for line in (task_dir / "steps.jsonl").read_text().splitlines():
            rec = json.loads(line)
            counted += bool(rec.get("counted"))
            refused += (not rec.get("counted")) and (not rec.get("ok")) and "wait" not in rec.get("action", "")
    except FileNotFoundError:
        pass
    return counted, refused


def check_usage(args, agent: dict) -> None:
    """Stop before the run costs the owner money or their week: any rate-limit window the session
    reported (the all-model 7-day window, a model-specific one) at or over the guard, or overage."""
    rl = agent.get("rate_limit") or {}
    if rl.get("isUsingOverage") and not args.allow_overage:
        raise UsageGuard("the subscription is now billing overage; stopping (pass --allow-overage to continue)")
    for name, window in (rl.get("unifiedWindows") or {}).items():
        used = window.get("utilization")
        if used is not None and used >= args.max_utilization:
            raise UsageGuard(f"rate-limit window {name!r} is at {used:.0%}, at or over the "
                             f"--max-utilization guard of {args.max_utilization:.0%}; stopping")


def probe_usage(args) -> dict:
    """A one-word session with the run's model, to read the account's rate-limit windows."""
    work = Path(tempfile.mkdtemp(prefix="cu-osworld-probe-"))
    (work / "mcp.json").write_text('{"mcpServers":{}}')
    cmd = [CLAUDE, "-p", "Reply with the single word: ok", "--system-prompt", "You answer in one word.",
           "--model", args.model, "--tools", "", "--mcp-config", str(work / "mcp.json"), "--strict-mcp-config",
           "--permission-mode", "dontAsk", "--setting-sources", "", "--disable-slash-commands",
           "--no-session-persistence", "--output-format", "stream-json", "--verbose"]
    info: dict = {}
    try:
        done = subprocess.run(cmd, cwd=work, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120)
        for line in done.stdout.splitlines():
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            if event.get("type") == "system" and event.get("subtype") == "init":
                info["model"] = event.get("model")
            elif event.get("type") == "rate_limit_event":
                info["rate_limit"] = event.get("rate_limit_info")
    finally:
        shutil.rmtree(work, ignore_errors=True)
    return info


def wait_for_limit(agent: dict) -> None:
    rl = agent.get("rate_limit") or {}
    reset = rl.get("resetsAt")
    pause = 600.0
    if reset:
        pause = min(max(reset - time.time() + 30, 60), 6 * 3600)
    log.warning("Claude reported a usage/rate limit; sleeping %.0f min before retrying this task", pause / 60)
    time.sleep(pause)


def run_task(args, env, qemu_vm, run_dir: Path, domain: str, task_id: str) -> dict:
    task_dir = run_dir / "tasks" / domain / task_id
    task_dir.mkdir(parents=True, exist_ok=True)
    task = load_task(domain, task_id)
    result = {"domain": domain, "id": task_id, "instruction": task["instruction"],
              "infeasible_by_design": task["evaluator"]["func"] == "infeasible",
              "needs_proxy": bool(task.get("proxy")), "started_at": dt.datetime.now().isoformat(timespec="seconds"),
              "max_steps": args.max_steps, "status": "error"}
    t0 = time.time()
    while True:
        try:
            env.is_environment_used = True          # always start from the snapshot
            try:
                env.reset(task_config=task)
            except BaseException:
                # OSWorld caches setup downloads by name and reuses whatever is there; a download
                # cut short (Ctrl-C, a crash) would otherwise be served truncated to later runs.
                shutil.rmtree(Path(args.cache_dir) / task_id, ignore_errors=True)
                raise
            result["reset_seconds"] = round(time.time() - t0, 1)
            time.sleep(args.ready_wait)             # let the apps the setup launched come up
            (task_dir / "initial.png").write_bytes(env.controller.get_screenshot() or b"")
            agent = run_agent(args, qemu_vm, task_dir, task["instruction"])
        except Exception as e:  # noqa: BLE001 - recorded; a broken task must not end the run
            log.exception("task %s/%s failed before evaluation", domain, task_id)
            result["error"] = f"{type(e).__name__}: {e}"
            return result
        if agent["limit_hit"]:
            check_usage(args, agent)
            if args.stop_on_limit:
                raise UsageGuard("Claude reported a usage limit for this model; stopping (--stop-on-limit)")
            wait_for_limit(agent)
            t0 = time.time()
            continue
        break

    steps, refused = read_steps(task_dir)
    result.update({
        "marker": agent["marker"], "steps": steps, "steps_refused_over_budget": refused,
        "tool_calls": agent["tool_calls"], "turns": agent["turns"], "model": agent["model"],
        "agent_seconds": agent["agent_seconds"], "timed_out": agent["timed_out"],
        "terminal_reason": agent["terminal_reason"], "agent_error": agent["is_error"],
        "tool_errors": agent["tool_errors"], "permission_denials": agent["denials"],
        "usage": agent["usage"], "cost_usd": agent["cost_usd"], "agent_tools": agent["tools"],
        "final_text": (agent["final_text"] or "")[-2000:],
    })
    # The session must have had our tools and nothing else.
    foreign = [t for t in agent["tools"] if not t.startswith("mcp__guest__")]
    if foreign or not agent["tools"]:
        result["error"] = f"agent session had unexpected tools: {foreign or 'none at all'}"
        return result
    try:
        # OSWorld's convention: the agent's last action is DONE or FAIL; infeasible tasks are
        # scored on FAIL. No marker (timeout, budget, crash) means neither.
        if agent["marker"] in ("DONE", "FAIL"):
            env.step(agent["marker"], pause=0)
        time.sleep(args.settle)                     # the standard wait before evaluation
        (task_dir / "final.png").write_bytes(env.controller.get_screenshot() or b"")
        t1 = time.time()
        with fair_postconfig(env, result):
            for attempt in (1, 2):
                try:
                    result["score"] = float(env.evaluate())
                    break
                except RuntimeError as e:
                    # OSWorld raises this when its pre-evaluation steps could not start. Nothing
                    # has run yet, so one retry is safe.
                    if "Postconfig setup failed" not in str(e) or attempt == 2:
                        raise
                    log.warning("evaluation could not start (%s); retrying once in 30 s", e)
                    result["evaluate_retried"] = True
                    time.sleep(30)
        result["evaluate_seconds"] = round(time.time() - t1, 1)
        result["status"] = "completed"
    except Exception as e:  # noqa: BLE001
        log.exception("evaluation of %s/%s raised", domain, task_id)
        result["error"] = f"evaluation raised {type(e).__name__}: {e}"
    result["wall_seconds"] = round(time.time() - t0, 1)
    result["_guard"] = agent.get("rate_limit")
    return result



@contextlib.contextmanager
def fair_postconfig(env, result: dict):
    """Run OSWorld's pre-evaluation steps without two artefacts of this setup.

    1. Before any step, OSWorld probes the guest's `/terminal` endpoint, which walks every
       application over AT-SPI. An application that has stopped answering AT-SPI (seen with
       LibreOffice in Notes view and after pasting a chart) makes the probe fail for minutes and
       the task goes unscored although the control server is fine. We probe ourselves; when the
       probe stays dead but the server answers `/platform`, the steps run anyway and the result
       is marked `probe_bypassed`.
    2. Steps such as `killall gnome-terminal-server` return before their effect is on disk (bash
       writes its history on SIGHUP); the checks that follow read it immediately. A short pause
       after the steps removes the race.
    """
    ctrl = env.setup_controller
    original = ctrl.setup

    def probe(path: str, tries: int, timeout: float) -> bool:
        for _ in range(tries):
            try:
                requests.get(ctrl.http_server + path, timeout=timeout).raise_for_status()
                return True
            except requests.exceptions.RequestException:
                time.sleep(3)
        return False

    def setup(config, use_proxy=False):
        if not config:
            return original(config, use_proxy)
        if probe("/terminal", 6, 20):
            ok = original(config, use_proxy)
        elif probe("/platform", 3, 10):
            log.warning("guest /terminal is not answering; running the postconfig steps without it")
            result["probe_bypassed"] = True
            ctrl.use_proxy = use_proxy
            for i, cfg in enumerate(config):
                if getattr(ctrl, "_{:}_setup".format(cfg["type"]))(**cfg["parameters"]) is False:
                    raise RuntimeError(f"postconfig step {i + 1} returned False")
            ok = True
        else:
            return False
        time.sleep(2.0)
        return ok

    ctrl.setup = setup
    try:
        yield
    finally:
        ctrl.setup = original


def summarize(run_dir: Path, meta: dict) -> dict:
    rows = []
    for f in sorted((run_dir / "tasks").glob("*/*/result.json")):
        rows.append(json.loads(f.read_text()))
    done = [r for r in rows if r.get("status") == "completed"]
    by_domain: dict[str, dict] = {}
    for r in done:
        d = by_domain.setdefault(r["domain"], {"n": 0, "score": 0.0})
        d["n"] += 1
        d["score"] += r["score"]
    tok = lambda r, k: (r.get("usage") or {}).get(k, 0) or 0  # noqa: E731
    summary = {
        **meta,
        "tasks_completed": len(done), "tasks_errored": len(rows) - len(done),
        "score_sum": round(sum(r["score"] for r in done), 4),
        "success_rate": round(sum(r["score"] for r in done) / len(done), 4) if done else None,
        "by_domain": {k: {"n": v["n"], "score": round(v["score"], 4)} for k, v in sorted(by_domain.items())},
        "mean_steps": round(sum(r["steps"] for r in done) / len(done), 1) if done else None,
        "mean_agent_seconds": round(sum(r["agent_seconds"] for r in done) / len(done), 1) if done else None,
        "mean_wall_seconds": round(sum(r.get("wall_seconds", 0) for r in done) / len(done), 1) if done else None,
        "total_cost_usd_list_price": round(sum(r.get("cost_usd") or 0 for r in done), 2),
        "tokens": {k: sum(tok(r, k) for r in done) for k in
                   ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens")},
        "models": sorted({r.get("model") for r in done if r.get("model")}),
        "tasks": [{k: r.get(k) for k in ("domain", "id", "score", "marker", "steps", "tool_calls", "turns",
                                           "agent_seconds", "wall_seconds", "cost_usd", "timed_out",
                                           "infeasible_by_design", "status", "error")} for r in rows],
    }
    (run_dir / "summary.json").write_text(json.dumps(summary, indent=1) + "\n")
    lines = [f"# Run `{meta['run_id']}`", "",
             f"- model: {', '.join(summary['models']) or 'n/a'}; step budget {meta['max_steps']}; "
             f"observation: accessibility tree + screenshots",
             f"- OSWorld revision: `{meta['osworld_revision']}`",
             f"- completed {len(done)} tasks, score {summary['score_sum']} "
             f"({(summary['success_rate'] or 0):.1%}); {summary['tasks_errored']} errored", "",
             "| domain | id | score | result | steps | tool calls | agent s | list-price $ |", "|---|---|---|---|---|---|---|---|"]
    for r in rows:
        lines.append(f"| {r['domain']} | `{r['id'][:8]}` | {r.get('score', '—')} | {r.get('marker') or '—'}"
                     f"{' (timeout)' if r.get('timed_out') else ''} | {r.get('steps', '—')} | "
                     f"{r.get('tool_calls', '—')} | {r.get('agent_seconds', '—')} | "
                     f"{(r.get('cost_usd') or 0):.2f} |")
    (run_dir / "summary.md").write_text("\n".join(lines) + "\n")
    return summary


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--run-id", required=True)
    ap.add_argument("--tasks", help="JSON file {domain: [task ids]} (e.g. OSWorld's test_nogdrive.json)")
    ap.add_argument("--task", action="append", default=[], help="domain/task-id; repeatable")
    ap.add_argument("--model", default="fable", help="Claude Code model alias or id (default: fable)")
    ap.add_argument("--effort", default=None, help="Claude Code effort level (default: the CLI's)")
    ap.add_argument("--max-steps", type=int, default=100, help="executed GUI actions per task (default 100)")
    ap.add_argument("--max-turns", type=int, default=200, help="model turns per task (default 200)")
    ap.add_argument("--timeout", type=float, default=2400, help="agent wall-clock seconds per task")
    ap.add_argument("--ready-wait", type=float, default=30, help="seconds between setup and the agent")
    ap.add_argument("--settle", type=float, default=20, help="seconds between the agent and evaluation")
    ap.add_argument("--observe", default="diff", choices=["none", "tree", "diff", "screenshot"])
    ap.add_argument("--max-dimension", type=int, default=1568, help="longest screenshot edge shown to the model")
    ap.add_argument("--tree-tokens", type=int, default=6000)
    ap.add_argument("--max-utilization", type=float, default=0.90,
                    help="stop when any of the subscription's rate-limit windows reaches this fraction")
    ap.add_argument("--allow-overage", action="store_true", help="keep going when usage is billed as overage")
    ap.add_argument("--stop-on-limit", action="store_true",
                    help="stop the run when Claude reports a usage limit, instead of sleeping until it resets")
    ap.add_argument("--max-cost", type=float, default=None,
                    help="stop when this run's summed list-price cost (USD) reaches this amount")
    ap.add_argument("--rerun", action="store_true", help="run tasks again even if they have a result")
    ap.add_argument("--retry-errors", action="store_true", help="run tasks again whose result is an error")
    ap.add_argument("--keep-vm", action="store_true", help="leave the guest running at the end")
    ap.add_argument("--profile", choices=sorted(PROFILES), default="default",
                    help="default: system_prompt.md, as before; fast: system_prompt_fast.md plus the claude "
                         "flags in --claude-config (default ../latency/recommended.json when it exists)")
    ap.add_argument("--mcp-bin", type=Path, default=None,
                    help=f"the cu-osworld-mcp binary to give the agent (default {MCP_BIN.relative_to(REPO)})")
    ap.add_argument("--vnc", metavar="HOST:PORT",
                    help="pass CU_OSWORLD_VNC=HOST:PORT to the MCP server (the guest's QEMU VNC display)")
    ap.add_argument("--claude-config", metavar="FILE",
                    help="JSON {\"args\": [...], \"env\": {...}} of extra claude CLI arguments and environment; "
                         "'none' for nothing (the fast profile's default is ../latency/recommended.json if present)")
    ap.add_argument("--cache-dir", type=Path, default=Path(os.environ.get("CU_OSWORLD_CACHE_DIR") or HERE / "cache"),
                    help="OSWorld's per-task download cache (default $CU_OSWORLD_CACHE_DIR or ./cache); give a "
                         "second VM its own so two runners never share half-written files")
    args = ap.parse_args()
    # make_env changes the working directory; resolve the paths the user gave now.
    args.mcp_bin = args.mcp_bin.expanduser().resolve() if args.mcp_bin else MCP_BIN
    args.cache_dir = args.cache_dir.expanduser().resolve()
    config_path = args.claude_config
    if config_path is None and args.profile == "fast" and RECOMMENDED_CLAUDE_CONFIG.exists():
        config_path = str(RECOMMENDED_CLAUDE_CONFIG)
    if config_path in (None, "none", ""):
        config_path = None
    elif not Path(config_path).exists():
        sys.exit(f"--claude-config {config_path}: no such file")
    try:
        args.claude_extra = load_claude_config(Path(config_path).resolve() if config_path else None)
    except ValueError as e:
        sys.exit(str(e))
    args.claude_config = str(Path(config_path).resolve()) if config_path else None

    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(name)s: %(message)s")
    logging.getLogger("desktopenv").setLevel(logging.WARNING)
    if not (HERE / PROFILES[args.profile]).exists():
        sys.exit(f"{HERE / PROFILES[args.profile]} is missing (profile {args.profile})")
    if not args.mcp_bin.exists():
        sys.exit(f"{args.mcp_bin} is missing: CARGO_TARGET_DIR=target/cu-osworld cargo build --release -p cu-osworld")

    todo: list[tuple[str, str]] = []
    if args.tasks:
        for domain, ids in json.loads(Path(args.tasks).read_text()).items():
            todo += [(domain, i) for i in ids]
    todo += [tuple(t.split("/", 1)) for t in args.task]
    if not todo:
        sys.exit("no tasks: pass --tasks FILE or --task domain/id")

    run_dir = HERE / "results" / args.run_id
    (run_dir / "tasks").mkdir(parents=True, exist_ok=True)
    revision = subprocess.run(["git", "-C", str(OSWORLD), "rev-parse", "HEAD"], capture_output=True,
                              text=True).stdout.strip()
    meta = {"run_id": args.run_id, "osworld_revision": revision, "max_steps": args.max_steps,
            "model_flag": args.model, "effort": args.effort, "observe": args.observe,
            "max_dimension": args.max_dimension, "tree_tokens": args.tree_tokens,
            "ready_wait": args.ready_wait, "settle": args.settle, "timeout": args.timeout,
            "claude_code_version": subprocess.run([CLAUDE, "--version"], capture_output=True, text=True).stdout.strip(),
            "guest": "official Ubuntu-arm image under QEMU/HVF (aarch64), 1920x1080"}
    if args.profile != "default" or args.mcp_bin != MCP_BIN or args.vnc or args.claude_config:
        # Recorded only when a new option is in use, so a default run's summary is as before.
        meta.update({"profile": args.profile, "system_prompt": PROFILES[args.profile],
                     "mcp_bin": str(args.mcp_bin), "vnc": args.vnc, "claude_config": args.claude_config,
                     "claude_extra_args": args.claude_extra["args"],
                     "claude_extra_env": sorted(args.claude_extra["env"])})

    probe = probe_usage(args)
    meta["model"] = probe.get("model")
    log.info("model %s; rate-limit windows: %s", probe.get("model"),
             {k: v.get("utilization") for k, v in ((probe.get("rate_limit") or {}).get("unifiedWindows") or {}).items()})
    try:
        check_usage(args, probe)
    except UsageGuard as e:
        sys.exit(f"not starting: {e}")

    env, qemu_vm = make_env(args)
    stopped = None
    spent = 0.0
    for previous in run_dir.glob("tasks/*/*/result.json"):
        try:
            spent += json.loads(previous.read_text()).get("cost_usd") or 0
        except (OSError, ValueError):
            pass
    try:
        for n, (domain, task_id) in enumerate(todo, 1):
            out = run_dir / "tasks" / domain / task_id / "result.json"
            if out.exists() and not args.rerun:
                previous = json.loads(out.read_text())
                if previous.get("status") == "completed" or not args.retry_errors:
                    continue
            log.info("[%d/%d] %s/%s", n, len(todo), domain, task_id)
            result = run_task(args, env, qemu_vm, run_dir, domain, task_id)
            guard = result.pop("_guard", None)
            out.parent.mkdir(parents=True, exist_ok=True)
            out.write_text(json.dumps(result, indent=1) + "\n")
            log.info("    -> score %s, marker %s, %s steps, %.0f s", result.get("score"), result.get("marker"),
                     result.get("steps"), result.get("agent_seconds") or 0)
            summarize(run_dir, meta)
            spent += result.get("cost_usd") or 0
            if args.max_cost is not None and spent >= args.max_cost:
                raise UsageGuard(f"this run has cost ${spent:.2f} at list price, at or over --max-cost {args.max_cost}")
            check_usage(args, {"rate_limit": guard})
    except UsageGuard as e:
        stopped = str(e)
        log.warning("%s", e)
    except KeyboardInterrupt:
        stopped = "interrupted"
    finally:
        if not args.keep_vm:
            try:
                env.close()
            except Exception:  # noqa: BLE001
                log.exception("stopping the guest failed")
    summary = summarize(run_dir, {**meta, "stopped": stopped})
    print(json.dumps({k: summary[k] for k in ("tasks_completed", "tasks_errored", "score_sum", "success_rate",
                                               "by_domain", "stopped")}, indent=1))
    return 3 if stopped else 0


if __name__ == "__main__":
    sys.exit(main())
