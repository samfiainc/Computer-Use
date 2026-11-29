// The whole Computer API against the in-memory mock backend. Nothing here touches the machine.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { Computer, Observation, Screenshot, UIElement, defaultSocketPath, fitSize } from 'computer-use-native';

const types = (computer) => computer.mock.takeEvents().map((e) => e.type);

test('mock computer identity', () => {
  const computer = Computer.mock();
  assert.equal(computer.kind, 'mock');
  assert.equal(computer.hasOcr, true);
  assert.ok(computer.mock);
  assert.throws(() => new Computer({}), TypeError);
});

test('displays, apps and windows (async and sync agree)', async () => {
  const computer = Computer.mock();
  const displays = await computer.displays();
  assert.deepEqual(displays, [
    { id: 1, bounds: { x: 0, y: 0, width: 1280, height: 800 }, scale: 2, isMain: true, name: 'Mock Display' },
  ]);
  assert.deepEqual(computer.displaysSync(), displays);

  const apps = await computer.apps();
  assert.equal(apps.length, 1);
  assert.deepEqual(apps[0], {
    pid: 4242,
    name: 'MockApp',
    bundleId: 'com.example.MockApp',
    path: '/Applications/MockApp.app',
    active: true,
    hidden: false,
  });
  assert.deepEqual(computer.appsSync(), apps);
  assert.deepEqual(await computer.frontmostApp(), apps[0]);

  const windows = await computer.windows();
  assert.deepEqual(windows, [
    {
      id: 1,
      pid: 4242,
      appName: 'MockApp',
      title: 'Mock Window',
      bounds: { x: 200, y: 200, width: 600, height: 400 },
      layer: 0,
      onScreen: true,
    },
  ]);
  assert.deepEqual(computer.windowsSync(), windows);
});

test('click variants record exactly the expected low-level events', async () => {
  const computer = Computer.mock();
  await computer.click(10, 20);
  assert.deepEqual(computer.mock.takeEvents(), [
    { type: 'mouse_move', x: 10, y: 20 },
    { type: 'mouse_down', x: 10, y: 20, button: 'left', clickCount: 1, modifiers: {} },
    { type: 'mouse_up', x: 10, y: 20, button: 'left', clickCount: 1, modifiers: {} },
  ]);

  await computer.doubleClick({ x: 5, y: 6 });
  const double = computer.mock.takeEvents();
  assert.deepEqual(double.map((e) => [e.type, e.clickCount]), [
    ['mouse_move', undefined],
    ['mouse_down', 1],
    ['mouse_up', 1],
    ['mouse_down', 2],
    ['mouse_up', 2],
  ]);

  await computer.rightClick(7, 8, { modifiers: ['cmd', 'shift'] });
  const right = computer.mock.takeEvents();
  assert.equal(right[1].button, 'right');
  assert.deepEqual(right[1].modifiers, { cmd: true, shift: true });

  await computer.click(1, 2, { button: 'middle', count: 3, modifiers: 'ctrl+alt' });
  const triple = computer.mock.takeEvents();
  assert.equal(triple.filter((e) => e.type === 'mouse_down').length, 3);
  assert.equal(triple[1].button, 'middle');
  assert.deepEqual(triple[1].modifiers, { alt: true, ctrl: true });

  await computer.click(1, 2, { button: 'forward' });
  assert.deepEqual(computer.mock.takeEvents()[1].button, { other: 4 });
});

test('clicking without a position uses the cursor', async () => {
  const computer = Computer.mock();
  await computer.move(33, 44);
  assert.deepEqual(await computer.cursorPosition(), { x: 33, y: 44 });
  assert.deepEqual(computer.cursorPositionSync(), { x: 33, y: 44 });
  computer.mock.takeEvents();
  await computer.click();
  await computer.click({ button: 'right' });
  const events = computer.mock.takeEvents();
  assert.deepEqual([events[0].x, events[0].y], [33, 44]);
  assert.equal(events[4].button, 'right');
});

test('sync input variants', () => {
  const computer = Computer.mock();
  computer.moveSync(1, 2);
  computer.moveSync({ x: 3, y: 4 });
  computer.clickSync(5, 6);
  computer.doubleClickSync(5, 6);
  computer.rightClickSync({ x: 5, y: 6 });
  computer.scrollSync(0, 120, { x: 9, y: 9 });
  computer.typeSync('héllo ✓');
  computer.keySync('cmd+shift+a');
  computer.keySync(['ctrl', 'c']);
  computer.performSync({ type: 'key_down', key: 'shift' });
  const events = computer.mock.takeEvents();
  assert.deepEqual(events.slice(0, 2), [
    { type: 'mouse_move', x: 1, y: 2 },
    { type: 'mouse_move', x: 3, y: 4 },
  ]);
  assert.deepEqual(events.find((e) => e.type === 'scroll'), { type: 'scroll', x: 9, y: 9, dx: 0, dy: 120 });
  assert.deepEqual(events.find((e) => e.type === 'type_text'), { type: 'type_text', text: 'héllo ✓' });
  const keys = events.filter((e) => e.type === 'key_down');
  assert.deepEqual(keys, [
    { type: 'key_down', key: 'a', modifiers: { cmd: true, shift: true } },
    { type: 'key_down', key: 'c', modifiers: { ctrl: true } },
    { type: 'key_down', key: 'shift', modifiers: {} },
  ]);
});

test('move, drag, scroll, type and key', async () => {
  const computer = Computer.mock();
  await computer.move({ x: 1, y: 1 });
  await computer.drag({ x: 0, y: 0 }, { x: 10, y: 10 });
  assert.deepEqual(types(computer), ['mouse_move', 'mouse_move', 'mouse_down', 'mouse_drag', 'mouse_up']);

  await computer.drag([{ x: 0, y: 0 }, { x: 5, y: 5 }, { x: 9, y: 9 }], { button: 'right', durationMs: 4 });
  const drag = computer.mock.takeEvents();
  assert.deepEqual(drag.map((e) => e.type), ['mouse_move', 'mouse_down', 'mouse_drag', 'mouse_drag', 'mouse_up']);
  assert.equal(drag[2].button, 'right');
  assert.deepEqual(await computer.cursorPosition(), { x: 9, y: 9 });

  await computer.scroll(-30, 60);
  assert.deepEqual(computer.mock.takeEvents(), [{ type: 'scroll', x: null, y: null, dx: -30, dy: 60 }]);

  await computer.type('Hello, wörld');
  await computer.key('Return');
  await computer.key(['cmd', 'v']);
  await computer.keyDown('shift');
  await computer.keyUp('shift');
  await computer.mouseDown({ at: { x: 2, y: 3 }, button: 'left' });
  await computer.mouseUp();
  await computer.releaseAll();
  const events = computer.mock.takeEvents();
  assert.deepEqual(events[0], { type: 'type_text', text: 'Hello, wörld' });
  assert.deepEqual(events[1], { type: 'key_down', key: 'return', modifiers: {} });
  assert.deepEqual(events[3], { type: 'key_down', key: 'v', modifiers: { cmd: true } });
  assert.deepEqual(events.slice(5).map((e) => e.type), ['key_down', 'key_up', 'mouse_move', 'mouse_down', 'mouse_up']);
});

test('perform accepts every action shape with camelCase fields', async () => {
  const computer = Computer.mock();
  await computer.perform({ type: 'click', at: { x: 1, y: 2 }, count: 2, modifiers: { cmd: true } });
  await computer.perform({ type: 'drag', path: [{ x: 0, y: 0 }, { x: 1, y: 1 }], durationMs: 2 });
  await computer.perform({ type: 'scroll', dy: 5 });
  await computer.perform({ type: 'type_text', text: '"quoted": text_with_underscores' });
  await computer.perform({ type: 'key', chord: 'cmd+c' });
  await computer.perform({ type: 'wait', ms: 1 });
  await computer.perform({ type: 'press', element: 'mock:ok' });
  await computer.perform({ type: 'set_value', element: 'mock:field', value: 'durationMs' });
  await computer.perform({ type: 'focus', element: 'mock:field' });
  const events = computer.mock.takeEvents();
  assert.deepEqual(events.find((e) => e.type === 'type_text').text, '"quoted": text_with_underscores');
  assert.deepEqual(events.slice(-3), [
    { type: 'element_action', element: 'mock:ok', action: 'AXPress' },
    { type: 'set_value', element: 'mock:field', value: 'durationMs' },
    { type: 'focus', element: 'mock:field' },
  ]);
});

test('tree', async () => {
  const computer = Computer.mock();
  const tree = await computer.tree();
  assert.equal(tree.pid, 4242);
  assert.equal(tree.appName, 'MockApp');
  assert.equal(tree.truncated, false);
  assert.equal(tree.root.role, 'AXApplication');
  const window = tree.root.children[0];
  assert.deepEqual(window.children.map((c) => c.role), ['AXTextField', 'AXButton']);
  assert.deepEqual(window.children[1], {
    id: 'mock:ok',
    role: 'AXButton',
    title: 'OK',
    frame: { x: 300, y: 400, width: 80, height: 30 },
    enabled: true,
    focused: false,
    selected: false,
    actions: ['AXPress'],
  });
  assert.equal((await computer.tree({ pid: 4242, maxDepth: 3, visibleOnly: false })).pid, 4242);
});

test('find, findFirst, findOne and findBest', async () => {
  const computer = Computer.mock();
  const all = await computer.find('*');
  assert.equal(all.length, 4);
  assert.ok(all.every((e) => e instanceof UIElement));

  const [ok] = await computer.find('window[title~="mock"] button[title="OK"]:enabled');
  assert.equal(ok.id, 'mock:ok');
  assert.equal(ok.label, 'OK');
  assert.deepEqual(ok.path, [0, 1]);
  assert.deepEqual(ok.center, { x: 340, y: 415 });
  assert.equal(ok.children, undefined);

  assert.equal((await computer.findOne('textfield')).id, 'mock:field');
  assert.equal((await computer.findFirst('*')).role, 'AXApplication');
  assert.equal(await computer.findFirst('slider'), null);
  assert.deepEqual(await computer.find('slider'), []);

  const best = await computer.findBest('ok button', { limit: 1 });
  assert.equal(best.length, 1);
  assert.equal(best[0].id, 'mock:ok');
  assert.equal(best[0].score, 1);
});

test('element actions', async () => {
  const computer = Computer.mock();
  const ok = await computer.findOne('button');
  await ok.press();
  await ok.click();
  await ok.click({ count: 2 });
  const events = computer.mock.takeEvents();
  assert.deepEqual(events[0], { type: 'element_action', element: 'mock:ok', action: 'AXPress' });
  assert.deepEqual(events[1], { type: 'mouse_move', x: 340, y: 415 });
  assert.equal(events.filter((e) => e.type === 'mouse_down').length, 3);

  const field = await computer.findOne('textfield');
  await field.setValue('Sam');
  await field.focus();
  const fresh = await field.refresh();
  assert.equal(fresh.value, 'Sam');
  assert.equal(fresh.focused, true);
  assert.deepEqual(fresh.path, field.path);
  assert.equal((await computer.focusedElement()).id, 'mock:field');
  assert.equal((await computer.element('mock:field')).value, 'Sam');

  // By id or by anything carrying one, including raw tree nodes.
  await computer.setValue('mock:field', 'x');
  const tree = await computer.tree();
  await computer.press(tree.root.children[0].children[1]);
  await computer.focus({ id: 'mock:ok' });
  assert.deepEqual(computer.mock.takeEvents().map((e) => e.type).slice(-3), ['set_value', 'element_action', 'focus']);

  const hit = await computer.elementAt(340, 415);
  assert.equal(hit.id, 'mock:ok');
  assert.equal((await computer.elementAt({ x: 310, y: 350 })).id, 'mock:field');
});

test('observe renders text and marks, and clickMark acts on them', async () => {
  const computer = Computer.mock();
  assert.equal(computer.lastObservation, null);
  const observation = await computer.observe({ ocr: 'off' });
  assert.ok(observation instanceof Observation);
  assert.equal(computer.lastObservation, observation);
  assert.match(observation.text, /\[1\] textfield "Name"/);
  assert.match(observation.text, /\[2\] button "OK"/);
  assert.equal(String(observation), observation.text);
  assert.ok(observation.tokens > 0);
  assert.equal(observation.marks.length, 2);
  assert.equal(observation.marksShown, 2);
  assert.deepEqual(observation.app, { pid: 4242, name: 'MockApp', bundleId: 'com.example.MockApp' });
  assert.equal(observation.windows[0].title, 'Mock Window');
  assert.equal(observation.screenshot, null);
  assert.equal(observation.tree, null);
  assert.ok(observation.timings.totalUs >= 0);

  const ok = observation.mark(2);
  assert.equal(ok.label, 'OK');
  assert.equal(ok.pressable, true);
  assert.deepEqual(ok.point, { x: 340, y: 415 });
  assert.deepEqual(ok.action, { type: 'press', element: 'mock:ok', action: null });
  assert.equal(observation.mark(99), null);

  await computer.clickMark(2);
  assert.deepEqual(computer.mock.takeEvents(), [{ type: 'element_action', element: 'mock:ok', action: 'AXPress' }]);
  // The text field is not pressable: it is clicked at its point.
  await observation.click(1);
  assert.deepEqual(types(computer), ['mouse_move', 'mouse_down', 'mouse_up']);
});

test('observe options', async () => {
  const computer = Computer.mock();
  const json = await computer.observe({ format: 'json' });
  // Every format starts with the app / windows header; the body follows.
  assert.deepEqual(JSON.parse(json.text.slice(json.text.indexOf('['))), [
    { i: 1, role: 'textfield', label: 'Name' },
    { i: 2, role: 'button', label: 'OK' },
  ]);
  const compact = await computer.observe({ format: 'compact', coords: 'point', profile: 'minimal', ocr: 'off' });
  assert.match(compact.text, /340,415/);
  const limited = await computer.observe({ maxElements: 1 });
  assert.equal(limited.marksShown, 1);
  const rich = await computer.observe({ screenshot: true, includeTree: true, ocr: 'always' });
  assert.ok(rich.screenshot instanceof Screenshot);
  assert.equal(rich.screenshot.width, 2560);
  assert.ok(rich.tree.role);
});

test('ocr and findText', async () => {
  const computer = Computer.mock();
  const regions = await computer.ocr();
  assert.deepEqual(regions, [{ text: 'OK', bounds: { x: 330, y: 408, width: 20, height: 14 }, confidence: 1 }]);
  const shot = await computer.screenshot();
  assert.deepEqual(await computer.ocr(shot), regions);
  assert.deepEqual(await shot.ocr(), regions);
  assert.deepEqual(await computer.ocr({ region: { x: 0, y: 0, width: 100, height: 100 } }), regions);

  const matches = await computer.findText('ok');
  assert.deepEqual(matches, [{ ...regions[0], center: { x: 340, y: 415 } }]);
  assert.deepEqual(await computer.findText('ok', { caseSensitive: true }), []);
  assert.equal((await computer.findText('O', { exact: true })).length, 0);
  assert.equal((await computer.findText('OK', { exact: true, screenshot: shot })).length, 1);
});

test('launch, activate, open, focusWindow and quit', async () => {
  const computer = Computer.mock();
  assert.equal(await computer.launch('MockApp'), 4242);
  assert.equal(await computer.launch('com.example.MockApp'), 4242);
  await computer.activate(4242);
  await computer.activate('MockApp');
  await computer.open('https://example.com/');
  await computer.focusWindow(1);
  await computer.focusWindow((await computer.windows())[0]);
  assert.deepEqual(computer.mock.takeEvents(), [
    { type: 'launch', app: 'MockApp' },
    { type: 'launch', app: 'com.example.MockApp' },
    { type: 'activate', pid: 4242 },
    { type: 'launch', app: 'MockApp' },
    { type: 'open', target: 'https://example.com/' },
    { type: 'focus_window', window: 1 },
    { type: 'focus_window', window: 1 },
  ]);
  await computer.quit(4242);
  assert.deepEqual(await computer.apps(), []);
  assert.deepEqual(await computer.windows(), []);
});

test('permissions', async () => {
  const computer = Computer.mock();
  assert.deepEqual(await computer.permissions(), { accessibility: true, screenRecording: true });
  computer.mock.setTrusted(false);
  assert.deepEqual(computer.permissionsSync(), { accessibility: false, screenRecording: true });
  // observe() degrades instead of failing: the reason lands in the notes.
  const observation = await computer.observe({ ocr: 'off' });
  assert.ok(observation.notes.some((note) => /Accessibility/.test(note)), observation.notes.join('; '));
});

test('helpers', () => {
  assert.deepEqual(fitSize(2560, 1600, 2, 'points'), { width: 1280, height: 800 });
  assert.deepEqual(fitSize(3840, 2160, 1, { maxLongEdge: 1920 }), { width: 1920, height: 1080 });
  assert.deepEqual(fitSize(800, 600), { width: 800, height: 600 });
  assert.match(defaultSocketPath(), /daemon\.sock$|\.sock$/);
});

test('mock computers are independent', async () => {
  const a = Computer.mock();
  const b = Computer.mock();
  await a.click(1, 1);
  assert.equal(a.mock.events().length, 3);
  assert.equal(a.mock.events().length, 3, 'events() does not clear');
  assert.equal(b.mock.events().length, 0);
});
