# computer-use-native

Fast native computer use for macOS from Node.js and TypeScript: screen capture, synthetic
mouse and keyboard input, the accessibility tree, app and window control, on-device OCR, and
ready-made adapters for the Anthropic, OpenAI and AI SDK computer tools.

It is a thin [napi-rs](https://napi.rs) layer over the Rust toolkit in this repository. Native
calls run on the libuv thread pool and return Promises; calls that take microseconds also have
`*Sync` twins. Screenshot pixels are handed to JavaScript without copying.

> Status: not published to npm. Build it from source (below). macOS on Apple silicon or Intel.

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
to simulate the Accessibility permission, and `canonicalEvents({ take })`, which returns the
log in the toolkit's canonical form shared by the Rust, C and Python surfaces:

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
- No listener is left on the signal, so one long-lived signal can serve any number of calls.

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
await daemon.stop();
```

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
the calls finish on the pool and their results are dropped.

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
| `npm test` | `node --test` suite against the mock |
| `npm run typecheck` | Compiles `test/types.ts` against the published typings |
| `npm run bench` | Call-overhead benchmark against the mock |
| `scripts/verify-pack.sh` | Packs both npm packages as a release would, installs the tarballs into a throwaway project and smoke-tests them through `require`, `import` and `tsc` |

Requirements: Node.js >= 18.17 and a Rust toolchain. `cargo build --no-default-features` (or
`npm run build -- --no-default-features`) leaves out the real macOS backend and builds only the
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
                checked number conversions, test-only hooks
lib/native.*    addon loader and the generated native typings
lib/index.*     the public API (CJS implementation, ESM wrapper, hand-written typings)
lib/abort.cjs   AbortSignal plumbing shared by every asynchronous call
lib/adapters.*  Anthropic, OpenAI and AI SDK tool adapters
test/           node:test suites and compile-time type checks
bench/          call-overhead benchmark
scripts/        packaging verification
npm/            the per-platform packages that carry the prebuilt addon
```

The addon also exports a handful of underscore-prefixed functions (`_testPanic`,
`_testViewCount`, `_mockSetFrame`, ...). They exist for the test suite, are absent from the
typings, and are not API.
