// A Rust panic must surface as an InternalError and leave the process and its objects usable.
// The hooks used here (`_testPanic*`) are private to the test suite.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import v8 from 'node:v8';
import vm from 'node:vm';

import { Computer, ComputerUseError, InternalError } from 'computer-use-native';

const require = createRequire(import.meta.url);
const native = require('../lib/native.cjs');
const { convert } = require('../lib/errors.cjs');

v8.setFlagsFromString('--expose-gc');
const gc = vm.runInNewContext('gc');
const tick = () => new Promise((resolve) => setImmediate(resolve));

function thrown(fn) {
  try {
    fn();
  } catch (error) {
    return convert(error);
  }
  assert.fail('expected a throw');
}

test('the suite runs against a release build when asked to', { skip: !process.env.CU_NODE_EXPECT_RELEASE }, () => {
  assert.equal(native._testBuildProfile(), 'release');
});

test('a panic on the JavaScript thread is thrown as InternalError', () => {
  for (const [mode, pattern] of [
    [0, /test panic/],
    [1, /view table locked/],
    [2, /panic/],
  ]) {
    const error = thrown(() => native._testPanic(mode));
    assert.ok(error instanceof InternalError, `${error}`);
    assert.ok(error instanceof ComputerUseError);
    assert.equal(error.code, 'internal');
    assert.match(error.message, /^internal error: /);
    assert.match(error.message, pattern);
  }
});

test('a panic on a pool thread rejects the promise with InternalError', async () => {
  for (const [mode, pattern] of [
    [0, /native code panicked: test panic/],
    [1, /view table locked/],
    [2, /native code panicked$/],
  ]) {
    const error = await native._testPanicTask(mode).then(
      () => assert.fail('expected a rejection'),
      (e) => convert(e),
    );
    assert.ok(error instanceof InternalError, `${error}`);
    assert.equal(error.code, 'internal');
    assert.match(error.message, pattern);
  }
  // Many at once: every pool thread panics repeatedly and keeps serving work.
  const results = await Promise.allSettled(Array.from({ length: 64 }, (_, i) => native._testPanicTask(i % 3)));
  assert.ok(results.every((r) => r.status === 'rejected'));
});

test('everything keeps working after panics, including locks that were held', async () => {
  const computer = Computer.mock();
  const before = (await computer.screenshot()).pixels;
  for (let i = 0; i < 3; i++) {
    thrown(() => native._testPanic(1));
    await assert.rejects(native._testPanicTask(1));
  }
  // The view table's mutex was poisoned by the panics above; it must still serve.
  const shot = await computer.screenshot();
  assert.equal(shot.pixels, before);
  assert.deepEqual([...shot.pixels.subarray(4, 8)], [1, 0, 1, 255]);
  assert.equal(typeof native._testViewCount(), 'number');
  await computer.click(3, 4);
  assert.equal(computer.mock.takeEvents().length, 3);
  assert.equal((await computer.tree()).pid, 4242);
  assert.equal((await computer.observe({ ocr: 'off' })).marks.length, 2);
  assert.ok((await shot.png({ maxDimension: 64 })).length > 0);
});

test('a panic inside a Buffer finalizer is contained and the frame is still released', async () => {
  const settle = async () => {
    for (let i = 0; i < 6; i++) {
      gc();
      await tick();
    }
  };
  await settle();
  const n = native.NativeComputer.mock();
  const baseline = native._testViewCount();
  n._mockSetFrame(64, 64, 0);
  native._testPanicInFinalizer(true);
  (() => {
    const pixels = n.captureSync().pixels();
    assert.equal(pixels.length, 64 * 64 * 4);
    assert.equal(native._testViewCount(), baseline + 1);
  })();
  n._mockSetFrame(8, 8, 0); // the mock lets go of the 64x64 frame
  await settle();
  assert.equal(native._testPanicInFinalizer(false), false, 'the finalizer ran and panicked');
  assert.equal(native._testViewCount(), baseline, 'its table entry is gone all the same');
  assert.equal(n.captureSync().pixels().length, 8 * 8 * 4);
});
