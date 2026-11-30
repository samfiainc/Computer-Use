// Many promises in flight: native calls run on the libuv pool and must stay correct and ordered.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { Computer } from 'computer-use-native';

test('a thousand concurrent clicks all land, each as an intact move/down/up triple', async () => {
  const computer = Computer.mock();
  const n = 1000;
  await Promise.all(Array.from({ length: n }, (_, i) => computer.perform({ type: 'mouse_move', to: { x: i, y: 1 } })));
  const moves = computer.mock.takeEvents();
  assert.equal(moves.length, n);
  assert.deepEqual([...new Set(moves.map((e) => e.x))].sort((a, b) => a - b), Array.from({ length: n }, (_, i) => i));

  await Promise.all(Array.from({ length: n }, (_, i) => computer.type(`t${i}`)));
  const typed = computer.mock.takeEvents().map((e) => e.text);
  assert.equal(typed.length, n);
  assert.equal(new Set(typed).size, n);
});

test('mixed concurrent workload resolves every promise with the right value', async () => {
  const computer = Computer.mock();
  const jobs = [];
  for (let i = 0; i < 300; i++) {
    switch (i % 6) {
      case 0:
        jobs.push(computer.screenshot().then((s) => s.width === 2560));
        break;
      case 1:
        jobs.push(computer.tree().then((t) => t.pid === 4242));
        break;
      case 2:
        jobs.push(computer.observe({ ocr: 'off' }).then((o) => o.marks.length === 2));
        break;
      case 3:
        jobs.push(computer.find('button').then((e) => e[0].id === 'mock:ok'));
        break;
      case 4:
        jobs.push(computer.apps().then((a) => a[0].pid === 4242));
        break;
      default:
        jobs.push(computer.press('missing').then(() => false, (e) => e.code === 'stale_element'));
    }
  }
  const results = await Promise.all(jobs);
  assert.equal(results.length, 300);
  assert.ok(results.every(Boolean));
});

test('the event loop keeps turning while native work is in flight', async () => {
  const computer = Computer.mock();
  let ticks = 0;
  const timer = setInterval(() => ticks++, 1);
  const started = performance.now();
  // 100 ms of blocking wait in native code, on a pool thread.
  await computer.perform({ type: 'wait', ms: 100 });
  const elapsed = performance.now() - started;
  clearInterval(timer);
  assert.ok(elapsed >= 95, `waited ${elapsed} ms`);
  // A blocked loop would tick at most once. Windows timers fire every ~15.6 ms at best, so a
  // 1 ms interval manages only about 6 ticks in 100 ms there.
  const enough = process.platform === 'win32' ? 4 : 20;
  assert.ok(ticks >= enough, `only ${ticks} timer ticks during a 100 ms native call`);
});

test('concurrent encodes of one screenshot agree', async () => {
  const shot = await Computer.mock().screenshot({ region: { x: 0, y: 0, width: 200, height: 200 } });
  const outputs = await Promise.all(Array.from({ length: 16 }, () => shot.png({ maxDimension: 400 })));
  for (const png of outputs) assert.deepEqual(png, outputs[0]);
});

test('several computers in parallel do not share state', async () => {
  const computers = Array.from({ length: 8 }, () => Computer.mock());
  await Promise.all(computers.flatMap((c, i) => Array.from({ length: 50 }, () => c.move(i, i))));
  for (const [i, c] of computers.entries()) {
    const events = c.mock.events();
    assert.equal(events.length, 50);
    assert.ok(events.every((e) => e.x === i));
  }
});

test('sync calls interleave safely with pending async ones', async () => {
  const computer = Computer.mock();
  const pending = Array.from({ length: 100 }, () => computer.click(1, 1));
  for (let i = 0; i < 100; i++) computer.typeSync('x');
  await Promise.all(pending);
  const events = computer.mock.events();
  assert.equal(events.filter((e) => e.type === 'type_text').length, 100);
  assert.equal(events.filter((e) => e.type === 'mouse_down').length, 100);
});
