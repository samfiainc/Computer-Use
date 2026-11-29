// Smoke test of the INSTALLED package through import. Run by scripts/verify-pack.sh from a
// throwaway project; everything goes through the mock, nothing touches the machine.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import cu, { Computer, ComputerUseError, InvalidArgumentError, Observer, StaleElementError, Subscription } from 'computer-use-native';
import * as adapters from 'computer-use-native/adapters';

const project = process.cwd();
const modules = path.join(project, 'node_modules') + path.sep;

const entry = fileURLToPath(import.meta.resolve('computer-use-native'));
assert.ok(entry.startsWith(modules), `resolved ${entry}, not the installed package`);
assert.ok(entry.endsWith(path.join('computer-use-native', 'lib', 'index.mjs')));
assert.ok(fileURLToPath(import.meta.resolve('computer-use-native/adapters')).startsWith(modules));
assert.equal(cu.Computer, Computer);

const addons = process.report.getReport().sharedObjects.filter((file) => /computer-use\.[\w-]+\.node$/.test(file));
assert.equal(addons.length, 1, `expected one addon, saw ${JSON.stringify(addons)}`);
const platformPackage = path.join(modules, `computer-use-native-${process.platform}-${process.arch}`) + path.sep;
assert.ok(
  fs.realpathSync(addons[0]).startsWith(fs.realpathSync(platformPackage)),
  `addon loaded from ${addons[0]}, expected ${platformPackage}`,
);

const computer = Computer.mock();
const shot = await computer.screenshot();
assert.deepEqual([shot.width, shot.height, shot.format], [2560, 1600, 'bgra8']);
assert.deepEqual([...shot.pixels.subarray(4, 8)], [1, 0, 1, 255]);
assert.equal((await shot.jpeg(70)).readUInt16BE(0), 0xffd8);

assert.equal((await computer.tree()).appName, 'MockApp');
const observation = await computer.observe({ ocr: 'off' });
assert.equal(observation.marks.length, 2);
await computer.clickMark(2);

await computer.click({ x: 10, y: 20 }, { button: 'right' });
await computer.type('hello');
computer.keySync('Return');
assert.deepEqual(
  computer.mock.events().map((e) => e.type),
  ['element_action', 'mouse_move', 'mouse_down', 'mouse_up', 'type_text', 'key_down', 'key_up'],
);
computer.mock.clearEvents();

const stale = await computer.press('gone').catch((e) => e);
assert.ok(stale instanceof StaleElementError && stale instanceof ComputerUseError);
await assert.rejects(computer.click(1), InvalidArgumentError);
const controller = new AbortController();
const pending = computer.perform({ type: 'wait', ms: 200 }, { signal: controller.signal });
controller.abort();
await assert.rejects(pending, { name: 'AbortError' });

const tool = adapters.aiSdkComputerTool(computer);
assert.deepEqual(await tool.execute({ action: 'type', text: 'x' }), { ok: true });
const openai = await adapters.executeOpenAIComputerCall(computer, { type: 'computer_call', call_id: 'c', actions: [] });
assert.match(openai.output.image_url, /^data:image\/png;base64,/);

// Waiting, the stateful observer, the one-call step, annotation and daemon events.
const quick = { quietMs: 5, maxWaitMs: 500, reactionWindowMs: 0, pollMs: 1 };
assert.equal((await computer.actAndSettle([{ type: 'type_text', text: 'x' }], quick)).effect, 'no_change');
assert.equal((await computer.waitFor({ type: 'window', title: 'mock' }, { timeoutMs: 500 })).value.appName, 'MockApp');
const observer = computer.observer({ ocr: 'off' });
assert.ok(observer instanceof Observer);
assert.equal((await observer.observe()).turn, 1);
const step = await computer.step([{ type: 'key', chord: 'tab' }], { settle: false, observe: { format: 'compact' }, observer });
assert.deepEqual([step.performed, step.effect, step.observation.turn, step.observation.text], [1, 'performed', 2, 'no changes\n']);
assert.equal((await shot.annotate(step.observation)).contentHashSync(), 'a99eddb4602d9c57');
assert.equal(await shot.contentHash(), '048a732aa68aac92');
const waiting = new AbortController();
const minute = computer.step([{ type: 'wait', ms: 60_000 }], { settle: false, signal: waiting.signal });
setTimeout(() => waiting.abort(), 20);
await assert.rejects(minute, { name: 'AbortError' });
const daemon = computer.serve(path.join(os.tmpdir(), `cu-verify-pack-esm-${process.pid}.sock`));
try {
  const subscription = Computer.connect(daemon.socketPath).subscribe(['focus', 'kill_switch']);
  assert.ok(subscription instanceof Subscription);
  assert.equal((await subscription.next()).value.event, 'focus_changed');
  daemon.setKillSwitch(true, 'smoke');
  assert.deepEqual((await subscription.next()).value, { seq: 2, event: 'kill_switch', data: { engaged: true, reason: 'smoke' } });
  subscription.close();
  assert.deepEqual(await subscription.next(), { value: undefined, done: true });
} finally {
  await daemon.stop();
}

// Same instance through both module systems.
const required = createRequire(import.meta.url)('computer-use-native');
assert.equal(required, cu);
assert.equal(required.Computer, Computer);
assert.ok(stale instanceof required.StaleElementError);

console.log(`smoke.mjs ok (node ${process.version}, addon ${path.relative(project, addons[0])})`);
