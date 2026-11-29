// settle / actAndSettle / waitFor, the stateful observer and the one-call step.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
  Computer,
  InvalidArgumentError,
  Observation,
  Observer,
  Screenshot,
  StaleElementError,
  TimeoutError,
  UIElement,
} from 'computer-use-native';

const QUICK = { quietMs: 5, maxWaitMs: 500, reactionWindowMs: 0, pollMs: 1 };

/** The mock's default tree with one more button, to make an observer see a change. */
async function treeWithExtraButton(computer, title = 'Cancel') {
  const tree = await computer.tree();
  const window = tree.root.children[0];
  window.children.push({
    id: `t:${title.toLowerCase()}`,
    role: 'AXButton',
    title,
    frame: { x: 400, y: 400, width: 80, height: 30 },
    enabled: true,
    focused: false,
    selected: false,
    actions: ['AXPress'],
  });
  return tree;
}

test('settle reports a still screen as stable and hands over the settled frame', async () => {
  const computer = Computer.mock();
  const report = await computer.settle(QUICK);
  assert.equal(report.outcome, 'stable');
  assert.equal(report.changed, false);
  assert.equal(report.netChanged, false);
  assert.deepEqual([report.changedBounds, report.changedRects, report.noiseRects], [null, [], []]);
  assert.ok(report.elapsedMs >= 5 && report.quietForMs >= 5 && report.samples >= 2);
  assert.ok(report.screenshot instanceof Screenshot);
  assert.deepEqual([report.screenshot.width, report.screenshot.height], [2560, 1600]);
  assert.equal(report.screenshot.pixels, (await computer.screenshot()).pixels, 'the same frame, not a copy');
  assert.deepEqual(computer.mock.events(), [], 'settling performs no input');
  // Defaults, and both spellings of the keys.
  assert.equal((await computer.settle()).outcome, 'stable');
  assert.equal((await computer.settle({ quiet_ms: 5, max_wait_ms: 200, poll_ms: 1 })).outcome, 'stable');
  // A region; a deadline shorter than the quiet period is a timeout outcome, not an error.
  const region = await computer.settle({ ...QUICK, region: { x: 0, y: 0, width: 100, height: 100 } });
  assert.equal(region.outcome, 'stable');
  assert.equal((await computer.settle({ quietMs: 5000, maxWaitMs: 20, pollMs: 1 })).outcome, 'timeout');
});

test('actAndSettle performs in order, reports the effect and joins the action queue', async () => {
  const computer = Computer.mock();
  const report = await computer.actAndSettle(
    [
      { type: 'click', at: { x: 340, y: 415 } },
      { type: 'type_text', text: 'hi' },
      { type: 'drag', path: [{ x: 0, y: 0 }, { x: 5, y: 5 }], durationMs: 0 },
    ],
    QUICK,
  );
  assert.equal(report.effect, 'no_change');
  assert.equal(report.performed, 3);
  assert.equal(report.settle.outcome, 'stable');
  assert.ok(report.actionMs >= 0 && report.elapsedMs >= report.settle.elapsedMs);
  assert.ok(report.screenshot instanceof Screenshot);
  assert.equal(computer.mock.takeEvents().length, 8);

  // Issued between two other actions without awaiting any: strictly in issue order.
  const all = [
    computer.type('a'),
    computer.actAndSettle([{ type: 'type_text', text: 'b' }, { type: 'wait', ms: 30 }, { type: 'type_text', text: 'c' }], QUICK),
    computer.type('d'),
    computer.step([{ type: 'type_text', text: 'e' }], { settle: false }),
    computer.type('f'),
  ];
  await Promise.all(all);
  assert.deepEqual(
    computer.mock.takeEvents().map((e) => e.text),
    ['a', 'b', 'c', 'd', 'e', 'f'],
  );

  // A failing action rejects with its own error; what came before it was performed, and the
  // queue moves on.
  const failed = computer.actAndSettle([{ type: 'type_text', text: 'x' }, { type: 'press', element: 'gone' }, { type: 'type_text', text: 'y' }], QUICK);
  const after = computer.type('z');
  await assert.rejects(failed, StaleElementError);
  await after;
  assert.deepEqual(
    computer.mock.takeEvents().map((e) => e.text),
    ['x', 'z'],
  );
  assert.equal((await computer.actAndSettle([], QUICK)).performed, 0);
});

test('waitFor resolves with what matched, for every kind of condition', async () => {
  const computer = Computer.mock();
  const wait = { timeoutMs: 200, pollMs: 1 };
  const ok = await computer.waitFor({ type: 'element', selector: 'button[title="OK"]', state: 'enabled' }, wait);
  assert.equal(ok.polls, 1);
  assert.ok(ok.elapsedMs >= 0);
  assert.deepEqual(
    [ok.value.id, ok.value.role, ok.value.title, ok.value.enabled, ok.value.frame],
    ['mock:ok', 'AXButton', 'OK', true, { x: 300, y: 400, width: 80, height: 30 }],
  );
  assert.equal((await computer.waitFor({ type: 'element', id: 'mock:field' }, wait)).value.role, 'AXTextField');
  assert.equal((await computer.waitFor({ type: 'element', role: 'AXButton', title: 'OK' }, wait)).value.id, 'mock:ok');
  assert.equal((await computer.waitFor({ type: 'element', label: 'Name', state: 'value', value: { exact: '' } }, wait)).value.id, 'mock:field');
  assert.equal((await computer.waitFor({ type: 'element', selector: 'slider', state: 'gone' }, wait)).value, null);
  // Results use this package's camelCase, like `windows()` and `apps()`.
  const window = await computer.waitFor({ type: 'window', title: 'mock' }, wait);
  assert.deepEqual(window.value, (await computer.windows())[0]);
  assert.equal(window.value.appName, 'MockApp');
  const app = await computer.waitFor({ type: 'app', bundleId: 'com.example.MockApp', state: 'frontmost' }, wait);
  assert.deepEqual(app.value, await computer.frontmostApp());
  assert.equal((await computer.waitFor({ type: 'app', bundle_id: 'com.example.MockApp' }, wait)).value.pid, 4242);
  const text = await computer.waitFor({ type: 'text', text: 'ok' }, wait);
  assert.deepEqual([text.value.text, text.value.confidence], ['OK', 1]);
  assert.equal((await computer.waitFor({ type: 'text', text: { exact: 'Submit' }, gone: true }, wait)).value, null);
  const delay = await computer.waitFor({ type: 'delay', ms: 20 });
  assert.ok(delay.elapsedMs >= 19, `${delay.elapsedMs}`);
  assert.deepEqual([delay.polls, delay.value], [0, null]);
  assert.deepEqual(computer.mock.events(), []);
});

test('a wait that runs out rejects with TimeoutError', async () => {
  const computer = Computer.mock();
  const started = performance.now();
  for (const condition of [{ type: 'element', selector: 'slider' }, { type: 'screen_change' }, { type: 'focus_change' }, { type: 'text', text: 'nowhere' }]) {
    const error = await computer.waitFor(condition, { timeoutMs: 30, pollMs: 1 }).catch((e) => e);
    assert.ok(error instanceof TimeoutError, `${condition.type}: ${error}`);
    assert.equal(error.code, 'timeout');
    assert.ok(error.timeoutMs >= 30 && error.timeoutMs < 2000, `${error.timeoutMs}`);
  }
  assert.ok(performance.now() - started < 3000);
  await assert.rejects(computer.waitForElement('slider', { timeoutMs: 20 }), TimeoutError);
  await assert.rejects(computer.step([], { settle: false, waitFor: { type: 'element', selector: 'slider' }, wait: { timeoutMs: 20 } }), TimeoutError);
});

test('waitForElement resolves to a live UIElement, or null for gone', async () => {
  const computer = Computer.mock();
  const button = await computer.waitForElement('button[title="OK"]', { state: 'enabled', timeoutMs: 200 });
  assert.ok(button instanceof UIElement);
  assert.deepEqual([button.id, button.label, button.center], ['mock:ok', 'OK', { x: 340, y: 415 }]);
  await button.press();
  assert.deepEqual(computer.mock.takeEvents(), [{ type: 'element_action', element: 'mock:ok', action: 'AXPress' }]);
  assert.equal(await computer.waitForElement('slider', { state: 'gone' }), null);
  assert.equal((await computer.waitForElement({ id: 'mock:field' })).role, 'AXTextField');
  assert.equal((await computer.waitForElement({ role: 'AXButton', title: 'OK' })).id, 'mock:ok');
  assert.equal((await computer.waitForElement({ label: 'Name' }, { state: 'value', value: { exact: '' } })).id, 'mock:field');
  // It appears while we wait.
  const pending = computer.waitForElement('button[title="Later"]', { timeoutMs: 2000, pollMs: 2 });
  setTimeout(async () => computer.mock.setTree(await treeWithExtraButton(computer, 'Later')), 30);
  assert.equal((await pending).id, 't:later');
});

test('an observer keeps mark numbers across turns and renders deltas', async () => {
  const computer = Computer.mock();
  const observer = computer.observer({ ocr: 'off' });
  assert.ok(observer instanceof Observer);
  assert.deepEqual([observer.turns, observer.last], [0, null]);

  const first = await observer.observe();
  assert.deepEqual([first.turn, first.full, first.delta, first.marks], [1, true, null, [1, 2]]);
  assert.match(first.text, /\[2\] button "OK"/);
  assert.equal(first.tokens, first.observation.tokens);
  assert.ok(first.observation instanceof Observation);
  assert.equal(first.observation.text, first.text);
  assert.equal(observer.last, first.observation);
  assert.equal(computer.lastObservation, first.observation);
  assert.equal(observer.turns, 1);

  const second = await observer.observe();
  assert.deepEqual([second.turn, second.full, second.text, second.marks], [2, false, 'no changes\n', [1, 2]]);
  assert.deepEqual(second.delta, {
    appeared: [],
    disappeared: [],
    changed: [],
    renumbered: [],
    focus: null,
    textAppeared: [],
    textDisappeared: [],
    unchanged: 2,
    context: [],
  });
  // The turn's text is the delta; its observation still renders the whole screen.
  assert.match(second.observation.text, /\[1\] textfield "Name"/);

  computer.mock.setTree(await treeWithExtraButton(computer));
  const third = await observer.observe({ format: 'compact' });
  assert.deepEqual(third.marks, [1, 2, 3]);
  assert.equal(third.full, false);
  assert.deepEqual(
    third.delta.appeared.map((m) => [m.index, m.label, m.id]),
    [[3, 'Cancel', 't:cancel']],
  );
  assert.equal(third.delta.unchanged, 2);
  assert.match(third.text, /Cancel/);
  assert.match(third.observation.text, /^3\tbutton\tCancel$/m, 'the observation renders in the requested format');

  // The numbers act: through the turn's observation, and through the computer.
  await third.observation.click(3);
  await computer.clickMark(2);
  assert.deepEqual(
    computer.mock.takeEvents().map((e) => e.element),
    ['t:cancel', 'mock:ok'],
  );

  // setOptions is validated at once and applies from the next turn; numbering continues.
  assert.throws(() => observer.setOptions({ ocr: 'sometimes' }), InvalidArgumentError);
  assert.throws(() => observer.setOptions('off'), InvalidArgumentError);
  assert.throws(() => observer.setOptions({ screenshot: NaN }), InvalidArgumentError);
  assert.equal(third.observation.screenshot, null);
  observer.setOptions({ screenshot: true });
  const fourth = await observer.observe();
  assert.equal(fourth.turn, 4);
  assert.ok(fourth.observation.screenshot instanceof Screenshot);

  // reset(): a first turn again, numbering from 1.
  observer.reset();
  assert.deepEqual([observer.turns, observer.last], [0, null]);
  const again = await observer.observe();
  assert.deepEqual([again.turn, again.full, again.delta, again.marks], [1, true, null, [1, 2, 3]]);
  assert.equal(observer.turns, 1);
});

test('observers are independent, never block the event loop, and survive concurrent turns', async () => {
  const computer = Computer.mock();
  const a = computer.observer({ ocr: 'off' });
  const b = computer.observer({ ocr: 'off' });
  await a.observe();
  await a.observe();
  assert.equal((await b.observe()).turn, 1);
  // Several turns at once are serialized natively: every turn number is handed out once.
  const turns = await Promise.all(Array.from({ length: 16 }, () => a.observe()));
  assert.deepEqual(turns.map((t) => t.turn).sort((x, y) => x - y), Array.from({ length: 16 }, (_, i) => i + 3));
  assert.equal(a.turns, 18);
  // reset() while a turn is in flight returns at once; the turn in flight does not undo it.
  const inFlight = a.observe();
  a.reset();
  assert.equal(a.turns, 0);
  await inFlight;
  assert.equal(a.turns, 0);
  assert.equal(a.last, null);
  assert.equal((await a.observe()).turn, 1);
  // Options are validated when the observer is made.
  assert.throws(() => computer.observer({ ocr: 'sometimes' }), InvalidArgumentError);
  assert.throws(() => computer.observer([]), InvalidArgumentError);
  assert.throws(() => computer.observer('balanced'), InvalidArgumentError);
  await assert.rejects(a.observe({ format: 'pdf' }), InvalidArgumentError);
  assert.equal((await a.observe()).turn, 2, 'a rejected render consumed no turn');
});

test('step(actions, { observe }): act, settle, wait and observe in one call', async () => {
  const computer = Computer.mock();
  const result = await computer.step(
    [
      { type: 'click', at: { x: 340, y: 415 } },
      { type: 'type_text', text: 'hi' },
    ],
    {
      settle: QUICK,
      waitFor: { type: 'element', selector: 'button[title="OK"]' },
      wait: { timeoutMs: 200 },
      observe: { format: 'outline', options: { ocr: 'off' } },
    },
  );
  assert.deepEqual([result.performed, result.effect], [2, 'no_change']);
  assert.equal(result.settle.outcome, 'stable');
  assert.deepEqual([result.waited.polls, result.waited.value.id], [1, 'mock:ok']);
  assert.ok(result.screenshot instanceof Screenshot);
  const turn = result.observation;
  assert.deepEqual([turn.turn, turn.full, turn.delta, turn.marks], [1, true, null, [1, 2]]);
  assert.match(turn.text, /\[2\] button "OK"/);
  assert.ok(turn.observation instanceof Observation);
  assert.equal(computer.lastObservation, turn.observation);
  assert.equal(computer.mock.takeEvents().length, 4);
  await computer.clickMark(2);
  assert.equal(computer.mock.takeEvents()[0].element, 'mock:ok');

  // Nothing but actions: performed, no settle, no observation, no frame.
  assert.deepEqual(await computer.step([{ type: 'key', chord: 'tab' }], { settle: false }), {
    performed: 1,
    effect: 'performed',
    settle: null,
    waited: null,
    observation: null,
    screenshot: null,
  });
  // Defaults: settle with the after-action settings, no observation.
  const plain = await computer.step([{ type: 'type_text', text: 'x' }]);
  assert.deepEqual([plain.performed, plain.observation, plain.settle.outcome], [1, null, 'stable']);
  assert.ok(['no_change', 'settled'].includes(plain.effect));
  // The request form, and no actions at all.
  const request = await computer.step({ actions: [{ type: 'type_text', text: 'y' }], settle: false, observe: true });
  assert.deepEqual([request.performed, request.observation.turn], [1, 1]);
  const look = await computer.step(null, { settle: false, observe: { format: 'compact' } });
  assert.deepEqual([look.performed, look.effect], [0, 'performed']);
  assert.match(look.observation.text, /^2\tbutton\tOK$/m);
  assert.equal((await computer.step()).performed, 0);
});

test('step with an observer continues its turns', async () => {
  const computer = Computer.mock();
  const observer = computer.observer({ ocr: 'off' });
  const first = await computer.step([], { settle: false, observe: true, observer });
  assert.deepEqual([first.observation.turn, first.observation.full], [1, true]);
  assert.equal(observer.turns, 1);
  assert.equal(observer.last, first.observation.observation);

  computer.mock.setTree(await treeWithExtraButton(computer, 'Later'));
  const second = await computer.step([{ type: 'press', element: 'mock:ok' }], { settle: QUICK, observe: true, observer });
  assert.deepEqual([second.observation.turn, second.observation.full, second.observation.marks], [2, false, [1, 2, 3]]);
  assert.equal(second.observation.delta.appeared[0].label, 'Later');
  assert.equal(computer.lastObservation, second.observation.observation);
  await computer.clickMark(3);
  assert.deepEqual(
    computer.mock.takeEvents().map((e) => e.element),
    ['mock:ok', 't:later'],
  );
  // A turn through the observer itself continues the count, and reset() is honoured by steps.
  assert.equal((await observer.observe()).turn, 3);
  observer.reset();
  assert.equal((await computer.step([], { settle: false, observe: true, observer })).observation.turn, 1);
  // Without `observe` the observer is not consulted.
  assert.equal((await computer.step([], { settle: false, observer })).observation, null);
  assert.equal(observer.turns, 1);

  // An observer has its own observe options: passing more is refused, as is a foreign observer.
  await assert.rejects(computer.step([], { settle: false, observe: { options: { ocr: 'off' } }, observer }), InvalidArgumentError);
  await assert.rejects(computer.step([], { observe: true, observer: Computer.mock().observer() }), InvalidArgumentError);
  await assert.rejects(computer.step([], { observe: true, observer: {} }), InvalidArgumentError);
});

test('everything is validated before the first action', async () => {
  const computer = Computer.mock();
  const action = [{ type: 'type_text', text: 'never' }];
  const big = 2n ** 64n;
  const cyclic = {};
  cyclic.self = cyclic;
  let deep = { quietMs: 5 };
  for (let i = 0; i < 300; i++) deep = { region: deep };
  const throwing = {
    get quietMs() {
      throw new Error('getter');
    },
  };
  const calls = {
    // Settle options.
    'unknown key': () => computer.actAndSettle(action, { quiet: 5 }),
    'negative duration': () => computer.actAndSettle(action, { quietMs: -1 }),
    NaN: () => computer.actAndSettle(action, { quietMs: NaN }),
    Infinity: () => computer.actAndSettle(action, { maxWaitMs: Infinity }),
    'more than a day': () => computer.actAndSettle(action, { maxWaitMs: 1e12 }),
    'string duration': () => computer.actAndSettle(action, { quietMs: '5' }),
    'partial region': () => computer.actAndSettle(action, { region: { x: 0 } }),
    'NaN in a region': () => computer.actAndSettle(action, { region: { x: 0, y: NaN, width: 1, height: 1 } }),
    'options as a number': () => computer.actAndSettle(action, 7),
    'options as a string': () => computer.actAndSettle(action, 'fast'),
    'options as an array': () => computer.actAndSettle(action, [QUICK]),
    BigInt: () => computer.actAndSettle(action, { quietMs: big }),
    'a cycle': () => computer.actAndSettle(action, cyclic),
    'deep nesting': () => computer.actAndSettle(action, deep),
    'a throwing getter': () => computer.actAndSettle(action, throwing),
    'a non-signal': () => computer.actAndSettle(action, { signal: 'now' }),
    // Actions.
    'actions as an object': () => computer.actAndSettle({ type: 'type_text', text: 'never' }, QUICK),
    'actions missing': () => computer.actAndSettle(undefined, QUICK),
    'unknown action': () => computer.actAndSettle([...action, { type: 'teleport' }], QUICK),
    'NaN in an action': () => computer.actAndSettle([...action, { type: 'click', at: { x: NaN, y: 1 } }], QUICK),
    'huge wait action': () => computer.actAndSettle([...action, { type: 'wait', ms: 2 ** 40 }], QUICK),
    // Steps.
    'step: unknown key': () => computer.step(action, { observ: true }),
    'step: bad settle': () => computer.step(action, { settle: 3 }),
    'step: bad settle options': () => computer.step(action, { settle: { quiet: 1 } }),
    'step: bad format': () => computer.step(action, { observe: { format: 'pdf' } }),
    'step: bad observe options': () => computer.step(action, { observe: { options: { ocr: 1 } } }),
    'step: bad action': () => computer.step([...action, { type: 'teleport' }]),
    'step: a string': () => computer.step('click'),
    'step: a number': () => computer.step(5),
    'step: options as a string': () => computer.step(action, 'observe'),
    'step: NaN': () => computer.step(action, { wait: { timeoutMs: NaN } }),
    'step: request with bad actions': () => computer.step({ actions: 'click' }),
  };
  for (const [name, call] of Object.entries(calls)) {
    await assert.rejects(call(), InvalidArgumentError, name);
  }
  assert.deepEqual(computer.mock.events(), [], 'not one action was performed');
  // The queue is intact afterwards.
  await computer.type('still works');
  assert.equal(computer.mock.events().length, 1);
});

test('malformed conditions and wait options are invalid arguments, before any waiting', async () => {
  const computer = Computer.mock();
  const started = performance.now();
  const wait = { timeoutMs: 60_000 };
  for (const [condition, options] of [
    [{ type: 'element' }, wait],
    [{ type: 'element', selector: 'button', id: 'x' }, wait],
    [{ type: 'element', selector: 'button[' }, wait],
    [{ type: 'element', selector: 'button', state: 'sleepy' }, wait],
    [{ type: 'element', selector: 'button', bogus: 1 }, wait],
    [{ type: 'element', selector: 'button', state: 'value' }, wait],
    [{ type: 'window', title: 3 }, wait],
    [{ type: 'window', pid: 2 ** 40 }, wait],
    [{ type: 'app' }, wait],
    [{ type: 'text' }, wait],
    [{ type: 'delay' }, wait],
    [{ type: 'delay', ms: -5 }, wait],
    [{ type: 'delay', ms: NaN }, wait],
    [{ type: 'delay', ms: 1e15 }, wait],
    [{ type: 'weather' }, wait],
    [{}, wait],
    ['element', wait],
    [null, wait],
    [undefined, wait],
    [['element'], wait],
    [42, wait],
    [{ type: 'delay', ms: 1 }, { timeout: 20 }],
    [{ type: 'delay', ms: 1 }, { timeoutMs: -1 }],
    [{ type: 'delay', ms: 1 }, { timeoutMs: 'soon' }],
    [{ type: 'delay', ms: 1 }, 20],
  ]) {
    await assert.rejects(computer.waitFor(condition, options), InvalidArgumentError, JSON.stringify([condition, options]));
  }
  for (const selector of [null, undefined, 5]) {
    await assert.rejects(computer.waitForElement(selector), InvalidArgumentError);
  }
  await assert.rejects(computer.waitForElement('button', 'enabled'), InvalidArgumentError);
  await assert.rejects(computer.settle({ quiet: 1 }), InvalidArgumentError);
  await assert.rejects(computer.settle(5), InvalidArgumentError);
  assert.ok(performance.now() - started < 2000, 'none of them waited');
});

test('the mock can be given another tree and other text', async () => {
  const computer = Computer.mock();
  computer.mock.setTree(await treeWithExtraButton(computer));
  assert.deepEqual(
    (await computer.find('button')).map((e) => e.id),
    ['mock:ok', 't:cancel'],
  );
  // The toolkit's own snake_case spelling works too.
  computer.mock.setTree({ pid: 7, app_name: 'Other', root: { role: 'AXApplication', enabled: true, focused: false, selected: false }, truncated: false });
  assert.equal((await computer.tree()).appName, 'Other');
  computer.mock.setText([{ text: 'Submit', bounds: { x: 10, y: 20, width: 60, height: 14 }, confidence: 0.9 }]);
  assert.deepEqual((await computer.findText('submit')).map((m) => m.center), [{ x: 40, y: 27 }]);
  assert.equal((await computer.waitFor({ type: 'text', text: 'Submit' }, { timeoutMs: 100 })).value.text, 'Submit');
  for (const bad of [undefined, null, 'tree', 5, { pid: 1 }, { pid: 'x', appName: 'A', root: {}, truncated: false }]) {
    assert.throws(() => computer.mock.setTree(bad), InvalidArgumentError, JSON.stringify(bad));
  }
  for (const bad of [undefined, 'text', [{ text: 'x' }], [{ text: 'x', bounds: { x: NaN, y: 0, width: 1, height: 1 }, confidence: 1 }]]) {
    assert.throws(() => computer.mock.setText(bad), InvalidArgumentError, JSON.stringify(bad));
  }
});

test('keyDown and keyUp carry modifier flags when given', async () => {
  const computer = Computer.mock();
  await computer.keyDown('shift');
  await computer.keyDown('a', { modifiers: ['shift'] });
  await computer.keyUp('a', { modifiers: 'shift' });
  await computer.keyUp('shift');
  assert.deepEqual(computer.mock.takeEvents(), [
    { type: 'key_down', key: 'shift', modifiers: {} },
    { type: 'key_down', key: 'a', modifiers: { shift: true } },
    { type: 'key_up', key: 'a', modifiers: { shift: true } },
    { type: 'key_up', key: 'shift', modifiers: {} },
  ]);
  await assert.rejects(computer.keyDown('nosuchkey', { modifiers: ['shift'] }), InvalidArgumentError);
  await assert.rejects(computer.keyDown('a', { modifiers: ['hyper'] }), InvalidArgumentError);
  assert.deepEqual(computer.mock.events(), []);
});
