// Screenshot.annotate / diff / contentHash, and the lifetime of the pixel Buffers of frames
// that come out of annotate, settle, step and observer turns.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import v8 from 'node:v8';
import vm from 'node:vm';

import { Computer, InvalidArgumentError, Screenshot } from 'computer-use-native';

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

const QUICK = { quietMs: 5, maxWaitMs: 500, reactionWindowMs: 0, pollMs: 1 };
const BOX = [{ rect: { x: 300, y: 400, width: 80, height: 30 }, label: '1' }];

/** A mock whose screen is its own small allocation. */
function mockWith(width, height, padding = 0) {
  const n = native.NativeComputer.mock();
  n._mockSetFrame(width, height, padding);
  return { n, computer: new Computer(n) };
}

test('contentHash is the 16-hex-digit hash every binding computes', async () => {
  const computer = Computer.mock();
  const shot = await computer.screenshot();
  const hash = await shot.contentHash();
  assert.equal(hash, '048a732aa68aac92', 'the default mock screen, as pinned by the conformance vectors');
  assert.equal(shot.contentHashSync(), hash);
  assert.equal(await (await computer.screenshot()).contentHash(), hash, 'equal pixels hash equal');
  assert.match(hash, /^[0-9a-f]{16}$/);
  // Row padding does not count; size does.
  const plain = await mockWith(40, 30, 0).computer.screenshot();
  const padded = await mockWith(40, 30, 12).computer.screenshot();
  assert.notEqual(plain.stride, padded.stride);
  assert.equal(plain.contentHashSync(), padded.contentHashSync());
  assert.notEqual(plain.contentHashSync(), (await mockWith(30, 40).computer.screenshot()).contentHashSync());
  // An empty frame has a hash too.
  assert.match((await mockWith(0, 0).computer.screenshot()).contentHashSync(), /^[0-9a-f]{16}$/);
});

test('annotate draws on a copy and leaves the original alone', async () => {
  const computer = Computer.mock();
  const shot = await computer.screenshot();
  const before = shot.contentHashSync();
  const marked = await shot.annotate(BOX);
  assert.ok(marked instanceof Screenshot);
  assert.deepEqual([marked.width, marked.height, marked.stride, marked.format, marked.scale], [shot.width, shot.height, shot.stride, shot.format, shot.scale]);
  assert.deepEqual(marked.bounds, shot.bounds);
  assert.notEqual(marked.contentHashSync(), before);
  assert.equal(shot.contentHashSync(), before, 'the original is untouched');
  assert.notEqual(marked.pixels, shot.pixels);
  assert.notEqual(marked.pixels.buffer, shot.pixels.buffer, 'a separate allocation');
  // Deterministic, and the same through the sync twin.
  assert.equal((await shot.annotate(BOX)).contentHashSync(), marked.contentHashSync());
  assert.equal(shot.annotateSync(BOX).contentHashSync(), marked.contentHashSync());
  // The outline was drawn where the rectangle is (points -> pixels at 2x).
  const diff = await shot.diff(marked);
  assert.equal(diff.identical, false);
  assert.ok(diff.bounds.x >= 280 && diff.bounds.x <= 300 && diff.bounds.y <= 400, JSON.stringify(diff.bounds));
  assert.ok(diff.bounds.x + diff.bounds.width >= 380);
  // No marks: an identical copy.
  assert.equal((await shot.annotate([])).contentHashSync(), before);
  // A mark far outside the frame draws no outline; the toolkit still puts its tag at the
  // nearest edge of the picture (reported upstream: cu-bridge documents such marks as
  // clipped away). Either way nothing is drawn out of bounds.
  const off = await shot.diff(await shot.annotate([{ rect: { x: 9000, y: 9000, width: 5, height: 5 } }]));
  assert.ok(off.identical || (off.bounding.x + off.bounding.width <= 2560 && off.bounding.y + off.bounding.height <= 1600 && off.changedFraction < 0.001));
  // Labels default to index, then to position; a style changes the picture.
  const styled = await shot.annotate(BOX, { thickness: 3, fontScale: 2, fillAlpha: 60, palette: ['#ff0000', [0, 0, 255], [0, 255, 0, 128], '#00ff0080'] });
  assert.notEqual(styled.contentHashSync(), marked.contentHashSync());
  assert.equal(
    (await shot.annotate(BOX, { thickness: 3, font_scale: 2, fill_alpha: 60, palette: ['#ff0000', [0, 0, 255], [0, 255, 0, 128], '#00ff0080'] })).contentHashSync(),
    styled.contentHashSync(),
    'snake_case style keys are the same style',
  );
  assert.notEqual(
    (await shot.annotate([{ rect: BOX[0].rect, index: 7 }])).contentHashSync(),
    (await shot.annotate([{ rect: BOX[0].rect, index: 8 }])).contentHashSync(),
  );
  // The result is a full Screenshot: it encodes, and can be annotated again.
  const png = await marked.png({ maxDimension: 256 });
  assert.equal(png.readUInt32BE(16), 256);
  assert.notEqual((await marked.annotate([{ rect: { x: 10, y: 10, width: 40, height: 40 } }])).contentHashSync(), marked.contentHashSync());
});

test('annotate takes an observation, a turn or a step result and draws its marks', async () => {
  const computer = Computer.mock();
  const shot = await computer.screenshot();
  const observation = await computer.observe({ ocr: 'off' });
  const fromObservation = await shot.annotate(observation);
  assert.equal(fromObservation.contentHashSync(), 'a99eddb4602d9c57', 'as pinned by the conformance vectors');
  assert.equal(shot.annotateSync(observation).contentHashSync(), 'a99eddb4602d9c57');
  const turn = await computer.observer({ ocr: 'off' }).observe();
  assert.equal((await shot.annotate(turn)).contentHashSync(), 'a99eddb4602d9c57');
  assert.equal((await shot.annotate(turn.observation, { thickness: 1.5 })).contentHashSync(), 'a99eddb4602d9c57');
  const step = await computer.step([], { settle: false, observe: { options: { ocr: 'off' } } });
  assert.equal(shot.annotateSync(step.observation).contentHashSync(), 'a99eddb4602d9c57');
  // The same boxes by hand.
  const boxes = observation.marks.map((m) => ({ rect: m.frame, label: String(m.index) }));
  assert.equal((await shot.annotate(boxes)).contentHashSync(), 'a99eddb4602d9c57');
  // The screenshot an observation carries can be annotated with it.
  const withShot = await computer.observe({ ocr: 'off', screenshot: true });
  assert.equal((await withShot.screenshot.annotate(withShot)).contentHashSync(), 'a99eddb4602d9c57');
});

test('diff reports changed tiles in pixels and their bounds in points', async () => {
  const computer = Computer.mock();
  const a = await computer.screenshot();
  const same = await a.diff(await computer.screenshot());
  assert.deepEqual(same, { identical: true, changedFraction: 0, changedTiles: 0, totalTiles: 4000, rects: [], bounding: null, bounds: null });
  const b = await a.annotate([{ rect: { x: 0, y: 0, width: 8, height: 8 } }]);
  const diff = await a.diff(b, { tile: 16 });
  assert.equal(diff.identical, false);
  assert.ok(diff.changedTiles >= 1 && diff.changedTiles <= 16, `${diff.changedTiles}`);
  assert.equal(diff.totalTiles, 160 * 100);
  assert.ok(diff.changedFraction > 0 && diff.changedFraction < 0.01);
  assert.deepEqual([diff.bounding.x, diff.bounding.y], [0, 0]);
  assert.deepEqual([diff.bounds.x, diff.bounds.y, diff.bounds.width], [0, 0, diff.bounding.width / 2]);
  assert.ok(diff.rects.length >= 1 && diff.rects.every((r) => r.width % 16 === 0));
  assert.deepEqual(a.diffSync(b, { tile: 16 }), diff);
  assert.equal((await a.diff(b, { tile: 64, maxRects: 1 })).rects.length, 1);
  assert.deepEqual(await a.diff(b, { tile: 64, max_rects: 1, merge_slack: 0.5, tolerance: 0 }), await a.diff(b, { tile: 64, maxRects: 1, mergeSlack: 0.5 }));
  // A tolerance above the largest channel difference hides the change.
  assert.equal((await a.diff(b, { tolerance: 255 })).identical, true);
});

test('hostile marks, styles and diff arguments are invalid arguments, never a crash', async () => {
  const computer = Computer.mock();
  const shot = await computer.screenshot();
  const rect = { x: 0, y: 0, width: 1, height: 1 };
  const cyclic = [{ rect }];
  cyclic[0].self = cyclic;
  for (const [marks, style] of [
    [{}, undefined],
    [undefined, undefined],
    [null, undefined],
    ['12', undefined],
    [5, undefined],
    [[{ label: '1' }], undefined],
    [[null], undefined],
    [[5], undefined],
    [[{ rect: { x: 0, y: 0, width: 1, height: '1' } }], undefined],
    [[{ rect: { x: 0, y: 0, width: -1, height: 1 } }], undefined],
    [[{ rect: { x: NaN, y: 0, width: 1, height: 1 } }], undefined],
    [[{ rect: { x: Infinity, y: 0, width: 1, height: 1 } }], undefined],
    [[{ rect, label: 'x'.repeat(65) }], undefined],
    [[{ rect, label: {} }], undefined],
    [[{ rect, label: 1n }], undefined],
    [cyclic, undefined],
    [Array.from({ length: 10_001 }, () => ({ rect })), undefined],
    [[{ rect }], { palette: [] }],
    [[{ rect }], { palette: ['red'] }],
    [[{ rect }], { palette: [[1, 2, 300]] }],
    [[{ rect }], { palette: Array.from({ length: 257 }, () => '#000000') }],
    [[{ rect }], { fontScale: 0 }],
    [[{ rect }], { fontScale: 17 }],
    [[{ rect }], { fillAlpha: 256 }],
    [[{ rect }], { thickness: -1 }],
    [[{ rect }], { thickness: NaN }],
    [[{ rect }], { colour: 1 }],
    [[{ rect }], 'bold'],
    [[{ rect }], 3],
  ]) {
    const what = `${JSON.stringify(marks, (k, v) => (typeof v === 'bigint' ? `${v}n` : k === 'self' ? '[cycle]' : v))?.slice(0, 80)} ${JSON.stringify(style)}`;
    await assert.rejects(shot.annotate(marks, style), InvalidArgumentError, what);
    assert.throws(() => shot.annotateSync(marks, style), InvalidArgumentError, what);
  }
  // 10,000 marks is the limit, and it works.
  const many = Array.from({ length: 10_000 }, (_, i) => ({ rect: { x: (i % 100) * 12, y: Math.floor(i / 100) * 8, width: 10, height: 6 } }));
  assert.equal((await shot.annotate(many)).width, 2560);

  const other = await mockWith(32, 48).computer.screenshot();
  for (const [b, options] of [
    [other, undefined],
    [undefined, undefined],
    [null, undefined],
    [{}, undefined],
    [shot.pixels, undefined],
    [shot.native, undefined],
    [shot, { tile: 0 }],
    [shot, { tile: 4097 }],
    [shot, { tile: 1.5 }],
    [shot, { tolerance: 256 }],
    [shot, { maxRects: 0 }],
    [shot, { mergeSlack: -1 }],
    [shot, { tiles: 1 }],
    [shot, { tile: NaN }],
    [shot, 16],
  ]) {
    await assert.rejects(shot.diff(b, options), InvalidArgumentError, JSON.stringify(options));
    assert.throws(() => shot.diffSync(b, options), InvalidArgumentError, JSON.stringify(options));
  }
  // Empty frames: nothing to draw on or compare.
  for (const [w, h] of [[0, 0], [0, 4], [4, 0]]) {
    const empty = await mockWith(w, h).computer.screenshot();
    await assert.rejects(empty.annotate([{ rect }]), InvalidArgumentError);
    assert.throws(() => empty.annotateSync([]), InvalidArgumentError);
    await assert.rejects(empty.diff(empty), InvalidArgumentError);
    assert.throws(() => empty.diffSync(empty), InvalidArgumentError);
  }
  // Padded rows and tiny frames are fine.
  const padded = await mockWith(5, 3, 12).computer.screenshot();
  const marked = await padded.annotate([{ rect: { x: 0, y: 0, width: 1280, height: 800 } }]);
  assert.deepEqual([marked.width, marked.height], [5, 3]);
  assert.equal((await padded.diff(marked)).identical, false);
  assert.equal((await mockWith(1, 1).computer.screenshot()).annotateSync([{ rect }]).width, 1);
});

test('an annotated frame owns its pixels: the view outlives every screenshot involved', async () => {
  await settle();
  const baseline = native._testViewCount();
  let pixels = await (async () => {
    const { n, computer } = mockWith(300, 200);
    const shot = await computer.screenshot();
    const marked = await shot.annotate([{ rect: { x: 100, y: 100, width: 200, height: 200 } }]);
    n._mockSetFrame(1, 1, 0);
    return marked.pixels;
  })();
  const expected = Buffer.from(pixels);
  assert.equal(native._testViewCount(), baseline + 1);
  const churn = Array.from({ length: 64 }, () => Buffer.alloc(300 * 200 * 4, 0x55));
  await settle();
  assert.equal(churn.length, 64);
  assert.equal(pixels.length, 300 * 200 * 4);
  assert.ok(pixels.equals(expected), 'every byte is intact after the screenshots were collected');
  assert.equal(native._testViewCount(), baseline + 1);
  pixels = null;
  await settle();
  assert.equal(native._testViewCount(), baseline, 'released once the Buffer is collected');
});

test('frames from settle, actAndSettle, step and turns share the one view of their allocation', async () => {
  await settle();
  const baseline = native._testViewCount();
  const { n, computer } = mockWith(64, 32);
  const view = (await computer.screenshot()).pixels;
  const observer = computer.observer({ ocr: 'off', screenshot: true });
  const sources = [
    (await computer.settle(QUICK)).screenshot,
    (await computer.actAndSettle([{ type: 'type_text', text: 'x' }], QUICK)).screenshot,
    (await computer.step([], { settle: QUICK })).screenshot,
    (await computer.step([], { settle: false, observe: { options: { ocr: 'off', screenshot: true } } })).screenshot,
    (await observer.observe()).observation.screenshot,
    (await computer.step([], { settle: false, observe: true, observer })).screenshot,
  ];
  for (const [i, shot] of sources.entries()) {
    assert.ok(shot instanceof Screenshot, `source ${i}`);
    assert.equal(shot.pixels, view, `source ${i} hands out the same Buffer`);
  }
  assert.equal(native._testViewCount(), baseline + 1, 'one external view for the one allocation');
  // An annotated copy is its own allocation with its own (single) view.
  const marked = await sources[0].annotate([{ rect: { x: 0, y: 0, width: 10, height: 10 } }]);
  assert.notEqual(marked.pixels, view);
  assert.equal(marked.pixels, marked.pixels);
  assert.equal(native._testViewCount(), baseline + 2);
  assert.ok(view.equals(n.captureSync().pixels()), 'annotating did not write into the shared frame');
});

test('runtimes without external buffers get copies of annotated and settled frames too', async () => {
  const { computer } = mockWith(48, 24);
  const baseline = native._testViewCount();
  native._testForceCopy(true);
  try {
    const settled = (await computer.settle(QUICK)).screenshot;
    const marked = await settled.annotate([{ rect: { x: 0, y: 0, width: 20, height: 10 } }]);
    assert.equal(settled.pixels.length, 48 * 24 * 4);
    assert.equal(marked.pixels.length, 48 * 24 * 4);
    const hash = marked.contentHashSync();
    marked.pixels.fill(0);
    assert.equal(marked.contentHashSync(), hash, 'a copy: writing to it does not reach the frame');
    assert.equal(native._testViewCount(), baseline);
  } finally {
    native._testForceCopy(false);
  }
});

test('collected views of annotated frames do not pile up under GC pressure', async () => {
  await settle();
  const baseline = native._testViewCount();
  const { computer } = mockWith(32, 32);
  const shot = await computer.screenshot();
  let checksum = 0;
  for (let i = 0; i < 400; i++) {
    const marked = i % 2 ? shot.annotateSync([{ rect: { x: i % 600, y: 0, width: 300, height: 300 }, index: i }]) : await shot.annotate([{ rect: { x: 0, y: i % 300, width: 300, height: 300 }, index: i }]);
    checksum += marked.pixels[5] + marked.pixels.length;
    if (i % 40 === 0) gc();
  }
  assert.ok(checksum > 0);
  await settle();
  assert.equal(native._testViewCount(), baseline + (shot.pixels ? 1 : 0));
});
