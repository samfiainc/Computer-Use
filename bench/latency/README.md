# Headless Claude Code driver latency

Which `claude -p` configuration gets to the first tool call soonest, and which turns a tool result
into the next tool call fastest? We measured this against an MCP server that answers instantly, so
everything we timed is the driver and the model.

Setup: Claude Code 2.1.332, model `fable` (`claude-fable-5-2`), subscription login. Runs were made
on 2026-11-30 while the OSWorld benchmark was running on the same account. 150 runs cost **$6.74
at list price**. The account was in overage, so that amount was actually billed.

## What we found

1. **The client is not where the time goes.** In a `--debug-file` trace, `claude` sends its first
   API request about 330 ms after spawn. Between an MCP result and the next request it spends
   about 20 ms. A TLS round trip to `api.anthropic.com` takes about 25 ms from this machine. The
   rest of each turn is the API.
2. **A single-action turn takes about 1.35 s.** About 1.0 s of that is waiting for the first
   streamed event. The other 0.35 s is streaming the tool call. A turn whose answer is a 5-token
   `DONE` takes only 0.58 s.
   - Each `click` call bills **74 output tokens**. The stream-json `assistant` event shows 24 of
     them, which is where the "~24 tokens" figure came from. The other ~50 are produced before the
     tool block starts streaming. `thinking_tokens` is 0 at every effort level.
3. **Batching actions is the biggest lever.** When the model makes several tool calls in one
   response, each extra action costs **0.47 s instead of 1.35 s**. In the 6-click task, wall time
   to the result drops from 9.45 s to 4.70 s.
   - Claude Code runs each call as soon as its block finishes streaming, in order. It waits for one
     MCP call's result before sending the next call. We checked this with a 1 s tool: the next
     request arrived 5 ms after the previous result. So batched GUI actions never overlap.
4. **Pre-spawning the process saves about 0.35 s per task.** Start a `--input-format stream-json`
   process ahead of time and write the instruction to its stdin when the task starts. Time to first
   tool call drops from 1.78 s to 1.43–1.46 s (median). This is the same saving as reusing one
   warm session (1.46 s), but each task still gets a fresh context.
5. **Fast mode made things slower.** It works in `-p` with `--settings '{"fastMode": true}'`; the
   result reports `usage.speed: "fast"`.
   - It speeds up streaming (0.35 s → 0.11 s per tool call) but waiting for the first event got
     longer (1.00 s → 1.43 s).
   - Net per turn: 1.53 s vs 1.35 s with text results, and 2.04 s vs 1.40 s with a screenshot.
   - It costs 2.2× (text) to 2.9× (image), and it is billed to usage credits, not the
     subscription.
6. **Effort, system prompt size and the environment flags changed little.**
   - All effort levels produced the same 74 output tokens per call. Turn medians were 1.33 s for
     `low` and 1.44 s for `medium`, against 1.35 s for the default.
   - A system prompt of 0.3, 4.6 or 20 kB made no measurable difference: it is cached, and the
     cache is reused across processes.
   - The quiet and clean environments had the lowest per-turn medians (1.27 and 1.29 s against
     1.35 s). This is not a firm result: the baseline itself switches between ~1.27 s and ~1.5 s
     runs, and in the last batch `clean_env` had slow runs too. They are free, so we recommend
     them, but count on no more than about 0.05 s per turn from them.
7. **A screenshot costs money far more than time on Fable.**
   - A ~126 kB 1568×882 JPEG in every tool result adds ~2,000 input tokens per turn. That made
     turns about 0.05 s slower (1.40 s vs 1.35 s median) but cost about $0.02 more per turn (a
     5-turn run cost $0.122 instead of about $0.026).
   - On Opus the same image turns took 3.0 s, against 1.5 s for text.
8. **Opus is slower than Fable here.** Per turn: 1.53 s vs 1.35 s with text, 3.03 s vs 1.40 s
   with images. First tool call: 4.9 s median vs 1.8 s. Opus also produces more output tokens
   (88 per call with text, 114 with images, against 74).

### Comparison with real OSWorld turns

The fable-v3 OSWorld transcripts (24 tasks, 151 messages) show a median of 1.75 s from tool result
to the next assistant event. Each turn there adds a median of ~2,000 new input tokens on top of
~10k cached tokens. Our stub turn with an image adds the same number of tokens and took 1.40 s. We
think the extra ~0.35 s comes from what the model does with real observations. We could not
measure that with a stub.

## Results

Each run asks for K `click` calls, one per turn (K = 6; K = 5 for image cells). "turn" is measured
at the stub, from flushing a result to receiving the next call. "first tool" is measured from
process spawn; for prespawn, best and the warm tasks it is measured from writing the stdin message.
`--include-partial-messages` is on in every cell except `baseline_nopartial`, which shows the flag
costs nothing. The p90 columns pool all turns of all runs.

| cell | what changes vs baseline | runs | first tool s (med / p90) | turn s (med / p90, n) | wait for 1st stream event s | wall s (med) | cost / run $ |
|---|---|---|---|---|---|---|---|
| baseline | run.py flags and env | 20 | 1.78 / 2.15 | 1.35 / 1.58, 100 | 1.00 | 9.45 | 0.032 |
| baseline_nopartial | no `--include-partial-messages` | 5 | 1.71 / 1.86 | 1.37 / 1.59, 25 | – | 9.70 | 0.032 |
| clean_env | also strip `CLAUDE*`, `AI_AGENT`, `T3CODE_*` | 15 | 1.75 / 1.96 | 1.29 / 1.53, 75 | 0.95 | 9.12 | 0.031 |
| quiet_env | + quiet env vars (see recommended.json) | 10 | 1.69 / 1.76 | 1.27 / 1.48, 50 | 0.93 | 8.85 | 0.031 |
| no_advisor | `CLAUDE_CODE_DISABLE_ADVISOR_TOOL=1` (undocumented) | 5 | 1.74 / 2.24 | 1.28 / 1.52, 25 | 0.93 | 8.84 | 0.032 |
| effort_low | `--effort low` | 10 | 1.76 / 1.78 | 1.33 / 1.60, 50 | 0.98 | 9.28 | 0.032 |
| effort_medium | `--effort medium` | 10 | 1.73 / 1.83 | 1.44 / 1.62, 50 | 1.09 | 9.79 | 0.032 |
| fast | `--settings '{"fastMode": true}'` | 5 | 2.24 / 4.41 | 1.53 / 1.85, 25 | 1.43 | 11.96 | 0.070 |
| pad_4k | 4.6 kB system prompt (run.py's size) | 5 | 1.84 / 2.15 | 1.38 / 1.69, 25 | 1.06 | 9.98 | 0.040 |
| pad_20k | 20 kB system prompt | 5 | 1.92 / 2.13 | 1.41 / 1.51, 25 | 1.03 | 9.52 | 0.061 |
| parallel | prompt asks for all 6 calls in one response | 5 | 1.82 / 2.03 | 0.47 / 0.48, 25 ¹ | – | 4.70 | 0.032 |
| parallel_delay | parallel, each call takes 1 s | 2 | 1.99 / 2.15 | 0.01, 10 ² | – | 8.75 | 0.031 |
| prespawn | stream-json process idle 5 s, then the task | 5 | 1.46 / 1.52 | 1.29 / 1.62, 25 | 0.95 | 8.95 | 0.032 |
| warm (cold / 4 later tasks) | 5 tasks in one stream-json session | 3 + 12 | cold 1.75 / warm 1.46 (p90 1.65) | 1.29 / 1.65, 75 | 0.95 | 9.07 | 0.029 |
| **best** | clean + quiet env + prespawn | 5 | **1.43 / 1.52** | 1.29 / 1.50, 25 | 0.94 | 8.77 | 0.031 |
| **best_parallel** | best + parallel prompt | 5 | 1.57 / 1.77 | 0.47 / 0.49, 25 ¹ | – | **4.35** | 0.031 |
| image | each result carries the 126 kB JPEG | 5 | 1.75 / 1.85 | 1.40 / 1.74, 20 | 1.03 | 8.40 | 0.122 |
| image_fast | image + fast mode | 3 | 2.35 / 3.77 | 2.04 / 2.35, 12 | 1.93 | 13.00 | 0.360 |
| opus | `--model opus` | 5 | 4.93 / 6.74 | 1.53 / 2.52, 25 | 1.16 | 15.24 | 0.023 |
| opus_image | opus + image | 3 | 3.69 / 6.06 | 3.03 / 3.65, 12 | 2.68 | 20.99 | 0.097 |

¹ Time between successive calls inside one response. There is no new API request between them;
this is the time to stream the next tool block.
² With 1 s tools, each next call was already generated and was sent 5 ms after the previous
result.

Full per-run data is in `results/runs.jsonl`, the generated table in `results/report.md`, and raw
streams in `results/raw/` (gitignored). The first eight records, tagged `_inheritedenv`, are smoke
runs. They inherited this agent session's environment and are not part of the table.

## Recommendation

**Flags and environment** (also in `recommended.json`):

- Keep run.py's flags unchanged.
- Strip the variables the launching Claude session leaks into the child: `CLAUDECODE`,
  `CLAUDE_AGENT_SDK_VERSION`, `CLAUDE_EFFORT`, `CLAUDE_PID`, `AI_AGENT`, `T3CODE_*`. run.py already
  strips `CLAUDE_CODE_*` and `ANTHROPIC_*`. `CLAUDE_EFFORT` is a variable Claude Code sets for
  hooks and Bash; it does not set the child's effort.
- Add the quiet variables. They stop the Haiku session-title request, the claude.ai connector
  fetch, telemetry, the auto-updater and similar background work. `rate_limit_event`, which run.py
  uses as its usage guard, is still emitted with them (checked in all 20 quiet-env runs).

**Driver: pre-spawn each task's session.** Start the process as soon as the task's MCP config and
system prompt are known, for example at the start of run.py's 30 s `--ready-wait`. Then:

```python
cmd = claude_command(...)                        # as today, minus the positional instruction
cmd += ["--input-format", "stream-json"]
proc = subprocess.Popen(cmd, cwd=work, env=env, stdin=subprocess.PIPE,
                        stdout=subprocess.PIPE, stderr=err, text=True, bufsize=1)
# ... CLI boots and connects the MCP server while the VM settles ...
proc.stdin.write(json.dumps({"type": "user", "session_id": "", "parent_tool_use_id": None,
                             "message": {"role": "user", "content": instruction}}) + "\n")
proc.stdin.flush()
# read stdout as today; after the `result` event:
proc.stdin.close()
```

One catch: the MCP server connects at spawn. The guest server has to be reachable then, and its
per-task env (`CU_OSWORLD_STEP_LOG`) has to be final.

**Prompting:** tell the model it may issue several independent actions in one response, for
example "type the text, then press Enter" or "fill these three fields", and that they run in
order. Each batched action saves ~0.9 s.

- This is a quality trade-off: the model commits to actions without seeing their intermediate
  results. Use it only for predictable sequences.
- The guest server's own `batch` tool gives the same saving. Native parallel tool calls need no
  extra tool.

**Expected saving:**
- About 0.35 s per task from pre-spawning, plus the CLI and MCP start-up that the measurement no
  longer sees. Real MCP servers connect more slowly than the stub's 94 ms.
- At most ~0.05–0.1 s per turn from the environment changes; this is not firmly established.
- ~0.9 s for every action the model batches instead of taking a turn for it.
- For a 10-turn task with no batching that is about 1 s of ~14.5 s of model time (~7%). If 4 of
  the 10 actions get batched it is about 4.5 s (~30%).

**Don't use:**
- Fast mode: slower here, 2–3× the cost, billed to usage credits.
- `--bare` / `CLAUDE_CODE_SIMPLE`: needs an API key and never reads the subscription login.
- `--effort low` for speed: no measured gain, and possible quality loss on hard steps.
- Switching to Opus for speed: it is slower, especially with images.

## Other options we researched (from the docs, code.claude.com/docs)

- **Agent SDK (Python and TypeScript):** it runs the same Claude Code binary, and `ClaudeSDKClient`
  is the same stream-json session. It brings no latency advantage over driving the CLI directly.
  The quickstart sets it up with `ANTHROPIC_API_KEY`, and the overview says third-party products
  may not offer claude.ai login. Not measured.
- **Reusing one warm session across tasks:** it works (`warm` cell), but conversations pile up in
  one context. The docs list no way to clear context in `-p`: `/clear` is not a print-mode command.
  Pre-spawning gives the same start-up saving with a fresh context.
- **Prompt caching:** automatic. On a subscription the main conversation gets a 1 h TTL. We saw the
  system prompt cache reused across processes: the first `pad_20k` run cost $0.144 and later runs
  about $0.04. Keep the system prompt and tool definitions byte-identical across tasks.
  `DISABLE_PROMPT_CACHING*` would only add cost.
- **`--safe-mode`, `--exclude-dynamic-system-prompt-sections`, `--system-prompt-snapshot`:**
  `--exclude-dynamic-system-prompt-sections` is ignored when `--system-prompt` is given.
  Start-up is already ~0.3 s, and pre-spawning hides it. Not measured.
- **Tool search:** already off here. `--tools ""` removes ToolSearch, so all MCP tools load up
  front, which is what we want.
- **`--include-partial-messages`:** no latency cost. It gives per-turn TTFT if you want it, but it
  makes transcripts larger.

## Not measured

- Answer quality under any of these settings, including how well the model batches actions.
- Real MCP servers: connect time and per-call overhead. The guest server's `CU_MCP_SETTLE_MS=1500`
  is outside "tool result in → next tool call out" but is in task wall time; check it separately.
- Behaviour at other times of day. Every cell was run in interleaved order within a few hours of
  one night, so the per-turn baseline drifted between ~1.27 s and ~1.5 s runs.
- Fast mode with large outputs. It may pay off where output, not first-token time, dominates.

## Files

- `stub_mcp.py`: a stdio MCP server, stdlib only. It provides `click` and `screenshot`, returns
  text or an image (`STUB_RESULT`), can add a delay (`STUB_DELAY_MS`), and logs per-call
  timestamps.
- `harness.py`: defines the cells (`--list`), runs them interleaved (`python3 harness.py baseline
  fast --reps 5`), keeps a cost ledger with a `--budget` stop, stops on a real usage-limit refusal,
  and prints the table (`--report`).
- `make_image.py`: draws the synthetic desktop JPEG (`screenshot.jpg`) without touching the real
  screen.
- `recommended.json`: the flags, environment and pre-spawn protocol above, in machine-readable
  form.
