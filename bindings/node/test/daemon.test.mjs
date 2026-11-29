// A Computer served over a Unix socket and driven through a second, daemon-connected Computer.
import assert from 'node:assert/strict';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';

import { Computer, NotFoundError, StaleElementError } from 'computer-use-native';

const socketPath = (name) => path.join(os.tmpdir(), `cu-node-${process.pid}-${name}.sock`);

test('daemon-connected computer mirrors the served one', async () => {
  const host = Computer.mock();
  const daemon = host.serve(socketPath('a'));
  try {
    assert.equal(daemon.socketPath, socketPath('a'));
    const remote = Computer.connect(daemon.socketPath);
    assert.equal(remote.kind, 'daemon');
    assert.equal(remote.mock, undefined);

    await remote.click(12, 34);
    await remote.type('over the wire');
    await remote.key('cmd+s');
    remote.scrollSync(0, 10);
    const events = host.mock.takeEvents();
    assert.deepEqual(events.slice(0, 3).map((e) => [e.type, e.x, e.y]), [
      ['mouse_move', 12, 34],
      ['mouse_down', 12, 34],
      ['mouse_up', 12, 34],
    ]);
    assert.ok(events.some((e) => e.type === 'type_text' && e.text === 'over the wire'));
    assert.ok(events.some((e) => e.type === 'key_down' && e.key === 's' && e.modifiers.cmd));
    assert.ok(events.some((e) => e.type === 'scroll' && e.dy === 10));

    const shot = await remote.screenshot();
    assert.deepEqual([shot.width, shot.height, shot.format], [2560, 1600, 'bgra8']);
    assert.deepEqual([...shot.pixels.subarray((3 * 2560 + 10) * 4, (3 * 2560 + 10) * 4 + 4)], [10, 3, 13, 255]);
    assert.equal((await shot.png({ fit: 'points' })).readUInt32BE(16), 1280);

    assert.deepEqual(await remote.apps(), await host.apps());
    assert.deepEqual(await remote.windows(), await host.windows());
    assert.deepEqual(await remote.displays(), await host.displays());
    assert.deepEqual(await remote.tree(), await host.tree());
    assert.match((await remote.observe({ ocr: 'off' })).text, /\[2\] button "OK"/);
    assert.equal((await remote.findOne('button')).id, 'mock:ok');
    assert.equal((await remote.ocr())[0].text, 'OK');

    const permissions = await remote.permissions();
    assert.equal(permissions.accessibility, true);
    assert.equal(permissions.screenRecording, null);

    // Errors keep their codes across the socket.
    await assert.rejects(remote.press('gone'), StaleElementError);
    await assert.rejects(remote.launch('NoSuchApp'), NotFoundError);

    const results = await Promise.all(Array.from({ length: 200 }, (_, i) => remote.move(i, i)));
    assert.equal(results.length, 200);
    assert.equal(host.mock.takeEvents().filter((e) => e.type === 'mouse_move').length, 200);
  } finally {
    await daemon.stop();
    await daemon.stop();
  }
});

test('a stopped daemon refuses new connections', async () => {
  const daemon = Computer.mock().serve(socketPath('b'));
  await daemon.stop();
  assert.throws(() => Computer.connect(socketPath('b')));
});
