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

// `import cu from ...` gives the whole module, which is what the CommonJS-flavoured typings promise.
export default cjs;
