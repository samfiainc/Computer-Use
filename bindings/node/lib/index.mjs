// ESM entry point: named exports over the CommonJS implementation.
import cjs from './index.cjs';

export const {
  Computer,
  Screenshot,
  UIElement,
  Observation,
  Observer,
  Subscription,
  Daemon,
  FIT_PRESETS,
  fitSize,
  defaultSocketPath,
  ComputerUseError,
  PermissionDeniedError,
  NotFoundError,
  TimeoutError,
  UnsupportedError,
  InvalidArgumentError,
  StaleElementError,
  BlockedError,
  CancelledError,
  PlatformError,
  IoError,
  AmbiguousError,
  InternalError,
  AnthropicComputerAdapter,
  OpenAIComputerAdapter,
  executeAnthropicToolCall,
  executeAnthropicToolCalls,
  executeOpenAIComputerCall,
  openAIInputItems,
  aiSdkComputerTool,
  COMPUTER_TOOL_INPUT_SCHEMA,
  ANTHROPIC_NOT_EXECUTED,
} = cjs;

// `import cu from ...` gives the whole module, which is what the CommonJS-flavoured typings promise.
export default cjs;
