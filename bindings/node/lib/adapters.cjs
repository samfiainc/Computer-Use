'use strict';
// Tool adapters: execute a model's computer-use tool call against a `Computer` and return the
// result in the provider's own shape. Schemas follow crates/cu-agent/PROVIDERS.md.
//
// Models address the screen in pixels of the screenshot they were sent. Each adapter shrinks
// screenshots to the provider's vision budget and maps coordinates back to global points.

const { fitSize, resolveFit } = require('./fit.cjs');
const { ComputerUseError, BlockedError, InvalidArgumentError, NotFoundError } = require('./errors.cjs');

const { abortReason, signalOf, sleep } = require('./abort.cjs');

/** `{ signal }` for a computer call, or undefined when the adapter call has no signal. */
const callOptions = (signal) => (signal === undefined ? undefined : { signal });

/** Reject with the signal's reason once it has aborted; adapters check this between steps. */
function checkAborted(signal) {
  if (signal !== undefined && signal.aborted) throw abortReason(signal);
}

const invalid = (message) => new InvalidArgumentError(`invalid argument: ${message}`);

function pair(value, name) {
  const p = Array.isArray(value) ? value : value && typeof value === 'object' ? [value.x, value.y] : null;
  if (!p || p.length < 2 || !Number.isFinite(p[0]) || !Number.isFinite(p[1])) {
    throw invalid(`${name} must be [x, y]`);
  }
  return [p[0], p[1]];
}

function interpolate(from, to, steps) {
  const path = [from];
  for (let i = 1; i <= steps; i++) {
    const t = i / steps;
    path.push({ x: from.x + (to.x - from.x) * t, y: from.y + (to.y - from.y) * t });
  }
  return path;
}

/** Screenshot scaling and the image-pixel <-> point mapping that goes with it. */
class ScreenSpace {
  constructor(computer, fit) {
    this.computer = computer;
    this.fit = resolveFit(fit);
    this.geometry = null;
  }

  /** Capture the main display, shrink it to the budget, and remember its geometry. */
  async capture(signal) {
    const shot = await this.computer.screenshot(callOptions(signal));
    const image = await shot.encode({ fit: this.fit, signal });
    this.geometry = { bounds: shot.bounds, width: image.width, height: image.height };
    return { data: image.data.toString('base64'), mediaType: image.mimeType, width: image.width, height: image.height };
  }

  /** Capture a region given in image pixels (`[x0, y0, x1, y1]`) without touching the mapping. */
  async captureRegion(region, signal) {
    if (!Array.isArray(region) || region.length !== 4 || !region.every(Number.isFinite)) {
      throw invalid('region must be [x0, y0, x1, y1]');
    }
    const a = await this.toPoint([Math.min(region[0], region[2]), Math.min(region[1], region[3])]);
    const b = await this.toPoint([Math.max(region[0], region[2]), Math.max(region[1], region[3])]);
    const shot = await this.computer.screenshot({
      region: { x: a.x, y: a.y, width: b.x - a.x, height: b.y - a.y },
      signal,
    });
    const image = await shot.encode({ fit: this.fit, signal });
    return { data: image.data.toString('base64'), mediaType: image.mimeType, width: image.width, height: image.height };
  }

  /** The geometry of the last screenshot, or what the next one will have. */
  async size() {
    if (!this.geometry) {
      const displays = await this.computer.displays();
      const main = displays.find((d) => d.isMain) ?? displays[0];
      if (!main) throw new NotFoundError('not found: no display');
      const { width, height } = fitSize(
        Math.round(main.bounds.width * main.scale),
        Math.round(main.bounds.height * main.scale),
        main.scale,
        this.fit,
      );
      this.geometry = { bounds: main.bounds, width, height };
    }
    return this.geometry;
  }

  async toPoint(coordinate, name = 'coordinate') {
    const [x, y] = pair(coordinate, name);
    const g = await this.size();
    return { x: g.bounds.x + (x * g.bounds.width) / g.width, y: g.bounds.y + (y * g.bounds.height) / g.height };
  }

  async toImage(point) {
    const g = await this.size();
    return {
      x: ((point.x - g.bounds.x) * g.width) / g.bounds.width,
      y: ((point.y - g.bounds.y) * g.height) / g.bounds.height,
    };
  }

  /** Scale a distance in image pixels to points. */
  async toPointDelta(dx, dy) {
    const g = await this.size();
    return { dx: (dx * g.bounds.width) / g.width, dy: (dy * g.bounds.height) / g.height };
  }
}

/**
 * Hold keys down around `fn`, releasing them (in reverse) even when it throws or `signal`
 * aborts. The releases never carry the signal: an aborted call must not leave keys held. A
 * key-down that was aborted may still have happened, so it is released as well.
 */
async function withHeld(computer, keys, fn, signal) {
  const held = [];
  try {
    for (const key of keys) {
      held.push(key);
      await computer.keyDown(key, callOptions(signal));
    }
    return await fn();
  } finally {
    for (const key of held.reverse()) await computer.keyUp(key).catch(() => {});
  }
}

const splitKeys = (text) =>
  String(text ?? '')
    .split('+')
    .map((k) => k.trim())
    .filter(Boolean);

function errorText(error) {
  return error instanceof ComputerUseError ? error.message : `error: ${error?.message ?? error}`;
}

// --- Anthropic ----------------------------------------------------------------------------------

const ANTHROPIC_NOT_EXECUTED = 'Not executed: an earlier computer action in this turn failed.';
const ANTHROPIC_TOOLSET = 'computer_toolset_20260801';
const ANTHROPIC_FIT = Object.freeze({ maxLongEdge: 1568, maxPixels: 1_150_000, maxPixelsPerPoint: 1 });
const CLICKS = {
  left_click: ['left', 1],
  right_click: ['right', 1],
  middle_click: ['middle', 1],
  double_click: ['left', 2],
  triple_click: ['left', 3],
};

const anthropicImage = (image) => ({
  type: 'image',
  source: { type: 'base64', media_type: image.mediaType, data: image.data },
});

class AnthropicComputerAdapter {
  constructor(computer, options = {}) {
    this.computer = computer;
    this.options = {
      toolVersion: ANTHROPIC_TOOLSET,
      scrollPointsPerClick: 100,
      dragDurationMs: 200,
      dragSteps: 8,
      enableZoom: false,
      ...options,
    };
    this.screen = new ScreenSpace(computer, options.fit ?? ANTHROPIC_FIT);
  }

  /** The entry for the request's `tools` array. Legacy versions need the display size. */
  async tool() {
    const type = this.options.toolVersion;
    if (type === ANTHROPIC_TOOLSET) return { type };
    const { width, height } = await this.screen.size();
    const tool = { type, name: 'computer', display_width_px: width, display_height_px: height };
    if (type === 'computer_20251124' && this.options.enableZoom) tool.enable_zoom = true;
    return tool;
  }

  /** Run one `tool_use` block and return its `tool_result`. Failures become `is_error` results. */
  async execute(block, options) {
    const signal = signalOf(options);
    const { toolset, action } = this.#identify(block);
    checkAborted(signal);
    try {
      return this.#result(block, toolset, await this.#run(action, block.input ?? {}, signal));
    } catch (error) {
      // An abort is the caller's doing, not something to report to the model.
      checkAborted(signal);
      return this.#result(block, toolset, errorText(error), true);
    }
  }

  /**
   * Run the computer `tool_use` blocks of one assistant turn in order. After a failure the
   * remaining blocks are answered as not executed, as the API requires. With
   * `attachScreenshot`, a batch that succeeds without ending in an image gets a fresh
   * screenshot appended to its last result.
   */
  async executeAll(blocks, options = {}) {
    const signal = signalOf(options);
    const results = [];
    let failed = false;
    for (const block of blocks) {
      if (failed) {
        results.push(this.#result(block, this.#identify(block).toolset, ANTHROPIC_NOT_EXECUTED, true));
        continue;
      }
      const result = await this.execute(block, callOptions(signal));
      failed = result.is_error === true;
      results.push(result);
    }
    const last = results[results.length - 1];
    if (options.attachScreenshot && last && !failed && typeof last.content === 'string') {
      last.content = [{ type: 'text', text: last.content }, anthropicImage(await this.screen.capture(signal))];
    }
    return results;
  }

  #identify(block) {
    if (!block || block.type !== 'tool_use' || typeof block.id !== 'string') {
      throw invalid('expected a tool_use content block');
    }
    if (block.toolset_name === 'computer') return { toolset: true, action: block.name };
    if (block.name === 'computer') return { toolset: false, action: block.input?.action };
    throw invalid(`tool_use ${JSON.stringify(block.name)} is not a computer tool call`);
  }

  #result(block, toolset, content, isError) {
    const result = { type: 'tool_result', tool_use_id: block.id };
    if (toolset) result.toolset_name = 'computer';
    result.content = content;
    if (isError) result.is_error = true;
    return result;
  }

  async #run(action, input, signal) {
    const { computer, screen, options } = this;
    const call = callOptions(signal);
    const at = async (name = 'coordinate') => (input[name] == null ? undefined : screen.toPoint(input[name], name));
    const modifiers = splitKeys(input.text);
    if (action in CLICKS) {
      const [button, count] = CLICKS[action];
      const p = await at();
      await computer.click(p?.x, p?.y, { button, count, modifiers: modifiers.length ? modifiers : undefined, signal });
      return 'OK';
    }
    switch (action) {
      case 'screenshot':
        return [anthropicImage(await screen.capture(signal))];
      case 'zoom':
        return [anthropicImage(await screen.captureRegion(input.region, signal))];
      case 'mouse_move': {
        const p = await screen.toPoint(input.coordinate);
        await computer.move(p.x, p.y, call);
        return 'OK';
      }
      case 'left_click_drag': {
        const from = await screen.toPoint(input.start_coordinate, 'start_coordinate');
        const to = await screen.toPoint(input.coordinate);
        const path = interpolate(from, to, Math.max(1, options.dragSteps));
        await withHeld(
          computer,
          modifiers,
          () => computer.drag(path, { durationMs: options.dragDurationMs, signal }),
          signal,
        );
        return 'OK';
      }
      case 'left_mouse_down':
        await computer.mouseDown(call);
        return 'OK';
      case 'left_mouse_up':
        await computer.mouseUp(call);
        return 'OK';
      case 'cursor_position': {
        const p = await screen.toImage(await computer.cursorPosition(call));
        return `X=${Math.round(p.x)}, Y=${Math.round(p.y)}`;
      }
      case 'scroll': {
        const amount = (input.scroll_amount ?? 3) * options.scrollPointsPerClick;
        const delta = { up: [0, -amount], down: [0, amount], left: [-amount, 0], right: [amount, 0] }[
          input.scroll_direction
        ];
        if (!delta || !Number.isFinite(amount)) throw invalid('scroll needs scroll_direction and a numeric scroll_amount');
        const p = await at();
        await withHeld(computer, modifiers, () => computer.scroll(delta[0], delta[1], p, call), signal);
        return 'OK';
      }
      case 'type':
        if (typeof input.text !== 'string') throw invalid('type needs text');
        await computer.type(input.text, call);
        return 'OK';
      case 'key': {
        const combos = String(input.text ?? '').split(/\s+/).filter(Boolean);
        if (!combos.length) throw invalid('key needs text');
        const repeat = Math.min(Math.max(Math.trunc(input.repeat ?? 1), 1), 100);
        for (let i = 0; i < repeat; i++) for (const combo of combos) await computer.key(combo, call);
        return 'OK';
      }
      case 'hold_key': {
        if (!modifiers.length) throw invalid('hold_key needs text');
        const ms = seconds(input.duration);
        await withHeld(computer, modifiers, () => sleep(ms, signal), signal);
        return 'OK';
      }
      case 'wait':
        await sleep(seconds(input.duration), signal);
        return 'OK';
      default:
        throw invalid(`unknown computer action ${JSON.stringify(action)}`);
    }
  }
}

/** A provider `duration` in seconds (0..=300) as milliseconds. */
function seconds(duration) {
  if (!Number.isFinite(duration) || duration < 0) throw invalid('duration must be a number of seconds');
  return Math.min(duration, 300) * 1000;
}

// --- OpenAI -------------------------------------------------------------------------------------

const OPENAI_FIT = Object.freeze({ maxLongEdge: 1600, maxPixelsPerPoint: 1 });
const OPENAI_BUTTONS = { left: 'left', right: 'right', wheel: 'middle', middle: 'middle', back: 'back', forward: 'forward' };
const MODIFIER_KEYS = new Set([
  'ctrl', 'control', 'alt', 'option', 'opt', 'shift', 'cmd', 'command', 'meta', 'super', 'win', 'windows', 'fn',
]);

const openaiKey = (key) => (String(key).length > 1 ? String(key).toLowerCase() : String(key));

class OpenAIComputerAdapter {
  constructor(computer, options = {}) {
    this.computer = computer;
    this.options = { waitMs: 2000, dragDurationMs: 200, environment: 'mac', ...options };
    this.screen = new ScreenSpace(computer, options.fit ?? OPENAI_FIT);
  }

  /** The GA tool entry. */
  tool() {
    return { type: 'computer' };
  }

  /** The legacy `computer_use_preview` tool entry, which declares the display size. */
  async previewTool() {
    const { width, height } = await this.screen.size();
    return {
      type: 'computer_use_preview',
      display_width: width,
      display_height: height,
      environment: this.options.environment,
    };
  }

  /**
   * Run a `computer_call` item (its `actions` batch, or the preview's single `action`) and
   * return the `computer_call_output` carrying a fresh screenshot. If an action fails the
   * batch stops, the screenshot is still returned, and the failure is exposed as a
   * non-enumerable `error` property (see `openAIInputItems`).
   */
  async execute(call, options) {
    const signal = signalOf(options);
    if (!call || call.type !== 'computer_call' || typeof call.call_id !== 'string') {
      throw invalid('expected a computer_call output item');
    }
    checkAborted(signal);
    const pending = call.pending_safety_checks ?? [];
    if (pending.length) {
      const acknowledge = this.options.acknowledgeSafetyChecks;
      const summary = pending.map((c) => c.code ?? c.id).join(', ');
      if (!acknowledge) {
        throw new BlockedError(`blocked: pending safety checks (${summary}); pass acknowledgeSafetyChecks to review them`);
      }
      if (!(await acknowledge(pending, call))) {
        throw new BlockedError(`blocked: safety checks not acknowledged (${summary})`);
      }
    }
    const actions = Array.isArray(call.actions) ? call.actions : call.action ? [call.action] : [];
    let failure;
    try {
      for (const action of actions) {
        checkAborted(signal);
        await this.#run(action, signal);
      }
    } catch (error) {
      failure = error;
    }
    checkAborted(signal);
    const image = await this.screen.capture(signal);
    const output = {
      type: 'computer_call_output',
      call_id: call.call_id,
      output: {
        type: 'computer_screenshot',
        image_url: `data:${image.mediaType};base64,${image.data}`,
        detail: 'original',
      },
    };
    if (pending.length) output.acknowledged_safety_checks = pending;
    if (failure) Object.defineProperty(output, 'error', { value: failure, enumerable: false });
    return output;
  }

  async #run(action, signal) {
    const { computer, screen, options } = this;
    const call = callOptions(signal);
    if (!action || typeof action.type !== 'string') throw invalid('computer action needs a type');
    const held = (action.keys ?? []).map(openaiKey);
    const at = () => screen.toPoint([action.x, action.y], 'x/y');
    switch (action.type) {
      case 'click': {
        const button = OPENAI_BUTTONS[action.button ?? 'left'];
        if (!button) throw invalid(`unknown button ${JSON.stringify(action.button)}`);
        const p = await at();
        return computer.click(p.x, p.y, { button, modifiers: held.length ? held : undefined, signal });
      }
      case 'double_click': {
        const p = await at();
        return computer.doubleClick(p.x, p.y, { modifiers: held.length ? held : undefined, signal });
      }
      case 'move': {
        const p = await at();
        return withHeld(computer, held, () => computer.move(p.x, p.y, call), signal);
      }
      case 'drag': {
        if (!Array.isArray(action.path) || action.path.length < 2) throw invalid('drag needs a path of two or more points');
        const path = [];
        for (const point of action.path) path.push(await screen.toPoint(point, 'path point'));
        return withHeld(computer, held, () => computer.drag(path, { durationMs: options.dragDurationMs, signal }), signal);
      }
      case 'scroll': {
        const p = await at();
        const d = await screen.toPointDelta(action.scroll_x ?? 0, action.scroll_y ?? 0);
        return withHeld(computer, held, () => computer.scroll(d.dx, d.dy, p, call), signal);
      }
      case 'keypress': {
        const keys = (action.keys ?? []).map(openaiKey);
        if (!keys.length) throw invalid('keypress needs keys');
        const modifiers = keys.filter((k) => MODIFIER_KEYS.has(k));
        const others = keys.filter((k) => !MODIFIER_KEYS.has(k));
        if (!others.length) return computer.key(keys.join('+'), call);
        for (const key of others) await computer.key([...modifiers, key].join('+'), call);
        return undefined;
      }
      case 'type':
        if (typeof action.text !== 'string') throw invalid('type needs text');
        return computer.type(action.text, call);
      case 'wait':
        return sleep(options.waitMs, signal);
      case 'screenshot':
        return undefined; // every output carries one
      default:
        throw invalid(`unknown computer action ${JSON.stringify(action.type)}`);
    }
  }
}

/**
 * The items to append to the next request's `input`: the output itself, plus a user message
 * describing the failure when an action failed (the API defines no error field).
 */
function openAIInputItems(output) {
  const items = [output];
  if (output.error) {
    items.push({ role: 'user', content: `The last computer action failed: ${errorText(output.error)}` });
  }
  return items;
}

// --- AI SDK -------------------------------------------------------------------------------------

const AI_SDK_ACTIONS = [
  'screenshot', 'observe', 'click', 'double_click', 'right_click', 'move', 'drag', 'scroll',
  'type', 'key', 'click_mark', 'cursor_position', 'wait',
];

/** JSON Schema of the provider-neutral computer tool's input. */
const COMPUTER_TOOL_INPUT_SCHEMA = Object.freeze({
  type: 'object',
  properties: {
    action: { type: 'string', enum: AI_SDK_ACTIONS, description: 'What to do.' },
    x: { type: 'number', description: 'X in screenshot pixels (click, double_click, right_click, move, drag start, scroll).' },
    y: { type: 'number', description: 'Y in screenshot pixels.' },
    to_x: { type: 'number', description: 'Drag end X in screenshot pixels.' },
    to_y: { type: 'number', description: 'Drag end Y in screenshot pixels.' },
    dx: { type: 'number', description: 'Horizontal scroll in screenshot pixels; positive reveals content to the right.' },
    dy: { type: 'number', description: 'Vertical scroll in screenshot pixels; positive reveals content further down.' },
    text: { type: 'string', description: 'Text to type.' },
    keys: { type: 'string', description: 'Key or chord to press, e.g. "Return" or "cmd+shift+p".' },
    mark: { type: 'integer', description: 'Number of an element from the last observe result.' },
    ms: { type: 'number', description: 'Milliseconds to wait (at most 10000).' },
  },
  required: ['action'],
  additionalProperties: false,
});

const AI_SDK_DESCRIPTION =
  'Control the Mac. "screenshot" returns an image; coordinates are pixels of that image. ' +
  '"observe" returns a text outline of the frontmost app with numbered elements that ' +
  '"click_mark" can act on without coordinates. Other actions: click, double_click, right_click, ' +
  'move, drag (x,y to to_x,to_y), scroll (dx,dy at x,y), type (text), key (keys), cursor_position, wait (ms).';

/**
 * A tool definition in the AI SDK's `tool()` shape: `{ description, inputSchema, execute,
 * toModelOutput }`. Pass the SDK's `jsonSchema` helper so `inputSchema` is wrapped the way the
 * SDK expects; without it the raw JSON Schema is returned for you to wrap.
 */
function aiSdkComputerTool(computer, options = {}) {
  const screen = new ScreenSpace(computer, options.fit ?? ANTHROPIC_FIT);
  const imagePart = options.imagePartType ?? 'file-data';

  async function run(input, signal) {
    const call = callOptions(signal);
    const point = () => screen.toPoint([input.x, input.y], 'x/y');
    const optionalPoint = () => (input.x == null || input.y == null ? undefined : point());
    switch (input.action) {
      case 'screenshot':
        return { ok: true, image: await screen.capture(signal) };
      case 'observe':
        return { ok: true, text: (await computer.observe({ ...options.observe, signal })).text };
      case 'click':
      case 'double_click':
      case 'right_click': {
        const p = await optionalPoint();
        const method = { click: 'click', double_click: 'doubleClick', right_click: 'rightClick' }[input.action];
        await computer[method](p?.x, p?.y, call);
        return { ok: true };
      }
      case 'move': {
        const p = await point();
        await computer.move(p.x, p.y, call);
        return { ok: true };
      }
      case 'drag': {
        const from = await point();
        const to = await screen.toPoint([input.to_x, input.to_y], 'to_x/to_y');
        await computer.drag(interpolate(from, to, 8), { durationMs: options.dragDurationMs ?? 200, signal });
        return { ok: true };
      }
      case 'scroll': {
        const d = await screen.toPointDelta(input.dx ?? 0, input.dy ?? 0);
        await computer.scroll(d.dx, d.dy, await optionalPoint(), call);
        return { ok: true };
      }
      case 'type':
        if (typeof input.text !== 'string') throw invalid('type needs text');
        await computer.type(input.text, call);
        return { ok: true };
      case 'key':
        if (typeof input.keys !== 'string') throw invalid('key needs keys');
        await computer.key(input.keys, call);
        return { ok: true };
      case 'click_mark':
        await computer.clickMark(input.mark, call);
        return { ok: true };
      case 'cursor_position': {
        const p = await screen.toImage(await computer.cursorPosition(call));
        return { ok: true, text: `x=${Math.round(p.x)}, y=${Math.round(p.y)}` };
      }
      case 'wait':
        await sleep(Math.min(Math.max(input.ms ?? 1000, 0), 10_000), signal);
        return { ok: true };
      default:
        throw invalid(`unknown action ${JSON.stringify(input.action)}`);
    }
  }

  return {
    description: options.description ?? AI_SDK_DESCRIPTION,
    inputSchema: options.jsonSchema ? options.jsonSchema(COMPUTER_TOOL_INPUT_SCHEMA) : COMPUTER_TOOL_INPUT_SCHEMA,
    /**
     * Failures come back as `{ ok: false, error }` so the model can react. The only rejection
     * is an abort: the AI SDK passes `{ abortSignal }` as the second argument (`{ signal }` is
     * accepted too), and an aborted call rejects with the signal's reason.
     */
    async execute(input, callInfo) {
      const signal = signalOf({ signal: callInfo?.abortSignal ?? callInfo?.signal });
      checkAborted(signal);
      try {
        return await run(input ?? {}, signal);
      } catch (error) {
        checkAborted(signal);
        return { ok: false, error: { code: error?.code ?? 'other', message: errorText(error) } };
      }
    },
    /** Accepts both `{ output }` (current SDK) and the bare output (AI SDK 5). */
    toModelOutput(arg) {
      const output = arg && typeof arg === 'object' && 'output' in arg ? arg.output : arg;
      if (!output || output.ok === false) {
        return { type: 'error-text', value: output?.error?.message ?? 'computer action failed' };
      }
      if (output.image) {
        const { data, mediaType, width, height } = output.image;
        return {
          type: 'content',
          value: [
            { type: 'text', text: `Screenshot (${width}x${height}).` },
            { type: imagePart, data, mediaType },
          ],
        };
      }
      return { type: 'text', value: output.text ?? 'OK' };
    },
  };
}

// --- Convenience functions ----------------------------------------------------------------------

// One adapter per (computer, options object), so screenshot geometry carries across calls.
const DEFAULTS = {};
const cache = new WeakMap();

function adapterFor(kind, Adapter, computer, options) {
  let perComputer = cache.get(computer);
  if (!perComputer) cache.set(computer, (perComputer = { anthropic: new WeakMap(), openai: new WeakMap() }));
  const key = options ?? DEFAULTS;
  let adapter = perComputer[kind].get(key);
  if (!adapter) perComputer[kind].set(key, (adapter = new Adapter(computer, options)));
  return adapter;
}

/** Execute one Anthropic `tool_use` block (toolset member or legacy `computer`) into a `tool_result`. */
function executeAnthropicToolCall(computer, block, options, call) {
  return adapterFor('anthropic', AnthropicComputerAdapter, computer, options).execute(block, call);
}

/** Execute a turn's computer `tool_use` blocks in order with the API's batch semantics. */
function executeAnthropicToolCalls(computer, blocks, options, call) {
  const adapter = adapterFor('anthropic', AnthropicComputerAdapter, computer, options);
  return adapter.executeAll(blocks, call ? { ...options, signal: call.signal } : options);
}

/** Execute an OpenAI `computer_call` item into a `computer_call_output`. */
function executeOpenAIComputerCall(computer, call, options, callOptions) {
  return adapterFor('openai', OpenAIComputerAdapter, computer, options).execute(call, callOptions);
}

module.exports = {
  AnthropicComputerAdapter,
  OpenAIComputerAdapter,
  executeAnthropicToolCall,
  executeAnthropicToolCalls,
  executeOpenAIComputerCall,
  openAIInputItems,
  aiSdkComputerTool,
  COMPUTER_TOOL_INPUT_SCHEMA,
  ANTHROPIC_NOT_EXECUTED,
};
