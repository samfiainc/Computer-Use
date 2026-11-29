// Compiled (never run) by scripts/verify-pack.sh against the INSTALLED typings, once as an ES
// module and once as CommonJS, under `node16` and `bundler` resolution.
import cu, {
  Computer,
  ComputerUseError,
  InternalError,
  StaleElementError,
  type Action,
  type CallOptions,
  type CanonicalMockEvent,
  type MockEvent,
  type Screenshot,
} from 'computer-use-native';
import { AnthropicComputerAdapter, executeOpenAIComputerCall, type AnthropicToolResult } from 'computer-use-native/adapters';

export async function main(signal: AbortSignal): Promise<void> {
  const computer: Computer = cu.Computer.mock();
  const options: CallOptions = { signal };
  const shot: Screenshot = await computer.screenshot({ maxDimension: 1280, signal });
  const png: Buffer = await shot.png({ fit: 'claude', signal });
  const pixels: Buffer = shot.pixels;
  void [png, pixels];

  const action: Action = { type: 'click', at: { x: 1, y: 2 } };
  await computer.perform(action, options);
  await computer.click(1, 2, { button: 'right', signal });
  await computer.type('hello', options);
  const tree = await computer.tree({ maxDepth: 4, signal });
  const observation = await computer.observe({ format: 'compact', signal });
  void [tree.root.role, observation.text];

  const events: MockEvent[] = computer.mock?.events() ?? [];
  const canonical: CanonicalMockEvent[] = computer.mock?.canonicalEvents({ take: true }) ?? [];
  computer.mock?.clearEvents();
  const releases: number = computer.mock?.releaseAllCount() ?? 0;
  void [events, canonical, releases];

  try {
    await computer.press('gone');
  } catch (error) {
    if (error instanceof StaleElementError) void error.code;
    else if (error instanceof InternalError) void error.message;
    else if (error instanceof ComputerUseError) void error.code;
  }

  const adapter = new AnthropicComputerAdapter(computer);
  const result: AnthropicToolResult = await adapter.execute(
    { type: 'tool_use', id: 't', name: 'screenshot', toolset_name: 'computer', input: {} },
    options,
  );
  void result.tool_use_id;
  void (await executeOpenAIComputerCall(computer, { type: 'computer_call', call_id: 'c', actions: [] }, undefined, options));
}
