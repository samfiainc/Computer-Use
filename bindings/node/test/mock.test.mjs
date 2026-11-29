// The mock's inspection hooks: the published event shape, the canonical one, and the counters.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { Computer, UnsupportedError } from 'computer-use-native';

async function exercise(computer) {
  await computer.click(1, 2, { button: 4, modifiers: 'cmd+shift' });
  await computer.drag({ x: 0, y: 0 }, { x: 3, y: 3 });
  await computer.scroll(0, 5);
  await computer.scroll(1, 5, { x: 2, y: 2 });
  await computer.key('cmd+a');
  await computer.type('hi');
  await computer.press('mock:ok');
  await computer.setValue('mock:field', 'v');
  await computer.focus('mock:field');
  await computer.launch('MockApp');
  await computer.activate(4242);
  await computer.focusWindow(1);
  await computer.open('x://y');
  await computer.quit(4242);
}

const CANONICAL = [
  { event: 'mouse_move', data: { x: 1, y: 2 } },
  { event: 'mouse_down', data: { at: { x: 1, y: 2 }, button: { other: 4 }, click_count: 1, modifiers: { cmd: true, shift: true } } },
  { event: 'mouse_up', data: { at: { x: 1, y: 2 }, button: { other: 4 }, click_count: 1, modifiers: { cmd: true, shift: true } } },
  { event: 'mouse_move', data: { x: 0, y: 0 } },
  { event: 'mouse_down', data: { at: { x: 0, y: 0 }, button: 'left', click_count: 1, modifiers: {} } },
  { event: 'mouse_drag', data: { to: { x: 3, y: 3 }, button: 'left' } },
  { event: 'mouse_up', data: { at: { x: 3, y: 3 }, button: 'left', click_count: 1, modifiers: {} } },
  { event: 'scroll', data: { at: null, dx: 0, dy: 5 } },
  { event: 'scroll', data: { at: { x: 2, y: 2 }, dx: 1, dy: 5 } },
  { event: 'key_down', data: { key: 'a', modifiers: { cmd: true } } },
  { event: 'key_up', data: { key: 'a', modifiers: { cmd: true } } },
  { event: 'type_text', data: 'hi' },
  { event: 'element_action', data: { id: 'mock:ok', action: 'AXPress' } },
  { event: 'set_value', data: { id: 'mock:field', value: 'v' } },
  { event: 'focus', data: 'mock:field' },
  { event: 'launch', data: 'MockApp' },
  { event: 'activate', data: 4242 },
  { event: 'focus_window', data: 1 },
  { event: 'open', data: 'x://y' },
  { event: 'quit', data: 4242 },
];

// The shape `events()` has always had; it must never change.
const PUBLISHED = [
  { type: 'mouse_move', x: 1, y: 2 },
  { type: 'mouse_down', x: 1, y: 2, button: { other: 4 }, clickCount: 1, modifiers: { cmd: true, shift: true } },
  { type: 'mouse_up', x: 1, y: 2, button: { other: 4 }, clickCount: 1, modifiers: { cmd: true, shift: true } },
  { type: 'mouse_move', x: 0, y: 0 },
  { type: 'mouse_down', x: 0, y: 0, button: 'left', clickCount: 1, modifiers: {} },
  { type: 'mouse_drag', x: 3, y: 3, button: 'left' },
  { type: 'mouse_up', x: 3, y: 3, button: 'left', clickCount: 1, modifiers: {} },
  { type: 'scroll', x: null, y: null, dx: 0, dy: 5 },
  { type: 'scroll', x: 2, y: 2, dx: 1, dy: 5 },
  { type: 'key_down', key: 'a', modifiers: { cmd: true } },
  { type: 'key_up', key: 'a', modifiers: { cmd: true } },
  { type: 'type_text', text: 'hi' },
  { type: 'element_action', element: 'mock:ok', action: 'AXPress' },
  { type: 'set_value', element: 'mock:field', value: 'v' },
  { type: 'focus', element: 'mock:field' },
  { type: 'launch', app: 'MockApp' },
  { type: 'activate', pid: 4242 },
  { type: 'focus_window', window: 1 },
  { type: 'open', target: 'x://y' },
  { type: 'quit', pid: 4242 },
];

test('canonicalEvents() is the toolkit serde shape; events() keeps its published shape', async () => {
  const computer = Computer.mock();
  await exercise(computer);
  assert.deepEqual(computer.mock.canonicalEvents(), CANONICAL);
  assert.deepEqual(computer.mock.canonicalEvents({ take: false }), CANONICAL);
  assert.deepEqual(computer.mock.canonicalEvents({}), CANONICAL);
  assert.deepEqual(computer.mock.events(), PUBLISHED);
  // Plain data: no prototypes, no shared references between calls.
  const [first] = computer.mock.canonicalEvents();
  first.data.x = 99;
  assert.equal(Object.getPrototypeOf(first), Object.prototype);
  assert.deepEqual(computer.mock.canonicalEvents()[0], CANONICAL[0]);
});

test('canonicalEvents({ take: true }) and clearEvents() empty the log', async () => {
  const computer = Computer.mock();
  await exercise(computer);
  assert.deepEqual(computer.mock.canonicalEvents({ take: true }), CANONICAL);
  assert.deepEqual(computer.mock.canonicalEvents(), []);
  assert.deepEqual(computer.mock.events(), []);
  await computer.type('again');
  assert.equal(computer.mock.events().length, 1);
  assert.equal(computer.mock.clearEvents(), undefined);
  assert.deepEqual(computer.mock.events(), []);
  assert.deepEqual(computer.mock.takeEvents(), []);
  computer.mock.clearEvents();
});

test('releaseAllCount() counts releases, which never appear in the event log', async () => {
  const computer = Computer.mock();
  assert.equal(computer.mock.releaseAllCount(), 0);
  await computer.releaseAll();
  await computer.keyDown('shift');
  await computer.releaseAll();
  assert.equal(computer.mock.releaseAllCount(), 2);
  assert.deepEqual(computer.mock.canonicalEvents(), [{ event: 'key_down', data: { key: 'shift', modifiers: {} } }]);
  computer.mock.clearEvents();
  assert.equal(computer.mock.releaseAllCount(), 2, 'clearing events does not reset the counter');
  assert.equal(Computer.mock().mock.releaseAllCount(), 0, 'counters are per computer');
});

test('the mock controls exist on mock computers only', async () => {
  const host = Computer.mock();
  const daemon = host.serve(`${process.env.TMPDIR ?? '/tmp/'}cu-node-mockctl-${process.pid}.sock`);
  try {
    const remote = Computer.connect(daemon.socketPath);
    assert.equal(remote.mock, undefined);
    await remote.releaseAll();
    assert.equal(host.mock.releaseAllCount(), 1);
  } finally {
    await daemon.stop();
  }
  const { createRequire } = await import('node:module');
  const native = createRequire(import.meta.url)('../lib/native.cjs');
  const remoteLike = Object.create(native.NativeComputer.prototype);
  assert.throws(() => remoteLike.mockClearEvents(), Error);
  assert.equal(typeof UnsupportedError, 'function');
});
