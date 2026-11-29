// ESM entry point for the provider tool adapters.
import cjs from './adapters.cjs';

export const {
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
