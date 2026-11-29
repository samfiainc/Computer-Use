// AbortSignal on every promise-returning call.
import assert from 'node:assert/strict';
import { getEventListeners } from 'node:events';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';

import {
  AnthropicComputerAdapter,
  Computer,
  InvalidArgumentError,
  OpenAIComputerAdapter,
  aiSdkComputerTool,
  executeAnthropicToolCall,
  executeAnthropicToolCalls,
  executeOpenAIComputerCall,
} from 'computer-use-native';

const require = createRequire(import.meta.url);
const { abortable, sleep } = require('../lib/abort.cjs');

const listeners = (signal) => getEventListeners(signal, 'abort').length;
const aborted = (reason) => AbortSignal.abort(reason);

const QUICK = { quietMs: 5, maxWaitMs: 500, reactionWindowMs: 0, pollMs: 1 };

/** Every promise-returning call of the public API, as `(signal) => promise`, by category. */
function calls(computer, shot, observation, element, daemon, observer) {
  const s = (signal) => ({ signal });
  return {
    reads: {
      screenshot: (signal) => computer.screenshot(s(signal)),
      'screenshot(region)': (signal) => computer.screenshot({ region: { x: 0, y: 0, width: 5, height: 5 }, signal }),
      displays: (signal) => computer.displays(s(signal)),
      cursorPosition: (signal) => computer.cursorPosition(s(signal)),
      tree: (signal) => computer.tree(s(signal)),
      observe: (signal) => computer.observe({ ocr: 'off', signal }),
      find: (signal) => computer.find('button', s(signal)),
      findFirst: (signal) => computer.findFirst('button', s(signal)),
      findOne: (signal) => computer.findOne('button', s(signal)),
      findBest: (signal) => computer.findBest('ok', { limit: 1, signal }),
      elementAt: (signal) => computer.elementAt(310, 410, s(signal)),
      'elementAt(point)': (signal) => computer.elementAt({ x: 310, y: 410 }, s(signal)),
      element: (signal) => computer.element('mock:ok', s(signal)),
      // Nothing has focus in the mock; what matters here is that the call is made and can be aborted.
      focusedElement: (signal) => computer.focusedElement(s(signal)).catch((e) => (e.code === 'not_found' ? undefined : Promise.reject(e))),
      'ocr()': (signal) => computer.ocr(undefined, s(signal)),
      'ocr(capture)': (signal) => computer.ocr(s(signal)),
      'ocr(screenshot)': (signal) => computer.ocr(shot, s(signal)),
      findText: (signal) => computer.findText('OK', s(signal)),
      apps: (signal) => computer.apps(s(signal)),
      frontmostApp: (signal) => computer.frontmostApp(s(signal)),
      windows: (signal) => computer.windows(s(signal)),
      permissions: (signal) => computer.permissions(s(signal)),
      'Screenshot.encode': (signal) => shot.encode({ maxDimension: 32, signal }),
      'Screenshot.png': (signal) => shot.png({ maxDimension: 32, signal }),
      'Screenshot.jpeg(options)': (signal) => shot.jpeg({ maxDimension: 32, signal }),
      'Screenshot.jpeg(quality)': (signal) => shot.jpeg(50, s(signal)),
      'Screenshot.ocr': (signal) => shot.ocr(s(signal)),
      'UIElement.refresh': (signal) => element.refresh(s(signal)),
      settle: (signal) => computer.settle({ ...QUICK, signal }),
      waitFor: (signal) => computer.waitFor({ type: 'element', selector: 'button' }, { timeoutMs: 500, signal }),
      'waitFor(delay)': (signal) => computer.waitFor({ type: 'delay', ms: 1 }, s(signal)),
      waitForElement: (signal) => computer.waitForElement('button', { state: 'enabled', timeoutMs: 500, signal }),
      'Observer.observe': (signal) => observer.observe({ format: 'compact', signal }),
      'Observer.observe(render, options)': (signal) => observer.observe(undefined, s(signal)),
      'Screenshot.annotate': (signal) => shot.annotate(observation, undefined, s(signal)),
      'Screenshot.annotate(marks, style)': (signal) => shot.annotate([{ rect: { x: 1, y: 1, width: 9, height: 9 } }], { thickness: 1, signal }),
      'Screenshot.diff': (signal) => shot.diff(shot, { tile: 64, signal }),
      'Screenshot.contentHash': (signal) => shot.contentHash(s(signal)),
    },
    actions: {
      click: (signal) => computer.click(1, 2, s(signal)),
      'click(point)': (signal) => computer.click({ x: 1, y: 2 }, s(signal)),
      'click()': (signal) => computer.click(s(signal)),
      doubleClick: (signal) => computer.doubleClick(1, 2, s(signal)),
      rightClick: (signal) => computer.rightClick({ x: 1, y: 2 }, s(signal)),
      move: (signal) => computer.move(1, 2, s(signal)),
      'move(point)': (signal) => computer.move({ x: 1, y: 2 }, s(signal)),
      drag: (signal) => computer.drag({ x: 0, y: 0 }, { x: 5, y: 5 }, s(signal)),
      'drag(path)': (signal) => computer.drag([{ x: 0, y: 0 }, { x: 5, y: 5 }], s(signal)),
      scroll: (signal) => computer.scroll(0, 10, undefined, s(signal)),
      'scroll(at)': (signal) => computer.scroll(0, 10, { x: 1, y: 1 }, s(signal)),
      type: (signal) => computer.type('x', s(signal)),
      key: (signal) => computer.key('cmd+a', s(signal)),
      keyDown: (signal) => computer.keyDown('shift', s(signal)),
      keyUp: (signal) => computer.keyUp('shift', s(signal)),
      mouseDown: (signal) => computer.mouseDown(s(signal)),
      mouseUp: (signal) => computer.mouseUp({ at: { x: 1, y: 1 }, signal }),
      perform: (signal) => computer.perform({ type: 'key', chord: 'a' }, s(signal)),
      releaseAll: (signal) => computer.releaseAll(s(signal)),
      press: (signal) => computer.press('mock:ok', undefined, s(signal)),
      'press(target, options)': (signal) => computer.press('mock:ok', s(signal)),
      setValue: (signal) => computer.setValue('mock:field', 'v', s(signal)),
      focus: (signal) => computer.focus('mock:field', s(signal)),
      clickMark: (signal) => computer.clickMark(observation.marks[0].index, s(signal)),
      'Observation.click': (signal) => observation.click(observation.marks[0].index, s(signal)),
      'UIElement.click': (signal) => element.click(s(signal)),
      'UIElement.press': (signal) => element.press(undefined, s(signal)),
      'UIElement.press(options)': (signal) => element.press(s(signal)),
      'UIElement.setValue': (signal) => element.setValue('v', s(signal)),
      'UIElement.focus': (signal) => element.focus(s(signal)),
      launch: (signal) => computer.launch('MockApp', s(signal)),
      activate: (signal) => computer.activate(4242, s(signal)),
      'activate(name)': (signal) => computer.activate('MockApp', s(signal)),
      focusWindow: (signal) => computer.focusWindow(1, s(signal)),
      open: (signal) => computer.open('mock://x', s(signal)),
      // The mock cannot hide applications: the call goes all the way down and says so.
      hide: (signal) => computer.hide(4242, s(signal)).catch((e) => (e.code === 'unsupported' ? undefined : Promise.reject(e))),
      unhide: (signal) => computer.unhide(4242, s(signal)).catch((e) => (e.code === 'unsupported' ? undefined : Promise.reject(e))),
      'keyDown(modifiers)': (signal) => computer.keyDown('a', { modifiers: ['shift'], signal }),
      'keyUp(modifiers)': (signal) => computer.keyUp('a', { modifiers: 'shift', signal }),
      actAndSettle: (signal) => computer.actAndSettle([{ type: 'type_text', text: 'x' }], { ...QUICK, signal }),
      step: (signal) => computer.step([{ type: 'type_text', text: 'x' }], { settle: QUICK, observe: { options: { ocr: 'off' } }, signal }),
      'step(request)': (signal) => computer.step({ actions: [{ type: 'key', chord: 'a' }], settle: false, observe: true, observer, signal }),
      // Last: the mock forgets an app (and its windows) once it quit, so a second quit is an
      // honest not_found.
      quit: (signal) => computer.quit(4242, s(signal)).catch((e) => (e.code === 'not_found' ? undefined : Promise.reject(e))),
    },
    other: {
      'Daemon.stop': (signal) => daemon.stop(s(signal)),
    },
  };
}

async function fixture() {
  const computer = Computer.mock();
  const shot = await computer.screenshot();
  const observation = await computer.observe({ ocr: 'off' });
  const element = await computer.findOne('button');
  const daemon = Computer.mock().serve(path.join(os.tmpdir(), `cu-node-abort-${process.pid}-${Math.random().toString(36).slice(2)}.sock`));
  const observer = computer.observer({ ocr: 'off' });
  computer.mock.clearEvents();
  return { computer, shot, observation, element, daemon, observer, table: calls(computer, shot, observation, element, daemon, observer) };
}

/**
 * Every method the published typings declare as returning a Promise, as `Class.method`
 * (`method` alone for `Computer`). The iterator protocol of `Subscription` is left out: a
 * subscription takes its signal once, when it is created (test/subscribe.test.mjs).
 */
function declaredAsyncMethods() {
  const typings = fs.readFileSync(new URL('../lib/index.d.ts', import.meta.url), 'utf8');
  const methods = new Set();
  let owner = null;
  for (const line of typings.split('\n')) {
    const cls = /^export (?:declare )?class (\w+)/.exec(line);
    if (cls) owner = cls[1];
    else if (/^}/.test(line)) owner = null;
    const method = /^  (\w+)\(.*\): Promise</.exec(line);
    if (owner && method && owner !== 'Subscription') methods.add(owner === 'Computer' ? method[1] : `${owner}.${method[1]}`);
  }
  return methods;
}

test('the table below covers every promise-returning method the typings declare', async () => {
  const f = await fixture();
  const covered = new Set(flat(f.table).map(([name]) => name.replace(/\(.*$/, '')));
  const declared = declaredAsyncMethods();
  assert.ok(declared.size >= 55, `only ${declared.size} async methods found in the typings`);
  for (const name of ['click', 'settle', 'step', 'Screenshot.annotate', 'Observer.observe', 'Daemon.stop', 'UIElement.press']) {
    assert.ok(declared.has(name), `the typings scan missed ${name}`);
  }
  assert.deepEqual([...declared].filter((name) => !covered.has(name)).sort(), [], 'async methods without abort coverage');
  assert.deepEqual([...covered].filter((name) => !declared.has(name)).sort(), [], 'table entries that are not declared methods');
  await f.daemon.stop();
});

const flat = (table) => Object.values(table).flatMap((group) => Object.entries(group));

test('without a signal, and with one that never aborts, every call behaves as before', async () => {
  const f = await fixture();
  const controller = new AbortController();
  for (const [name, call] of flat(f.table)) {
    if (name === 'Daemon.stop') continue;
    await call(undefined).catch((error) => assert.fail(`${name} without signal: ${error}`));
    await call(controller.signal).catch((error) => assert.fail(`${name} with signal: ${error}`));
    assert.equal(listeners(controller.signal), 0, `${name} left a listener behind`);
  }
  assert.ok(f.computer.mock.events().length > 40);
  await f.daemon.stop({ signal: controller.signal });
});

test('an already-aborted signal rejects with its reason and nothing reaches the machine', async () => {
  const f = await fixture();
  const custom = new Error('stop it');
  for (const [name, call] of flat(f.table)) {
    const error = await call(aborted()).then(
      () => assert.fail(`${name} resolved`),
      (e) => e,
    );
    assert.equal(error.name, 'AbortError', `${name}: ${error}`);
    assert.ok(error instanceof DOMException, name);
    assert.equal(await call(aborted(custom)).catch((e) => e), custom, name);
  }
  assert.deepEqual(f.computer.mock.events(), [], 'no input was recorded');
  assert.equal(f.computer.mock.releaseAllCount(), 0);
  // The daemon was not stopped by the aborted stop(): it still accepts connections.
  assert.equal(Computer.connect(f.daemon.socketPath).kind, 'daemon');
  await f.daemon.stop();
});

test('aborting while a call is in flight rejects promptly with the reason', async () => {
  const f = await fixture();
  for (const [name, call] of flat(f.table)) {
    if (name === 'Daemon.stop') continue;
    const controller = new AbortController();
    const reason = new Error(`abort ${name}`);
    const promise = call(controller.signal);
    assert.equal(listeners(controller.signal), 1, `${name} listens while pending`);
    controller.abort(reason);
    assert.equal(await promise.catch((e) => e), reason, name);
    assert.equal(listeners(controller.signal), 0, `${name} left a listener behind`);
  }
  // A long native operation: the promise settles long before the native work does.
  const controller = new AbortController();
  const started = performance.now();
  const slow = f.computer.perform({ type: 'wait', ms: 400 }, { signal: controller.signal });
  setTimeout(() => controller.abort(), 20);
  await assert.rejects(slow, { name: 'AbortError' });
  assert.ok(performance.now() - started < 300, 'rejected without waiting for the native call');
  // The native call still runs to completion, and later actions wait for it.
  await f.computer.type('after');
  assert.ok(performance.now() - started >= 380, 'the next action started only after the aborted one finished');
  await f.daemon.stop();
});

test('an action aborted while queued behind another never runs; one already started may have', async () => {
  const computer = Computer.mock();
  const controller = new AbortController();
  const first = computer.perform({ type: 'wait', ms: 150 });
  const queued = [
    computer.type('never', { signal: controller.signal }),
    computer.click(7, 7, { signal: controller.signal }),
    computer.key('cmd+q', { signal: controller.signal }),
    computer.quit(4242, { signal: controller.signal }),
    computer.press('mock:ok', { signal: controller.signal }),
    computer.releaseAll({ signal: controller.signal }),
  ];
  const kept = computer.type('kept');
  controller.abort();
  for (const promise of queued) await assert.rejects(promise, { name: 'AbortError' });
  await first;
  await kept;
  await computer.type('later');
  assert.deepEqual(
    computer.mock.events().map((e) => e.text ?? e.type),
    ['kept', 'later'],
    'only the actions that were not aborted ran, in order',
  );
  assert.equal(computer.mock.releaseAllCount(), 0);

  // Started natively before the abort: the promise rejects, yet the input happened.
  const late = new AbortController();
  computer.mock.clearEvents();
  const typed = computer.type('in flight', { signal: late.signal });
  await new Promise((resolve) => setTimeout(resolve, 30));
  late.abort();
  await typed.then(
    () => {},
    (error) => assert.equal(error.name, 'AbortError'),
  );
  assert.deepEqual(computer.mock.events().map((e) => e.text), ['in flight']);
});

test('one long-lived signal serves 10,000 calls without accumulating listeners', async () => {
  const computer = Computer.mock();
  const controller = new AbortController();
  const { signal } = controller;
  let peak = 0;
  for (let i = 0; i < 2500; i++) {
    const batch = [
      computer.move(i, i, { signal }),
      computer.cursorPosition({ signal }),
      computer.apps({ signal }),
      computer.key('hyper+q', { signal }).catch((error) => assert.ok(error instanceof InvalidArgumentError)),
    ];
    peak = Math.max(peak, listeners(signal));
    await Promise.all(batch);
    if (i % 500 === 0) assert.equal(listeners(signal), 0);
  }
  assert.ok(peak <= 4, `at most one listener per pending call, saw ${peak}`);
  assert.equal(listeners(signal), 0);
  assert.equal(computer.mock.takeEvents().length, 2500);
  // Calls rejected by an abort clean up too.
  for (let i = 0; i < 100; i++) {
    const each = new AbortController();
    const any = AbortSignal.any([signal, each.signal]);
    const pending = [computer.type('x', { signal: any }), computer.apps({ signal: any }), computer.tree({ signal: any })];
    each.abort();
    for (const p of pending) await assert.rejects(p, { name: 'AbortError' });
    assert.equal(listeners(any), 0);
  }
  assert.equal(listeners(signal) <= 100, true);
});

test('a signal that is not an AbortSignal is an invalid argument', async () => {
  const computer = Computer.mock();
  for (const signal of ['abort', 1, {}, { aborted: false }, () => {}]) {
    await assert.rejects(computer.click(1, 2, { signal }), InvalidArgumentError);
    await assert.rejects(computer.screenshot({ signal }), InvalidArgumentError);
    await assert.rejects(computer.type('x', { signal }), InvalidArgumentError);
  }
  await computer.click(1, 2, { signal: null });
  await computer.click(1, 2, { signal: undefined });
  assert.equal(computer.mock.events().length, 6);
});

test('abortable(): the helper the calls are built on', async () => {
  const controller = new AbortController();
  // No signal: a plain promise, and a synchronous throw becomes a rejection.
  assert.equal(await abortable(undefined, () => 5), 5);
  await assert.rejects(abortable(undefined, () => { throw new RangeError('sync'); }), RangeError);
  // Already aborted: start is not called.
  let started = 0;
  await assert.rejects(abortable(aborted(), () => started++), { name: 'AbortError' });
  assert.equal(started, 0);
  // Settles normally: onAbort is not called, the listener is gone.
  const hooks = [];
  assert.equal(await abortable(controller.signal, async () => 'done', (r) => hooks.push(r)), 'done');
  await assert.rejects(abortable(controller.signal, async () => { throw new RangeError('async'); }, (r) => hooks.push(r)), RangeError);
  await assert.rejects(abortable(controller.signal, () => { throw new RangeError('sync'); }, (r) => hooks.push(r)), RangeError);
  assert.equal(listeners(controller.signal), 0);
  // Aborted while pending: onAbort gets the reason exactly once, even if it throws, and the
  // late result of the underlying work is dropped without an unhandled rejection.
  let finish;
  const pending = abortable(controller.signal, () => new Promise((_, reject) => (finish = reject)), (reason) => {
    hooks.push(reason);
    throw new Error('cancel hook failed');
  });
  const reason = new Error('why');
  controller.abort(reason);
  assert.equal(await pending.catch((e) => e), reason);
  finish(new Error('late failure'));
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(hooks, [reason]);
  assert.equal(listeners(controller.signal), 0);

  // sleep() is abortable() over a timer that is cleared on abort.
  const timer = new AbortController();
  const nap = sleep(60_000, timer.signal);
  timer.abort();
  await assert.rejects(nap, { name: 'AbortError' });
  await sleep(1);
});

const toolUse = (name, input = {}) => ({ type: 'tool_use', id: `toolu_${name}`, name, toolset_name: 'computer', input });

test('adapters: an aborted call rejects instead of reporting an error to the model', async () => {
  const computer = Computer.mock();
  const anthropic = new AnthropicComputerAdapter(computer);
  const openai = new OpenAIComputerAdapter(computer);
  const tool = aiSdkComputerTool(computer);
  const openaiCall = { type: 'computer_call', call_id: 'c1', actions: [{ type: 'type', text: 'a' }, { type: 'wait' }, { type: 'type', text: 'b' }] };

  // Already aborted: nothing happens at all.
  for (const call of [
    () => anthropic.execute(toolUse('type', { text: 'x' }), { signal: aborted() }),
    () => anthropic.executeAll([toolUse('type', { text: 'x' })], { signal: aborted() }),
    () => openai.execute(openaiCall, { signal: aborted() }),
    () => tool.execute({ action: 'type', text: 'x' }, { abortSignal: aborted() }),
    () => tool.execute({ action: 'type', text: 'x' }, { signal: aborted() }),
    () => executeAnthropicToolCall(computer, toolUse('type', { text: 'x' }), undefined, { signal: aborted() }),
    () => executeAnthropicToolCalls(computer, [toolUse('type', { text: 'x' })], undefined, { signal: aborted() }),
    () => executeOpenAIComputerCall(computer, openaiCall, undefined, { signal: aborted() }),
  ]) {
    await assert.rejects(call(), { name: 'AbortError' });
  }
  assert.deepEqual(computer.mock.events(), []);

  // Mid-batch: the long wait is cut short and the rest of the batch does not run.
  const started = performance.now();
  let controller = new AbortController();
  setTimeout(() => controller.abort(), 30);
  await assert.rejects(
    anthropic.executeAll([toolUse('type', { text: 'one' }), toolUse('wait', { duration: 30 }), toolUse('type', { text: 'two' })], {
      signal: controller.signal,
    }),
    { name: 'AbortError' },
  );
  controller = new AbortController();
  setTimeout(() => controller.abort(), 30);
  await assert.rejects(openai.execute(openaiCall, { signal: controller.signal }), { name: 'AbortError' });
  controller = new AbortController();
  setTimeout(() => controller.abort(), 30);
  await assert.rejects(tool.execute({ action: 'wait', ms: 10_000 }, { abortSignal: controller.signal }), { name: 'AbortError' });
  assert.ok(performance.now() - started < 5000);
  assert.deepEqual(
    computer.mock.takeEvents().map((e) => e.text),
    ['one', 'a'],
  );

  // Keys held around an aborted step are released.
  controller = new AbortController();
  setTimeout(() => controller.abort(), 30);
  await assert.rejects(anthropic.execute(toolUse('hold_key', { text: 'shift', duration: 30 }), { signal: controller.signal }), {
    name: 'AbortError',
  });
  assert.deepEqual(
    computer.mock.takeEvents().map((e) => e.type),
    ['key_down', 'key_up'],
  );

  // With a live signal, results are what they always were.
  controller = new AbortController();
  const result = await anthropic.execute(toolUse('type', { text: 'ok' }), { signal: controller.signal });
  assert.deepEqual(result, { type: 'tool_result', tool_use_id: 'toolu_type', toolset_name: 'computer', content: 'OK' });
  assert.equal((await openai.execute({ type: 'computer_call', call_id: 'c2', actions: [] }, { signal: controller.signal })).call_id, 'c2');
  assert.deepEqual(await tool.execute({ action: 'type', text: 'x' }, { abortSignal: controller.signal, toolCallId: 't' }), { ok: true });
  assert.equal(listeners(controller.signal), 0);
});
