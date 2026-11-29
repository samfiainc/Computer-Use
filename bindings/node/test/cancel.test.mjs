// Aborting the waiting calls cancels the NATIVE work, not just the promise: the pool thread
// is free again within milliseconds, queued actions move on, and nothing keeps the process
// alive. (test/abort.test.mjs covers the promise side for every call.)
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { getEventListeners } from 'node:events';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { promisify } from 'node:util';
import v8 from 'node:v8';
import vm from 'node:vm';

import { CancelledError, Computer } from 'computer-use-native';

const run = promisify(execFile);
const entry = pathToFileURL(path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'lib', 'index.mjs')).href;
const listeners = (signal) => getEventListeners(signal, 'abort').length;
const MINUTE = 60_000;

/** Calls that would block a pool thread for a minute, as `(computer, signal) => promise`. */
const BLOCKING = {
  'waitFor(delay)': (c, signal) => c.waitFor({ type: 'delay', ms: MINUTE }, { signal }),
  'waitFor(element)': (c, signal) => c.waitFor({ type: 'element', selector: 'slider' }, { timeoutMs: MINUTE, signal }),
  'waitFor(screen_change)': (c, signal) => c.waitFor({ type: 'screen_change' }, { timeoutMs: MINUTE, signal }),
  waitForElement: (c, signal) => c.waitForElement('slider', { timeoutMs: MINUTE, signal }),
  settle: (c, signal) => c.settle({ quietMs: MINUTE, maxWaitMs: MINUTE, signal }),
  'actAndSettle(wait action)': (c, signal) => c.actAndSettle([{ type: 'wait', ms: MINUTE }], { signal }),
  'actAndSettle(settling)': (c, signal) => c.actAndSettle([], { quietMs: MINUTE, maxWaitMs: MINUTE, signal }),
  'step(wait action)': (c, signal) => c.step([{ type: 'wait', ms: MINUTE }], { settle: false, signal }),
  'step(settling)': (c, signal) => c.step([], { settle: { quietMs: MINUTE, maxWaitMs: MINUTE }, signal }),
  'step(waitFor)': (c, signal) => c.step([], { settle: false, waitFor: { type: 'delay', ms: MINUTE }, signal }),
};

test('an abort rejects a minute-long wait within 100 ms, with the reason, and leaves no listener', async () => {
  for (const [name, call] of Object.entries(BLOCKING)) {
    const computer = Computer.mock();
    const controller = new AbortController();
    const reason = new Error(`stop ${name}`);
    const pending = call(computer, controller.signal);
    assert.equal(listeners(controller.signal), 1, name);
    await new Promise((resolve) => setTimeout(resolve, 25)); // the native call is running by now
    const aborted = performance.now();
    controller.abort(reason);
    assert.equal(await pending.catch((e) => e), reason, name);
    assert.ok(performance.now() - aborted < 100, `${name} took ${performance.now() - aborted} ms to reject`);
    assert.equal(listeners(controller.signal), 0, name);
    // The native work has stopped too: an action queued behind it runs at once instead of
    // after the minute (actAndSettle and step hold the action queue while they run).
    const queued = performance.now();
    await computer.type('next');
    assert.ok(performance.now() - queued < 500, `${name}: the queue was held for ${performance.now() - queued} ms`);
  }
});

test('more aborted waits than pool threads leave the pool free', async () => {
  const computer = Computer.mock();
  const size = Number(process.env.UV_THREADPOOL_SIZE) || 4;
  const controller = new AbortController();
  // Four times the pool: without native cancellation each would hold a thread for a minute,
  // and the ones still queued behind them would each start a fresh minute afterwards.
  const waits = [];
  const makers = Object.values(BLOCKING).filter((_, i) => i < 4);
  for (let i = 0; i < size * 4; i++) waits.push(makers[i % makers.length](Computer.mock(), controller.signal));
  await new Promise((resolve) => setTimeout(resolve, 30));
  controller.abort();
  const results = await Promise.allSettled(waits);
  assert.ok(results.every((r) => r.status === 'rejected' && r.reason.name === 'AbortError'));
  const started = performance.now();
  // Every pool thread is needed for these to finish promptly.
  const trees = await Promise.all(Array.from({ length: size * 2 }, () => computer.tree()));
  await (await computer.screenshot()).png({ maxDimension: 64 });
  const took = performance.now() - started;
  assert.equal(trees.length, size * 2);
  assert.ok(took < 1000, `ordinary calls took ${took} ms after the aborts`);
});

test('a cancelled call that had already been issued natively reports CancelledError there', async () => {
  // What the native side says when its token fires (the JavaScript promise has already been
  // rejected with the signal's reason by then; this checks the mapping underneath).
  const { createRequire } = await import('node:module');
  const require = createRequire(import.meta.url);
  const native = require('../lib/native.cjs');
  const { convert } = require('../lib/errors.cjs');
  const n = native.NativeComputer.mock();
  const token = new native.NativeCancel();
  assert.equal(token.cancelled, false);
  const pending = n.waitFor(JSON.stringify({ type: 'delay', ms: MINUTE }), undefined, token);
  setTimeout(() => token.cancel('user pressed stop'), 20);
  const error = convert(await pending.catch((e) => e));
  assert.ok(error instanceof CancelledError, `${error}`);
  assert.equal(error.code, 'cancelled');
  assert.match(error.message, /user pressed stop/);
  assert.equal(token.cancelled, true);
  token.cancel('again'); // sticky, harmless
  // A fired token stops a call before it does anything.
  const before = convert(await n.actAndSettle(JSON.stringify([{ type: 'type_text', text: 'never' }]), undefined, token).catch((e) => e));
  assert.equal(before.code, 'cancelled');
  assert.equal(n.mockEvents(false), '[]');
});

test('what a cancelled batch had performed stays performed; the rest never runs', async () => {
  const computer = Computer.mock();
  const controller = new AbortController();
  const pending = computer.actAndSettle(
    [
      { type: 'type_text', text: 'one' },
      { type: 'wait', ms: MINUTE },
      { type: 'type_text', text: 'never' },
    ],
    { signal: controller.signal },
  );
  setTimeout(() => controller.abort(), 40);
  await assert.rejects(pending, { name: 'AbortError' });
  await computer.type('after');
  assert.deepEqual(
    computer.mock.events().map((e) => e.text),
    ['one', 'after'],
  );
  // Aborted while still queued behind another action: nothing of it runs.
  const queued = new AbortController();
  computer.mock.clearEvents();
  const first = computer.perform({ type: 'wait', ms: 80 });
  const never = computer.step([{ type: 'type_text', text: 'never' }], { settle: false, signal: queued.signal });
  const neverEither = computer.actAndSettle([{ type: 'type_text', text: 'never' }], { signal: queued.signal });
  queued.abort();
  await assert.rejects(never, { name: 'AbortError' });
  await assert.rejects(neverEither, { name: 'AbortError' });
  await first;
  await computer.type('kept');
  assert.deepEqual(
    computer.mock.events().map((e) => e.text),
    ['kept'],
  );
});

test('one long-lived signal serves 10,000 cancellable calls without leaking listeners or memory', async () => {
  v8.setFlagsFromString('--expose-gc');
  const gc = vm.runInNewContext('gc');
  const tick = () => new Promise((resolve) => setImmediate(resolve));
  const settle = async () => {
    for (let i = 0; i < 6; i++) {
      gc();
      await tick();
    }
  };
  const computer = Computer.mock();
  const observer = computer.observer({ ocr: 'off' });
  const { signal } = new AbortController();
  const round = async (count) => {
    let peak = 0;
    for (let i = 0; i < count; i++) {
      const batch = [
        computer.waitFor({ type: 'delay', ms: 0 }, { signal }),
        computer.waitFor({ type: 'element', selector: 'button' }, { signal }),
        computer.step([], { settle: false, signal }),
        observer.observe(undefined, { signal }),
      ];
      peak = Math.max(peak, listeners(signal));
      await Promise.all(batch);
    }
    return peak;
  };
  await round(250); // warm up
  await settle();
  const before = process.memoryUsage();
  const peak = await round(2500);
  assert.ok(peak <= 4, `at most one listener per pending call, saw ${peak}`);
  assert.equal(listeners(signal), 0);
  await settle();
  const after = process.memoryUsage();
  const MB = 1024 * 1024;
  assert.ok(after.heapUsed - before.heapUsed < 8 * MB, `heapUsed grew by ${after.heapUsed - before.heapUsed}`);
  assert.ok(after.external - before.external < 2 * MB, `external grew by ${after.external - before.external}`);
  assert.ok(after.rss - before.rss < 48 * MB, `rss grew by ${after.rss - before.rss}`);
  // Calls that end by abort clean up as well.
  for (let i = 0; i < 200; i++) {
    const each = new AbortController();
    const any = AbortSignal.any([signal, each.signal]);
    const pending = computer.waitFor({ type: 'delay', ms: MINUTE }, { signal: any });
    each.abort();
    await assert.rejects(pending, { name: 'AbortError' });
    assert.equal(listeners(any), 0);
  }
});

test('a process whose minute-long waits were all aborted exits on its own, at once', async () => {
  // In a child process, so that "nothing keeps the event loop alive" is observable: a pool
  // thread still sleeping in a wait would hold the exit back for the rest of its minute.
  const script = `
    import { Computer } from ${JSON.stringify(entry)};
    const computer = Computer.mock();
    const controller = new AbortController();
    const { signal } = controller;
    const waits = [];
    for (let i = 0; i < 12; i++) {
      waits.push(
        computer.waitFor({ type: 'delay', ms: 60000 }, { signal }),
        computer.settle({ quietMs: 60000, maxWaitMs: 60000, signal }),
        computer.step([{ type: 'wait', ms: 60000 }], { settle: false, signal }),
      );
    }
    setTimeout(() => controller.abort(new Error('enough')), 50);
    const results = await Promise.allSettled(waits);
    const tree = await computer.tree();
    console.log(JSON.stringify({ rejected: results.filter((r) => r.reason?.message === 'enough').length, pid: tree.pid }));
    // No process.exit(): the loop must drain by itself.
  `;
  const started = performance.now();
  const { stdout } = await run(process.execPath, ['--input-type=module', '-e', script], { timeout: 20_000 });
  const took = performance.now() - started;
  assert.deepEqual(JSON.parse(stdout), { rejected: 36, pid: 4242 });
  assert.ok(took < 5000, `the child took ${took} ms to exit`);
});
