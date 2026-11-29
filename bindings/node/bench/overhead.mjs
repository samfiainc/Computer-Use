// Call overhead of the bindings, measured against the in-memory mock backend (whose own work is
// a mutex lock and a Vec push), so the numbers are the cost of crossing into native code and
// back. Run with `npm run bench` after `npm run build`.
//
//   sync      one N-API call on the calling thread
//   await     one Promise round trip through the libuv thread pool, awaited one at a time
//   parallel  the same, 1000 in flight at once (amortized per call)

import { Computer, executeAnthropicToolCall } from '../lib/index.mjs';

const computer = Computer.mock();
const rows = [];

function fmt(ns) {
  if (ns < 1e3) return `${ns.toFixed(0)} ns`;
  if (ns < 1e6) return `${(ns / 1e3).toFixed(2)} us`;
  return `${(ns / 1e6).toFixed(2)} ms`;
}

function record(mode, name, ns) {
  rows.push({ mode, name, 'per call': fmt(ns), 'calls/s': Math.round(1e9 / ns).toLocaleString('en-US') });
  computer.mock.takeEvents();
}

function sync(name, fn, iterations = 200_000) {
  for (let i = 0; i < Math.min(iterations, 2_000); i++) fn(i);
  computer.mock.takeEvents();
  const start = process.hrtime.bigint();
  for (let i = 0; i < iterations; i++) fn(i);
  record('sync', name, Number(process.hrtime.bigint() - start) / iterations);
}

async function serial(name, fn, iterations = 20_000) {
  for (let i = 0; i < Math.min(iterations, 500); i++) await fn(i);
  computer.mock.takeEvents();
  const start = process.hrtime.bigint();
  for (let i = 0; i < iterations; i++) await fn(i);
  record('await', name, Number(process.hrtime.bigint() - start) / iterations);
}

async function parallel(name, fn, rounds = 20, width = 1000) {
  await Promise.all(Array.from({ length: width }, (_, i) => fn(i)));
  computer.mock.takeEvents();
  const start = process.hrtime.bigint();
  for (let r = 0; r < rounds; r++) {
    const pending = new Array(width);
    for (let i = 0; i < width; i++) pending[i] = fn(i);
    await Promise.all(pending);
    computer.mock.takeEvents();
  }
  record('parallel', name, Number(process.hrtime.bigint() - start) / (rounds * width));
}

sync('cursorPositionSync()', () => computer.cursorPositionSync());
sync('moveSync(x, y)', (i) => computer.moveSync(i & 1023, 5), 100_000);
sync('clickSync(x, y)', (i) => computer.clickSync(i & 1023, 5), 100_000);
sync("typeSync('hello')", () => computer.typeSync('hello'), 100_000);
sync("keySync('cmd+c')", () => computer.keySync('cmd+c'), 100_000);
sync("performSync({type:'scroll'})", () => computer.performSync({ type: 'scroll', dy: 10 }), 100_000);
sync('permissionsSync()', () => computer.permissionsSync());
sync('appsSync()', () => computer.appsSync(), 50_000);
sync('windowsSync()', () => computer.windowsSync(), 50_000);
sync('screenshotSync()', () => computer.screenshotSync(), 50_000);
sync('screenshotSync().pixels', () => computer.screenshotSync().pixels, 50_000);

await serial('move(x, y)', (i) => computer.move(i & 1023, 5));
await serial('click(x, y)', (i) => computer.click(i & 1023, 5));
await serial("type('hello')", () => computer.type('hello'));
await serial('cursorPosition()', () => computer.cursorPosition());
await serial('apps()', () => computer.apps());
await serial('screenshot()', () => computer.screenshot());
await serial('tree()', () => computer.tree(), 10_000);
await serial("find('button')", () => computer.find('button'), 10_000);
await serial("observe({ocr:'off'})", () => computer.observe({ ocr: 'off' }), 5_000);
await serial('anthropic left_click', (i) =>
  executeAnthropicToolCall(computer, { type: 'tool_use', id: 't', name: 'left_click', toolset_name: 'computer', input: { coordinate: [i & 1023, 5] } }),
);

await parallel('move(x, y)', (i) => computer.move(i, 5));
await parallel('click(x, y)', (i) => computer.click(i, 5));
await parallel('screenshot()', () => computer.screenshot());
await parallel('tree()', () => computer.tree(), 10);

// Encoding is real work, not overhead; listed for scale (2560x1600 mock frame).
const shot = await computer.screenshot();
await serial('png() 2560x1600', () => shot.png(), 20);
await serial("png({fit:'points'}) -> 1280x800", () => shot.png({ fit: 'points' }), 30);
await serial('jpeg(80) 2560x1600', () => shot.jpeg(80), 30);

console.log(`node ${process.version}, ${process.platform}-${process.arch}, UV_THREADPOOL_SIZE=${process.env.UV_THREADPOOL_SIZE ?? 4}`);
console.table(rows);
