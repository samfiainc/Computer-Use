// Memory stays bounded over many iterations, and V8 is told about native pixel memory.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import v8 from 'node:v8';
import vm from 'node:vm';

import { Computer } from 'computer-use-native';

const require = createRequire(import.meta.url);
const native = require('../lib/native.cjs');

v8.setFlagsFromString('--expose-gc');
const gc = vm.runInNewContext('gc');
const tick = () => new Promise((resolve) => setImmediate(resolve));
async function settle() {
  for (let i = 0; i < 8; i++) {
    gc();
    await tick();
  }
}
const MB = 1024 * 1024;

test('10,000 x (screenshot + tree + observation + pixels) does not grow memory', async () => {
  // A small screen keeps this fast; every iteration paints a new one, so each screenshot is a
  // distinct native allocation and a distinct external Buffer.
  const n = native.NativeComputer.mock();
  const computer = new Computer(n);
  const [width, height] = [48, 32];
  let checksum = 0;
  async function iterate(count) {
    for (let i = 0; i < count; i++) {
      n._mockSetFrame(width, height, i % 3 ? 0 : 8);
      const shot = await computer.screenshot();
      const pixels = shot.pixels;
      checksum += pixels[4] + pixels[pixels.length - 1] + pixels.length;
      const tree = await computer.tree();
      const observation = await computer.observe({ ocr: 'off', screenshot: true });
      checksum += tree.root.children.length + observation.marks.length + observation.screenshot.pixels[4];
      if (i % 97 === 0) checksum += shot.rgba().length + shot.pixelAt(1, 1)[3];
    }
  }

  await iterate(1000); // warm up: JIT, allocator arenas, the mock's own state
  await settle();
  const before = process.memoryUsage();
  const views = native._testViewCount();

  await iterate(10_000);
  await settle();
  const after = process.memoryUsage();

  assert.ok(checksum > 0);
  assert.equal(native._testViewCount(), views, 'the shared-buffer table is back at its baseline');
  const grew = (key) => after[key] - before[key];
  assert.ok(grew('external') < 2 * MB, `external grew by ${grew('external')} bytes`);
  assert.ok(grew('arrayBuffers') < 2 * MB, `arrayBuffers grew by ${grew('arrayBuffers')} bytes`);
  assert.ok(grew('heapUsed') < 8 * MB, `heapUsed grew by ${grew('heapUsed')} bytes`);
  // A leak of even one 6 KB frame per iteration would be 60 MB.
  assert.ok(grew('rss') < 48 * MB, `rss grew by ${grew('rss')} bytes`);
});

test('native pixel memory is visible to V8 and collected under its pressure', async () => {
  const n = native.NativeComputer.mock();
  const frameBytes = 1024 * 1024 * 4;
  await settle();
  const idle = process.memoryUsage();
  const views = native._testViewCount();

  // Held: the bytes show up as external memory (that is what lets V8 schedule collections).
  // The loops live in their own functions so no stack slot of this one keeps a Buffer alive.
  const hold = () => {
    const held = [];
    for (let i = 0; i < 8; i++) {
      n._mockSetFrame(1024, 1024, 0);
      held.push(n.captureSync().pixels());
    }
    const holding = process.memoryUsage();
    assert.ok(holding.external - idle.external >= 7 * frameBytes, `external rose by ${holding.external - idle.external}`);
    assert.equal(native._testViewCount(), views + 8);
  };
  hold();
  n._mockSetFrame(1, 1, 0);
  await settle();
  assert.ok(process.memoryUsage().external - idle.external < frameBytes);
  assert.equal(native._testViewCount(), views);

  // Churn 1.2 GB of distinct frames without ever calling gc(): V8 must collect on its own.
  const churn = async () => {
    let peak = 0;
    for (let i = 0; i < 300; i++) {
      n._mockSetFrame(1024, 1024, 0);
      const pixels = (await n.capture()).pixels();
      assert.equal(pixels[4], 1);
      if (i % 10 === 0) peak = Math.max(peak, process.memoryUsage().rss - idle.rss);
    }
    return peak;
  };
  const peak = await churn();
  assert.ok(peak < 600 * MB, `rss peaked ${Math.round(peak / MB)} MB above idle while churning 1200 MB of frames`);
  n._mockSetFrame(1, 1, 0);
  await settle();
  assert.equal(native._testViewCount(), views);
});
