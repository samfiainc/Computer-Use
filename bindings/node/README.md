# computer-use-native

Fast native computer use for macOS, Windows and Linux from Node.js and TypeScript: screen capture, synthetic
mouse and keyboard input, the accessibility tree, app and window control, on-device OCR, and
ready-made adapters for the Anthropic, OpenAI and AI SDK computer tools.

It is a thin [napi-rs](https://napi.rs) layer over the Rust toolkit in this repository. Native
calls run on the libuv thread pool and return Promises; calls that take microseconds also have
`*Sync` twins. Screenshot pixels are handed to JavaScript without copying.

> Status: not published to npm. Build it from source (below). macOS on Apple silicon or Intel,
> Windows x64, and Linux x64/arm64 with glibc. Linux connects to the current X11 desktop; Wayland is not
> supported. Linux prebuilts are not published.

## Quick start

```sh
cd bindings/node
npm install
npm run build        # compiles the addon: computer-use.darwin-<arch>.node
npm test             # runs entirely against an in-memory mock; touches nothing on your Mac
```

```ts
import fs from 'node:fs/promises';
import { Computer } from 'computer-use-native';

const computer = Computer.system();           // never prompts; missing permissions surface as errors
console.log(await computer.permissions());    // { accessibility: true, screenRecording: true }

const shot = await computer.screenshot();
await fs.writeFile('screen.png', await shot.png({ fit: 'points' }));

await computer.click(640, 400);
await computer.type('hello');
await computer.key('cmd+a');
```

CommonJS works the same way: `const { Computer } = require('computer-use-native')`.

Coordinates are global logical **points**, origin at the top-left of the main display, y down.
Pixels only exist inside a `Screenshot` (`shot.toPoint(px, py)` / `shot.toPixel(point)` convert).

### Develop against the mock

`Computer.mock()` is an in-memory computer (one 1280x800 @2x display, one app, a window with a
text field and an OK button) that records input instead of performing it:

```ts
const computer = Computer.mock();
await computer.click(10, 20);
computer.mock.takeEvents();
// [ { type: 'mouse_move', x: 10, y: 20 },
//   { type: 'mouse_down', x: 10, y: 20, button: 'left', clickCount: 1, modifiers: {} },
//   { type: 'mouse_up', ... } ]
```

`computer.mock` also has `events()` (the same without clearing), `clearEvents()`,
`releaseAllCount()` (how often `releaseAll()` ran; releases are not events), `setTrusted(bool)`
to simulate the Accessibility permission, `setTree(tree)` and `setText(regions)` to change what
the mock shows (the shapes `tree()` and `ocr()` return), and `canonicalEvents({ take })`, which
returns the log in the toolkit's canonical form shared by the Rust, C and Python surfaces:

```ts
computer.mock.canonicalEvents();
// [ { event: 'mouse_move', data: { x: 10, y: 20 } },
//   { event: 'mouse_down', data: { at: { x: 10, y: 20 }, button: 'left', click_count: 1, modifiers: {} } },
//   ... ]
```

## API tour

Full signatures and doc comments are in [`lib/index.d.ts`](lib/index.d.ts).

### Screen

```ts
const shot = await computer.screenshot({ display, window, region, maxDimension, showCursor, maxAgeMs });
shot.width; shot.height; shot.scale; shot.bounds; shot.format;   // 'bgra8' on macOS
shot.pixels;                       // Buffer over native memory: zero-copy, read-only
shot.rgba();                       // tightly packed RGBA copy you may mutate
await shot.png();                  // Buffer
await shot.jpeg(80);               // Buffer
await shot.encode({ format: 'webp', fit: 'claude' });   // { data, width, height, mimeType }
```

`fit` shrinks before encoding: a preset (`'claude'`, `'claude-high-res'`, `'openai'`,
`'points'`) or `{ maxLongEdge, maxShortEdge, maxPixels, maxPixelsPerPoint }`.

`shot.pixels` aliases the capture backend's own allocation: row `y` starts at `y * stride`, rows
may be padded, and screenshots of the same frame return the same `Buffer`. The Buffer keeps the
pixels alive by itself, after the `Screenshot` and the `Computer` are gone.

**Do not write to it.** JavaScript has no read-only Buffers, so a write goes straight into
memory that other screenshots of the same frame, capture caches and encoders on other threads
are reading. Use `shot.rgba()` or `Buffer.from(shot.pixels)` for pixels of your own.

You get a private copy instead of a view when a view is impossible: in runtimes that forbid
external buffers (Electron), in a `worker_threads` worker while another thread holds the view of
the same frame, and after someone detached the view (`pixels.buffer.transfer()`). External
buffers cannot be transferred to another thread; `postMessage` copies them or throws.

#### Set-of-marks, diffs and hashes

```ts
const observation = await computer.observe({ screenshot: true });
const marked = await observation.screenshot.annotate(observation);   // numbered boxes, on a copy
await shot.annotate([{ rect: { x: 300, y: 400, width: 80, height: 30 }, label: '1' }],
                    { thickness: 2, fontScale: 2, fillAlpha: 40, palette: ['#e61928', [20, 110, 240]] });

const diff = await before.diff(after, { tile: 32, tolerance: 0, maxRects: 8 });
// { identical, changedFraction, changedTiles, totalTiles,
//   rects: [...pixels], bounding: {...pixels} | null, bounds: {...points} | null }

await shot.contentHash();          // '048a732aa68aac92': 16 hex digits, equal pixels hash equal
```

`annotate` takes an `Observation`, an observer turn, or your own `{ rect, label }` boxes in
points, and returns a new `Screenshot`; the original is never modified. `contentHash` is the same
value in every binding of the toolkit (it ignores row padding and metadata; it is not
cryptographic). All three run off the event loop and have `annotateSync`, `diffSync` and
`contentHashSync` twins; on a 2560x1600 frame each takes around a millisecond (measured on
Apple silicon against the mock: hash 0.5 ms, diff 0.3 ms, annotate 1.6 ms).

Native frame memory is reported to V8 and collected under its pressure, but Node.js only runs
native finalizers between event-loop turns. A loop that takes screenshots with `screenshotSync()`
and never awaits anything therefore holds every frame until it yields: in long synchronous loops,
`await` something (or use `screenshot()`) now and then.

### Input

```ts
await computer.click(x, y, { button: 'right', count: 2, modifiers: ['cmd', 'shift'] });
await computer.doubleClick(x, y);
await computer.rightClick({ x, y });
await computer.move(x, y);
await computer.drag({ x: 0, y: 0 }, { x: 200, y: 200 }, { durationMs: 150 });
await computer.scroll(0, 300, { x, y });      // positive dy reveals content further down
await computer.type('Unicode text, layout independent');
await computer.key('cmd+shift+4');            // also ['cmd', 'c'], 'Return', 'ctrl+c', 'Page_Down'
await computer.perform({ type: 'key_down', key: 'shift' });   // the full action vocabulary
```

Sync twins: `clickSync`, `doubleClickSync`, `rightClickSync`, `moveSync`, `scrollSync`,
`typeSync`, `keySync`, `cursorPositionSync`, `performSync`, `screenshotSync`, `displaysSync`,
`appsSync`, `windowsSync`, `permissionsSync`.

#### Ordering

Actions (pointer, keyboard, `perform`, `releaseAll`, element actions, app and window control)
run **in the order you issue them, one at a time, per `Computer`**, whether or not you await
each one: `computer.type('a'); computer.type('b')` types `ab`, and a click's move/down/up is
never interleaved with another action. A failed action does not hold up the ones behind it.
Arguments are read when you make the call, not when its turn comes.

Three things are outside that queue. Reads (`screenshot`, `tree`, `observe`, `find*`,
`cursorPosition`, ...) run concurrently on the thread pool, so await an action before reading
its effect. The `*Sync` twins run immediately on the calling thread; do not mix them with
asynchronous input that is still pending. And two `Computer` objects for the same machine do
not know about each other.

The thread pool is libuv's (4 threads unless `UV_THREADPOOL_SIZE` says otherwise) and is shared
with `fs`, `dns.lookup` and `crypto`; a native call that blocks for long (a `wait` action, a
slow accessibility tree) occupies one of its threads for that time.

Numbers are checked rather than coerced: ids (`pid`, `window`, `display`) must be exact
integers, coordinates must be finite and come in pairs, limits must be non-negative (fractions
round down, `Infinity` means "no limit"). Anything else is an `InvalidArgumentError`, never a
silently different target.

### Waiting for the UI

```ts
const settled = await computer.settle({ quietMs: 100, maxWaitMs: 3000 });
// { outcome: 'stable' | 'timeout', changed, netChanged, changedBounds, changedRects, elapsedMs, ...,
//   screenshot }                      <- the settled screen: no need to capture again

const acted = await computer.actAndSettle([{ type: 'click', at: { x: 340, y: 415 } }, { type: 'type_text', text: 'hi' }]);
// { effect: 'no_change' | 'settled' | 'unsettled', performed: 2, settle: {...}, screenshot }

await computer.waitFor({ type: 'element', selector: 'button[title="Done"]', state: 'enabled' }, { timeoutMs: 5000 });
await computer.waitFor({ type: 'window', title: 'Save', state: 'gone' });
await computer.waitFor({ type: 'app', bundleId: 'com.apple.TextEdit', state: 'frontmost' });
await computer.waitFor({ type: 'text', text: 'Upload complete' });          // OCR
await computer.waitFor({ type: 'screen_change', region });  // also 'focus_change', { type: 'delay', ms }
const button = await computer.waitForElement('button[title="Done"]', { state: 'enabled' });   // a UIElement
```

`settle` waits until the screen has been quiet for `quietMs`; running out of `maxWaitMs` is an
outcome, not an error. `actAndSettle` performs the actions (as part of the action queue below)
and then settles, with a 250 ms window for the UI to start reacting; `effect` tells you whether
anything visibly happened. `waitFor` resolves to `{ elapsedMs, polls, value }` with what matched
(the element, window, app or text region), or rejects with `TimeoutError`.

These option objects are the toolkit's own, the same ones its C and Python bindings take, in
camelCase (snake_case keys such as `quiet_ms` work too). They are checked strictly: a wrong
type, a `NaN`, a duration over a day, or an unknown key (in settle, wait, condition, step, style
and diff options) is an `InvalidArgumentError` before any input is sent. The full list of keys is
in [`lib/index.d.ts`](lib/index.d.ts).

### Stateful observer

`computer.observe()` describes the whole screen every time. An observer remembers the previous
turn: marks keep their numbers for as long as their element stays on screen, and each turn after
the first is rendered as a delta when that is shorter.

```ts
const observer = computer.observer({ ocr: 'off' });
let turn = await observer.observe();              // turn 1: the full outline
turn.text;                                        //   app: Finder ... [1] textfield "Name" [2] button "OK"
turn = await observer.observe();                  // turn 2
turn.text;                                        //   'no changes\n', or '+ [3] button "Cancel"\n'
turn.full; turn.turn; turn.marks; turn.delta;     // false, 2, [1, 2, 3], { appeared, disappeared, changed, ... }
turn.observation;                                 // the whole Observation (always the full text)
await computer.clickMark(3);                      // numbers resolve against the latest turn
observer.reset();                                 // the model's context was cleared: start over at 1
```

`observe(renderOptions?, { signal }?)` takes the render options (`format`, `coords`,
`tokenBudget`, ...); what is observed is set when the observer is created and changed with
`setOptions()`. `reset()` and `setOptions()` never block: they take effect with the next turn you
issue. `observer.turns` and `observer.last` describe the latest completed turn.

### One-call step

One agent step is usually "act, wait for the UI, look". `step` does it in one call and one trip
to the thread pool:

```ts
const result = await computer.step(
  [{ type: 'click', at: { x: 340, y: 415 } }, { type: 'type_text', text: 'quarterly report' }],
  {
    settle: true,                                             // default; false, or settle options
    waitFor: { type: 'element', selector: 'button[title="Done"]' },   // optional, then `wait: { timeoutMs }`
    observe: { format: 'outline', tokenBudget: 800 },         // or true; default false
    observer,                                                 // optional: make it a turn of an observer
  },
);
// { performed: 2, effect: 'settled', settle: {...}, waited: {...} | null,
//   observation: { text, tokens, full, turn, marks, delta, observation } | null,
//   screenshot }                                             <- the settled screen
```

Everything in the request is validated before the first action, so a typo costs no input. A
failing action rejects with its own error, with the earlier ones performed. `step(request)` with
`actions` inside the object works as well. Steps are part of the action queue.

### Cancellation

Every promise-returning call takes an `AbortSignal`, in its options bag or as a trailing
`{ signal }` argument:

```ts
const controller = new AbortController();
await computer.click(640, 400, { signal: controller.signal });
await computer.type('hello', { signal: controller.signal });
await computer.observe({ format: 'compact', signal: AbortSignal.timeout(2000) });
await shot.jpeg(80, { signal: controller.signal });
```

- A signal that is **already aborted** rejects with `signal.reason` (an `AbortError`
  `DOMException` by default) and nothing is sent to the machine.
- Aborting **while an action waits its turn** behind earlier actions rejects at once, and the
  action is guaranteed never to run. This is how to drop a backlog: abort, then
  `await computer.releaseAll()`.
- Aborting **after the native call has started** also rejects at once, but the work cannot be
  recalled: it finishes in the background and its result is discarded. For input this means the
  action **may have happened** (or may still happen within the next moments); look at the screen
  before assuming either. Later actions still wait for it to finish, so order is preserved.
- The waiting calls are **cancelled natively**: aborting `settle`, `actAndSettle`, `waitFor`,
  `waitForElement`, `step` or an observer turn stops the native work within milliseconds, so the
  thread-pool thread it occupied is free again and actions queued behind it proceed. Each such
  call carries a cancellation token that the signal's listener fires; a batch stops at the next
  action boundary (a `wait` action is interrupted), a settle or wait stops mid-poll. What a
  cancelled `actAndSettle` or `step` had already performed stays performed.
- No listener is left on the signal, so one long-lived signal can serve any number of calls.

The promise always rejects with `signal.reason`, never with the toolkit's `CancelledError`:
that class is what a daemon answers while its kill switch is engaged.

The adapters take the same option (`adapter.execute(block, { signal })`,
`executeAnthropicToolCall(computer, block, options, { signal })`, and the AI SDK's own
`{ abortSignal }`). There an abort rejects instead of being reported to the model as a failed
action, stops the rest of a batch, cuts `wait` actions short, and still releases held keys.

### Accessibility, observations and selectors

```ts
const tree = await computer.tree();                       // { pid, appName, root, truncated }

const observation = await computer.observe();             // a few hundred tokens instead of a screenshot
console.log(observation.text);
//   app: Finder
//   window "Documents"
//     [9] button "Back"
//     [19] searchfield "Search"
await computer.clickMark(9);                               // AXPress when possible, else a click

const save = await computer.findOne('window button[title="Save"]:enabled');
await save.press();                                        // accessibility action, no mouse movement
await save.click();                                        // or a real click at its centre
const field = (await computer.findBest('search field'))[0];
await field.setValue('quarterly report');
```

The selector language is documented in [`crates/cu-query/SELECTORS.md`](../../crates/cu-query/SELECTORS.md).

### Apps, windows, OCR, permissions

```ts
await computer.apps(); await computer.windows(); await computer.displays();
const pid = await computer.launch('com.apple.TextEdit');
await computer.activate(pid);
await computer.open('https://example.com');

const [hit] = await computer.findText('Submit');           // OCR
if (hit) await computer.click(hit.center);

await computer.permissions();    // { accessibility, screenRecording } - never prompts
```

### Daemon

A long-lived daemon can hold the macOS permissions and a warm capture stream; any process then
connects over a Unix socket (frames arrive through shared memory).

```ts
const daemon = Computer.system().serve();          // host one from Node...
const computer = Computer.connect();               // ...or connect to one that is running
daemon.setKillSwitch(true, 'operator pressed stop');   // refuse all input until released
await daemon.stop();
```

#### Events

A daemon-connected computer can subscribe to what the daemon sees:

```ts
const subscription = computer.subscribe(['focus', 'apps', 'kill_switch'], { signal });
for await (const event of subscription) {
  // { seq: 1, event: 'focus_changed', data: { app: { pid, name, bundleId, ... } } }
  // { seq: 2, event: 'app_launched' | 'app_terminated', data: { app } }
  // { seq: 3, event: 'kill_switch', data: { engaged: true, reason: '...' } }
  if (done(event)) break;                          // leaving the loop closes the subscription
}

const frames = computer.subscribe({ topics: ['frames'], intervalMs: 100, transport: 'inline' });
const { value } = await frames.next();             // { seq, event: 'frame', data: {...}, screenshot }
frames.close();
```

`subscribe(topics | request, { signal }?)` returns at once; the connection (a second one to the
same daemon) is made when the first event is asked for. `focus` reports the current frontmost
application once on subscribe. The iterator ends in one of three ways: you close it (`break`,
`close()`, `return()`, `await using`), the signal aborts (the pending `next()` rejects with its
reason), or the daemon goes away (a `shutdown` event if it said goodbye, then one `IoError`).
After any of them `next()` resolves `{ done: true }`. Other kinds of computer throw
`UnsupportedError`.

Lifetime, precisely:

- Each subscription reads on **its own thread**, never on the libuv pool, and only when an event
  has been asked for. Events you do not ask for in time are dropped by the daemon; a gap in
  `seq` shows it. Nothing is buffered in your process.
- **A pending `next()` keeps the process alive**, like any pending read: a `for await` loop over
  events that never come runs forever. A subscription nobody is waiting on does not: the
  process can exit with it open.
- Close what you open. A subscription that is dropped without closing keeps its thread and
  connection until the garbage collector finds it, which then closes both.

`daemon.notify('frames' | 'focus' | 'apps')` lets the hosting process tell subscribers to look
now instead of at their next poll.

### Errors

Every failure is a `ComputerUseError` subclass with a stable `.code`:

| Class | `.code` | Extra |
| --- | --- | --- |
| `PermissionDeniedError` | `permission_denied` | `.permission` (`accessibility`, `screen_recording`, ...) |
| `NotFoundError` | `not_found` | |
| `TimeoutError` | `timeout` | `.timeoutMs` |
| `UnsupportedError` | `unsupported` | |
| `InvalidArgumentError` | `invalid_argument` | |
| `StaleElementError` | `stale_element` | |
| `BlockedError` | `blocked` | |
| `CancelledError` | `cancelled` | |
| `PlatformError` | `platform` | `.platformCode` |
| `IoError` | `io` | |
| `AmbiguousError` | `ambiguous` | `.count` (selector matched several elements) |
| `InternalError` | `internal` | a bug in the native layer (see below) |

```ts
try {
  await computer.tree();
} catch (error) {
  if (error instanceof PermissionDeniedError) console.error(`grant ${error.permission} in System Settings`);
  else throw error;
}
```

Async methods always reject (never throw synchronously), including for bad arguments. A sync
twin throws the same class with the same code and message its async counterpart rejects with.
Codes this version does not know (the toolkit may add some) surface as a plain
`ComputerUseError` with the new `.code`.

A Rust panic never takes the process down: the addon is built with unwinding, every entry point
catches, and the panic becomes an `InternalError` thrown from the call (or rejecting its
promise). The computer, its screenshots and every other object stay usable afterwards. Rust
still prints the panic message to stderr; please report it.

## Threads

The addon can be loaded in the main thread and in any number of `worker_threads` workers at
once; each gets its own classes, and `Computer` objects cannot be passed between threads (create
one per thread; mock computers are then independent, `Computer.system()` and daemon connections
address the same machine). Terminating a worker while its native calls are in flight is safe:
the calls finish on the pool and their results are dropped. They are not cancelled, though: a
long `waitFor` keeps its pool thread until its own deadline, so abort such calls before
terminating the worker. Its subscriptions and hosted daemons are closed for you.

Threads the addon uses: the libuv pool for every promise-returning call, one thread per open
event subscription, and the daemon's own threads when you `serve()`.

## Tool adapters

Each adapter executes a model's tool call against a `Computer` and returns the provider's own
result shape. Screenshots are shrunk to the provider's vision budget and to one pixel per point,
and the model's pixel coordinates are mapped back to points for you. The schemas were verified
against the providers' documentation on 2026-11-29; see
[`crates/cu-agent/PROVIDERS.md`](../../crates/cu-agent/PROVIDERS.md).

### Anthropic

```ts
import Anthropic from '@anthropic-ai/sdk';
import { AnthropicComputerAdapter, Computer } from 'computer-use-native';

const adapter = new AnthropicComputerAdapter(Computer.system());
const messages = [{ role: 'user', content: 'Open the Downloads folder.' }];

for (;;) {
  const response = await client.messages.create({
    model, max_tokens: 4096, messages,
    tools: [await adapter.tool()],                 // { type: 'computer_toolset_20260801' }
  });
  messages.push({ role: 'assistant', content: response.content });
  const calls = response.content.filter((b) => b.type === 'tool_use' && b.toolset_name === 'computer');
  if (!calls.length) break;
  // Runs the batch in order; after a failure the rest are answered as not executed.
  messages.push({ role: 'user', content: await adapter.executeAll(calls) });
}
```

`executeAnthropicToolCall(computer, block)` handles a single block, and both the toolset members
and the legacy `computer_20251124` / `computer_20250124` tool (`toolVersion` option). Action
failures come back as `is_error: true` results rather than rejections.

### OpenAI

```ts
import { OpenAIComputerAdapter, openAIInputItems } from 'computer-use-native';

const adapter = new OpenAIComputerAdapter(computer, {
  acknowledgeSafetyChecks: async (checks) => confirmWithUser(checks),
});
let response = await client.responses.create({ model, tools: [adapter.tool()], input: task });
for (;;) {
  const calls = response.output.filter((item) => item.type === 'computer_call');
  if (!calls.length) break;
  const input = [];
  for (const call of calls) input.push(...openAIInputItems(await adapter.execute(call)));
  response = await client.responses.create({ model, tools: [adapter.tool()], previous_response_id: response.id, input });
}
```

Calls carrying `pending_safety_checks` are refused with `BlockedError` unless
`acknowledgeSafetyChecks` approves them.

### AI SDK

```ts
import { generateText, jsonSchema, tool } from 'ai';
import { aiSdkComputerTool } from 'computer-use-native';

const result = await generateText({
  model,
  tools: { computer: tool(aiSdkComputerTool(computer, { jsonSchema })) },
  prompt: 'Rename the selected file to report.pdf',
});
```

A provider-neutral tool (`screenshot`, `observe`, `click`, `click_mark`, `type`, `key`, ...)
whose `toModelOutput` returns screenshots as image content.

## Safety

`Computer.system()` controls the real machine with the privileges of your terminal. Nothing in
this package prompts for permissions or sends screen contents anywhere; the adapters only build
the objects you then send to a provider yourself. The test suite and benchmark use the mock only.

## Building and packaging

| Script | What it does |
| --- | --- |
| `npm run build` | Release build of the addon for the host, plus `lib/native.d.ts` (generated by napi-rs) |
| `npm run build:debug` | Faster, unoptimized build |
| `npm test` | `node --test` suite against the mock, including the cross-language conformance vectors (`test/conformance.test.mjs`) |
| `npm run typecheck` | Compiles `test/types.ts` against the published typings |
| `npm run bench` | Call-overhead benchmark against the mock |
| `scripts/verify-pack.sh` | Packs both npm packages as a release would, installs the tarballs into a throwaway project and checks them through `require`, `import`, the conformance vectors and `tsc` |

Requirements: Node.js >= 18.17 and Rust 1.88+. Linux builds target x64/arm64 with glibc and
require an X11 desktop session at runtime. `cargo build --no-default-features` (or
`npm run build -- --no-default-features`) leaves out the real system backend and builds only the
mock and the daemon client, which is enough to run the tests.

The package is laid out for prebuilt binaries the usual napi-rs way: `npm/darwin-arm64` and
`npm/darwin-x64` are the per-platform packages, `napi.targets` in `package.json` lists the
triples, and `lib/native.cjs` loads a local build first and the platform package second. A
release would build each target (`npm run build -- --target x86_64-apple-darwin`), collect the
binaries with `napi artifacts`, and let `napi prepublish` add the `optionalDependencies`; the
steps are written down in [`RELEASING.md`](RELEASING.md). Nothing here has been published.

## Layout

```
src/            Rust: NativeComputer, frames and zero-copy buffers, async tasks, error encoding,
                checked number conversions, the cu-bridge operations (bridge.rs), daemon
                subscriptions (events.rs), test-only hooks
lib/native.*    addon loader and the generated native typings
lib/index.*     the public API (CJS implementation, ESM wrapper, hand-written typings)
lib/abort.cjs   AbortSignal plumbing shared by every asynchronous call
lib/adapters.*  Anthropic, OpenAI and AI SDK tool adapters
test/           node:test suites, the conformance runner and compile-time type checks
bench/          call-overhead benchmark
scripts/        packaging verification
npm/            the per-platform packages that carry the prebuilt addon
```

### One implementation, four surfaces

Settle, wait-for, the observer, `step`, `annotate`, `diff`, `contentHash` and the event stream
are not implemented in this package: they are [`cu-bridge`](../../crates/cu-ffi/bridge), which
the C and Python bindings wrap as well. `crates/cu-ffi/conformance/vectors.json` pins their
behaviour (and that of the input primitives) for all of them;
`node --test test/conformance.test.mjs` replays every case through the public API of this
package, and `CU_CONFORMANCE_VECTORS=/path/to/vectors.json` points it at another copy.

The addon also exports a handful of underscore-prefixed functions (`_testPanic`,
`_testViewCount`, `_mockSetFrame`, ...). They exist for the test suite, are absent from the
typings, and are not API.
