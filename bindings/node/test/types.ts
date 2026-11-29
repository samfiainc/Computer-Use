// Compile-time checks of the public typings (`npm run typecheck`); never executed.
import {
  AmbiguousError,
  Computer,
  ComputerUseError,
  InternalError,
  PermissionDeniedError,
  aiSdkComputerTool,
  executeAnthropicToolCall,
  executeOpenAIComputerCall,
  fitSize,
  openAIInputItems,
  type Action,
  type CanonicalMockEvent,
  type Mark,
  type UIElement,
} from 'computer-use-native';
import { AnthropicComputerAdapter } from 'computer-use-native/adapters';

async function main(): Promise<void> {
  const computer = Computer.mock();
  const kind: 'system' | 'mock' | 'daemon' = computer.kind;
  void kind;

  const shot = await computer.screenshot({ maxDimension: 1280 });
  const png: Buffer = await shot.png({ fit: 'claude' });
  const jpeg: Buffer = await shot.jpeg(70);
  const raw: Buffer = shot.pixels;
  const [r, g, b, a]: number[] = shot.pixelAt(0, 0);
  void [png, jpeg, raw, r, g, b, a, shot.width * shot.height, shot.bounds.width];

  await computer.click(10, 20, { button: 'right', modifiers: ['cmd', 'shift'] });
  await computer.click({ x: 1, y: 2 });
  await computer.click();
  computer.clickSync(1, 2);
  await computer.drag({ x: 0, y: 0 }, { x: 5, y: 5 }, { durationMs: 100 });
  await computer.drag([{ x: 0, y: 0 }, { x: 5, y: 5 }]);
  await computer.key(['cmd', 'c']);
  await computer.type('hello');
  const action: Action = { type: 'drag', path: [{ x: 0, y: 0 }], durationMs: 10 };
  await computer.perform(action);
  // @ts-expect-error unknown action type
  await computer.perform({ type: 'explode' });
  // @ts-expect-error a click needs both coordinates
  await computer.click(1);

  const observation = await computer.observe({ format: 'compact', ocr: 'off' });
  const mark: Mark | null = observation.mark(1);
  void mark?.action;
  await computer.clickMark(1);

  const found: UIElement[] = await computer.find('button:enabled');
  await found[0]?.press();
  const one = await computer.findOne('button');
  await one.setValue('x');
  const text = await computer.findText('OK', { exact: true });
  void text[0]?.center.x;

  const apps = await computer.apps();
  const pid: number = await computer.launch(apps[0]?.bundleId ?? 'Finder');
  await computer.activate(pid);
  const { accessibility, screenRecording } = await computer.permissions();
  void [accessibility, screenRecording];
  computer.mock?.setTrusted(false);

  try {
    await computer.tree();
  } catch (error) {
    if (error instanceof PermissionDeniedError) void error.permission;
    else if (error instanceof AmbiguousError) void error.count;
    else if (error instanceof ComputerUseError && error.code === 'not_found') void error.message;
  }

  const result = await executeAnthropicToolCall(computer, {
    type: 'tool_use',
    id: 'toolu_1',
    name: 'screenshot',
    toolset_name: 'computer',
    input: {},
  });
  void result.tool_use_id;
  const adapter = new AnthropicComputerAdapter(computer, { toolVersion: 'computer_20251124' });
  void (await adapter.tool());

  const output = await executeOpenAIComputerCall(computer, {
    type: 'computer_call',
    call_id: 'call_1',
    actions: [{ type: 'click', x: 1, y: 2, button: 'left' }],
  });
  void openAIInputItems(output);

  const tool = aiSdkComputerTool(computer, { jsonSchema: (schema) => ({ wrapped: schema }) });
  const wrapped: { wrapped: unknown } = tool.inputSchema;
  void wrapped;
  void tool.toModelOutput({ output: await tool.execute({ action: 'screenshot' }) });

  // Cancellation: a trailing argument or a member of the options bag, on every async call.
  const { signal } = new AbortController();
  await computer.screenshot({ signal });
  await computer.click(1, 2, { signal });
  await computer.click({ x: 1, y: 2 }, { button: 'left', signal });
  await computer.move(1, 2, { signal });
  await computer.scroll(0, 1, undefined, { signal });
  await computer.type('x', { signal });
  await computer.key('a', { signal });
  await computer.perform(action, { signal });
  await computer.press(one, 'AXPress', { signal });
  await computer.press(one, { signal });
  await computer.tree({ maxDepth: 3, signal });
  await computer.observe({ signal });
  await computer.find('button', { signal });
  await computer.apps({ signal });
  await computer.ocr(shot, { signal });
  await shot.png({ signal });
  await shot.jpeg(80, { signal });
  await one.click({ signal });
  await one.refresh({ signal });
  await observation.click(1, { signal });
  await adapter.execute({ type: 'tool_use', id: 't', name: 'screenshot', toolset_name: 'computer', input: {} }, { signal });
  await adapter.executeAll([], { attachScreenshot: true, signal });
  await executeOpenAIComputerCall(computer, { type: 'computer_call', call_id: 'c', actions: [] }, undefined, { signal });
  await tool.execute({ action: 'screenshot' }, { abortSignal: signal, toolCallId: 'x' });
  // @ts-expect-error a signal must be an AbortSignal
  await computer.type('x', { signal: 'no' });

  // Mock controls.
  const canonical: CanonicalMockEvent[] = computer.mock?.canonicalEvents({ take: true }) ?? [];
  for (const event of canonical) {
    if (event.event === 'mouse_down') void event.data.click_count;
    if (event.event === 'type_text') void event.data.toUpperCase();
  }
  computer.mock?.clearEvents();
  const releases: number | undefined = computer.mock?.releaseAllCount();
  void releases;
  const internal: 'internal' = InternalError.code;
  void internal;

  const size: { width: number; height: number } = fitSize(2560, 1600, 2, 'points');
  void size;

  await using daemon = computer.serve();
  void daemon.socketPath;
}

void main;
