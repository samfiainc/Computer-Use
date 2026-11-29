// Provider adapters against the mock: wire shapes in, wire shapes out, right input in between.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
  ANTHROPIC_NOT_EXECUTED,
  AnthropicComputerAdapter,
  BlockedError,
  COMPUTER_TOOL_INPUT_SCHEMA,
  Computer,
  InvalidArgumentError,
  OpenAIComputerAdapter,
  aiSdkComputerTool,
  executeAnthropicToolCall,
  executeAnthropicToolCalls,
  executeOpenAIComputerCall,
  openAIInputItems,
} from 'computer-use-native';

const FAST = { dragDurationMs: 0 };
let nextId = 0;
const member = (name, input = {}) => ({ type: 'tool_use', id: `toolu_${++nextId}`, name, toolset_name: 'computer', input });
const legacy = (action, input = {}) => ({ type: 'tool_use', id: `toolu_${++nextId}`, name: 'computer', input: { action, ...input } });
const pngWidth = (base64) => Buffer.from(base64, 'base64').readUInt32BE(16);
const pngHeight = (base64) => Buffer.from(base64, 'base64').readUInt32BE(20);

// --- Anthropic ----------------------------------------------------------------------------------

test('anthropic: tool definitions', async () => {
  const computer = Computer.mock();
  assert.deepEqual(await new AnthropicComputerAdapter(computer).tool(), { type: 'computer_toolset_20260801' });
  assert.deepEqual(await new AnthropicComputerAdapter(computer, { toolVersion: 'computer_20251124', enableZoom: true }).tool(), {
    type: 'computer_20251124',
    name: 'computer',
    display_width_px: 1280,
    display_height_px: 800,
    enable_zoom: true,
  });
  assert.deepEqual(await new AnthropicComputerAdapter(computer, { toolVersion: 'computer_20250124', fit: { maxLongEdge: 640 } }).tool(), {
    type: 'computer_20250124',
    name: 'computer',
    display_width_px: 640,
    display_height_px: 400,
  });
});

test('anthropic: screenshot result is a toolset tool_result with a base64 PNG at point resolution', async () => {
  const computer = Computer.mock();
  const block = member('screenshot');
  const result = await executeAnthropicToolCall(computer, block);
  assert.deepEqual(Object.keys(result), ['type', 'tool_use_id', 'toolset_name', 'content']);
  assert.equal(result.type, 'tool_result');
  assert.equal(result.tool_use_id, block.id);
  assert.equal(result.toolset_name, 'computer');
  assert.equal(result.content.length, 1);
  const { type, source } = result.content[0];
  assert.equal(type, 'image');
  assert.deepEqual(Object.keys(source), ['type', 'media_type', 'data']);
  assert.equal(source.type, 'base64');
  assert.equal(source.media_type, 'image/png');
  assert.deepEqual([pngWidth(source.data), pngHeight(source.data)], [1280, 800]);
  assert.deepEqual(computer.mock.events(), [], 'a screenshot injects nothing');
});

test('anthropic: legacy calls omit toolset_name', async () => {
  const computer = Computer.mock();
  const block = legacy('left_click', { coordinate: [100, 200] });
  const result = await executeAnthropicToolCall(computer, block);
  assert.deepEqual(result, { type: 'tool_result', tool_use_id: block.id, content: 'OK' });
  assert.deepEqual(computer.mock.takeEvents()[0], { type: 'mouse_move', x: 100, y: 200 });
});

test('anthropic: click family, with modifiers and at the cursor', async () => {
  const computer = Computer.mock();
  const run = (name, input) => executeAnthropicToolCall(computer, member(name, input), FAST);
  const downs = () => computer.mock.takeEvents().filter((e) => e.type === 'mouse_down');

  assert.equal((await run('left_click', { coordinate: [10, 20] })).content, 'OK');
  assert.deepEqual(downs(), [{ type: 'mouse_down', x: 10, y: 20, button: 'left', clickCount: 1, modifiers: {} }]);
  await run('right_click', { coordinate: [10, 20] });
  assert.equal(downs()[0].button, 'right');
  await run('middle_click', { coordinate: [10, 20] });
  assert.equal(downs()[0].button, 'middle');
  await run('double_click', { coordinate: [10, 20] });
  assert.deepEqual(downs().map((e) => e.clickCount), [1, 2]);
  await run('triple_click', { coordinate: [10, 20] });
  assert.deepEqual(downs().map((e) => e.clickCount), [1, 2, 3]);
  await run('left_click', { coordinate: [10, 20], text: 'shift+super' });
  assert.deepEqual(downs()[0].modifiers, { cmd: true, shift: true });

  await run('mouse_move', { coordinate: [300, 400] });
  await run('left_click');
  const [down] = downs();
  assert.deepEqual([down.x, down.y], [300, 400]);
  assert.equal((await run('cursor_position')).content, 'X=300, Y=400');
});

test('anthropic: coordinates are scaled from screenshot pixels to points', async () => {
  const computer = Computer.mock();
  const options = { fit: { maxLongEdge: 640 }, dragDurationMs: 0 };
  const shot = await executeAnthropicToolCall(computer, member('screenshot'), options);
  assert.deepEqual([pngWidth(shot.content[0].source.data), pngHeight(shot.content[0].source.data)], [640, 400]);
  await executeAnthropicToolCall(computer, member('left_click', { coordinate: [320, 200] }), options);
  assert.deepEqual(computer.mock.takeEvents()[0], { type: 'mouse_move', x: 640, y: 400 });
  // And back: the cursor is reported in screenshot pixels.
  assert.equal((await executeAnthropicToolCall(computer, member('cursor_position'), options)).content, 'X=320, Y=200');
});

test('anthropic: drag, mouse down/up, scroll', async () => {
  const computer = Computer.mock();
  const run = (name, input) => executeAnthropicToolCall(computer, member(name, input), FAST);
  await run('left_click_drag', { start_coordinate: [0, 0], coordinate: [80, 160] });
  const drag = computer.mock.takeEvents();
  assert.deepEqual(drag.slice(0, 2).map((e) => e.type), ['mouse_move', 'mouse_down']);
  assert.equal(drag.filter((e) => e.type === 'mouse_drag').length, 8);
  assert.deepEqual(drag.at(-1), { type: 'mouse_up', x: 80, y: 160, button: 'left', clickCount: 1, modifiers: {} });

  await run('left_mouse_down');
  await run('left_mouse_up');
  assert.deepEqual(computer.mock.takeEvents().map((e) => e.type), ['mouse_down', 'mouse_up']);

  await run('scroll', { coordinate: [50, 60], scroll_direction: 'down', scroll_amount: 3 });
  await run('scroll', { scroll_direction: 'up', scroll_amount: 1 });
  await run('scroll', { scroll_direction: 'left', scroll_amount: 2 });
  await run('scroll', { scroll_direction: 'right', scroll_amount: 2, text: 'shift' });
  const events = computer.mock.takeEvents();
  assert.deepEqual(events.slice(0, 3), [
    { type: 'scroll', x: 50, y: 60, dx: 0, dy: 300 },
    { type: 'scroll', x: null, y: null, dx: 0, dy: -100 },
    { type: 'scroll', x: null, y: null, dx: -200, dy: 0 },
  ]);
  assert.deepEqual(events.slice(3).map((e) => [e.type, e.key ?? e.dx]), [
    ['key_down', 'shift'],
    ['scroll', 200],
    ['key_up', 'shift'],
  ]);
});

test('anthropic: type, key (with repeat and xdotool spellings), hold_key, wait', async () => {
  const computer = Computer.mock();
  const run = (name, input) => executeAnthropicToolCall(computer, member(name, input), FAST);
  await run('type', { text: 'Hello\n' });
  assert.deepEqual(computer.mock.takeEvents(), [{ type: 'type_text', text: 'Hello\n' }]);

  await run('key', { text: 'ctrl+s' });
  await run('key', { text: 'Return' });
  await run('key', { text: 'alt+Tab' });
  await run('key', { text: 'Page_Down', repeat: 3 });
  await run('key', { text: 'Down Down' });
  const keys = computer.mock.takeEvents().filter((e) => e.type === 'key_down');
  assert.deepEqual(keys.map((e) => [e.key, e.modifiers]), [
    ['s', { ctrl: true }],
    ['return', {}],
    ['tab', { alt: true }],
    ['page_down', {}],
    ['page_down', {}],
    ['page_down', {}],
    ['down', {}],
    ['down', {}],
  ]);

  const started = performance.now();
  await run('hold_key', { text: 'shift', duration: 0.05 });
  await run('wait', { duration: 0.05 });
  assert.ok(performance.now() - started >= 95);
  assert.deepEqual(computer.mock.takeEvents().map((e) => [e.type, e.key]), [
    ['key_down', 'shift'],
    ['key_up', 'shift'],
  ]);
});

test('anthropic: zoom returns the region without disturbing the coordinate mapping', async () => {
  const computer = Computer.mock();
  const result = await executeAnthropicToolCall(computer, member('zoom', { region: [0, 0, 640, 400] }));
  assert.equal(result.content[0].type, 'image');
  assert.equal(result.is_error, undefined);
  await executeAnthropicToolCall(computer, member('left_click', { coordinate: [7, 9] }));
  assert.deepEqual(computer.mock.takeEvents()[0], { type: 'mouse_move', x: 7, y: 9 });
});

test('anthropic: failures become is_error results, not rejections', async () => {
  const computer = Computer.mock();
  for (const block of [
    member('left_click', { coordinate: 'here' }),
    member('mouse_move'),
    member('key', { text: 'hyper+q' }),
    member('scroll', { scroll_direction: 'sideways', scroll_amount: 1 }),
    member('type', {}),
    member('wait', { duration: -1 }),
    member('zoom', { region: [1, 2] }),
    member('teleport'),
    legacy('teleport'),
  ]) {
    const result = await executeAnthropicToolCall(computer, block);
    assert.equal(result.is_error, true, block.name);
    assert.equal(typeof result.content, 'string');
    assert.match(result.content, /invalid argument/);
    assert.equal(result.tool_use_id, block.id);
  }
  assert.deepEqual(computer.mock.events(), []);
  await assert.rejects(executeAnthropicToolCall(computer, { type: 'tool_use', id: 'x', name: 'bash', input: {} }), InvalidArgumentError);
  await assert.rejects(executeAnthropicToolCall(computer, { type: 'text', text: 'hi' }), InvalidArgumentError);
});

test('anthropic: a batch stops at the first failure and answers the rest as not executed', async () => {
  const computer = Computer.mock();
  const blocks = [
    member('left_click', { coordinate: [1, 1] }),
    member('key', { text: 'hyper+q' }),
    member('type', { text: 'never typed' }),
    member('screenshot'),
  ];
  const results = await executeAnthropicToolCalls(computer, blocks, FAST);
  assert.deepEqual(results.map((r) => r.tool_use_id), blocks.map((b) => b.id));
  assert.equal(results[0].content, 'OK');
  assert.equal(results[1].is_error, true);
  assert.notEqual(results[1].content, ANTHROPIC_NOT_EXECUTED);
  for (const skipped of results.slice(2)) {
    assert.deepEqual(skipped, {
      type: 'tool_result',
      tool_use_id: skipped.tool_use_id,
      toolset_name: 'computer',
      content: 'Not executed: an earlier computer action in this turn failed.',
      is_error: true,
    });
  }
  assert.ok(!computer.mock.events().some((e) => e.type === 'type_text'));
});

test('anthropic: attachScreenshot adds an image to a batch that does not end with one', async () => {
  const computer = Computer.mock();
  const adapter = new AnthropicComputerAdapter(computer, FAST);
  const results = await adapter.executeAll([member('left_click', { coordinate: [1, 1] }), member('type', { text: 'x' })], {
    attachScreenshot: true,
  });
  assert.equal(results[0].content, 'OK');
  assert.deepEqual(results[1].content.map((c) => c.type), ['text', 'image']);
  assert.deepEqual(results[1].content[0], { type: 'text', text: 'OK' });

  const ending = await adapter.executeAll([member('type', { text: 'x' }), member('screenshot')], { attachScreenshot: true });
  assert.deepEqual(ending[1].content.map((c) => c.type), ['image']);
  assert.equal(JSON.stringify(await adapter.executeAll([])), '[]');
});

// --- OpenAI -------------------------------------------------------------------------------------

const call = (actions, extra = {}) => ({ type: 'computer_call', id: 'cu_1', call_id: `call_${++nextId}`, status: 'completed', pending_safety_checks: [], actions, ...extra });

test('openai: tool definitions', async () => {
  const adapter = new OpenAIComputerAdapter(Computer.mock());
  assert.deepEqual(adapter.tool(), { type: 'computer' });
  assert.deepEqual(await adapter.previewTool(), { type: 'computer_use_preview', display_width: 1280, display_height: 800, environment: 'mac' });
});

test('openai: output is a computer_call_output with a data-URL screenshot', async () => {
  const computer = Computer.mock();
  const item = call([{ type: 'screenshot' }]);
  const output = await executeOpenAIComputerCall(computer, item);
  assert.deepEqual(Object.keys(output), ['type', 'call_id', 'output']);
  assert.equal(output.type, 'computer_call_output');
  assert.equal(output.call_id, item.call_id);
  assert.deepEqual(Object.keys(output.output), ['type', 'image_url', 'detail']);
  assert.equal(output.output.type, 'computer_screenshot');
  assert.equal(output.output.detail, 'original');
  const prefix = 'data:image/png;base64,';
  assert.ok(output.output.image_url.startsWith(prefix));
  assert.equal(pngWidth(output.output.image_url.slice(prefix.length)), 1280);
  assert.equal(output.error, undefined);
  assert.deepEqual(openAIInputItems(output), [output]);
  assert.deepEqual(computer.mock.events(), []);
});

test('openai: a batch of actions runs in order', async () => {
  const computer = Computer.mock();
  const output = await executeOpenAIComputerCall(
    computer,
    call([
      { type: 'click', x: 10, y: 20, button: 'left' },
      { type: 'click', x: 10, y: 20, button: 'right', keys: ['SHIFT'] },
      { type: 'click', x: 10, y: 20, button: 'wheel' },
      { type: 'click', x: 10, y: 20, button: 'back' },
      { type: 'double_click', x: 30, y: 40 },
      { type: 'move', x: 50, y: 60 },
      { type: 'drag', path: [{ x: 0, y: 0 }, [5, 5], { x: 9, y: 9 }] },
      { type: 'scroll', x: 100, y: 100, scroll_x: 0, scroll_y: 240 },
      { type: 'type', text: 'hello' },
      { type: 'keypress', keys: ['CTRL', 'A'] },
      { type: 'keypress', keys: ['ENTER'] },
      { type: 'keypress', keys: ['CMD', 'SHIFT', 'ARROWLEFT'] },
    ]),
    FAST,
  );
  assert.equal(output.error, undefined);
  const events = computer.mock.takeEvents();
  const downs = events.filter((e) => e.type === 'mouse_down');
  assert.deepEqual(downs.slice(0, 4).map((e) => e.button), ['left', 'right', 'middle', { other: 3 }]);
  assert.deepEqual(downs[1].modifiers, { shift: true });
  assert.deepEqual(downs.slice(4, 6).map((e) => [e.x, e.clickCount]), [[30, 1], [30, 2]]);
  assert.ok(events.some((e) => e.type === 'mouse_move' && e.x === 50 && e.y === 60));
  assert.equal(events.filter((e) => e.type === 'mouse_drag').length, 2);
  assert.deepEqual(events.find((e) => e.type === 'scroll'), { type: 'scroll', x: 100, y: 100, dx: 0, dy: 240 });
  assert.deepEqual(events.find((e) => e.type === 'type_text'), { type: 'type_text', text: 'hello' });
  assert.deepEqual(events.filter((e) => e.type === 'key_down').map((e) => [e.key, e.modifiers]), [
    ['A', { ctrl: true }],
    ['return', {}],
    ['left', { cmd: true, shift: true }],
  ]);
});

test('openai: the preview single-action shape and wait', async () => {
  const computer = Computer.mock();
  const started = performance.now();
  await executeOpenAIComputerCall(computer, { type: 'computer_call', call_id: 'c', action: { type: 'wait' } }, { waitMs: 30 });
  assert.ok(performance.now() - started >= 28);
  await executeOpenAIComputerCall(computer, { type: 'computer_call', call_id: 'c', action: { type: 'click', x: 3, y: 4 } });
  assert.deepEqual(computer.mock.takeEvents()[0], { type: 'mouse_move', x: 3, y: 4 });
});

test('openai: coordinates and scroll distances are scaled', async () => {
  const computer = Computer.mock();
  const options = { fit: { maxLongEdge: 640 } };
  await executeOpenAIComputerCall(computer, call([{ type: 'scroll', x: 320, y: 200, scroll_y: 50 }]), options);
  assert.deepEqual(computer.mock.takeEvents(), [{ type: 'scroll', x: 640, y: 400, dx: 0, dy: 100 }]);
});

test('openai: a failed action stops the batch, still returns the screenshot, and is reported', async () => {
  const computer = Computer.mock();
  const output = await executeOpenAIComputerCall(
    computer,
    call([{ type: 'type', text: 'a' }, { type: 'keypress', keys: ['HYPER', 'Q'] }, { type: 'type', text: 'never' }]),
  );
  assert.ok(output.error instanceof InvalidArgumentError);
  assert.ok(output.output.image_url.startsWith('data:image/png;base64,'));
  assert.ok(!('error' in JSON.parse(JSON.stringify(output))), 'the error is not serialized');
  assert.deepEqual(computer.mock.events().filter((e) => e.type === 'type_text').map((e) => e.text), ['a']);
  const items = openAIInputItems(output);
  assert.equal(items.length, 2);
  assert.equal(items[0], output);
  assert.equal(items[1].role, 'user');
  assert.match(items[1].content, /failed: invalid argument/);

  for (const bad of [{ type: 'fly' }, { type: 'click', x: 'a', y: 1 }, { type: 'click', x: 1, y: 1, button: 'pinky' }, { type: 'drag', path: [] }, {}]) {
    assert.ok((await executeOpenAIComputerCall(computer, call([bad]))).error instanceof InvalidArgumentError);
  }
  await assert.rejects(executeOpenAIComputerCall(computer, { type: 'function_call', call_id: 'x' }), InvalidArgumentError);
});

test('openai: pending safety checks must be acknowledged', async () => {
  const computer = Computer.mock();
  const checks = [{ id: 'cu_sc_1', code: 'malicious_instructions', message: 'Looks suspicious.' }];
  const item = () => call([{ type: 'click', x: 1, y: 1 }], { pending_safety_checks: checks });

  await assert.rejects(executeOpenAIComputerCall(computer, item()), BlockedError);
  await assert.rejects(executeOpenAIComputerCall(computer, item(), { acknowledgeSafetyChecks: () => false }), BlockedError);
  assert.deepEqual(computer.mock.events(), [], 'nothing runs without acknowledgement');

  let seen;
  const output = await executeOpenAIComputerCall(computer, item(), {
    acknowledgeSafetyChecks: async (pending) => {
      seen = pending;
      return true;
    },
  });
  assert.deepEqual(seen, checks);
  assert.deepEqual(output.acknowledged_safety_checks, checks);
  assert.equal(computer.mock.events().length, 3);
});

// --- AI SDK -------------------------------------------------------------------------------------

test('ai sdk: tool shape', () => {
  const computer = Computer.mock();
  const raw = aiSdkComputerTool(computer);
  assert.deepEqual(Object.keys(raw).sort(), ['description', 'execute', 'inputSchema', 'toModelOutput']);
  assert.equal(raw.inputSchema, COMPUTER_TOOL_INPUT_SCHEMA);
  assert.equal(raw.inputSchema.type, 'object');
  assert.deepEqual(raw.inputSchema.required, ['action']);
  assert.ok(raw.inputSchema.properties.action.enum.includes('click_mark'));
  assert.equal(typeof raw.description, 'string');

  const wrapped = aiSdkComputerTool(computer, { jsonSchema: (schema) => ({ jsonSchema: schema }), description: 'd' });
  assert.deepEqual(wrapped.inputSchema, { jsonSchema: COMPUTER_TOOL_INPUT_SCHEMA });
  assert.equal(wrapped.description, 'd');
});

test('ai sdk: execute and toModelOutput', async () => {
  const computer = Computer.mock();
  const tool = aiSdkComputerTool(computer, { dragDurationMs: 0, observe: { ocr: 'off' } });

  const shot = await tool.execute({ action: 'screenshot' }, { toolCallId: 't1', messages: [] });
  assert.equal(shot.ok, true);
  assert.deepEqual([shot.image.width, shot.image.height, shot.image.mediaType], [1280, 800, 'image/png']);
  const content = tool.toModelOutput({ toolCallId: 't1', input: {}, output: shot });
  assert.equal(content.type, 'content');
  assert.deepEqual(content.value[0], { type: 'text', text: 'Screenshot (1280x800).' });
  assert.deepEqual(content.value[1], { type: 'file-data', data: shot.image.data, mediaType: 'image/png' });
  // AI SDK 5 passes the bare output; older releases use other part types.
  assert.deepEqual(tool.toModelOutput(shot), content);
  assert.equal(aiSdkComputerTool(computer, { imagePartType: 'media' }).toModelOutput(shot).value[1].type, 'media');

  const observed = await tool.execute({ action: 'observe' });
  assert.match(observed.text, /\[2\] button "OK"/);
  assert.deepEqual(tool.toModelOutput({ output: observed }), { type: 'text', value: observed.text });

  for (const input of [
    { action: 'click', x: 10, y: 20 },
    { action: 'double_click', x: 10, y: 20 },
    { action: 'right_click', x: 10, y: 20 },
    { action: 'click' },
    { action: 'move', x: 1, y: 2 },
    { action: 'drag', x: 0, y: 0, to_x: 10, to_y: 10 },
    { action: 'scroll', dx: 0, dy: 100, x: 5, y: 5 },
    { action: 'scroll', dy: -100 },
    { action: 'type', text: 'hi' },
    { action: 'key', keys: 'cmd+shift+p' },
    { action: 'click_mark', mark: 2 },
    { action: 'wait', ms: 1 },
  ]) {
    const result = await tool.execute(input);
    assert.deepEqual(result, { ok: true }, JSON.stringify(input));
    assert.deepEqual(tool.toModelOutput({ output: result }), { type: 'text', value: 'OK' });
  }
  const events = computer.mock.takeEvents();
  assert.ok(events.some((e) => e.type === 'element_action' && e.element === 'mock:ok'));
  assert.ok(events.some((e) => e.type === 'key_down' && e.key === 'p' && e.modifiers.cmd && e.modifiers.shift));
  assert.ok(events.some((e) => e.type === 'scroll' && e.dy === -100 && e.x === null));
  assert.deepEqual(await tool.execute({ action: 'cursor_position' }), { ok: true, text: 'x=10, y=10' });
});

test('ai sdk: failures are returned, not thrown', async () => {
  const computer = Computer.mock();
  const tool = aiSdkComputerTool(computer);
  for (const input of [{ action: 'fly' }, { action: 'move' }, { action: 'key', keys: 'hyper+q' }, { action: 'type' }, { action: 'click_mark', mark: 1 }, undefined]) {
    const result = await tool.execute(input);
    assert.equal(result.ok, false);
    assert.match(result.error.code, /invalid_argument|not_found/);
    const output = tool.toModelOutput({ output: result });
    assert.equal(output.type, 'error-text');
    assert.equal(output.value, result.error.message);
  }
  assert.deepEqual(computer.mock.events(), []);
});
