// Daemon events as an async iterator: Computer.subscribe() against a daemon hosted in this
// process over a mock computer. Nothing here touches the real machine.
import assert from 'node:assert/strict';
import { execFile, execFileSync } from 'node:child_process';
import { getEventListeners } from 'node:events';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { promisify } from 'node:util';
import v8 from 'node:v8';
import vm from 'node:vm';

import { Computer, InvalidArgumentError, IoError, Screenshot, Subscription, UnsupportedError } from 'computer-use-native';

const require = createRequire(import.meta.url);
const native = require('../lib/native.cjs');
const run = promisify(execFile);
const entry = pathToFileURL(path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'lib', 'index.mjs')).href;

v8.setFlagsFromString('--expose-gc');
const gc = vm.runInNewContext('gc');
const tick = () => new Promise((resolve) => setImmediate(resolve));
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const listeners = (signal) => getEventListeners(signal, 'abort').length;

let counter = 0;
const socketPath = () => path.join(os.tmpdir(), `cu-node-sub-${process.pid}-${counter++}.sock`);

/** A daemon over a mock, the native mock behind it (to repaint its screen), and a client. */
function fixture() {
  const n = native.NativeComputer.mock();
  const host = new Computer(n);
  const daemon = host.serve(socketPath());
  const remote = Computer.connect(daemon.socketPath);
  return { n, host, daemon, remote };
}

/** `promise`, or a rejection if it has not settled after `ms`. */
function within(promise, ms, what) {
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`${what} did not settle within ${ms} ms`)), ms);
  });
  return Promise.race([promise, timeout]).finally(() => clearTimeout(timer));
}

test('events arrive in order through next() and for await; break closes the subscription', async () => {
  const { daemon, remote, host } = fixture();
  try {
    const subscription = remote.subscribe(['focus', 'kill_switch']);
    assert.ok(subscription instanceof Subscription);
    assert.equal(subscription.closed, false);
    assert.equal(subscription[Symbol.asyncIterator](), subscription);

    // `focus` reports the frontmost application once on subscribe.
    const first = await within(subscription.next(), 5000, 'the first event');
    assert.equal(first.done, false);
    assert.deepEqual(Object.keys(first.value).sort(), ['data', 'event', 'seq']);
    assert.deepEqual([first.value.seq, first.value.event], [1, 'focus_changed']);
    assert.deepEqual(first.value.data.app, await host.frontmostApp(), 'camelCase, like frontmostApp()');
    assert.equal(first.value.data.app.bundleId, 'com.example.MockApp');

    // The host pushes more.
    daemon.setKillSwitch(true, 'operator pressed stop');
    daemon.setKillSwitch(false);
    daemon.setKillSwitch(true);
    const seen = [];
    for await (const event of subscription) {
      seen.push(event);
      if (seen.length === 3) break;
    }
    assert.deepEqual(seen, [
      { seq: 2, event: 'kill_switch', data: { engaged: true, reason: 'operator pressed stop' } },
      { seq: 3, event: 'kill_switch', data: { engaged: false } },
      { seq: 4, event: 'kill_switch', data: { engaged: true } },
    ]);
    assert.equal(subscription.closed, true, 'break called return()');
    assert.deepEqual(await subscription.next(), { value: undefined, done: true });
    for await (const event of subscription) assert.fail(`a closed subscription yielded ${JSON.stringify(event)}`);
    // While engaged, the daemon refuses input; releasing it restores it.
    await assert.rejects(remote.type('refused'), { code: 'cancelled', message: /kill switch engaged/ });
    daemon.setKillSwitch(false);
    await remote.type('allowed');
    assert.deepEqual(host.mock.events().map((e) => e.text), ['allowed']);
  } finally {
    await daemon.stop();
  }
});

test('frame events carry the pixels as a Screenshot when the transport delivers them', async () => {
  const { n, daemon, remote } = fixture();
  try {
    n._mockSetFrame(64, 48, 0);
    const subscription = remote.subscribe({ topics: ['frames'], intervalMs: 5, transport: 'inline' });
    const seen = [];
    const repaint = setInterval(() => n._mockSetFrame(64, 48, 0), 15);
    try {
      for await (const event of subscription) {
        seen.push(event);
        if (seen.length === 3) break;
      }
    } finally {
      clearInterval(repaint);
    }
    for (const event of seen) {
      assert.equal(event.event, 'frame');
      assert.deepEqual([event.data.width, event.data.height, event.data.format], [64, 48, 'bgra8']);
      assert.ok(event.screenshot instanceof Screenshot);
      assert.deepEqual([event.screenshot.width, event.screenshot.height], [64, 48]);
      assert.deepEqual([...event.screenshot.pixels.subarray(4, 8)], [1, 0, 1, 255]);
      assert.equal(event.screenshot.pixels.length, 64 * 48 * 4);
    }
    assert.ok(seen[0].seq < seen[1].seq && seen[1].seq < seen[2].seq);
    // The pixels outlive the subscription and the daemon.
    const kept = seen[2].screenshot;
    subscription.close();
    await daemon.stop();
    gc();
    await tick();
    assert.equal((await kept.png()).readUInt32BE(16), 64);
    // Metadata only.
    const { n: n2, daemon: d2, remote: r2 } = fixture();
    try {
      const plain = r2.subscribe({ topics: ['frames'], interval_ms: 5, transport: 'none' });
      n2._mockSetFrame(8, 8, 0);
      const { value } = await within(plain.next(), 5000, 'a frame event');
      assert.equal(value.event, 'frame');
      assert.equal(value.screenshot, undefined);
      plain.close();
    } finally {
      await d2.stop();
    }
  } finally {
    await daemon.stop();
  }
});

test('next() calls made at once are answered in order; close() ends the pending ones', async () => {
  const { daemon, remote } = fixture();
  try {
    const subscription = remote.subscribe(['focus', 'kill_switch']);
    const pending = [subscription.next(), subscription.next(), subscription.next(), subscription.next()];
    await sleep(30);
    daemon.setKillSwitch(true);
    daemon.setKillSwitch(false);
    const [a, b, c] = await within(Promise.all(pending.slice(0, 3)), 5000, 'three events');
    assert.deepEqual([a.value.seq, b.value.seq, c.value.seq], [1, 2, 3]);
    assert.deepEqual([a.value.event, b.value.data.engaged, c.value.data.engaged], ['focus_changed', true, false]);
    // The fourth is still waiting; close() ends it, at once and without an error.
    const closed = performance.now();
    subscription.close();
    assert.deepEqual(await pending[3], { value: undefined, done: true });
    assert.ok(performance.now() - closed < 50);
    subscription.close();
    subscription.close();
    assert.deepEqual(await subscription.return(), { value: undefined, done: true });
    assert.equal(subscription.closed, true);
  } finally {
    await daemon.stop();
  }
});

test('a signal ends the subscription: the pending next() rejects with its reason, then done', async () => {
  const { daemon, remote } = fixture();
  try {
    const controller = new AbortController();
    const subscription = remote.subscribe(['focus'], { signal: controller.signal });
    assert.equal(listeners(controller.signal), 1);
    assert.equal((await subscription.next()).value.event, 'focus_changed');
    const pending = [subscription.next(), subscription.next()];
    const reason = new Error('enough');
    const aborted = performance.now();
    controller.abort(reason);
    assert.equal(await pending[0].catch((e) => e), reason);
    assert.deepEqual(await pending[1], { value: undefined, done: true }, 'the error is reported once');
    assert.ok(performance.now() - aborted < 50);
    assert.deepEqual(await subscription.next(), { value: undefined, done: true });
    assert.equal(subscription.closed, true);
    assert.equal(listeners(controller.signal), 0);

    // Aborted while nobody was waiting: the next next() says so, once.
    const idle = new AbortController();
    const quiet = remote.subscribe(['focus'], { signal: idle.signal });
    await quiet.next();
    idle.abort();
    assert.equal(quiet.closed, true);
    await assert.rejects(quiet.next(), { name: 'AbortError' });
    assert.deepEqual(await quiet.next(), { value: undefined, done: true });

    // In a for await loop the abort surfaces as the loop's exception.
    const looping = new AbortController();
    const seen = [];
    setTimeout(() => looping.abort(), 40);
    await assert.rejects(async () => {
      for await (const event of remote.subscribe(['focus'], { signal: looping.signal })) seen.push(event.event);
    }, { name: 'AbortError' });
    assert.deepEqual(seen, ['focus_changed']);
    assert.equal(listeners(looping.signal), 0);

    // Already aborted: nothing is opened, the first next() rejects with the reason.
    const stale = remote.subscribe(['focus'], { signal: AbortSignal.abort(reason) });
    assert.equal(stale.closed, true);
    assert.equal(await stale.next().catch((e) => e), reason);
    assert.deepEqual(await stale.next(), { value: undefined, done: true });
    stale.close();

    // close() and a normal end remove the listener too; one signal serves many subscriptions.
    const shared = new AbortController();
    for (let i = 0; i < 20; i++) {
      const each = remote.subscribe(['focus'], { signal: shared.signal });
      if (i % 2) await each.next();
      each.close();
      assert.equal(listeners(shared.signal), 0);
    }
    for (const bad of ['abort', 1, {}]) assert.throws(() => remote.subscribe(['focus'], { signal: bad }), InvalidArgumentError);
  } finally {
    await daemon.stop();
  }
});

test('when the daemon goes away the iteration ends with one error, then done', async () => {
  const { daemon, remote } = fixture();
  const subscription = remote.subscribe(['focus']);
  assert.equal((await subscription.next()).value.event, 'focus_changed');
  const pending = subscription.next();
  await daemon.stop();
  // The daemon says goodbye first...
  const goodbye = await within(pending, 5000, 'the shutdown event');
  assert.deepEqual([goodbye.value.event, typeof goodbye.value.data.reason], ['shutdown', 'string']);
  // ...then the connection is gone: an error, once.
  const error = await within(subscription.next(), 5000, 'the end of the stream').catch((e) => e);
  assert.ok(error instanceof IoError, `${error}`);
  assert.equal(error.code, 'io');
  assert.deepEqual(await subscription.next(), { value: undefined, done: true });
  assert.deepEqual(await subscription.next(), { value: undefined, done: true });
  assert.equal(subscription.closed, true);

  // A subscription whose daemon is already gone fails at its first next().
  const late = remote.subscribe(['focus']);
  const failure = await within(late.next(), 5000, 'the failed connection').catch((e) => e);
  assert.ok(failure instanceof Error && typeof failure.code === 'string', `${failure}`);
  assert.deepEqual(await late.next(), { value: undefined, done: true });

  // In a loop: the events, then the throw.
  const again = fixture();
  const seen = [];
  setTimeout(() => again.daemon.stop(), 40);
  await assert.rejects(async () => {
    for await (const event of again.remote.subscribe(['focus'])) seen.push(event.event);
  }, IoError);
  assert.deepEqual(seen, ['focus_changed', 'shutdown']);
});

test('only daemon-connected computers have events; bad requests are invalid arguments', async () => {
  assert.throws(() => Computer.mock().subscribe(['focus']), UnsupportedError);
  assert.throws(() => Computer.mock().subscribe(['focus']), { code: 'unsupported' });
  const { daemon, remote } = fixture();
  try {
    const cyclic = { topics: ['focus'] };
    cyclic.self = cyclic;
    for (const bad of [
      [],
      ['weather'],
      'focus',
      {},
      { topics: [] },
      { topics: 'focus' },
      { topics: ['focus'], intervalMs: -1 },
      { topics: ['focus'], intervalMs: NaN },
      { topics: ['focus'], intervalMs: 2 ** 40 },
      { topics: ['focus'], transport: 'pigeon' },
      { topics: ['focus'], capture: { target: { display: -1 } } },
      [1],
      [null],
      5,
      null,
      undefined,
      1n,
      cyclic,
    ]) {
      assert.throws(() => remote.subscribe(bad), InvalidArgumentError, String(JSON.stringify(bad, (k, v) => (typeof v === 'bigint' ? `${v}n` : k === 'self' ? 0 : v))));
    }
    // The connection still works.
    const ok = remote.subscribe({ topics: ['focus'], intervalMs: 50 });
    assert.equal((await ok.next()).value.seq, 1);
    ok.close();
  } finally {
    await daemon.stop();
  }
});

test('subscriptions do not use the libuv pool: more pending than pool threads, and work still runs', async () => {
  const { daemon, remote, host } = fixture();
  try {
    const size = Number(process.env.UV_THREADPOOL_SIZE) || 4;
    const subscriptions = Array.from({ length: size * 4 }, () => remote.subscribe(['kill_switch']));
    // Nothing happens on `kill_switch` until the switch moves: every next() stays pending.
    const pending = subscriptions.map((s) => s.next());
    await sleep(50);
    const started = performance.now();
    const trees = await Promise.all(Array.from({ length: size * 2 }, () => host.tree()));
    await remote.type('pool is free');
    await (await host.screenshot()).png({ maxDimension: 64 });
    const took = performance.now() - started;
    assert.equal(trees.length, size * 2);
    assert.ok(took < 1000, `ordinary calls took ${took} ms with ${pending.length} subscriptions waiting`);
    // One push reaches all of them.
    daemon.setKillSwitch(true, 'all');
    const events = await within(Promise.all(pending), 5000, 'the broadcast');
    assert.ok(events.every((e) => e.value.event === 'kill_switch' && e.value.data.reason === 'all' && e.value.seq === 1));
    daemon.setKillSwitch(false);
    for (const s of subscriptions) s.close();
  } finally {
    await daemon.stop();
  }
});

test('await using closes a subscription', { skip: typeof Symbol.asyncDispose !== 'symbol' }, async () => {
  const { daemon, remote } = fixture();
  try {
    const subscription = remote.subscribe(['focus']);
    assert.equal(typeof subscription[Symbol.asyncDispose], 'function');
    await subscription.next();
    assert.equal(await subscription[Symbol.asyncDispose](), undefined);
    assert.equal(subscription.closed, true);
    await subscription[Symbol.asyncDispose]();
  } finally {
    await daemon.stop();
  }
});

/** Threads of this process, as the OS counts them (read-only `ps`). */
// `ps -M` lists a process's threads on macOS; Windows has no `ps`, so ask PowerShell.
const threadCount = process.platform === 'win32'
  ? () => Number(execFileSync('powershell', ['-NoProfile', '-NonInteractive', '-Command', `(Get-Process -Id ${process.pid}).Threads.Count`]).toString().trim())
  : () => execFileSync('ps', ['-M', '-p', String(process.pid)]).toString().trim().split('\n').length - 1;

test('an abandoned subscription is collected: its signal listener, its thread and its connection go', async () => {
  const { daemon, remote } = fixture();
  try {
    const controller = new AbortController();
    const threads = threadCount();
    await (async () => {
      for (let i = 0; i < 20; i++) {
        const abandoned = remote.subscribe(['focus'], { signal: controller.signal });
        if (i % 2) await abandoned.next(); // connected, then dropped without close()
      }
    })();
    assert.equal(listeners(controller.signal), 20);
    assert.ok(threadCount() >= threads + 20, 'each subscription reads on a thread of its own');
    for (let i = 0; i < 100 && (listeners(controller.signal) > 0 || threadCount() > threads + 1); i++) {
      gc();
      await sleep(10);
    }
    assert.equal(listeners(controller.signal), 0, 'the garbage collector reached every abandoned subscription');
    // Reader threads ended, and with them the daemon's per-connection threads.
    assert.ok(threadCount() <= threads + 1, `${threadCount()} threads, ${threads} before`);
    // The daemon is none the worse for it.
    const fresh = remote.subscribe(['focus']);
    assert.equal((await fresh.next()).value.seq, 1);
    fresh.close();
  } finally {
    await daemon.stop();
  }
});

/** Run a script in a child process; resolves to `{ exited, stdout, ms }` (killed after `limit` ms). */
async function child(script, limit) {
  const started = performance.now();
  try {
    const { stdout } = await run(process.execPath, ['--input-type=module', '-e', script], { timeout: limit, killSignal: 'SIGKILL' });
    return { exited: true, stdout: stdout.trim(), ms: performance.now() - started };
  } catch (error) {
    if (error.killed) return { exited: false, stdout: String(error.stdout).trim(), ms: performance.now() - started };
    throw error;
  }
}

const PRELUDE = `
  import { Computer } from ${JSON.stringify(entry)};
  import os from 'node:os';
  import path from 'node:path';
  const daemon = Computer.mock().serve(path.join(os.tmpdir(), 'cu-node-sub-child-' + process.pid + '.sock'));
  const remote = Computer.connect(daemon.socketPath);
`;

test('process lifetime: an idle subscription does not hold the process; a pending next() does', async () => {
  // Never closed, nobody waiting: the process ends by itself, although the subscription's
  // thread and connection are still there. (The daemon is stopped, as it would hold the
  // process itself; the subscription is not told.)
  const idle = await child(
    `${PRELUDE}
    const subscription = remote.subscribe(['focus', 'kill_switch']);
    const first = await subscription.next();
    globalThis.keep = subscription;
    daemon.stop().then(() => console.log('idle ' + first.value.event));`,
    15_000,
  );
  assert.deepEqual([idle.exited, idle.stdout], [true, 'idle focus_changed']);
  assert.ok(idle.ms < 5000, `took ${idle.ms} ms`);

  // Never even asked for an event.
  const unused = await child(
    `${PRELUDE}
    globalThis.keep = [remote.subscribe(['focus']), remote.subscribe(['frames'])];
    daemon.stop().then(() => console.log('unused'));`,
    15_000,
  );
  assert.deepEqual([unused.exited, unused.stdout], [true, 'unused']);

  // Someone is waiting for an event that never comes: the process stays, like any pending read.
  const waiting = await child(
    `${PRELUDE}
    const other = Computer.mock().serve(path.join(os.tmpdir(), 'cu-node-sub-child2-' + process.pid + '.sock'));
    // Held, or the collector may finalize the server (stopping it, which ends the wait) once
    // this module body has run: nothing else refers to it.
    globalThis.keepOther = other;
    const subscription = Computer.connect(other.socketPath).subscribe(['kill_switch']);
    subscription.next().then((r) => console.log('event ' + JSON.stringify(r)));
    daemon.stop().then(() => console.log('waiting'));
    // The second daemon runs on a thread of its own, which does not hold the event loop.`,
    1500,
  );
  assert.deepEqual([waiting.exited, waiting.stdout], [false, 'waiting'], 'still running when the time limit killed it');

  // Closing lets it go.
  const closed = await child(
    `${PRELUDE}
    const subscription = remote.subscribe(['kill_switch']);
    const pending = subscription.next();
    setTimeout(() => subscription.close(), 50);
    const result = await pending;
    await daemon.stop();
    console.log('closed ' + result.done);`,
    15_000,
  );
  assert.deepEqual([closed.exited, closed.stdout], [true, 'closed true']);
  assert.ok(closed.ms < 5000, `took ${closed.ms} ms`);
});
