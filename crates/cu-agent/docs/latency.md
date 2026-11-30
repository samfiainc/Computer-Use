# Where a loop iteration's time goes, and what was done about it

A measured task through an MCP harness took 47 s for 11 actions: about 16 s of model latency
over 10 one-step turns, 15 s of fixed waits the model asked for, 9 s of verifying through the
GUI. The loop's own time is small next to that, so the work here has two aims, in this order:
make the model need fewer turns, and make everything around the model cost as close to
nothing as it can.

One iteration of `Agent::run` is: build the request, serialize it, send it and wait for the
model, parse the reply, run its tool calls, let the UI settle, capture and encode the
observation, and go round again. Each of those is measured with a scripted in-process model
(`cu_agent::scripted`: no network, a synthetic 2560x1600 Retina desktop that repaints a tenth
of the screen on every click, the real scaler and encoder), so every change has a number.

```sh
cargo test -p cu-agent --release --test loop_overhead -- --nocapture --test-threads=1
cargo bench -p cu-agent --bench loop_overhead
```

Numbers are from an Apple-silicon laptop and move by a millisecond or two between runs.
`cu_agent::profile::Profiler` gives the same per-turn split for a real run.

## Before

One `left_click` per turn, Anthropic client, default configuration, `Settle::None`:

| turn | build | serialize | parse | act | observe | total | request body |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.14 ms | 0.09 ms | 0.03 ms | 0.03 ms | 13.3 ms | 13.6 ms | 349 KB |
| 10 | 1.10 ms | 3.09 ms | 0.04 ms | 0.00 ms | 17.1 ms | 21.4 ms | 3.5 MB |
| 30 | 0.67 ms | 4.00 ms | 0.04 ms | 0.00 ms | 13.7 ms | 18.5 ms | 10.5 MB |

Where the time was:

* **Request build and serialization** grew with the history. `build_request` cloned every
  message (base64 screenshots included) to place cache markers, cloned them twice more to
  count existing markers, and the transport then serialized the whole tree: about 5 ms at
  turn 30, linear in the conversation.
* **The request body** is the real request-side cost, and a loopback measurement cannot see
  it. Every turn re-uploaded every screenshot: 10.5 MB by turn 30, which is over four seconds
  of upload on a 20 Mbit/s uplink before the model reads a token. A screen that had not
  changed was sent again in full.
* **HTTP**: the transport read the whole response before returning, so nothing could run
  until the model had finished writing. Connections were pooled, but the first request paid
  DNS, TCP and TLS after the first screenshot was already encoded.
* **Parsing** (JSON or SSE): tens of microseconds. Not a cost.
* **Tool execution**: microseconds for input events; real time only for gestures (a drag is
  200 ms), key holds and waits. All of it ran after the reply was complete.
* **Post-action wait**: the largest cost the loop itself adds. `Settle::ADAPTIVE` needs 100 ms
  of quiet; its polling backed off to 64 ms, so a reaction was noticed up to 40 ms late; a
  click that changed nothing waited the 250 ms reaction window. A model-requested `wait`
  slept its whole duration whatever the screen did.
* **Observation**: 13-17 ms (capture, 2x downscale 2-3 ms, compare, PNG + base64 about
  11 ms), run after the settle, in series.

## After

| per turn | before | after |
| --- | ---: | ---: |
| request build + serialize, turn 1 | 0.23 ms | 0.25 ms |
| request build + serialize, turn 30 | 4.7 ms | 0.22 ms |
| whole turn, settle off (30-turn mean; observe is 13 ms of it) | 18.9 ms | 13.2 ms |
| whole turn, default settle, screen repaints at once | 116-148 ms | 102 ms |
| whole turn, default settle, screen repaints 80 ms after the click | 228-283 ms | 189 ms |
| whole turn, default settle, click changes nothing | 255 ms | 255 ms |
| click, then a model-requested 2 s wait, screen done after 300 ms | 2229 ms | 423 ms |
| streamed turn of three calls, the first a 200 ms drag | 1117 ms | 860 ms |
| request body at turn 30 | 10.5 MB | 10.5 MB, or 349 KB with `threads` |
| request body growth per turn on an unchanged screen | 349 KB | under 1 KB |

Criterion (`loop_overhead`, settle off, whole runs): 1 turn 32.9 ms to 24.7 ms; 10 turns
152 ms to 140 ms; 30 turns 600 ms to 386 ms (20.0 to 12.9 ms per turn); 10 turns of three
clicks 184 ms to 136 ms.

With the default settle a turn is now the UI's own reaction time plus the 100 ms quiet period
plus 2-9 ms. What is left is the quiet period itself, which is a deliberate trade: a
screenshot taken too early costs a whole model turn.

## What changed, and what each change buys

Turn count first, because a turn is 1-2 s of model latency:

1. **`act` is a script** (`fast.rs`). A step's target can be named by text and role
   (`{"click": "Save"}`, `{"set": {"role": "textfield"}, "value": "a.pdf"}`) and is looked up
   when the step runs, after the screen has settled from the steps before, and waited for if
   it is not there yet. Any step can carry `wait_for`, or be one. The script stops at the
   first failed step and returns the UI at that point. A save-dialog flow (shortcut, field,
   button, check) is one model turn instead of four or five; at the measured 1.6 s per turn
   that is 5-6 s per flow. The vocabulary is the one `cu-mcp`'s `batch` teaches (`target`
   as text and role, `wait_for` conditions, `element`/`role`, stop at the first failure).
2. **A system prompt that asks for it** (`prompt.rs`): plan the whole task, send every step
   you are sure of in one turn, never wait for a fixed time, do not re-check through the GUI
   what the results already say. `AnthropicConfig::fast` and `fast::anthropic_agent` use it.
3. **The task arrives with the UI already observed** (`Agent::with_task_context`, installed
   by `fast::anthropic_agent`): the first turn can act on marks instead of being an
   `observe` call. One turn saved per task.
4. **Model-requested waits end when they have served their purpose**
   (`ExecutorConfig::adaptive_waits`): the moment the screen has changed and gone quiet. A
   wait during which nothing changes, or the screen never stops changing, still runs its
   full length; key holds and pauses inside gestures are never shortened. 2229 ms to 423 ms
   in the measured case; of the 15 s of fixed waits in the reference task, whatever was spent
   watching a finished screen.
5. **An unchanged screen is answered in words** (`skip_unchanged`, now on by default;
   Anthropic and Gemini, OpenAI's schema needs the image): no image tokens, no encode, and
   the same image is not uploaded again on every later turn. Together with the effect line
   every result already carries ("No visible change." / "Screen changed.") this is what the
   prompt points at when it says not to verify by screenshot.

Then the loop:

6. **Request bodies are assembled, not rebuilt** (`anthropic.rs`, `Wire`). Each message is
   serialized once when it joins the conversation; a request is the cached head, the stable
   prefix already in the buffer, and the few messages whose cache breakpoints moved, spliced
   as text. The transport gets bytes (`Transport::send_wire`). 4.7 ms to 0.2 ms at turn 30,
   and flat from there. A test compares the assembled body with `build_request` for every
   turn of a run.
7. **Streamed replies, and tool calls run as each block closes** (`AnthropicConfig::stream`,
   `ModelClient::send_streaming`, `Agent::execute_while_streaming`). What it buys is the run
   time of every call but the last: nothing measurable for calls that are only input events,
   the whole gesture for drags, long typing and waits (1117 ms to 860 ms above). A stream
   that breaks after a call ran is not retried: the turn continues with the blocks that
   completed, so no action is ever repeated.
8. **The observation is captured and encoded inside the quiet period**
   (`ExecutorConfig::overlap_observation`): the settle waits out all but the last half of the
   period (at most 50 ms), the capture and encode run, and one more look confirms the screen
   is still the same; if it moved, the screenshot is dropped and a full quiet period is
   waited again. Same screenshot as before, 13-40 ms less per turn.
9. **Reactions are noticed sooner** (`settle_poll_max`, 24 ms instead of 64 ms): about
   15-25 ms per turn when the UI takes a while to start reacting. On the real machine,
   `Computer::executor` now hands the executor the computer's event-driven waiter, so
   settles sleep on frame notifications instead of polling at all.
10. **The connection is opened while the first screenshot is taken**
    (`Transport::prewarm`, `ModelClient::prewarm`): the TCP and TLS handshakes (typically
    100-300 ms) no longer delay the first turn. Later turns reuse the kept-alive connection,
    as before.
11. **Message threads** (`AnthropicConfig::threads`, beta, off by default): every request
    after the first carries only the new messages, 349 KB instead of 10.5 MB at turn 30. The
    client keeps the whole conversation and replays it when the API cannot continue the
    thread, and turns threads off for the conversation when they are unsupported.

## Request-side settings, checked against the API documentation

Fetched from platform.claude.com on 2026-11-29 (prompt caching, fast mode, fine-grained tool
streaming, message threads). None of it was exercised against the live API: no key is
available to this work.

* **Prompt caching.** The render order is tools, system, messages; a breakpoint reads the
  longest earlier entry within 20 positions (a run of tool results counts as one), at most
  four breakpoints per request, cache reads at 0.025-0.1x (by model) and writes at 1.25x the
  input price.
  The client's placement was already right and is kept: one breakpoint on the system prompt
  (covering the tools), and one on the last tool result of each of the three most recent tool
  turns, so every turn reads the earlier conversation from the cache and pays full price only
  for its new tail. What changed is that placing them no longer costs a copy of the history.
  The system prompt and tool list are byte-stable across turns and runs; nothing dynamic sits
  ahead of a breakpoint. In a thread the breakpoint is the top-level automatic one, as the
  thread rules require.
* **Parallel tool use** is on (the default; `disable_parallel_tool_use` stays false), and the
  results of a turn go back in one message.
* **`max_tokens`** is 16,000 in the fast preset (streaming removes the timeout concern, and a
  scripted turn cut off by the limit is a wasted turn). It is not a latency lever by itself.
* **Thinking and effort.** On the current models thinking cannot be turned off; depth is set
  by `output_config.effort` (`AnthropicConfig::effort`). Lower effort means fewer, more
  consolidated tool calls and less preamble, which is latency, but it is a quality trade the
  caller should measure, so the preset leaves the model's default. `thinking_display` only
  changes what is returned, not what is generated.
* **Fast mode** (`AnthropicConfig::speed = Some("fast")`): up to 2.5x the output tokens per
  second, not a shorter time to first token. Twice the standard price at the time of writing
  ($8/$40 per MTok on Claude Opus 5.5, $16/$80 on Claude Fable 5.2), a separate rate limit,
  and a separate prompt cache from standard speed. Worth it when turns are long scripts;
  left off by default because it doubles the bill.
* **Priority tier** is not offered on Claude Opus 5.5 / 5, Sonnet 5.5 / 5, Haiku 5.5 or
  Fable 5.2 / 5.1 (from the API reference bundled with the tooling; that page was not
  re-fetched), so there is nothing to set.
* **Eager input streaming** (`eager_input_streaming` on user-defined tools) is not set: the
  loop runs a call only when its input is complete, so earlier fragments buy nothing, and
  the field gives up server-side validation of the input.
* **HTTP/2**: the bundled transport is `ureq` 2 (HTTP/1.1 with keep-alive). One request is
  in flight at a time, so multiplexing would not help; the handshake is what prewarming
  removes.

## Evaluated and not done

* **JPEG by default.** On the synthetic desktop (sharp text on flat panels) JPEG is not
  smaller than the built-in PNG: PNG 349 KB / 10.8 ms, cu-image PNG 717 KB / 1.8 ms, JPEG q60
  299 KB, q75 366 KB, q85 443 KB (all about 1.9 ms). Photographic content reverses that.
  Image tokens depend on dimensions, not bytes, and the encode time is now hidden in the
  quiet period, so the lossless default stays; `CuImageEncoder::jpeg` is there for
  photo-heavy screens.
* **Running script steps while the script is still streaming.** It needs a partial-JSON
  parser and unvalidated input; the steps of a script are milliseconds, the settles between
  them are not. Not worth the risk.
* **Sending the request before the screen has settled and resending if it changes.** It
  would take the quiet period off the critical path, but an abandoned request is billed
  input, and a wrong guess costs a turn.
* **Shorter quiet period or reaction window by default.** Both are configurable
  (`Settle::Adaptive { quiet, reaction, timeout }`); the defaults are the ones the settle
  bench validated for freshness, and the gain (tens of milliseconds) is small next to a
  stale screenshot's cost (a turn).
* **Cache pre-warming** (`max_tokens: 0`): only pays when there is idle time between
  building the agent and the first task, and it is rejected with `stream: true`.
* **Accessibility deltas attached to computer-tool results.** The fast tools already answer
  in deltas with no screenshot at all; adding outline text to every pixel-tool result costs
  tokens on every turn for a benefit only some turns have.
* **OpenAI and Gemini clients** keep whole-reply requests. Both hold the conversation
  server-side already (`previous_response_id`, interaction ids), so their requests do not
  grow; streaming them is the remaining step.

## Not verified

Everything above is measured or tested offline. Unverified against the real API: that the
streamed event sequence matches the scripted one in every case (the accumulator predates
this work and its fixtures come from the documentation), message-thread behaviour (error
codes, expiry, the fixed-field rules), `speed`, and that a HEAD request leaves a reusable
pooled connection behind in `ureq`. The turn-count gains depend on the model following the
prompt and using scripts; they are reasoned from the reference task, not measured on one.
