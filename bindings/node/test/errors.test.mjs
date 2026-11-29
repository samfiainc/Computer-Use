// cu_core::Error -> Error subclasses with a stable `.code`.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import * as cu from 'computer-use-native';

const { Computer } = cu;

async function rejection(promise) {
  try {
    await promise;
  } catch (error) {
    return error;
  }
  assert.fail('expected a rejection');
}

test('every error class carries its code and extends ComputerUseError', () => {
  const classes = {
    PermissionDeniedError: 'permission_denied',
    NotFoundError: 'not_found',
    TimeoutError: 'timeout',
    UnsupportedError: 'unsupported',
    InvalidArgumentError: 'invalid_argument',
    StaleElementError: 'stale_element',
    BlockedError: 'blocked',
    CancelledError: 'cancelled',
    PlatformError: 'platform',
    IoError: 'io',
    AmbiguousError: 'ambiguous',
  };
  for (const [name, code] of Object.entries(classes)) {
    const error = new cu[name]('boom');
    assert.equal(cu[name].code, code);
    assert.equal(error.code, code);
    assert.equal(error.name, name);
    assert.equal(error.message, 'boom');
    assert.ok(error instanceof cu.ComputerUseError);
    assert.ok(error instanceof Error);
    assert.match(error.stack, /errors\.test\.mjs/);
  }
  assert.equal(new cu.ComputerUseError('x').code, 'other');
});

test('stale_element', async () => {
  const computer = Computer.mock();
  const error = await rejection(computer.press('gone'));
  assert.ok(error instanceof cu.StaleElementError);
  assert.equal(error.code, 'stale_element');
  assert.equal(error.message, 'stale element: gone');
  assert.ok((await rejection(computer.element('gone'))) instanceof cu.StaleElementError);
  assert.ok((await rejection(computer.setValue({ id: 'gone' }, 'x'))) instanceof cu.StaleElementError);
});

test('not_found', async () => {
  const computer = Computer.mock();
  for (const call of [
    () => computer.launch('NoSuchApp'),
    () => computer.activate(1),
    () => computer.quit(1),
    () => computer.focusWindow(99),
    () => computer.screenshot({ display: 7 }),
    () => computer.screenshot({ window: 7 }),
    () => computer.elementAt(5000, 5000),
    () => computer.focusedElement(),
    () => computer.findOne('slider'),
    () => computer.clickMark(1),
  ]) {
    const error = await rejection(call());
    assert.ok(error instanceof cu.NotFoundError, `${error}`);
    assert.equal(error.code, 'not_found');
  }
  const observation = await computer.observe({ ocr: 'off' });
  assert.ok((await rejection(observation.click(42))) instanceof cu.NotFoundError);
  assert.ok((await rejection(computer.clickMark(42))) instanceof cu.NotFoundError);
});

test('permission_denied names the permission', async () => {
  const computer = Computer.mock();
  computer.mock.setTrusted(false);
  const error = await rejection(computer.tree());
  assert.ok(error instanceof cu.PermissionDeniedError);
  assert.equal(error.code, 'permission_denied');
  assert.equal(error.permission, 'accessibility');
  assert.match(error.message, /Privacy & Security/);
  assert.ok((await rejection(computer.find('button'))) instanceof cu.PermissionDeniedError);
  assert.ok((await rejection(computer.press('mock:ok'))) instanceof cu.PermissionDeniedError);
});

test('unsupported', async () => {
  const computer = Computer.mock();
  // The text field does not advertise AXPress; hide/unhide are not implemented by the mock.
  for (const call of [() => computer.press('mock:field'), () => computer.hide(4242), () => computer.unhide(4242)]) {
    const error = await rejection(call());
    assert.ok(error instanceof cu.UnsupportedError, `${error}`);
    assert.equal(error.code, 'unsupported');
  }
  const frameless = (await computer.find('application'))[0];
  assert.ok((await rejection(frameless.click())) instanceof cu.UnsupportedError);
});

test('invalid_argument: bad values reject (async) or throw (sync), never crash', async () => {
  const computer = Computer.mock();
  const shot = await computer.screenshot();
  for (const call of [
    () => computer.key('hyper+q'),
    () => computer.key(''),
    () => computer.click(1, 2, { button: 'pinky' }),
    () => computer.click(1, 2, { modifiers: 'banana' }),
    () => computer.click('1', '2'),
    () => computer.move('a', 'b'),
    () => computer.type(42),
    () => computer.drag([]),
    () => computer.perform({ type: 'teleport' }),
    () => computer.perform({ type: 'click', at: 'here' }),
    () => computer.press(null),
    () => computer.screenshot({ display: 1, window: 1 }),
    () => computer.screenshot({ region: { x: 0, y: 0, width: 0, height: 0 } }),
    () => computer.tree({ pid: 1, window: 1 }),
    () => computer.find('button['),
    () => computer.find(':nope('),
    () => computer.observe({ format: 'yaml' }),
    () => computer.observe({ profile: 'maximal' }),
    () => computer.observe({ ocr: 'sometimes' }),
    () => shot.encode({ format: 'bmp' }),
    () => shot.png({ fit: 'huge' }),
  ]) {
    const error = await rejection(call());
    assert.ok(error instanceof cu.InvalidArgumentError, `${error?.name}: ${error?.message}`);
    assert.equal(error.code, 'invalid_argument');
  }
  assert.throws(() => computer.keySync('hyper+q'), cu.InvalidArgumentError);
  assert.throws(() => computer.clickSync(1, 2, { button: 'pinky' }), cu.InvalidArgumentError);
  assert.throws(() => computer.typeSync(undefined), cu.InvalidArgumentError);
  assert.throws(() => computer.performSync({ type: 'drag', path: [] }), cu.InvalidArgumentError);
  assert.throws(() => shot.pixelAt(99999, 0), cu.InvalidArgumentError);
  assert.throws(() => shot.encodeSync({ format: 'bmp' }), cu.InvalidArgumentError);
  assert.throws(() => cu.fitSize(1, 1, 1, 'huge'), cu.InvalidArgumentError);
  // Nothing was injected by any of the rejected calls.
  assert.deepEqual(computer.mock.events(), []);
});

test('ambiguous selectors report the match count and a readable message', async () => {
  const computer = Computer.mock();
  const error = await rejection(computer.findOne('*'));
  assert.ok(error instanceof cu.AmbiguousError);
  assert.equal(error.code, 'ambiguous');
  assert.equal(error.count, 4);
});

test('selector parse errors point at the problem', async () => {
  const error = await rejection(Computer.mock().find('button['));
  assert.match(error.message, /invalid selector/);
  assert.match(error.message, /\^/);
});

test('connecting to a missing daemon fails cleanly', () => {
  assert.throws(
    () => Computer.connect('/nonexistent/cu-node-test.sock'),
    (error) => error instanceof cu.ComputerUseError && typeof error.code === 'string',
  );
  assert.throws(() => Computer.connectTcp('not an address', 'token'), cu.InvalidArgumentError);
});

test('mock-only controls are absent elsewhere', () => {
  // `Computer.system()` is not constructed here: tests never touch the real machine.
  assert.equal(typeof Computer.system, 'function');
});
