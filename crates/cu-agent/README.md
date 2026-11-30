# cu-agent

Adapters between the computer-use tools of Anthropic, OpenAI and Gemini and this toolkit, an
`Executor` that runs their tool calls against a `cu_core::Backend`, provider-neutral "fast
tools", and a small agent loop. The crate docs (`src/lib.rs`) describe the layers;
[`PROVIDERS.md`](PROVIDERS.md) records the provider documentation every adapter was checked
against. This file covers settling, the safety gate and cross-crate consistency.

## Cargo features

| Feature | Adds | Effect |
|---|---|---|
| `wait` (default) | `cu-wait` | `Settle::Adaptive` (the default) and the fast `wait_for` conditions run on cu-wait. cu-wait depends only on `cu-core` and `serde`, which this crate already uses |
| `http` | `ureq` | Blocking HTTPS transport and one-line agent constructors |
| `observe` | `cu-observe` | Fast tools observe through cu-observe |
| `image` | `cu-image` | `CuImageEncoder` |

## The fast path

A task's wall-clock time is turns times model latency, plus what the loop adds around each
turn. `docs/latency.md` measures both and lists what each of these buys:

```rust,ignore
// Streamed reply, scripted-turn system prompt, fast tools next to the computer tool, the UI
// observed before the first turn. `http::fast_anthropic_agent` is the one-liner over ureq.
let mut agent = cu_agent::fast::anthropic_agent(
    AnthropicConfig::fast(api_key, "claude-opus-5-5"),
    transport,
    Executor::new(backend, ExecutorConfig::default()),
);
agent.run("Export the open document as report.pdf")?;
```

* **Fewer turns.** `act` is a script: steps name their target by text and role, looked up
  (and waited for) when the step runs, any step can carry a `wait_for` condition, and the
  script stops at the first failure with the UI at that point. One turn carries a whole
  dialog flow. `prompt::system_prompt` tells the model to plan and batch, never to wait for
  a fixed time, and not to re-check through the GUI what results already say.
* **No dead time.** Tool calls of a streamed reply run as each block closes
  (`Agent::execute_while_streaming`); model-requested waits end once the screen has changed
  and settled (`ExecutorConfig::adaptive_waits`); the observation is captured and encoded
  inside the settle's quiet period (`overlap_observation`); an unchanged screen is answered
  in words (`skip_unchanged`); the connection is opened while the first screenshot is taken.
* **Small requests.** The client keeps the conversation serialized and assembles each body
  from it, so a turn costs its own new messages, not a walk over the history. With
  `AnthropicConfig::threads` (beta, opt-in) a turn also uploads only its new messages.
  `AnthropicConfig::speed = Some("fast".into())` turns on fast mode where the model has it
  (about twice the price).

Everything is testable offline: `scripted::ScriptedTransport` answers from a queue (whole
bodies or event streams delivered chunk by chunk, on the model's clock), `scripted::
SyntheticDesktop` repaints on input, and `profile::Profiler` splits any run, scripted or
real, into request, tool and observation time per turn.

## Settling and the effect of an action

`ExecutorConfig::settle` defaults to `Settle::ADAPTIVE` (quiet for 100 ms, 250 ms to start
reacting, at most 2.5 s). The first input since the last screenshot captures a small frame of
the screen first; the settle before the next screenshot compares against it through cu-wait and
returns as soon as the screen has been quiet, writing carets and spinners off as noise. It also
judges what the input did — `Effect::NoChange`, `Settled` or `Unsettled`, on
`Observation::effect` — and the model is told in a few tokens where the provider allows text:

| Where | How |
|---|---|
| Anthropic | a text block before the screenshot: `No visible change.` / `Screen changed.` / `Screen still changing.` |
| Gemini | an `effect` field in the `function_result` JSON |
| Fast tools `act` | appended to the first line: `ok: 2 action(s) done. No visible change.` |
| OpenAI | not sent: `computer_call_output` carries only a screenshot (the value is on the `Observation`) |

The executor's interrupt flag (set by `Agent`) aborts a settle at once through
`cu_wait::AbortSignal::from_flag`. `Executor::with_waiter` / `with_change_hub` hand settles and
waits a host's waiter, so platform event sources make them event-driven; with `with_sleeper`
(tests, cooperative runtimes) settles run on a clock that sleeps through the injected sleeper.
`Settle::POLL` is the previous fixed-interval default (60 ms polls, two quiet in a row); without
the `wait` feature `Adaptive` falls back to that loop and reports no effect.

## Fast `wait_for`

One condition per call instead of a guessed delay: `text` in the observation, a `mark` or
`label` (element) that exists or is `enabled` / `disabled` / `focused` or has a `value`, an
`app` or `window` (title) that is frontmost, or a `stable` screen; `gone` inverts it. The answer
carries the observation. On cu-wait each condition declares the kinds of change that can make
it true, so a host hub wakes the wait instead of a poll.

## Safety gate

`Executor::with_gate(Arc<dyn ActionGate>)` puts every tool call to a dependency-free
`ActionGate` before any of it runs: `check` gets the call's name and everything it will do
(`Intent::Input(cu_core::Action)` in global points — held keys as `KeyDown` … `KeyUp` — or
`Open` / `Launch`) and answers `Allow`, `Confirm(reason)` (then `confirm` decides; the default
refuses) or `Deny(reason)`; `audit` hears every outcome. Refused calls become error results
(`not executed: …`, `Error::Blocked`) and send no input. Reads — screenshots, zoom, cursor
position, waits — are never gated, nor are the releases of held input when a run ends. The
gate covers every provider adapter, the fast tools and `Executor::run`, so `cu-safety` can be
plugged in by the facade or CLI without this crate depending on it. (`Agent`'s own approval
and provider safety-check hooks still apply on top.)

## Consistency with cu-mcp

`tests/fixtures/shared/vectors.json` holds behaviour this crate and cu-mcp must agree on — key
names in the xdotool, OpenAI and DOM dialects (`Delete` is forward delete, `BackSpace` the Mac
delete key), 100 points per Anthropic `scroll_amount` click, coordinate mapping of downscaled
screenshots (including the far edge and out-of-range values), base64 and the default screenshot
encoding — and both crates' `tests/shared_vectors.rs` read it. This crate already matched the
provider documentation in every vector; the divergences were fixed in cu-mcp.

## Benchmarks

`cargo bench -p cu-agent --bench settle`: one step (an Anthropic `left_click`, then the
screenshot `finish_turn` attaches) on a 320×200 scripted screen that repaints 0, 30 or 120 ms
after the mouse goes down, or never. Run 2026-11-29 on a shared 15-core machine, load averages
12 / 10 / 11 rising to 28 / 14 / 13 (the waits are timer-bound, so load hardly moves them):

| Screen reacts after | `Settle::ADAPTIVE` (default) | | `Settle::POLL` (previous default) |
|---|---|---|---|
| 0 ms | 104 ms | `Settled` | 128 ms |
| 30 ms | 139 ms | `Settled` | 193 ms |
| 120 ms | 276 ms | `Settled` | 254 ms |
| never | 252 ms | `NoChange` | 128 ms |

Every screenshot showed the final screen in both columns. The adaptive settle is faster when the
UI reacts promptly, about as fast when it is slow, and pays its 250 ms reaction window when
nothing happens — the case where it tells the model the action had no visible effect. `cargo
bench -p cu-agent --bench pipeline` covers encoding, mapping and translation.
