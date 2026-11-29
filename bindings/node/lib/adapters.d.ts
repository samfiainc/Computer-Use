/**
 * Tool adapters: execute a model's computer-use tool call against a {@link Computer} and get
 * back the result in the provider's own wire shape, ready to append to the next request.
 *
 * Models address the screen in pixels of the screenshot they were last sent. Each adapter
 * shrinks screenshots to the provider's vision budget (and to one pixel per point, undoing
 * Retina scaling) and maps coordinates back to global points.
 */

import type { CallOptions, Computer, Fit, FitPreset, ObserveOptions } from './index';

interface AdapterOptions {
  /** Screenshot size limits. The default suits the provider's standard vision tier. */
  fit?: Fit | FitPreset;
  /** Time spent on a drag, in milliseconds (default 200). */
  dragDurationMs?: number;
}

// --- Anthropic -----------------------------------------------------------------------------------

/** The exact text the Messages API expects for blocks skipped after a failed batch action. */
export const ANTHROPIC_NOT_EXECUTED: 'Not executed: an earlier computer action in this turn failed.';

export type AnthropicToolVersion = 'computer_toolset_20260801' | 'computer_20251124' | 'computer_20250124';

export interface AnthropicAdapterOptions extends AdapterOptions {
  /** Which tool definition {@link AnthropicComputerAdapter.tool} produces (default: the toolset). */
  toolVersion?: AnthropicToolVersion;
  /** Points scrolled per wheel click of `scroll_amount` (default 100). */
  scrollPointsPerClick?: number;
  /** Intermediate points of a `left_click_drag` (default 8). */
  dragSteps?: number;
  /** Advertise `zoom` on `computer_20251124`. */
  enableZoom?: boolean;
}

/** A `tool_use` content block: a toolset member (`toolset_name: "computer"`) or the legacy `computer` tool. */
export interface AnthropicToolUse {
  type: 'tool_use';
  id: string;
  name: string;
  toolset_name?: string;
  input?: Record<string, unknown>;
}

export interface AnthropicTextBlock {
  type: 'text';
  text: string;
}

export interface AnthropicImageBlock {
  type: 'image';
  source: { type: 'base64'; media_type: string; data: string };
}

export interface AnthropicToolResult {
  type: 'tool_result';
  tool_use_id: string;
  /** Present exactly when the call was a toolset member. */
  toolset_name?: 'computer';
  content: string | Array<AnthropicTextBlock | AnthropicImageBlock>;
  is_error?: true;
}

export type AnthropicToolDefinition =
  | { type: 'computer_toolset_20260801' }
  | {
      type: 'computer_20251124' | 'computer_20250124';
      name: 'computer';
      display_width_px: number;
      display_height_px: number;
      enable_zoom?: true;
    };

export class AnthropicComputerAdapter {
  constructor(computer: Computer, options?: AnthropicAdapterOptions);
  /** The entry for the request's `tools` array. */
  tool(): Promise<AnthropicToolDefinition>;
  /**
   * Run one computer `tool_use` block. Action failures do not reject: they come back as a
   * result with `is_error: true` so the model can react.
   * An aborted `signal` does reject, with the signal's reason; see {@link CallOptions}.
   * @throws {InvalidArgumentError} when the block is not a computer tool call.
   */
  execute(block: AnthropicToolUse, options?: CallOptions): Promise<AnthropicToolResult>;
  /**
   * Run the computer blocks of one assistant turn in order. After a failure, the remaining
   * blocks are answered with {@link ANTHROPIC_NOT_EXECUTED}. With `attachScreenshot`, a batch
   * that succeeds without ending in an image gets a fresh screenshot on its last result.
   */
  executeAll(
    blocks: readonly AnthropicToolUse[],
    options?: { attachScreenshot?: boolean } & CallOptions,
  ): Promise<AnthropicToolResult[]>;
}

/**
 * Execute one Anthropic computer `tool_use` block and return its `tool_result`.
 * State (the screenshot geometry used to map coordinates) is kept per computer and per
 * `options` object, so pass the same object on every call, or use {@link AnthropicComputerAdapter}.
 */
export function executeAnthropicToolCall(
  computer: Computer,
  block: AnthropicToolUse,
  options?: AnthropicAdapterOptions,
  call?: CallOptions,
): Promise<AnthropicToolResult>;

/** Execute a turn's computer `tool_use` blocks in order, with the API's batch semantics. */
export function executeAnthropicToolCalls(
  computer: Computer,
  blocks: readonly AnthropicToolUse[],
  options?: AnthropicAdapterOptions & { attachScreenshot?: boolean },
  call?: CallOptions,
): Promise<AnthropicToolResult[]>;

// --- OpenAI --------------------------------------------------------------------------------------

export interface OpenAISafetyCheck {
  id: string;
  code?: string;
  message?: string;
}

export type OpenAIComputerAction =
  | { type: 'click'; x: number; y: number; button?: 'left' | 'right' | 'wheel' | 'back' | 'forward'; keys?: string[] }
  | { type: 'double_click'; x: number; y: number; keys?: string[] }
  | { type: 'drag'; path: Array<{ x: number; y: number } | [number, number]>; keys?: string[] }
  | { type: 'move'; x: number; y: number; keys?: string[] }
  | { type: 'scroll'; x: number; y: number; scroll_x?: number; scroll_y?: number; keys?: string[] }
  | { type: 'keypress'; keys: string[] }
  | { type: 'type'; text: string }
  | { type: 'wait' }
  | { type: 'screenshot' };

/** A `computer_call` output item: `actions` (GA tool) or a single `action` (preview tool). */
export interface OpenAIComputerCall {
  type: 'computer_call';
  id?: string;
  call_id: string;
  status?: string;
  pending_safety_checks?: OpenAISafetyCheck[];
  actions?: OpenAIComputerAction[];
  action?: OpenAIComputerAction;
}

export interface OpenAIComputerCallOutput {
  type: 'computer_call_output';
  call_id: string;
  output: { type: 'computer_screenshot'; image_url: string; detail: 'original' };
  acknowledged_safety_checks?: OpenAISafetyCheck[];
  /**
   * Set (non-enumerable, so it is not serialized) when an action of the call failed. The
   * screenshot is still current; see {@link openAIInputItems}.
   */
  readonly error?: Error;
}

export interface OpenAIAdapterOptions extends AdapterOptions {
  /** How long a `wait` action sleeps (default 2000; the API carries no duration). */
  waitMs?: number;
  /** `environment` of the legacy preview tool definition (default `mac`). */
  environment?: 'mac' | 'windows' | 'linux' | 'ubuntu' | 'browser';
  /**
   * Review pending safety checks; return true to acknowledge them and proceed. Without this
   * callback a call that carries pending checks is refused with {@link BlockedError}.
   */
  acknowledgeSafetyChecks?: (checks: OpenAISafetyCheck[], call: OpenAIComputerCall) => boolean | Promise<boolean>;
}

export class OpenAIComputerAdapter {
  constructor(computer: Computer, options?: OpenAIAdapterOptions);
  /** The GA tool entry. */
  tool(): { type: 'computer' };
  /** The legacy `computer_use_preview` tool entry, which declares the display size. */
  previewTool(): Promise<{ type: 'computer_use_preview'; display_width: number; display_height: number; environment: string }>;
  /**
   * Run a `computer_call` and return the `computer_call_output` with a fresh screenshot. A
   * failed action stops the batch but does not reject; it is reported on `.error`.
   * @throws {BlockedError} when pending safety checks are not acknowledged.
   * @throws {InvalidArgumentError} when the item is not a `computer_call`.
   * Rejects with the signal's reason when `options.signal` aborts; no output is produced then.
   */
  execute(call: OpenAIComputerCall, options?: CallOptions): Promise<OpenAIComputerCallOutput>;
}

/** Execute an OpenAI `computer_call` item and return its `computer_call_output`. */
export function executeOpenAIComputerCall(
  computer: Computer,
  call: OpenAIComputerCall,
  options?: OpenAIAdapterOptions,
  callOptions?: CallOptions,
): Promise<OpenAIComputerCallOutput>;

/**
 * The items to append to the next request's `input`: the output, plus a user message with the
 * failure text when an action failed (the API defines no error field on the output).
 */
export function openAIInputItems(
  output: OpenAIComputerCallOutput,
): Array<OpenAIComputerCallOutput | { role: 'user'; content: string }>;

// --- AI SDK --------------------------------------------------------------------------------------

export type ComputerToolAction =
  | 'screenshot'
  | 'observe'
  | 'click'
  | 'double_click'
  | 'right_click'
  | 'move'
  | 'drag'
  | 'scroll'
  | 'type'
  | 'key'
  | 'click_mark'
  | 'cursor_position'
  | 'wait';

/** Input of the provider-neutral computer tool. Coordinates are pixels of its screenshots. */
export interface ComputerToolInput {
  action: ComputerToolAction;
  x?: number;
  y?: number;
  to_x?: number;
  to_y?: number;
  dx?: number;
  dy?: number;
  text?: string;
  keys?: string;
  mark?: number;
  ms?: number;
}

export type ComputerToolOutput =
  | { ok: true; text?: string; image?: { data: string; mediaType: string; width: number; height: number } }
  | { ok: false; error: { code: string; message: string } };

/** JSON Schema of {@link ComputerToolInput}. */
export const COMPUTER_TOOL_INPUT_SCHEMA: Readonly<Record<string, unknown>>;

export type AiSdkToolResultOutput =
  | { type: 'text'; value: string }
  | { type: 'error-text'; value: string }
  | {
      type: 'content';
      value: Array<{ type: 'text'; text: string } | { type: string; data: string; mediaType: string }>;
    };

export interface AiSdkToolOptions<S = Readonly<Record<string, unknown>>> extends AdapterOptions {
  /**
   * The AI SDK's `jsonSchema` helper. When given, `inputSchema` is wrapped with it; otherwise
   * the raw JSON Schema is returned and must be wrapped before it reaches `tool()`.
   */
  jsonSchema?: (schema: Readonly<Record<string, unknown>>) => S;
  description?: string;
  /** Options for the `observe` action. */
  observe?: ObserveOptions;
  /**
   * Part type used for screenshots in `toModelOutput`: `file-data` (default, current SDK), or
   * `image-data` / `media` for older releases.
   */
  imagePartType?: 'file-data' | 'image-data' | 'media';
}

/**
 * A tool definition in the AI SDK's `tool()` shape:
 *
 * ```ts
 * import { tool, jsonSchema } from 'ai';
 * const computer = tool(aiSdkComputerTool(Computer.system(), { jsonSchema }));
 * ```
 *
 * `execute` does not reject for failed actions: they come back as `{ ok: false, error }` and
 * reach the model as an `error-text` result. The one rejection is an abort: the AI SDK passes
 * `{ abortSignal }` as the second argument (`{ signal }` works too), and an aborted call
 * rejects with the signal's reason.
 */
export function aiSdkComputerTool<S = Readonly<Record<string, unknown>>>(
  computer: Computer,
  options?: AiSdkToolOptions<S>,
): {
  description: string;
  inputSchema: S;
  execute(
    input: ComputerToolInput,
    options?: { abortSignal?: AbortSignal; signal?: AbortSignal; [key: string]: unknown },
  ): Promise<ComputerToolOutput>;
  toModelOutput(arg: { output: ComputerToolOutput } | ComputerToolOutput): AiSdkToolResultOutput;
};
