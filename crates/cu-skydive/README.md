# cu-skydive

A provider-neutral realtime voice and screen computer-use session engine for macOS. The core is
platform-independent and runs against `cu_core::Backend`; optional adapters add OpenAI Realtime,
JPEG frame streaming, CPAL audio, AppKit overlays, and the guarded system backend.

This crate is an implementation inspired by the interaction model described in OpenAI's Skydive
announcement. It is not Skydive and does not claim its latency, native-device integration, or safety
properties.

## Safety defaults

The CLI defaults to `MockProvider` and `MockComputer`. It does not contact a provider, open audio
devices, capture the screen, create overlay windows, or inject OS input unless the corresponding
options are explicitly selected.

```sh
cargo run -p cu-skydive --features cli --bin skydive
```

Useful mock commands are `/text hello`, `/overlay hello`, `/action click 10 20`, `/stop`, and
`/quit`. `--jsonl` provides the same operations as newline-delimited JSON.

Live modes are deliberately separate:

```sh
# Live provider and read-only screen capture; all model computer actions are policy-denied.
OPENAI_API_KEY=... cargo run -p cu-skydive --features cli --bin skydive -- \
  --provider openai --backend system --read-only --frames

# Live audio and native overlays are also opt-in. Headphones are recommended because echo
# cancellation is not implemented.
OPENAI_API_KEY=... cargo run -p cu-skydive --features cli --bin skydive -- \
  --provider openai --backend system --read-only \
  --microphone --playback --frames --native-overlay

# Real OS input requires this additional, explicit consent flag and cannot be combined with
# --read-only.
OPENAI_API_KEY=... cargo run -p cu-skydive --features cli --bin skydive -- \
  --provider openai --backend system --allow-real-input \
  --microphone --playback --frames --native-overlay
```

`--status` prints the selected configuration without connecting or constructing a backend. API keys
are read only from `OPENAI_API_KEY`, are redacted from provider debug output, and are not accepted as
CLI arguments. JSONL response-audio events contain sample metadata, not raw samples.

## Features

- `openai`: OpenAI Realtime GA WebSocket transport, 24 kHz mono PCM16 codecs, bounded command and
  parser bookkeeping, latest-image-wins queueing, and complete function-call parsing.
- `frames`: reusable JPEG encoding and a capacity-one latest-frame worker. Every frame carries its
  encoded dimensions and global logical `Rect`; the provider includes coordinate-conversion metadata
  and deletes the superseded conversation image.
- `microphone`: explicit-start CPAL capture and playback, bounded PCM queues, sample conversion,
  resampling, and immediate playback clearing.
- `native-overlay`: nonactivating AppKit annotation and status/Stop panels. The embedder must service
  the main run loop, or periodically call `NativeOverlay::pump` on the main thread.
- `system`: `computer_use::system_backend()` wrapped in `cu_safety::GuardedBackend`.
- `cli`: enables all adapters and the `skydive` binary.

## Session guarantees

- Only complete, validated `response.function_call_arguments.done` calls are admitted. Argument
  deltas and incomplete transcripts never execute actions. Invalid complete calls receive a
  correlated error tool result.
- Calls are generation-scoped and deduplicated. Explicit interruption invalidates pending calls,
  cancels waits, clears playback and overlays, and directly invokes `release_all`.
- One serial worker executes computer actions. Speech start clears playback for barge-in but does not
  implicitly cancel an admitted computer action; explicit interruption does.
- Provider, event, audio, frame, and action queues are bounded. Slow consumers can miss transient
  deltas rather than causing unbounded latency or memory growth.
- Model-callable computer actions are limited to pointer movement/click/scroll, Unicode text, key
  chords, and bounded waits. Raw held-key state, drags, and accessibility element handles are not in
  the model schema.

## Verification

```sh
export CARGO_TARGET_DIR=/Users/sam/Computer-Use/target/cu-skydive
cargo test -p cu-skydive
cargo test -p cu-skydive --all-features
cargo clippy -p cu-skydive --all-targets --all-features -- -D warnings
cargo bench -p cu-skydive --bench session -- --quick
```

Tests use mocks, synthetic media, and a loopback-only WebSocket server. The transport test checks
bearer authentication, GA session setup, text turns, grounded frame replacement, complete function
calls, tool results, and clean close without contacting OpenAI.

Actual CPAL device behavior, audible voice, real screen capture, native rendering and Stop-button
interaction, production WebSocket interoperability, real input policy behavior, multi-display visual
layout, and end-to-end latency remain live-validation tasks. No latency or safety parity should be
inferred from the synthetic tests or benchmarks.
