// Hostile arguments: nothing a caller passes may crash the process, be silently reinterpreted
// as a different target, or reach the machine.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { test } from 'node:test';

import { Computer, InvalidArgumentError, NotFoundError, fitSize } from 'computer-use-native';

const require = createRequire(import.meta.url);
const native = require('../lib/native.cjs');

const BAD_INTEGERS = [-1, 1.5, NaN, Infinity, -Infinity, 2 ** 32, 2 ** 32 + 4242, 2 ** 53, -(2 ** 31) - 1, 10n, '1', {}, [], true];

async function rejectsInvalid(call, label) {
  await assert.rejects(call, (error) => {
    assert.ok(error instanceof InvalidArgumentError, `${label}: ${error?.name}: ${error?.message}`);
    return true;
  });
}

test('identifiers must be exact integers: no wrapping onto another pid, window or display', async () => {
  const computer = Computer.mock();
  // 2^32 + 4242 used to wrap to pid 4242 and quit the mock app.
  await rejectsInvalid(computer.quit(2 ** 32 + 4242), 'quit');
  await rejectsInvalid(computer.activate(2 ** 32 + 4242), 'activate');
  await rejectsInvalid(computer.screenshot({ display: 2 ** 32 + 1 }), 'display wrap');
  await rejectsInvalid(computer.screenshot({ window: 2 ** 32 + 1 }), 'window wrap');
  await rejectsInvalid(computer.focusWindow(2 ** 32 + 1), 'focusWindow wrap');
  await rejectsInvalid(computer.tree({ pid: 2 ** 32 + 4242 }), 'tree pid wrap');
  for (const bad of BAD_INTEGERS) {
    const label = typeof bad === 'bigint' ? `${bad}n` : JSON.stringify(bad) ?? String(bad);
    if (bad !== -1 && bad !== -(2 ** 31) - 1) await rejectsInvalid(computer.quit(bad), `quit(${label})`);
    await rejectsInvalid(computer.hide(typeof bad === 'number' && Number.isInteger(bad) && Math.abs(bad) < 2 ** 31 ? NaN : bad), `hide(${label})`);
    await rejectsInvalid(computer.focusWindow(bad), `focusWindow(${label})`);
    await rejectsInvalid(computer.screenshot({ display: bad }), `display ${label}`);
    await rejectsInvalid(computer.screenshot({ window: bad }), `window ${label}`);
    await rejectsInvalid(computer.tree({ window: bad }), `tree window ${label}`);
    assert.throws(() => computer.screenshotSync({ display: bad }), InvalidArgumentError, `sync display ${label}`);
  }
  // A well-formed pid that is not running is an ordinary not_found.
  await assert.rejects(computer.quit(-1), NotFoundError);
  await assert.rejects(computer.quit(1), NotFoundError);
  assert.deepEqual(computer.mock.events(), [], 'nothing reached the machine');
});

test('limits round down, saturate, and reject NaN and negatives', async () => {
  const computer = Computer.mock();
  assert.equal((await computer.screenshot({ maxDimension: 4000.9, maxAgeMs: 0.5 })).width, 2560);
  assert.equal((await computer.tree({ maxDepth: Infinity, maxNodes: 1e300, timeoutMs: 2 ** 40 })).pid, 4242);
  assert.equal((await computer.observe({ ocr: 'off', maxElements: 1.9, tokenBudget: Infinity })).marks.length, 2);
  assert.equal((await computer.findBest('ok', { limit: 1.5 })).length, 1);
  for (const bad of [-1, NaN, -Infinity, '5', 5n]) {
    await rejectsInvalid(computer.screenshot({ maxDimension: bad }), `maxDimension ${String(bad)}`);
    await rejectsInvalid(computer.screenshot({ maxAgeMs: bad }), `maxAgeMs ${String(bad)}`);
    await rejectsInvalid(computer.tree({ maxDepth: bad }), `maxDepth ${String(bad)}`);
    await rejectsInvalid(computer.tree({ maxNodes: bad }), `maxNodes ${String(bad)}`);
    await rejectsInvalid(computer.tree({ timeoutMs: bad }), `timeoutMs ${String(bad)}`);
    await rejectsInvalid(computer.observe({ maxElements: bad }), `maxElements ${String(bad)}`);
    await rejectsInvalid(computer.observe({ tokenBudget: bad }), `tokenBudget ${String(bad)}`);
    await rejectsInvalid(computer.findBest('ok', { limit: bad }), `limit ${String(bad)}`);
    await rejectsInvalid(computer.click(1, 2, { count: bad }), `count ${String(bad)}`);
  }
  assert.deepEqual(computer.mock.events(), []);
});

test('fit and encoder options are validated instead of silently ignored', async () => {
  const shot = await Computer.mock().screenshot({ region: { x: 0, y: 0, width: 10, height: 10 } });
  for (const fit of [{ maxPixels: NaN }, { maxPixels: -5 }, { maxPixelsPerPoint: 0 }, { maxPixelsPerPoint: NaN }, { maxLongEdge: -1 }, { maxShortEdge: NaN }]) {
    await rejectsInvalid(shot.png({ fit }), JSON.stringify(fit));
    assert.throws(() => fitSize(100, 100, 1, fit), InvalidArgumentError);
  }
  await rejectsInvalid(shot.jpeg(NaN), 'quality NaN');
  await rejectsInvalid(shot.jpeg({ quality: -3 }), 'quality -3');
  assert.ok((await shot.jpeg(1000)).length > 0, 'an oversized quality clamps to 100');
  // Infinity means "no limit".
  assert.deepEqual(fitSize(100, 50, 1, { maxLongEdge: Infinity, maxPixels: Infinity, maxPixelsPerPoint: Infinity }), { width: 100, height: 50 });
  assert.deepEqual(fitSize(100.9, 50.2, 1, { maxLongEdge: 50 }), { width: 50, height: 25 });
  for (const bad of [-1, NaN]) {
    assert.throws(() => fitSize(bad, 10, 1, {}), InvalidArgumentError);
    assert.throws(() => fitSize(10, 10, bad, {}), InvalidArgumentError);
  }
  assert.throws(() => fitSize(10, 10, 0, {}), InvalidArgumentError);
});

test('coordinates must be finite and complete', async () => {
  const computer = Computer.mock();
  for (const call of [
    () => computer.click(5), // used to click wherever the cursor was
    () => computer.click(5, undefined, { button: 'right' }),
    () => computer.doubleClick(5),
    () => computer.move(5),
    () => computer.elementAt(5),
    () => computer.click(NaN, 1),
    () => computer.click(1, Infinity),
    () => computer.click({ x: NaN, y: 1 }),
    () => computer.move(NaN, NaN),
    () => computer.move({ x: 1, y: -Infinity }),
    () => computer.scroll(NaN, 1),
    () => computer.scroll(0, Infinity),
    () => computer.scroll(0, 1, { x: 1 }),
    () => computer.scroll(0, 1, { x: NaN, y: 1 }),
    () => computer.elementAt(NaN, 1),
    () => computer.screenshot({ region: { x: NaN, y: 0, width: 10, height: 10 } }),
    () => computer.screenshot({ region: { x: 0, y: 0, width: Infinity, height: 10 } }),
    () => computer.click(1, 2, { button: -1 }),
    () => computer.click(1, 2, { button: 256 }),
    () => computer.click(1, 2, { button: 1.5 }),
    () => computer.perform({ type: 'click', at: { x: NaN, y: 1 } }),
    () => computer.perform({ type: 'click', count: 300 }),
    () => computer.perform({ type: 'drag', path: [{ x: 0, y: 0 }], durationMs: -1 }),
    () => computer.perform(undefined),
    () => computer.perform(10n),
    () => computer.perform({ type: 'key', chord: 10n }),
    () => {
      const cycle = { type: 'key' };
      cycle.chord = cycle;
      return computer.perform(cycle);
    },
  ]) {
    await rejectsInvalid(call(), call.toString());
  }
  assert.throws(() => computer.clickSync(5), InvalidArgumentError);
  assert.throws(() => computer.moveSync(NaN, 0), InvalidArgumentError);
  assert.throws(() => computer.scrollSync(0, NaN), InvalidArgumentError);
  assert.throws(() => computer.performSync(10n), InvalidArgumentError);
  assert.throws(() => computer.screenshotSync('main'), InvalidArgumentError);
  assert.deepEqual(computer.mock.events(), []);
});

test('strings: interior NULs survive, lone surrogates are replaced, huge inputs are fine', async () => {
  const computer = Computer.mock();
  await computer.type('a\0b');
  await computer.type('x\ud800y');
  const big = 'é'.repeat(4 * 1024 * 1024);
  await computer.type(big);
  const [nul, surrogate, huge] = computer.mock.takeEvents();
  assert.equal(nul.text, 'a\0b');
  assert.equal(surrogate.text, 'x�y');
  assert.equal(huge.text.length, big.length);
  assert.deepEqual(computer.mock.canonicalEvents(), []);

  await computer.setValue('mock:field', 'v\0w');
  assert.equal(computer.mock.takeEvents()[0].value, 'v\0w');
  await rejectsInvalid(computer.find('button\0['), 'selector with NUL');
  await assert.rejects(computer.launch('No\0Such'), NotFoundError);
  await assert.rejects(computer.press('gone\ud800'), (e) => e.code === 'stale_element' || e.code === 'invalid_argument');
  await rejectsInvalid(computer.key('x'.repeat(1_000_000)), 'giant chord');
  assert.deepEqual(await computer.find('button'.repeat(200_000)), [], 'a giant (valid) selector just matches nothing');
  await rejectsInvalid(computer.find('['.repeat(200_000)), 'giant malformed selector');
  assert.equal((await computer.findBest('ok '.repeat(100_000))).length >= 0, true);
});

test('wrong receivers, missing arguments and exotic values throw ordinary errors', async () => {
  const computer = Computer.mock();
  const proto = native.NativeComputer.prototype;
  for (const receiver of [{}, null, undefined, 1, native.NativeComputer, Object.create(proto)]) {
    assert.throws(() => proto.captureSync.call(receiver), Error);
    assert.throws(() => proto.capture.call(receiver), Error);
    assert.throws(() => Reflect.get(proto, 'kind', receiver), Error);
  }
  assert.throws(() => native.NativeFrame.prototype.pixels.call(computer), Error);
  assert.throws(() => new native.NativeComputer(), Error);
  assert.throws(() => new native.NativeFrame(), Error);
  // Even a wrong receiver is a rejection from the asynchronous methods, never a synchronous throw.
  for (const method of ['click', 'type', 'key', 'move', 'screenshot', 'tree', 'perform', 'releaseAll', 'quit']) {
    await assert.rejects(Computer.prototype[method].call({}, 1, 2), TypeError, method);
  }
  assert.throws(() => Computer.prototype.clickSync.call({}, 1, 2), TypeError);
  for (const call of [
    () => computer.type(),
    () => computer.type(Symbol('s')),
    () => computer.type({ toString: () => 'x' }),
    () => computer.key(),
    () => computer.key(7),
    () => computer.find(),
    () => computer.findBest(),
    () => computer.launch(),
    () => computer.open(null),
    () => computer.quit(),
    () => computer.setValue('mock:field'),
    () => computer.element(),
    () => computer.screenshot(7),
    () => computer.screenshot('main'),
    () => computer.tree('front'),
    () => computer.observe(1),
    () => computer.scroll(),
    () => computer.ocr(5),
    () => computer.findBest('ok', 3),
    () => computer.find('button', 'all'),
  ]) {
    await rejectsInvalid(call(), call.toString());
  }
  // Options whose getters throw: the caller's own error comes back, as a rejection.
  const boom = new RangeError('getter');
  await assert.rejects(
    computer.screenshot({
      get display() {
        throw boom;
      },
    }),
    (error) => error === boom,
  );
  assert.throws(() => Computer.connectTcp('127.0.0.1:1\0', 't'), InvalidArgumentError);
  assert.throws(() => Computer.connect(5), InvalidArgumentError);
  assert.deepEqual(computer.mock.events(), []);
});
