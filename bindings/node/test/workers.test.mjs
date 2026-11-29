// The addon loaded in several threads at once: every environment gets its own classes, the
// view table stays consistent across them, and tearing a worker down mid-flight is harmless.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import v8 from 'node:v8';
import vm from 'node:vm';
import { Worker } from 'node:worker_threads';

import { Computer } from 'computer-use-native';

const require = createRequire(import.meta.url);
const native = require('../lib/native.cjs');
const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..');

v8.setFlagsFromString('--expose-gc');
const gc = vm.runInNewContext('gc');
const tick = () => new Promise((resolve) => setImmediate(resolve));
async function settle() {
  for (let i = 0; i < 6; i++) {
    gc();
    await tick();
  }
}

// Runs in the worker. `mode` decides how it ends; it always reports before ending.
const WORKER = `
const { parentPort, workerData } = require('node:worker_threads');
const { Computer } = require(workerData.root);
const native = require(workerData.root + '/lib/native.cjs');
(async () => {
  const computer = Computer.mock();
  const shot = await computer.screenshot();          // the process-wide default frame
  const shared = shot.pixels;
  const own = native.NativeComputer.mock();
  own._mockSetFrame(128, 128, 0);                    // an allocation only this thread exports
  const mine = own.captureSync().pixels();
  globalThis.keep = [shot, shared, mine, own, computer];
  await computer.click(1, 2);
  if (workerData.mode === 'busy') {
    for (let i = 0; i < 12; i++) computer.perform({ type: 'wait', ms: 200 }).catch(() => {});
    for (let i = 0; i < 12; i++) computer.screenshot().then((s) => s.png({ maxDimension: 256 })).catch(() => {});
    for (let i = 0; i < 12; i++) computer.tree().catch(() => {});
    native._testPanicTask(0).catch(() => {});
  }
  parentPort.postMessage({
    sharedLength: shared.length,
    sharedSample: [...shared.subarray(4, 8)],
    sharedIsCopy: shared !== (await computer.screenshot()).pixels || undefined,
    mineLength: mine.length,
    events: computer.mock.events().length,
    views: native._testViewCount(),
    panic: (() => { try { native._testPanic(0); } catch (e) { return e.message; } })(),
  });
  // Stay alive, holding the Buffers, until the parent terminates this thread.
  if (workerData.mode === 'idle' || workerData.mode === 'busy') setInterval(() => {}, 1000);
  if (workerData.mode === 'exit') process.exit(0);
  if (workerData.mode === 'throw') throw new Error('worker failed on purpose');
})();
`;

function spawn(mode) {
  const worker = new Worker(WORKER, { eval: true, workerData: { root, mode } });
  const message = new Promise((resolve, reject) => {
    worker.once('message', resolve);
    worker.once('error', reject);
  });
  const exited = new Promise((resolve) => worker.once('exit', resolve));
  worker.on('error', () => {});
  return { worker, message, exited };
}

// Must run first: it needs the default frame not to have been exported by this thread yet.
test('a view owned by another thread is copied here, and taken over once that thread is gone', async (t) => {
  const computer = Computer.mock();
  const { worker, message } = spawn('idle');
  t.after(() => worker.terminate());
  const report = await message; // the worker now owns the external view of the default frame
  assert.equal(report.views, 2);
  const a = (await computer.screenshot()).pixels;
  const b = (await computer.screenshot()).pixels;
  assert.notEqual(a, b, 'another environment owns the view, so this thread gets copies');
  assert.ok(a.equals(b));
  assert.deepEqual([...a.subarray(4, 8)], [1, 0, 1, 255]);
  assert.equal(native._testViewCount(), 2, 'copies are not tracked');
  await worker.terminate();
  await settle();
  assert.equal(native._testViewCount(), 0, "the dead thread's entries are gone");
  const c = (await computer.screenshot()).pixels;
  const d = (await computer.screenshot()).pixels;
  assert.equal(c, d, 'now this thread owns the zero-copy view');
  assert.ok(c.equals(a));
  assert.equal(native._testViewCount(), 1);
});

test('main thread and workers use the addon at the same time', async (t) => {
  const computer = Computer.mock();
  // Let views left by earlier tests be finalized first: a view that was collected but not yet
  // finalized would make this thread's next export a copy, and the default frame unowned.
  await settle();
  const shot = await computer.screenshot();
  const pixels = shot.pixels; // main owns the external view of the default frame
  const copy = Buffer.from(pixels);
  assert.equal((await computer.screenshot()).pixels, pixels, 'this thread owns the zero-copy view');
  const baseline = native._testViewCount();

  const workers = Array.from({ length: 4 }, () => spawn('idle'));
  // A failed assertion must not leave idle workers behind: they would keep the process alive.
  t.after(() => Promise.all(workers.map((w) => w.worker.terminate())));
  const [reports] = await Promise.all([
    Promise.all(workers.map((w) => w.message)),
    // Main keeps working while the workers start up and run.
    Promise.all(Array.from({ length: 200 }, (_, i) => computer.move(i, i))),
  ]);
  for (const report of reports) {
    assert.equal(report.sharedLength, copy.length);
    assert.deepEqual(report.sharedSample, [1, 0, 1, 255]);
    assert.equal(report.mineLength, 128 * 128 * 4);
    assert.equal(report.events, 3, 'each worker has its own mock');
    assert.equal(report.panic, 'test panic', 'a panic in a worker is an exception there');
  }
  // One external view per allocation, process-wide: main's, plus each worker's own frame.
  assert.equal(native._testViewCount(), baseline + workers.length);
  assert.equal(computer.mock.events().length, 200);

  await Promise.all(workers.map((w) => w.worker.terminate()));
  await settle();
  assert.equal(native._testViewCount(), baseline, 'terminated workers released their views');
  assert.ok(pixels.equals(copy), "main's pixels were not disturbed");
  assert.equal((await computer.screenshot()).pixels, pixels);
});

test('however a worker ends, the views it held are released', async (t) => {
  // An entry left behind would pin its frame forever, and a later environment allocated at
  // the same address could mistake the stale entry for its own.
  await settle();
  const baseline = native._testViewCount();
  for (const mode of ['idle', 'exit', 'throw', 'idle']) {
    const { worker, message, exited } = spawn(mode);
    t.after(() => worker.terminate());
    const report = await message;
    assert.equal(report.mineLength, 128 * 128 * 4);
    if (mode === 'idle') await worker.terminate();
    await exited;
    await settle();
    assert.equal(native._testViewCount(), baseline, `after ${mode}`);
  }
});

test('terminating a worker with native tasks in flight does not disturb the process', async (t) => {
  const computer = Computer.mock();
  await settle();
  const baseline = native._testViewCount();
  for (let round = 0; round < 3; round++) {
    const { worker, message } = spawn('busy');
    t.after(() => worker.terminate());
    await message;
    await worker.terminate(); // tasks are queued and running on the pool right now
    // The pool threads those tasks occupy are shared with this thread: work still gets done.
    assert.equal((await computer.tree()).pid, 4242);
    await computer.type(`round ${round}`);
  }
  await new Promise((resolve) => setTimeout(resolve, 300)); // let abandoned waits drain
  await settle();
  assert.equal(native._testViewCount(), baseline);
  assert.deepEqual(
    computer.mock.events().map((e) => e.text),
    ['round 0', 'round 1', 'round 2'],
  );
  assert.ok((await (await computer.screenshot()).png({ maxDimension: 64 })).length > 0);
});
