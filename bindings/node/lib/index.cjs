'use strict';
// The public API: `Computer` and the value classes around the native addon.
//
// The native layer returns structured data as JSON text (V8 parses it faster than N-API can
// build the objects) and encodes failures in tagged messages; this file parses both.

const native = require('./native.cjs');
const errors = require('./errors.cjs');
const { convert, InvalidArgumentError, NotFoundError, UnsupportedError } = errors;
const { FIT_PRESETS, resolveFit, fitSize } = require('./fit.cjs');

const BUTTONS = { left: 0, right: 1, middle: 2, back: 3, forward: 4 };

function buttonCode(button) {
  if (button == null) return undefined;
  if (typeof button === 'number') return button;
  const code = BUTTONS[button];
  if (code === undefined) throw new InvalidArgumentError(`invalid argument: unknown mouse button ${JSON.stringify(button)}`);
  return code;
}

/** A button in the wire form actions use: a name, or `{ other: n }` for extra buttons. */
function wireButton(button) {
  const code = buttonCode(button);
  if (code === undefined) return undefined;
  return ['left', 'right', 'middle'][code] ?? { other: code };
}

function modifierString(modifiers) {
  if (modifiers == null) return undefined;
  return Array.isArray(modifiers) ? modifiers.join('+') : modifiers;
}

/** Accept `(x, y, options)`, `({x, y}, options)` or `(options)`. */
function pointArgs(a, b, c) {
  if (typeof a === 'number') {
    // `click(5)` must not fall through to "click wherever the cursor is".
    if (typeof b !== 'number') throw new InvalidArgumentError('invalid argument: x was given without y');
    return [a, b, c];
  }
  if (a && typeof a.x === 'number' && typeof a.y === 'number') return [a.x, a.y, b];
  if (a == null || (typeof a === 'object' && !('x' in a) && !('y' in a))) return [undefined, undefined, a ?? b ?? c];
  throw new InvalidArgumentError('invalid argument: expected x and y as numbers, or a { x, y } point');
}

/**
 * An options bag as the native layer may see it. N-API reads properties off any value, so a
 * number or string passed where options belong would silently mean "all defaults".
 */
function bag(options) {
  if (options == null || typeof options === 'object') return options ?? undefined;
  throw new InvalidArgumentError(`invalid argument: options must be an object, got ${typeof options}`);
}

/** The action as JSON; a value JSON cannot represent (BigInt, cycles) is the caller's mistake. */
function actionJson(action) {
  try {
    return JSON.stringify(action);
  } catch (error) {
    throw new InvalidArgumentError(`invalid argument: action cannot be serialized: ${error.message}`, { cause: error });
  }
}

function chordString(chord) {
  return Array.isArray(chord) ? chord.join('+') : chord;
}

function elementId(target) {
  const id = typeof target === 'string' ? target : target && target.id;
  if (typeof id !== 'string') {
    throw new InvalidArgumentError('invalid argument: expected an element id or an element with an id');
  }
  return id;
}

function sync(fn) {
  try {
    return fn();
  } catch (error) {
    throw convert(error);
  }
}

// Native entry points validate arguments before queueing work and throw synchronously when
// they are bad; routing every call through an async function turns that into a rejection.
async function run(fn) {
  try {
    return await fn();
  } catch (error) {
    throw convert(error);
  }
}

const normalizePermissions = (p) => ({
  accessibility: p.accessibility,
  screenRecording: p.screenRecording ?? null,
});

const center = (r) => ({ x: r.x + r.width / 2, y: r.y + r.height / 2 });

function encodeOptions(format, options) {
  const o = typeof options === 'number' ? { quality: options } : bag(options) || {};
  let fit = resolveFit(o.fit);
  if (o.maxDimension != null) fit = { ...fit, maxLongEdge: o.maxDimension };
  return { format: o.format || format, quality: o.quality, fit };
}

/** A captured frame. Pixels stay in native memory until asked for. */
class Screenshot {
  #frame;
  #computer;
  #pixels;
  #pixelBytes = -1;

  /** @internal */
  constructor(frame, computer) {
    this.#frame = frame;
    this.#computer = computer;
    /** Width in pixels. */
    this.width = frame.width;
    /** Height in pixels. */
    this.height = frame.height;
  }

  /** @internal */
  get native() {
    return this.#frame;
  }

  get stride() {
    return this.#frame.stride;
  }

  get format() {
    return this.#frame.format;
  }

  get bounds() {
    return this.#frame.bounds;
  }

  get scale() {
    return this.#frame.scale;
  }

  get sequence() {
    return this.#frame.sequence;
  }

  get capturedAt() {
    return new Date(this.#frame.capturedAtMs);
  }

  get pixels() {
    // A cached Buffer whose ArrayBuffer was detached (`buffer.transfer()`) is useless: its
    // length drops to zero. Fetch a fresh view instead of handing that out forever.
    if (this.#pixels === undefined || this.#pixels.length !== this.#pixelBytes) {
      this.#pixels = this.#frame.pixels();
      this.#pixelBytes = this.#pixels.length;
    }
    return this.#pixels;
  }

  rgba() {
    return this.#frame.rgba();
  }

  pixelAt(x, y) {
    return sync(() => this.#frame.pixelAt(x, y));
  }

  toPoint(px, py) {
    const b = this.bounds;
    return { x: b.x + (px * b.width) / this.width, y: b.y + (py * b.height) / this.height };
  }

  toPixel(point) {
    const b = this.bounds;
    return { x: ((point.x - b.x) * this.width) / b.width, y: ((point.y - b.y) * this.height) / b.height };
  }

  encode(options) {
    return run(() => this.#frame.encode(encodeOptions('png', options)));
  }

  encodeSync(options) {
    return sync(() => this.#frame.encodeSync(encodeOptions('png', options)));
  }

  async png(options) {
    return (await this.encode({ ...options, format: 'png' })).data;
  }

  pngSync(options) {
    return this.encodeSync({ ...options, format: 'png' }).data;
  }

  async jpeg(options) {
    return (await run(() => this.#frame.encode(encodeOptions('jpeg', options)))).data;
  }

  jpegSync(options) {
    return sync(() => this.#frame.encodeSync(encodeOptions('jpeg', options))).data;
  }

  /** Recognize the text in this frame. */
  ocr() {
    return this.#computer.ocr(this);
  }

  get [Symbol.toStringTag]() {
    return 'Screenshot';
  }
}

/** One accessibility element found on screen, with the actions that can be taken on it. */
class UIElement {
  #computer;

  /** @internal */
  constructor(computer, data, path, score) {
    this.#computer = computer;
    Object.assign(this, data);
    this.id ??= null;
    this.actions ??= [];
    if (path) this.path = path;
    if (score !== undefined) this.score = score;
  }

  /** Title, description or value: whatever names the element. */
  get label() {
    return this.title || this.description || this.value || null;
  }

  /** Centre of the element's frame, or null when it has none. */
  get center() {
    return this.frame ? center(this.frame) : null;
  }

  /** Click the centre of the element with the mouse. */
  click(options) {
    const at = this.center;
    if (!at) return Promise.reject(new UnsupportedError(`unsupported: ${this.role} has no frame to click`));
    return this.#computer.click(at.x, at.y, options);
  }

  /** Perform an accessibility action (default `AXPress`) without moving the mouse. */
  press(action) {
    return this.#computer.press(this, action);
  }

  setValue(value) {
    return this.#computer.setValue(this, value);
  }

  focus() {
    return this.#computer.focus(this);
  }

  /** Re-read the element; rejects with `stale_element` when it is gone. */
  refresh() {
    return this.#computer.element(this);
  }
}

/** An LLM-ready snapshot: rendered text plus the numbered marks it refers to. */
class Observation {
  #computer;

  /** @internal */
  constructor(computer, payload, frame) {
    this.#computer = computer;
    const { observation, rendered, actions } = payload;
    this.text = rendered.text;
    this.tokens = rendered.tokens;
    this.marksShown = rendered.marksShown;
    this.omitted = rendered.omitted;
    this.marks = observation.marks;
    for (let i = 0; i < this.marks.length; i++) this.marks[i].action = actions[i];
    this.app = observation.app ?? null;
    this.windows = observation.windows ?? [];
    this.focused = observation.focused ?? null;
    this.tree = observation.tree ?? null;
    this.notes = observation.notes ?? [];
    this.timings = observation.timings;
    this.stats = observation.stats;
    this.screenshot = frame ? new Screenshot(frame, computer) : null;
  }

  mark(index) {
    return this.marks.find((m) => m.index === index) ?? null;
  }

  /** Act on a mark: an accessibility press when possible, otherwise a click at its point. */
  click(index) {
    const mark = this.mark(index);
    if (!mark) return Promise.reject(new NotFoundError(`not found: mark ${index}`));
    if (!mark.action) {
      return Promise.reject(new UnsupportedError(`unsupported: mark ${index} cannot be acted on`));
    }
    return this.#computer.perform(mark.action);
  }

  toString() {
    return this.text;
  }
}

/** A daemon hosted by this process; see {@link Computer.serve}. */
class Daemon {
  #daemon;

  /** @internal */
  constructor(daemon) {
    this.#daemon = daemon;
    this.socketPath = daemon.socketPath;
  }

  stop() {
    return run(() => this.#daemon.stop());
  }

  [Symbol.asyncDispose]() {
    return this.stop();
  }
}

/** Inspection hooks of a mock computer. */
class MockControls {
  #n;

  /** @internal */
  constructor(n) {
    this.#n = n;
  }

  events() {
    return JSON.parse(this.#n.mockEvents(false));
  }

  takeEvents() {
    return JSON.parse(this.#n.mockEvents(true));
  }

  canonicalEvents(options) {
    return JSON.parse(this.#n.mockCanonicalEvents(options?.take === true));
  }

  clearEvents() {
    this.#n.mockClearEvents();
  }

  releaseAllCount() {
    return this.#n.mockReleaseAllCount();
  }

  setTrusted(trusted) {
    this.#n.mockSetTrusted(trusted);
  }
}

class Computer {
  #n;
  #observation = null;

  /** @internal Use `Computer.system()`, `Computer.mock()` or `Computer.connect()`. */
  constructor(nativeComputer) {
    if (!(nativeComputer instanceof native.NativeComputer)) {
      throw new TypeError('use Computer.system(), Computer.mock() or Computer.connect()');
    }
    this.#n = nativeComputer;
    this.kind = nativeComputer.kind;
    this.mock = this.kind === 'mock' ? new MockControls(nativeComputer) : undefined;
  }

  static system() {
    return new Computer(sync(() => native.NativeComputer.system()));
  }

  static mock() {
    return new Computer(native.NativeComputer.mock());
  }

  static connect(socketPath) {
    return new Computer(sync(() => native.NativeComputer.connect(socketPath)));
  }

  static connectTcp(address, token) {
    return new Computer(sync(() => native.NativeComputer.connectTcp(address, token)));
  }

  get hasOcr() {
    return this.#n.hasOcr;
  }

  // --- Screen --------------------------------------------------------------------------------

  async screenshot(options) {
    return new Screenshot(await run(() => this.#n.capture(bag(options))), this);
  }

  screenshotSync(options) {
    return new Screenshot(sync(() => this.#n.captureSync(bag(options))), this);
  }

  async displays() {
    return JSON.parse(await run(() => this.#n.displays()));
  }

  displaysSync() {
    return JSON.parse(sync(() => this.#n.displaysSync()));
  }

  // --- Pointer and keyboard ------------------------------------------------------------------

  #click(isSync, count, button, a, b, c) {
    const [x, y, o] = pointArgs(a, b, c);
    const args = [x, y, buttonCode(o?.button ?? button), o?.count ?? count, modifierString(o?.modifiers)];
    return isSync ? this.#n.clickSync(...args) : this.#n.click(...args);
  }

  click(x, y, options) {
    return run(() => this.#click(false, undefined, undefined, x, y, options));
  }

  clickSync(x, y, options) {
    sync(() => this.#click(true, undefined, undefined, x, y, options));
  }

  doubleClick(x, y, options) {
    return run(() => this.#click(false, 2, undefined, x, y, options));
  }

  doubleClickSync(x, y, options) {
    sync(() => this.#click(true, 2, undefined, x, y, options));
  }

  rightClick(x, y, options) {
    return run(() => this.#click(false, undefined, 1, x, y, options));
  }

  rightClickSync(x, y, options) {
    sync(() => this.#click(true, undefined, 1, x, y, options));
  }

  move(x, y) {
    return run(() => {
      const [px, py] = pointArgs(x, y);
      return this.#n.move(px, py);
    });
  }

  moveSync(x, y) {
    sync(() => {
      const [px, py] = pointArgs(x, y);
      this.#n.moveSync(px, py);
    });
  }

  /** `drag(from, to, options)` or `drag([p0, p1, ...], options)`. */
  drag(from, to, options) {
    const path = Array.isArray(from) ? from : [from, to];
    const o = (Array.isArray(from) ? to : options) || {};
    return run(() => this.#n.perform(JSON.stringify({ type: 'drag', path, button: wireButton(o.button), durationMs: o.durationMs })));
  }

  scroll(dx, dy, at) {
    return run(() => this.#n.scroll(dx, dy, at?.x, at?.y));
  }

  scrollSync(dx, dy, at) {
    sync(() => this.#n.scrollSync(dx, dy, at?.x, at?.y));
  }

  type(text) {
    return run(() => this.#n.type(text));
  }

  typeSync(text) {
    sync(() => this.#n.typeSync(text));
  }

  key(chord) {
    return run(() => this.#n.key(chordString(chord)));
  }

  keySync(chord) {
    sync(() => this.#n.keySync(chordString(chord)));
  }

  keyDown(key) {
    return this.perform({ type: 'key_down', key });
  }

  keyUp(key) {
    return this.perform({ type: 'key_up', key });
  }

  mouseDown(options) {
    return run(() => this.#n.perform(JSON.stringify({ type: 'mouse_down', at: options?.at, button: wireButton(options?.button) })));
  }

  mouseUp(options) {
    return run(() => this.#n.perform(JSON.stringify({ type: 'mouse_up', at: options?.at, button: wireButton(options?.button) })));
  }

  async cursorPosition() {
    const [x, y] = await run(() => this.#n.cursorPosition());
    return { x, y };
  }

  cursorPositionSync() {
    const [x, y] = sync(() => this.#n.cursorPositionSync());
    return { x, y };
  }

  perform(action) {
    return run(() => this.#n.perform(actionJson(action)));
  }

  performSync(action) {
    sync(() => this.#n.performSync(actionJson(action)));
  }

  releaseAll() {
    return run(() => this.#n.releaseAll());
  }

  // --- Accessibility -------------------------------------------------------------------------

  async tree(options) {
    return JSON.parse(await run(() => this.#n.tree(bag(options))));
  }

  async observe(options) {
    const result = await run(() => this.#n.observe(bag(options)));
    const observation = new Observation(this, JSON.parse(result.json), result.frame());
    this.#observation = observation;
    return observation;
  }

  /** The most recent result of `observe()`, which `clickMark` resolves against. */
  get lastObservation() {
    return this.#observation;
  }

  clickMark(index) {
    if (!this.#observation) {
      return Promise.reject(new NotFoundError(`not found: mark ${index} (call observe() first)`));
    }
    return this.#observation.click(index);
  }

  #hits(json) {
    return JSON.parse(json).map((hit) => new UIElement(this, hit.element, hit.path, hit.score));
  }

  async find(selector, options) {
    return this.#hits(await run(() => this.#n.find(selector, 0, bag(options))));
  }

  async findFirst(selector, options) {
    return this.#hits(await run(() => this.#n.find(selector, 1, bag(options))))[0] ?? null;
  }

  async findOne(selector, options) {
    return this.#hits(await run(() => this.#n.find(selector, 2, bag(options))))[0];
  }

  async findBest(query, options) {
    const { limit, ...tree } = bag(options) || {};
    return this.#hits(await run(() => this.#n.findBest(query, limit ?? 5, tree)));
  }

  async elementAt(x, y) {
    const json = await run(() => {
      const [px, py] = pointArgs(x, y);
      return this.#n.elementAt(px, py);
    });
    return new UIElement(this, JSON.parse(json));
  }

  async focusedElement() {
    return new UIElement(this, JSON.parse(await run(() => this.#n.focusedElement())));
  }

  async element(target) {
    return new UIElement(this, JSON.parse(await run(() => this.#n.element(elementId(target)))), target?.path);
  }

  press(target, action) {
    return run(() => this.#n.perform(JSON.stringify({ type: 'press', element: elementId(target), action })));
  }

  setValue(target, value) {
    return run(() => this.#n.perform(JSON.stringify({ type: 'set_value', element: elementId(target), value })));
  }

  focus(target) {
    return run(() => this.#n.perform(JSON.stringify({ type: 'focus', element: elementId(target) })));
  }

  // --- Text recognition ----------------------------------------------------------------------

  async ocr(source) {
    const json =
      source instanceof Screenshot
        ? await run(() => this.#n.ocr(source.native))
        : await run(() => this.#n.ocr(undefined, bag(source)));
    return JSON.parse(json);
  }

  async findText(query, options) {
    const o = options || {};
    const fold = (s) => (o.caseSensitive ? s : s.toLowerCase());
    const needle = fold(String(query));
    const regions = await this.ocr(o.screenshot ?? o.capture);
    const matches = [];
    for (const region of regions) {
      const text = fold(region.text);
      if (o.exact ? text.trim() === needle : text.includes(needle)) {
        matches.push({ ...region, center: center(region.bounds) });
      }
    }
    return matches;
  }

  // --- Applications and windows --------------------------------------------------------------

  async apps() {
    return JSON.parse(await run(() => this.#n.apps()));
  }

  appsSync() {
    return JSON.parse(sync(() => this.#n.appsSync()));
  }

  async frontmostApp() {
    return JSON.parse(await run(() => this.#n.frontmostApp()));
  }

  async windows() {
    return JSON.parse(await run(() => this.#n.windows()));
  }

  windowsSync() {
    return JSON.parse(sync(() => this.#n.windowsSync()));
  }

  launch(app) {
    return run(() => this.#n.launch(app));
  }

  /** Bring an application to the front by pid, or by name / bundle id / path. */
  async activate(app) {
    if (typeof app === 'number') return run(() => this.#n.activate(app));
    await run(() => this.#n.launch(app));
  }

  quit(pid) {
    return run(() => this.#n.quit(pid));
  }

  hide(pid) {
    return run(() => this.#n.hide(pid));
  }

  unhide(pid) {
    return run(() => this.#n.unhide(pid));
  }

  focusWindow(id) {
    return run(() => this.#n.focusWindow(typeof id === 'number' ? id : id?.id));
  }

  open(target) {
    return run(() => this.#n.open(target));
  }

  // --- Permissions and daemon ----------------------------------------------------------------

  async permissions() {
    return normalizePermissions(await run(() => this.#n.permissions()));
  }

  permissionsSync() {
    return normalizePermissions(sync(() => this.#n.permissionsSync()));
  }

  serve(socketPath) {
    return new Daemon(sync(() => this.#n.serve(socketPath)));
  }
}

function defaultSocketPath() {
  return sync(() => native.defaultSocketPath());
}

const adapters = require('./adapters.cjs');

module.exports = {
  Computer,
  Screenshot,
  UIElement,
  Observation,
  Daemon,
  FIT_PRESETS,
  fitSize,
  defaultSocketPath,
  ...errors,
  ...adapters,
};
delete module.exports.convert;
