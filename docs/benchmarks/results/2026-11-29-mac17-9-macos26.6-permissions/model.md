## End-to-end step model (calculator)

> **A model, not a measurement.** It combines measured primitive latencies, the settle *simulation* and stated model-latency assumptions. Every input below says where it comes from. Rows for other stacks are their published numbers, **not measured by us**, taken on other machines (often VMs) and tasks: context, not a like-for-like comparison.

Measured inputs from: `docs/benchmarks/results/2026-11-29-mac17-9-macos26.6-permissions`.

### Model assumptions (not measured)

- model turn = 1500 ms fixed (network, queueing, time to first token) + new observation tokens at 5000 tokens/s (the rest of the context assumed prompt-cached) + 150 output tokens at 80 tokens/s
- batched loop: 3 actions per model turn, each followed by its own wait
- UI response profile pricing the waits: `120ms` (settle simulation)
- a stale observation wastes the whole turn once: the next turn, seconds later, sees the finished UI (best case; a wrong action taken on the stale screen is not priced)
- override any of these: `cu-bench model --model-base-ms … --prefill-tps … --output-tokens … --decode-tps … --batch … --profile …`

### Inputs

| input | value | provenance |
|---|---:|---|
| action tool call (MCP stdio round trip, mock click) | 13 µs | measured: `X1/mcp-click-mock cu T1 warm` p50, n=5000 |
| post the real input events | 0.1 ms | **ASSUMED** (not measurable without sending input; CGEventPost is not timed here (I0 times event construction only); the live harness's I3 l1 leg will replace this) |
| observation request transport (MCP stdio ping) | 8 µs | measured: `X1/mcp-ping cu T1 warm` p50, n=10000 |
| fresh display capture | 149 ms | measured: `C2/capture-fresh cu T0 warm` p50, n=131 |
| screenshot tool call without capture (MCP + downscale + JPEG + base64) | 4.8 ms | measured: `C6/mcp-screenshot-mock cu T1 warm` p50, n=300 |
| screenshot tokens (1356×848 after Fit::CLAUDE) | 1533 tokens | published, **not measured by us**: Anthropic vision docs: tokens ≈ width × height / 750; a provider formula applied to our output size, not a tokenizer count |
| AX tree read of the frontmost app | 30 ms | measured: `F1/observe-live cu T0 warm` p50, n=200 |
| prune + mark + render the outline (Finder fixture) | 0 µs | **ASSUMED** (included in the live AX observation above) |
| outline tokens (Finder fixture, heuristic estimate) | 1302 tokens | measured: `F1/observe+outline-finder cu T0 warm` p50, n=1000 |
| Observer delta turn (Finder fixture, one title changed) | 0.1 ms | measured: `F2/observer-delta-finder cu T0 warm` p50, n=1000 |
| delta tokens (heuristic estimate) | 20 tokens | measured: `F2/observer-delta-finder cu T0 warm` p50, n=1000 |
| wait: cu-wait settle (quiet 100 ms, reaction 250 ms) | 268 ms (stale 0.7%) | simulated: `120ms` × cu-wait settle (quiet 100 ms, reaction 250 ms), mean return over 1000 trials |
| wait: cu-wait settle (quiet 100 ms, reaction 1000 ms) | 269 ms (stale 0.0%) | simulated: `120ms` × cu-wait settle (quiet 100 ms, reaction 1000 ms), mean return over 1000 trials |
| wait: sleep 300 ms | 305 ms (stale 0.1%) | simulated: `120ms` × sleep 300 ms, mean return over 1000 trials |
| wait: sleep 2 s | 2.00 s (stale 0.0%) | simulated: `120ms` × sleep 2 s, mean return over 1000 trials |

### Per-step wall time by loop shape

*per action* = expected wall time per action, a turn with a stale observation costing one extra turn. *tool share* = time outside the model.

| loop | wait | actions/turn | tool | model | step | obs tokens | stale/turn | per action | tool share |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| screenshot-only | cu-wait settle (quiet 100 ms, reaction 250 ms) | 1 | 421 ms | 3.68 s | 4.10 s | 1533 | 0.7% | 4.13 s | 10% |
| screenshot-only | cu-wait settle (quiet 100 ms, reaction 1000 ms) | 1 | 423 ms | 3.68 s | 4.10 s | 1533 | 0.0% | 4.10 s | 10% |
| screenshot-only | sleep 300 ms | 1 | 458 ms | 3.68 s | 4.14 s | 1533 | 0.1% | 4.14 s | 11% |
| screenshot-only | sleep 2 s | 1 | 2.16 s | 3.68 s | 5.84 s | 1533 | 0.0% | 5.84 s | 37% |
| AX-text | cu-wait settle (quiet 100 ms, reaction 250 ms) | 1 | 298 ms | 3.64 s | 3.93 s | 1302 | 0.7% | 3.96 s | 8% |
| AX-text | cu-wait settle (quiet 100 ms, reaction 1000 ms) | 1 | 299 ms | 3.64 s | 3.93 s | 1302 | 0.0% | 3.93 s | 8% |
| AX-text | sleep 300 ms | 1 | 335 ms | 3.64 s | 3.97 s | 1302 | 0.1% | 3.97 s | 8% |
| AX-text | sleep 2 s | 1 | 2.04 s | 3.64 s | 5.67 s | 1302 | 0.0% | 5.67 s | 36% |
| AX-diff | cu-wait settle (quiet 100 ms, reaction 250 ms) | 1 | 298 ms | 3.38 s | 3.68 s | 20 | 0.7% | 3.70 s | 8% |
| AX-diff | cu-wait settle (quiet 100 ms, reaction 1000 ms) | 1 | 300 ms | 3.38 s | 3.68 s | 20 | 0.0% | 3.68 s | 8% |
| AX-diff | sleep 300 ms | 1 | 335 ms | 3.38 s | 3.71 s | 20 | 0.1% | 3.72 s | 9% |
| AX-diff | sleep 2 s | 1 | 2.04 s | 3.38 s | 5.41 s | 20 | 0.0% | 5.41 s | 38% |
| batched AX-diff | cu-wait settle (quiet 100 ms, reaction 250 ms) | 3 | 834 ms | 3.38 s | 4.21 s | 20 | 2.1% | 1.43 s | 20% |
| batched AX-diff | cu-wait settle (quiet 100 ms, reaction 1000 ms) | 3 | 838 ms | 3.38 s | 4.22 s | 20 | 0.0% | 1.41 s | 20% |
| batched AX-diff | sleep 300 ms | 3 | 946 ms | 3.38 s | 4.32 s | 20 | 0.3% | 1.45 s | 22% |
| batched AX-diff | sleep 2 s | 3 | 6.05 s | 3.38 s | 9.42 s | 20 | 0.0% | 3.14 s | 64% |

### AX-diff loop across UI response profiles

Expected wall time per action (share of turns that saw a stale observation in brackets), for every simulated profile.

| profile | cu-wait settle (quiet 100 ms, reaction 250 ms) | cu-wait settle (quiet 100 ms, reaction 1000 ms) | sleep 300 ms | sleep 2 s |
|---|---:|---:|---:|---:|
| `instant` | 3.53 s [0.0%] | 3.53 s [0.0%] | 3.71 s [0.0%] | 5.41 s [0.0%] |
| `30ms` | 3.57 s [0.0%] | 3.57 s [0.0%] | 3.71 s [0.0%] | 5.41 s [0.0%] |
| `120ms` | 3.70 s [0.7%] | 3.68 s [0.0%] | 3.72 s [0.1%] | 5.41 s [0.0%] |
| `400ms` | 7.17 s [95.5%] | 3.99 s [0.2%] | 6.90 s [85.7%] | 5.41 s [0.0%] |
| `animated` | 3.83 s [0.0%] | 3.83 s [0.0%] | 5.66 s [52.4%] | 5.41 s [0.0%] |
| `never` | 3.66 s [0.0%] | 4.41 s [0.0%] | 3.71 s [0.0%] | 5.41 s [0.0%] |
| `120ms+spinner` | 3.93 s [0.0%] | 3.93 s [0.0%] | 3.71 s [0.0%] | 5.41 s [0.0%] |

### Other stacks' published tool times (context only, not measured by us)

Each step adds the same assumed model turn as above (with screenshot-sized input) to the published tool time. Different machines, tasks and conditions: do not read these as a comparison with the rows above.

| what | published tool time | + assumed model turn | step | source (not measured by us) |
|---|---:|---:|---:|---|
| Synara (patched cua-driver): click, input plus observation | 659 ms | 3.68 s | 4.34 s | published, **not measured by us**: Synara docs/computer-use-cua/workstream-c-speed-spec.md via docs/research/landscape.md §Synara; vendor-measured p50, n=30, M4 Pro VM, macOS 26.5.2, contention noted by the authors |
| Synara (patched cua-driver): get_state, AX only | 219 ms | 3.68 s | 3.90 s | published, **not measured by us**: Synara docs/computer-use-cua/workstream-c-speed-spec.md via docs/research/landscape.md §Synara; vendor-measured p50, n=30, M4 Pro VM, macOS 26.5.2, contention noted by the authors |
| Peekaboo: `see` (screenshot plus AX), warm, CLI | 759 ms | 3.68 s | 4.44 s | published, **not measured by us**: Peekaboo changelog (3.0.0 betas) via docs/research/landscape.md §Peekaboo; vendor changelog, "Playground" test app, CLI invocations, machine not stated |
| Anthropic reference demo: fixed delay before each screenshot | 2.00 s | 3.68 s | 5.68 s | published, **not measured by us**: anthropics/claude-quickstarts computer.py `_screenshot_delay = 2.0` via landscape.md; a constant in source (verified), excluding capture and encode |
| OSWorld infrastructure: one click (median of 20) | 2.52 s | 3.68 s | 6.20 s | published, **not measured by us**: cua-speedrun (arXiv 2609.40284) Table 1 via docs/research/benchmarks.md §3.1; Linux VMs; about 2 s of it is a fixed post-action sleep |
