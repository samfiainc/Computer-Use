'use strict';
// Smoke test of the INSTALLED package through require(). Run by scripts/verify-pack.sh from a
// throwaway project; everything goes through the mock, nothing touches the machine.
const assert = require('node:assert/strict');
const path = require('node:path');

const project = process.cwd();
const modules = path.join(project, 'node_modules') + path.sep;

async function main() {
  const entry = require.resolve('computer-use-native');
  assert.ok(entry.startsWith(modules), `resolved ${entry}, not the installed package`);
  assert.ok(entry.endsWith(path.join('computer-use-native', 'lib', 'index.cjs')));
  const cu = require('computer-use-native');
  const adapters = require('computer-use-native/adapters');
  assert.ok(require.resolve('computer-use-native/adapters').startsWith(modules));
  assert.equal(require('computer-use-native/package.json').name, 'computer-use-native');
  assert.throws(() => require('computer-use-native/lib/native.cjs'), { code: 'ERR_PACKAGE_PATH_NOT_EXPORTED' });

  // The addon that got loaded is the platform package's, not a local build.
  const addons = process.report.getReport().sharedObjects.filter((file) => /computer-use\.[\w-]+\.node$/.test(file));
  assert.equal(addons.length, 1, `expected one addon, saw ${JSON.stringify(addons)}`);
  const platformPackage = path.join(modules, `computer-use-native-${process.platform}-${process.arch}`) + path.sep;
  assert.ok(
    require('node:fs').realpathSync(addons[0]).startsWith(require('node:fs').realpathSync(platformPackage)),
    `addon loaded from ${addons[0]}, expected ${platformPackage}`,
  );

  const computer = cu.Computer.mock();
  assert.equal(computer.kind, 'mock');

  const shot = await computer.screenshot();
  assert.deepEqual([shot.width, shot.height, shot.format], [2560, 1600, 'bgra8']);
  assert.deepEqual([...shot.pixels.subarray(4, 8)], [1, 0, 1, 255]);
  const png = await shot.png({ fit: 'points' });
  assert.deepEqual([png.readUInt32BE(16), png.readUInt32BE(20)], [1280, 800]);

  const tree = await computer.tree();
  assert.equal(tree.pid, 4242);
  const observation = await computer.observe({ ocr: 'off' });
  assert.match(observation.text, /\[2\] button "OK"/);

  await computer.click(10, 20);
  await computer.type('hello');
  await computer.key('cmd+a');
  computer.scrollSync(0, 5);
  assert.deepEqual(
    computer.mock.events().map((e) => e.type),
    ['mouse_move', 'mouse_down', 'mouse_up', 'type_text', 'key_down', 'key_up', 'scroll'],
  );
  assert.equal(computer.mock.canonicalEvents({ take: true })[0].event, 'mouse_move');
  await computer.releaseAll();
  assert.equal(computer.mock.releaseAllCount(), 1);

  const stale = await computer.press('gone').catch((e) => e);
  assert.ok(stale instanceof cu.StaleElementError && stale instanceof cu.ComputerUseError && stale instanceof Error);
  assert.equal(stale.code, 'stale_element');
  assert.throws(() => computer.keySync('hyper+q'), cu.InvalidArgumentError);
  await assert.rejects(computer.type('x', { signal: AbortSignal.abort() }), { name: 'AbortError' });
  assert.deepEqual(computer.mock.events(), []);

  assert.equal(adapters.AnthropicComputerAdapter, cu.AnthropicComputerAdapter);
  const result = await adapters.executeAnthropicToolCall(computer, {
    type: 'tool_use',
    id: 'toolu_1',
    name: 'left_click',
    toolset_name: 'computer',
    input: { coordinate: [10, 10] },
  });
  assert.equal(result.content, 'OK');
  assert.equal(computer.mock.takeEvents().length, 3);

  // Waiting, the stateful observer, the one-call step, annotation and daemon events.
  const quick = { quietMs: 5, maxWaitMs: 500, reactionWindowMs: 0, pollMs: 1 };
  assert.equal((await computer.settle(quick)).outcome, 'stable');
  assert.equal((await computer.waitForElement('button[title="OK"]', { timeoutMs: 500 })).id, 'mock:ok');
  const observer = computer.observer({ ocr: 'off' });
  assert.ok(observer instanceof cu.Observer);
  const step = await computer.step([{ type: 'type_text', text: 'hi' }], { settle: quick, observe: true, observer });
  assert.deepEqual([step.performed, step.effect, step.observation.turn, step.observation.marks], [1, 'no_change', 1, [1, 2]]);
  assert.ok(step.screenshot instanceof cu.Screenshot);
  assert.equal((await shot.annotate(step.observation)).contentHashSync(), 'a99eddb4602d9c57');
  assert.equal((await shot.diff(step.screenshot)).identical, true);
  const waiting = new AbortController();
  const minute = computer.waitFor({ type: 'delay', ms: 60_000 }, { signal: waiting.signal });
  setTimeout(() => waiting.abort(), 20);
  await assert.rejects(minute, { name: 'AbortError' });
  computer.mock.clearEvents();
  const daemon = computer.serve(path.join(require('node:os').tmpdir(), `cu-verify-pack-cjs-${process.pid}.sock`));
  try {
    const subscription = cu.Computer.connect(daemon.socketPath).subscribe(['focus']);
    assert.ok(subscription instanceof cu.Subscription);
    for await (const event of subscription) {
      assert.deepEqual([event.seq, event.event, event.data.app.name], [1, 'focus_changed', 'MockApp']);
      break;
    }
    assert.equal(subscription.closed, true);
  } finally {
    await daemon.stop();
  }

  // Same instance through both module systems.
  const esm = await import('computer-use-native');
  assert.equal(esm.Computer, cu.Computer);
  assert.equal(esm.default, cu);
  assert.ok(stale instanceof esm.StaleElementError);

  console.log(`smoke.cjs ok (node ${process.version}, addon ${path.relative(project, addons[0])})`);
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
