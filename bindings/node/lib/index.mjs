// ESM entry point: named exports over the CommonJS implementation.
import cjs from './index.cjs';

export const {
  Computer,
  Screenshot,
  UIElement,
  Observation,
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

export default cjs;
