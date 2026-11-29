// Screenshots: metadata, zero-copy pixels, encoders.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import zlib from 'node:zlib';

import { Computer } from 'computer-use-native';

const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

function pngSize(png) {
  assert.deepEqual(png.subarray(0, 8), PNG_SIGNATURE);
  assert.equal(png.toString('latin1', 12, 16), 'IHDR');
  return { width: png.readUInt32BE(16), height: png.readUInt32BE(20), bitDepth: png[24], colorType: png[25] };
}

/** Decode an 8-bit RGB / RGBA PNG with node's zlib, to check pixels end to end. */
function decodePng(png) {
  const { width, height, colorType } = pngSize(png);
  const channels = colorType === 6 ? 4 : 3;
  const idat = [];
  for (let offset = 8; offset < png.length; ) {
    const length = png.readUInt32BE(offset);
    if (png.toString('latin1', offset + 4, offset + 8) === 'IDAT') idat.push(png.subarray(offset + 8, offset + 8 + length));
    offset += 12 + length;
  }
  const raw = zlib.inflateSync(Buffer.concat(idat));
  const stride = width * channels;
  const out = Buffer.alloc(stride * height);
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (stride + 1)];
    const line = raw.subarray(y * (stride + 1) + 1, (y + 1) * (stride + 1));
    for (let x = 0; x < stride; x++) {
      const a = x >= channels ? out[y * stride + x - channels] : 0;
      const b = y > 0 ? out[(y - 1) * stride + x] : 0;
      const c = x >= channels && y > 0 ? out[(y - 1) * stride + x - channels] : 0;
      let predictor = 0;
      if (filter === 1) predictor = a;
      else if (filter === 2) predictor = b;
      else if (filter === 3) predictor = (a + b) >> 1;
      else if (filter === 4) {
        const p = a + b - c;
        const pa = Math.abs(p - a);
        const pb = Math.abs(p - b);
        const pc = Math.abs(p - c);
        predictor = pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
      }
      out[y * stride + x] = (line[x] + predictor) & 0xff;
    }
  }
  return { width, height, channels, data: out };
}

test('metadata', async () => {
  const computer = Computer.mock();
  const before = Date.now();
  const shot = await computer.screenshot();
  assert.equal(shot.width, 2560);
  assert.equal(shot.height, 1600);
  assert.equal(shot.stride, 2560 * 4);
  assert.equal(shot.format, 'bgra8');
  assert.equal(shot.scale, 2);
  assert.deepEqual(shot.bounds, { x: 0, y: 0, width: 1280, height: 800 });
  assert.ok(shot.capturedAt instanceof Date);
  assert.ok(Math.abs(shot.capturedAt.getTime() - before) < 5000);
  const next = computer.screenshotSync();
  assert.ok(next.sequence > shot.sequence);
  assert.deepEqual(shot.toPoint(2560, 1600), { x: 1280, y: 800 });
  assert.deepEqual(shot.toPixel({ x: 640, y: 400 }), { x: 1280, y: 800 });
  assert.equal(Object.prototype.toString.call(shot), '[object Screenshot]');
});

test('pixels are a zero-copy view of native memory', async () => {
  const computer = Computer.mock();
  const a = await computer.screenshot();
  const b = await computer.screenshot();
  const pixels = a.pixels;
  assert.ok(Buffer.isBuffer(pixels));
  assert.equal(pixels.length, 2560 * 1600 * 4);
  assert.equal(a.pixels, pixels, 'repeated reads return the same Buffer');

  // The test pattern is BGRA (x, y, x + y, 255).
  const at = (x, y) => [...pixels.subarray((y * 2560 + x) * 4, (y * 2560 + x) * 4 + 4)];
  assert.deepEqual(at(0, 0), [0, 0, 0, 255]);
  assert.deepEqual(at(10, 3), [10, 3, 13, 255]);
  assert.deepEqual(at(300, 700), [300 % 256, 700 % 256, 1000 % 256, 255]);
  assert.deepEqual(a.pixelAt(10, 3), [13, 3, 10, 255], 'pixelAt is RGBA');

  // Two captures of an unchanged mock screen share one allocation, so both screenshots hand
  // out the very same external Buffer: no second 16 MB allocation, no second backing store.
  assert.equal(b.pixels, pixels);
  assert.equal(b.pixels.buffer, pixels.buffer);

  // Memory accounting: holding many screenshots of the same frame costs no extra pixel memory.
  const baseline = process.memoryUsage().arrayBuffers;
  const shots = [];
  for (let i = 0; i < 50; i++) shots.push((await computer.screenshot()).pixels);
  const grown = process.memoryUsage().arrayBuffers - baseline;
  assert.ok(grown < 2560 * 1600 * 4, `50 screenshots grew arrayBuffers by ${grown} bytes`);
  assert.ok(shots.every((p) => p === pixels));
});

test('rgba() is an independent, mutable copy', async () => {
  const shot = await Computer.mock().screenshot();
  const rgba = shot.rgba();
  assert.equal(rgba.length, 2560 * 1600 * 4);
  assert.deepEqual([...rgba.subarray(40, 44)], [13 - 3, 0, 10, 255]);
  rgba.fill(7, 0, 4);
  assert.deepEqual([...shot.pixels.subarray(0, 4)], [0, 0, 0, 255]);
  assert.notEqual(shot.rgba().buffer, rgba.buffer);
});

test('png() round-trips the pixels', async () => {
  const shot = await Computer.mock().screenshot();
  const png = await shot.png();
  assert.deepEqual(pngSize(png), { width: 2560, height: 1600, bitDepth: 8, colorType: 2 });
  const decoded = decodePng(png);
  const rgb = (x, y) => [...decoded.data.subarray((y * 2560 + x) * 3, (y * 2560 + x) * 3 + 3)];
  assert.deepEqual(rgb(0, 0), [0, 0, 0]);
  assert.deepEqual(rgb(10, 3), [13, 3, 10]);
  assert.deepEqual(rgb(2559, 1599), [(2559 + 1599) % 256, 1599 % 256, 2559 % 256]);
  assert.deepEqual(shot.pngSync(), png);
});

test('fit shrinks before encoding', async () => {
  const shot = await Computer.mock().screenshot();
  assert.deepEqual(pngSize(await shot.png({ fit: 'points' })), { width: 1280, height: 800, bitDepth: 8, colorType: 2 });
  const claude = pngSize(await shot.png({ fit: 'claude' }));
  assert.ok(claude.width <= 1568 && claude.width * claude.height <= 1_150_000);
  assert.equal(Math.round((claude.width / claude.height) * 10), 16);
  assert.equal(pngSize(await shot.png({ maxDimension: 640 })).width, 640);
  assert.equal(pngSize(await shot.png({ fit: { maxShortEdge: 400 } })).height, 400);

  const encoded = await shot.encode({ fit: { maxLongEdge: 320 } });
  assert.deepEqual([encoded.width, encoded.height, encoded.mimeType], [320, 200, 'image/png']);
  assert.deepEqual(pngSize(encoded.data).width, 320);
  assert.deepEqual(shot.encodeSync({ fit: { maxLongEdge: 320 } }).data, encoded.data);
});

test('jpeg, qoi and webp', async () => {
  const shot = await Computer.mock().screenshot({ region: { x: 0, y: 0, width: 100, height: 100 } });
  const jpeg = await shot.jpeg();
  assert.deepEqual([...jpeg.subarray(0, 3)], [0xff, 0xd8, 0xff]);
  assert.deepEqual([...jpeg.subarray(-2)], [0xff, 0xd9]);
  const small = await shot.jpeg(10);
  const large = await shot.jpeg({ quality: 95 });
  assert.ok(small.length < jpeg.length && jpeg.length < large.length);
  assert.deepEqual(shot.jpegSync(10), small);
  assert.ok((await shot.jpeg({ quality: 80, maxDimension: 256 })).length < jpeg.length);

  const qoi = await shot.encode({ format: 'qoi' });
  assert.equal(qoi.data.toString('latin1', 0, 4), 'qoif');
  assert.equal(qoi.mimeType, 'image/qoi');
  const webp = await shot.encode({ format: 'webp', maxDimension: 128 });
  assert.equal(webp.data.toString('latin1', 0, 4), 'RIFF');
  assert.equal(webp.data.toString('latin1', 8, 12), 'WEBP');
});

test('capture options reach the backend', async () => {
  const computer = Computer.mock();
  assert.equal((await computer.screenshot({ display: 1 })).width, 2560);
  assert.equal((await computer.screenshot({ window: 1, showCursor: true, maxAgeMs: 50 })).width, 2560);
  assert.equal(computer.screenshotSync({ maxDimension: 4000 }).height, 1600);
});

test('pixel buffers stay valid after the screenshot object is gone', async () => {
  let pixels = (await Computer.mock().screenshot()).pixels;
  if (globalThis.gc) globalThis.gc();
  await new Promise((resolve) => setTimeout(resolve, 10));
  assert.deepEqual([...pixels.subarray(4, 8)], [1, 0, 1, 255]);
  pixels = null;
});
