// Lifetime and aliasing of the zero-copy pixel Buffers, and the table that keeps one external
// backing store per native allocation. Uses private hooks (`_mockSetFrame`, `_testViewCount`,
// `_testForceCopy`) to get distinct, small, padded and empty frames out of the mock.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import v8 from 'node:v8';
import vm from 'node:vm';
import { MessageChannel } from 'node:worker_threads';

import { Computer, InvalidArgumentError } from 'computer-use-native';

const require = createRequire(import.meta.url);
const native = require('../lib/native.cjs');

v8.setFlagsFromString('--expose-gc');
const gc = vm.runInNewContext('gc');
const tick = () => new Promise((resolve) => setImmediate(resolve));
async function settle() {
  for (let i = 0; i < 6; i++) {
    gc();
    await tick();
  }
}

/** The bytes `_mockSetFrame(width, height, padding)` paints. */
function pattern(width, height, padding = 0) {
  const stride = width * 4 + padding;
  const out = Buffer.alloc(stride * height, 0xaa);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) out.set([x % 256, y % 256, (x + y) % 256, 255], y * stride + x * 4);
  }
  return out;
}

/** A mock whose screen is its own allocation, not the process-wide default frame. */
function mockWith(width, height, padding = 0) {
  const n = native.NativeComputer.mock();
  n._mockSetFrame(width, height, padding);
  return { n, computer: new Computer(n) };
}

test('a Buffer outlives its screenshot, its computer and the frame the mock held', async () => {
  await settle();
  const baseline = native._testViewCount();
  const expected = pattern(300, 200);
  let pixels = await (async () => {
    const { n, computer } = mockWith(300, 200);
    const shot = await computer.screenshot();
    const view = shot.pixels;
    n._mockSetFrame(1, 1, 0); // the mock drops its reference to the 300x200 allocation
    return view;
  })();
  assert.equal(native._testViewCount(), baseline + 1);
  // Churn the allocator so freed memory would be reused, then collect everything collectable.
  const churn = Array.from({ length: 64 }, () => Buffer.alloc(300 * 200 * 4, 0x55));
  await settle();
  assert.equal(churn.length, 64);
  assert.equal(pixels.length, expected.length);
  assert.ok(pixels.equals(expected), 'every byte is intact after the owners were collected');
  assert.equal(native._testViewCount(), baseline + 1, 'the entry lives exactly as long as the Buffer');
  pixels = null;
  await settle();
  assert.equal(native._testViewCount(), baseline, 'and is removed once the Buffer is collected');
});

test('one allocation is never wrapped twice: every export is the same Buffer', async () => {
  await settle();
  const baseline = native._testViewCount();
  const { n, computer } = mockWith(64, 32);
  const frames = Array.from({ length: 20 }, () => n.captureSync());
  const views = frames.map((f) => f.pixels());
  assert.ok(views.every((v) => v === views[0]));
  assert.equal((await computer.screenshot()).pixels, views[0]);
  assert.equal((await computer.observe({ screenshot: true, ocr: 'off' })).screenshot.pixels, views[0]);
  assert.equal(native._testViewCount(), baseline + 1);
  // A different allocation gets its own Buffer.
  n._mockSetFrame(64, 32, 0);
  const other = n.captureSync().pixels();
  assert.notEqual(other, views[0]);
  assert.notEqual(other.buffer, views[0].buffer);
  assert.ok(other.equals(views[0]));
  assert.equal(native._testViewCount(), baseline + 2);
});

test('collected views do not pile up: the table returns to its baseline', async () => {
  await settle();
  const baseline = native._testViewCount();
  const { n } = mockWith(16, 16);
  for (let i = 0; i < 500; i++) {
    n._mockSetFrame(16, 16, 0);
    assert.equal(n.captureSync().pixels().length, 16 * 16 * 4);
    if (i % 50 === 0) await tick();
  }
  await settle();
  assert.equal(native._testViewCount(), baseline);
});

test('a view that was collected but not finalized yet is replaced by a correct copy', async () => {
  const { n } = mockWith(32, 32);
  const expected = pattern(32, 32);
  // No yield to the event loop inside this loop, so finalizers cannot run in between.
  for (let i = 0; i < 50; i++) {
    const frame = n.captureSync();
    assert.ok(frame.pixels().equals(expected));
    gc();
  }
  await settle();
  assert.ok(n.captureSync().pixels().equals(expected));
});

test('detaching the ArrayBuffer does not poison later reads', { skip: typeof ArrayBuffer.prototype.transfer !== 'function' }, async () => {
  const { computer } = mockWith(40, 30);
  const expected = pattern(40, 30);
  const shot = await computer.screenshot();
  const view = shot.pixels;
  const moved = view.buffer.transfer();
  assert.equal(view.length, 0, 'the old Buffer is detached');
  assert.ok(Buffer.from(moved).equals(expected), 'the memory moved with the ArrayBuffer and is still alive');
  // The same Screenshot, and new screenshots of the same frame, hand out whole pixels again.
  assert.ok(shot.pixels.equals(expected));
  assert.ok((await computer.screenshot()).pixels.equals(expected));
  assert.deepEqual(shot.pixelAt(3, 2), [5, 2, 3, 255]);
  assert.ok((await shot.png()).length > 0);
});

test('external pixels cannot be transferred away; cloning leaves them intact', async () => {
  const { computer } = mockWith(40, 30);
  const expected = pattern(40, 30);
  const shot = await computer.screenshot();
  const view = shot.pixels;
  for (const attempt of [
    () => structuredClone(view.buffer, { transfer: [view.buffer] }),
    () => {
      const { port1, port2 } = new MessageChannel();
      try {
        port1.postMessage(view, [view.buffer]);
      } finally {
        port1.close();
        port2.close();
      }
    },
  ]) {
    try {
      attempt();
    } catch (error) {
      assert.equal(error.name, 'DataCloneError');
    }
    // Whether the runtime refused or silently copied, this side still has every byte.
    assert.ok(shot.pixels.equals(expected));
  }
});

test('runtimes without external buffers get private copies', async () => {
  await settle();
  const { n, computer } = mockWith(48, 24);
  const expected = pattern(48, 24);
  const baseline = native._testViewCount();
  native._testForceCopy(true);
  try {
    const a = await computer.screenshot();
    const b = await computer.screenshot();
    assert.ok(a.pixels.equals(expected));
    assert.equal(a.pixels, a.pixels, 'still one Buffer per Screenshot');
    assert.notEqual(a.pixels, b.pixels);
    a.pixels.fill(0);
    assert.ok(b.pixels.equals(expected), 'a copy is private');
    assert.deepEqual(a.pixelAt(1, 1), [2, 1, 1, 255], 'and the frame itself is untouched');
    assert.equal(native._testViewCount(), baseline, 'copies are not tracked');
    assert.ok((await a.png()).equals(await b.png()));
  } finally {
    native._testForceCopy(false);
  }
  assert.equal(n.captureSync().pixels(), n.captureSync().pixels());
});

test('rows with padding: stride, pixels, rgba and encoders agree', async () => {
  const { computer } = mockWith(5, 3, 12);
  const shot = await computer.screenshot();
  assert.deepEqual([shot.width, shot.height, shot.stride], [5, 3, 32]);
  assert.ok(shot.pixels.equals(pattern(5, 3, 12)));
  assert.equal(shot.pixels.length, 32 * 3);
  const rgba = shot.rgba();
  assert.equal(rgba.length, 5 * 3 * 4);
  for (let y = 0; y < 3; y++) {
    for (let x = 0; x < 5; x++) {
      const want = [(x + y) % 256, y, x, 255];
      assert.deepEqual(shot.pixelAt(x, y), want);
      assert.deepEqual([...rgba.subarray((y * 5 + x) * 4, (y * 5 + x) * 4 + 4)], want);
    }
  }
  const png = await shot.png();
  assert.deepEqual([png.readUInt32BE(16), png.readUInt32BE(20)], [5, 3]);
  assert.ok(png.equals(shot.pngSync()));
  assert.equal((await shot.encode({ format: 'qoi' })).data.readUInt32BE(4), 5);
  assert.throws(() => shot.pixelAt(5, 0), InvalidArgumentError);
});

test('empty frames are handled without crashing', async () => {
  for (const [w, h] of [
    [0, 0],
    [0, 4],
    [4, 0],
  ]) {
    const { computer } = mockWith(w, h);
    const shot = await computer.screenshot();
    assert.deepEqual([shot.width, shot.height], [w, h]);
    assert.equal(shot.pixels.length, 0);
    assert.equal(shot.pixels, shot.pixels);
    assert.equal(shot.rgba().length, 0);
    assert.throws(() => shot.pixelAt(0, 0), InvalidArgumentError);
    // Encoding nothing is an error, not a crash.
    for (const format of ['png', 'jpeg', 'qoi', 'webp']) {
      await assert.rejects(shot.encode({ format }), InvalidArgumentError, `${format} ${w}x${h}`);
      assert.throws(() => shot.encodeSync({ format }), InvalidArgumentError);
    }
    await computer.observe({ screenshot: true, ocr: 'always' });
  }
});

test('pixelAt accepts fractional coordinates and rejects everything outside the frame', async () => {
  const { computer } = mockWith(8, 8);
  const shot = await computer.screenshot();
  assert.deepEqual(shot.pixelAt(2.9, 3.2), shot.pixelAt(2, 3));
  for (const [x, y] of [
    [-1, 0],
    [0, -0.5],
    [8, 0],
    [0, 8],
    [NaN, 0],
    [Infinity, 0],
    [2 ** 32, 0],
    [2 ** 32 + 1, 1],
  ]) {
    assert.throws(() => shot.pixelAt(x, y), InvalidArgumentError, `${x},${y}`);
  }
});
