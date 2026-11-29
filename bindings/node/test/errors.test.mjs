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
    InternalError: 'internal',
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

// --- The wire encoding of native errors ----------------------------------------------------------

import { createRequire } from 'node:module';

const { convert } = createRequire(import.meta.url)('../lib/errors.cjs');
const tagged = (payload) => Object.assign(new Error(`cu-error:${JSON.stringify(payload)}`), { code: 'GenericFailure' });

test('every cu_core error code maps to its documented class and properties', () => {
  const table = [
    ['permission_denied', cu.PermissionDeniedError, { permission: 'screen_recording' }],
    ['not_found', cu.NotFoundError, {}],
    ['timeout', cu.TimeoutError, { timeoutMs: 250 }],
    ['unsupported', cu.UnsupportedError, {}],
    ['invalid_argument', cu.InvalidArgumentError, {}],
    ['stale_element', cu.StaleElementError, {}],
    ['blocked', cu.BlockedError, {}],
    ['cancelled', cu.CancelledError, {}],
    ['platform', cu.PlatformError, { platformCode: -25204 }],
    ['io', cu.IoError, {}],
    ['ambiguous', cu.AmbiguousError, { count: 3 }],
    ['internal', cu.InternalError, {}],
  ];
  for (const [code, cls, details] of table) {
    const error = convert(tagged({ code, message: `m ${code}`, ...details }));
    assert.equal(error.constructor, cls, code);
    assert.equal(error.code, code);
    assert.equal(cls.code, code);
    assert.equal(error.message, `m ${code}`);
    assert.equal(error.name, cls.name);
    for (const [key, value] of Object.entries(details)) assert.equal(error[key], value, `${code}.${key}`);
  }
  // `other`, and codes a newer toolkit may add (the Rust enum is non-exhaustive), stay catchable
  // as the base class with the code preserved.
  for (const code of ['other', 'some_future_code']) {
    const error = convert(tagged({ code, message: 'x' }));
    assert.equal(error.constructor, cu.ComputerUseError);
    assert.equal(error.code, code);
  }
});

test('untagged native failures are classified, foreign errors pass through untouched', () => {
  const conversion = Object.assign(new Error('Failed to convert'), { code: 'StringExpected' });
  assert.ok(convert(conversion) instanceof cu.InvalidArgumentError);
  assert.equal(convert(conversion).cause, conversion);
  const failure = Object.assign(new Error('something inside napi'), { code: 'GenericFailure' });
  const internal = convert(failure);
  assert.ok(internal instanceof cu.InternalError);
  assert.equal(internal.message, 'internal error: something inside napi');
  assert.equal(internal.cause, failure);
  for (const foreign of [new TypeError('x'), Object.assign(new Error('y'), { code: 'ENOENT' }), 'a string', null, undefined, 7]) {
    assert.equal(convert(foreign), foreign);
  }
  const malformed = tagged({});
  malformed.message = 'cu-error:{not json';
  assert.equal(convert(malformed), malformed);
  const already = new cu.NotFoundError('x');
  assert.equal(convert(already), already);
});

test('sync and async twins fail the same way', async () => {
  const computer = Computer.mock();
  const pairs = [
    [() => computer.clickSync(1, 2, { button: 'pinky' }), () => computer.click(1, 2, { button: 'pinky' })],
    [() => computer.keySync('hyper+q'), () => computer.key('hyper+q')],
    [() => computer.typeSync(7), () => computer.type(7)],
    [() => computer.moveSync('a', 'b'), () => computer.move('a', 'b')],
    [() => computer.scrollSync(NaN, 0), () => computer.scroll(NaN, 0)],
    [() => computer.performSync({ type: 'press', element: 'gone' }), () => computer.perform({ type: 'press', element: 'gone' })],
    [() => computer.performSync({ type: 'teleport' }), () => computer.perform({ type: 'teleport' })],
    [() => computer.screenshotSync({ display: 9 }), () => computer.screenshot({ display: 9 })],
    [() => computer.screenshotSync({ display: 1.5 }), () => computer.screenshot({ display: 1.5 })],
  ];
  for (const [sync, async_] of pairs) {
    let thrown;
    try {
      sync();
    } catch (error) {
      thrown = error;
    }
    const rejected = await rejection(async_());
    assert.ok(thrown instanceof cu.ComputerUseError, sync.toString());
    assert.equal(rejected.constructor, thrown.constructor, sync.toString());
    assert.equal(rejected.code, thrown.code);
    assert.equal(rejected.message, thrown.message);
  }
  computer.mock.setTrusted(false);
  const denied = await rejection(computer.tree());
  assert.equal(denied.permission, 'accessibility');
});
