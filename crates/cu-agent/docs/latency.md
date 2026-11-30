# Where a loop iteration's time goes

One iteration of `Agent::run` is: build the request, serialize it, send it and wait for the
model, parse the reply, run its tool calls, let the UI settle, capture and encode the
observation, and go round again. This note records what each of those costs, measured with a
scripted in-process model (`cu_agent::scripted`: no network, a synthetic 2560x1600 Retina
desktop that repaints a tenth of the screen on every click, the real scaler and encoder), so
that every change to the loop has a number.

Reproduce with

```sh
cargo test -p cu-agent --release --test loop_overhead -- --nocapture
cargo bench -p cu-agent --bench loop_overhead
```

Numbers below are from an Apple-silicon laptop; they move a little between runs.

## Baseline (before this work)

One `left_click` per turn, Anthropic client, default configuration.

| turn | build | serialize | parse | act | observe | total | request body |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.14 ms | 0.09 ms | 0.03 ms | 0.03 ms | 13.3 ms | 13.6 ms | 349 KB |
| 10 | 1.10 ms | 3.09 ms | 0.04 ms | 0.00 ms | 17.1 ms | 21.4 ms | 3.5 MB |
| 30 | 0.67 ms | 4.00 ms | 0.04 ms | 0.00 ms | 13.7 ms | 18.5 ms | 10.5 MB |

(`Settle::None`; mean 18.9 ms per acting turn.) With the default settle the same turn takes

| screen | per turn |
| --- | ---: |
| repaints at once | 116-148 ms |
| repaints 80 ms after the click | 228-283 ms |
| never changes | 255 ms |

What that says about the loop as it was:

* **Request build and serialization** grow with the history. `build_request` cloned every
  message (base64 screenshots included) to place cache markers, cloned them twice more to
  count existing markers, and the transport then serialized the whole tree: about 5 ms at
  turn 30, linear in the conversation.
* **The request body is the real request-side cost.** Every turn re-uploads every screenshot:
  350 KB per PNG here, 10.5 MB by turn 30. On a 20 Mbit/s uplink that is over four seconds of
  upload per turn, far more than any CPU cost in this table, and it is invisible in a
  loopback measurement. A screen that did not change was sent again in full.
* **HTTP**: `UreqTransport` read the whole response before returning, so nothing could run
  until the model had finished writing; streamed responses were parsed after the fact.
  Connections are pooled (keep-alive) by `ureq`; the first request pays DNS + TCP + TLS.
* **Stream parsing / response parsing**: tens of microseconds. Not a cost.
* **Tool execution**: microseconds for input through the mock (real input injection is
  sub-millisecond to a few milliseconds per event). Calls ran only after the whole reply
  arrived.
* **Post-action wait**: the dominant cost the loop itself adds. `Settle::ADAPTIVE` needs
  100 ms of quiet; polling backs off to 64 ms, so a reaction 80 ms after the click was noticed
  up to 40 ms late; a click that changed nothing waited the full 250 ms reaction window. A
  model-requested `wait` always slept its full duration.
* **Observation**: 13-17 ms: capture, 2x downscale (about 2 ms), compare with the previous
  screenshot, PNG-encode and base64 (about 10 ms). It ran after the settle, in series.
