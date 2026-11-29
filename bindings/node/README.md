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

`shot.pixels` aliases the capture backend's own allocation (`stride * height` bytes; rows may be
padded). Screenshots of the same frame return the same `Buffer`. Do not write to it.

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

```ts
try {
  await computer.tree();
} catch (error) {
  if (error instanceof PermissionDeniedError) console.error(`grant ${error.permission} in System Settings`);
  else throw error;
}
```

Async methods always reject (never throw synchronously), including for bad arguments.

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

Requirements: Node.js >= 18.17 and a Rust toolchain. `cargo build --no-default-features` (or
`npm run build -- --no-default-features`) leaves out the real macOS backend and builds only the
mock and the daemon client, which is enough to run the tests.

The package is laid out for prebuilt binaries the usual napi-rs way: `npm/darwin-arm64` and
`npm/darwin-x64` are the per-platform packages, `napi.targets` in `package.json` lists the
triples, and `lib/native.cjs` loads a local build first and the platform package second. A
release would build each target (`npm run build -- --target x86_64-apple-darwin`), collect the
binaries with `napi artifacts`, and let `napi prepublish` add the `optionalDependencies`.
Nothing here has been published.

## Layout

```
src/            Rust: NativeComputer, frames and zero-copy buffers, async tasks, error encoding
lib/native.*    addon loader and the generated native typings
lib/index.*     the public API (CJS implementation, ESM wrapper, hand-written typings)
lib/adapters.*  Anthropic, OpenAI and AI SDK tool adapters
test/           node:test suites and compile-time type checks
bench/          call-overhead benchmark
```
