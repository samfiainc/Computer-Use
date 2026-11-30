// Memory stays bounded over many iterations, and V8 is told about native pixel memory.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { getEventListeners } from 'node:events';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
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

test('10,000 x (observer turn + step + annotate + diff + hash) does not grow memory', async () => {
  const n = native.NativeComputer.mock();
  const computer = new Computer(n);
  const observer = computer.observer({ ocr: 'off', screenshot: true });
  const { signal } = new AbortController();
  const settleOptions = { quietMs: 0, maxWaitMs: 50, reactionWindowMs: 0, pollMs: 1 };
  let checksum = 0;
  async function iterate(count) {
    for (let i = 0; i < count; i++) {
      n._mockSetFrame(48, 32, i % 3 ? 0 : 8); // a new allocation every iteration
      const turn = await observer.observe(i % 2 ? { format: 'compact' } : undefined, { signal });
      const shot = turn.observation.screenshot;
      const marked = await shot.annotate(turn, { thickness: 1 + (i % 3) });
      const pixels = marked.pixels;
      checksum += pixels[4] + pixels.length + turn.marks.length;
      const diff = shot.diffSync(marked, { tile: 8 });
      checksum += diff.changedTiles + (marked.contentHashSync() === shot.contentHashSync() ? 0 : 1);
      // Every fourth iteration settles as well; the rest only act and observe.
      const step = await computer.step([{ type: 'mouse_move', to: { x: i % 100, y: 1 } }], {
        settle: i % 4 ? false : settleOptions,
        observe: true,
        observer,
        signal,
      });
      checksum += step.performed + step.observation.turn + (step.screenshot ? step.screenshot.pixels[4] : 0);
      if (i % 97 === 0) {
        observer.reset();
        checksum += (await computer.waitFor({ type: 'element', selector: 'button' }, { signal })).polls;
        checksum += (await shot.contentHash({ signal })).length + (await shot.diff(marked, { signal })).totalTiles;
      }
      if (i % 500 === 0) n.mockClearEvents();
    }
  }

  await iterate(1000);
  await settle();
  const before = process.memoryUsage();
  const views = native._testViewCount();

  await iterate(10_000);
  await settle();
  const after = process.memoryUsage();

  assert.ok(checksum > 0);
  assert.equal(getEventListeners(signal, 'abort').length, 0);
  assert.equal(native._testViewCount(), views, 'the shared-buffer table is back at its baseline');
  const grew = (key) => after[key] - before[key];
  assert.ok(grew('external') < 2 * MB, `external grew by ${grew('external')} bytes`);
  assert.ok(grew('arrayBuffers') < 2 * MB, `arrayBuffers grew by ${grew('arrayBuffers')} bytes`);
  assert.ok(grew('heapUsed') < 8 * MB, `heapUsed grew by ${grew('heapUsed')} bytes`);
  assert.ok(grew('rss') < 48 * MB, `rss grew by ${grew('rss')} bytes`);
});

test('1,000 subscriptions opened, read and closed leave no threads, listeners or memory behind', async () => {
  // `ps -M` lists a process's threads on macOS; Windows has no `ps`, so ask PowerShell.
  const threadCount = process.platform === 'win32'
    ? () => Number(execFileSync('powershell', ['-NoProfile', '-NonInteractive', '-Command', `(Get-Process -Id ${process.pid}).Threads.Count`]).toString().trim())
    : () => execFileSync('ps', ['-M', '-p', String(process.pid)]).toString().trim().split('\n').length - 1;
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const daemon = Computer.mock().serve(path.join(os.tmpdir(), `cu-node-leak-${process.pid}.sock`));
  try {
    const remote = Computer.connect(daemon.socketPath);
    const { signal } = new AbortController();
    let events = 0;
    async function iterate(count) {
      for (let i = 0; i < count; i++) {
        const subscription = remote.subscribe(['focus', 'kill_switch'], { signal });
        switch (i % 4) {
          case 0: // opened and closed without ever connecting
            break;
          case 1: // one event, then close()
            events += (await subscription.next()).value.seq;
            break;
          case 2: // through the iterator protocol
            for await (const event of subscription) {
              events += event.seq;
              break;
            }
            break;
          default: {
            // closed while a next() is pending
            events += (await subscription.next()).value.seq;
            const pending = subscription.next();
            subscription.close();
            events += (await pending).done ? 1 : 0;
          }
        }
        subscription.close();
      }
    }
    await iterate(100);
    await settle();
    await sleep(200);
    const before = process.memoryUsage();
    const threads = threadCount();

    await iterate(1000);
    // 1100 subscriptions in all: a quarter never connect, a quarter read one event either way,
    // a quarter read one and are closed with a second read pending.
    assert.equal(events, 275 + 275 + 2 * 275);
    assert.equal(getEventListeners(signal, 'abort').length, 0);
    await settle();
    for (let i = 0; i < 100 && threadCount() > threads; i++) await sleep(20);
    assert.ok(threadCount() <= threads, `${threadCount()} threads after, ${threads} before`);
    const after = process.memoryUsage();
    const grew = (key) => after[key] - before[key];
    assert.ok(grew('external') < 2 * MB, `external grew by ${grew('external')} bytes`);
    assert.ok(grew('heapUsed') < 8 * MB, `heapUsed grew by ${grew('heapUsed')} bytes`);
    assert.ok(grew('rss') < 48 * MB, `rss grew by ${grew('rss')} bytes`);
    // The daemon still serves.
    await remote.type('still here');
  } finally {
    await daemon.stop();
  }
});
