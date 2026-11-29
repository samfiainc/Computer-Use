'use strict';
// The public API: `Computer` and the value classes around the native addon.
//
// The native layer returns structured data as JSON text (V8 parses it faster than N-API can
// build the objects) and encodes failures in tagged messages; this file parses both.

const native = require('./native.cjs');
const errors = require('./errors.cjs');
const { convert, InvalidArgumentError, NotFoundError, UnsupportedError } = errors;
const { FIT_PRESETS, resolveFit, fitSize } = require('./fit.cjs');
const { abortable, abortReason, signalOf } = require('./abort.cjs');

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

/** The options bag of a `pointArgs`-style call, found without validating anything. */
function pointOptions(a, b, c) {
  if (typeof a === 'number') return c;
  if (a && typeof a.x === 'number' && typeof a.y === 'number') return b;
  return a ?? b ?? c;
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

async function converted(fn) {
  try {
    return await fn();
  } catch (error) {
    throw convert(error);
  }
}

// Native entry points validate arguments before queueing work and throw synchronously when
// they are bad; routing every call through an async function turns that into a rejection.
// `options` is the call's options bag (or anything else): its `signal`, if any, can abort the
// wait. `onAbort` is passed through to `abortable` for natively cancellable operations.
function run(fn, options, onAbort) {
  let signal;
  try {
    signal = signalOf(options);
  } catch (error) {
    return Promise.reject(error);
  }
  if (signal === undefined) return converted(fn);
  return abortable(signal, () => converted(fn), onAbort);
}

const noop = () => {};

/** `press(target, action?, options?)` also accepts `press(target, options)`. */
function actionArgs(action, options) {
  return action != null && typeof action === 'object' ? [undefined, action] : [action, options];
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
    return run(() => this.#frame.encode(encodeOptions('png', options)), options);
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

  async jpeg(options, callOptions) {
    const call = callOptions ?? options;
    return (await run(() => this.#frame.encode(encodeOptions('jpeg', options)), call)).data;
  }

  jpegSync(options) {
    return sync(() => this.#frame.encodeSync(encodeOptions('jpeg', options))).data;
  }

  /** Recognize the text in this frame. */
  async ocr(options) {
    return this.#computer.ocr(this, options);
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
  async click(options) {
    const at = this.center;
    if (!at) throw new UnsupportedError(`unsupported: ${this.role} has no frame to click`);
    return this.#computer.click(at.x, at.y, options);
  }

  /** Perform an accessibility action (default `AXPress`) without moving the mouse. */
  async press(action, options) {
    return this.#computer.press(this, action, options);
  }

  async setValue(value, options) {
    return this.#computer.setValue(this, value, options);
  }

  async focus(options) {
    return this.#computer.focus(this, options);
  }

  /** Re-read the element; rejects with `stale_element` when it is gone. */
  async refresh(options) {
    return this.#computer.element(this, options);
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
  async click(index, options) {
    const mark = this.mark(index);
    if (!mark) throw new NotFoundError(`not found: mark ${index}`);
    if (!mark.action) throw new UnsupportedError(`unsupported: mark ${index} cannot be acted on`);
    return this.#computer.perform(mark.action, options);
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

  stop(options) {
    return run(() => this.#daemon.stop(), options);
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
  // Settles when the most recently issued action has finished; never rejects.
  #tail = Promise.resolve();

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

  /**
   * Run an action (anything that changes the machine) in issue order.
   *
   * The libuv pool has several threads, so two native calls issued back to back may run in
   * either order, or interleaved. Actions therefore go through a per-computer FIFO: each one
   * starts when the one issued before it has finished. `prepare` runs at once, validates and
   * snapshots the arguments, and returns the thunk that makes the native call when its turn
   * comes. A signal that aborts while the action is still waiting for its turn guarantees the
   * native call is never made.
   */
  #act(options, prepare) {
    return run(() => {
      const signal = signalOf(options);
      const go = prepare();
      const turn = this.#tail.then(() => {
        if (signal !== undefined && signal.aborted) throw abortReason(signal);
        return go();
      });
      this.#tail = turn.then(noop, noop);
      return turn;
    }, options);
  }

  #perform(options, build) {
    return this.#act(options, () => {
      const json = actionJson(build());
      return () => this.#n.perform(json);
    });
  }

  // --- Screen --------------------------------------------------------------------------------

  async screenshot(options) {
    return new Screenshot(await run(() => this.#n.capture(bag(options)), options), this);
  }

  screenshotSync(options) {
    return new Screenshot(sync(() => this.#n.captureSync(bag(options))), this);
  }

  async displays(options) {
    return JSON.parse(await run(() => this.#n.displays(), options));
  }

  displaysSync() {
    return JSON.parse(sync(() => this.#n.displaysSync()));
  }

  // --- Pointer and keyboard ------------------------------------------------------------------

  #clickArgs(count, button, a, b, c) {
    const [x, y, o] = pointArgs(a, b, c);
    return [x, y, buttonCode(o?.button ?? button), o?.count ?? count, modifierString(o?.modifiers)];
  }

  #click(count, button, a, b, c) {
    return this.#act(pointOptions(a, b, c), () => {
      const args = this.#clickArgs(count, button, a, b, c);
      return () => this.#n.click(...args);
    });
  }

  #clickSync(count, button, a, b, c) {
    sync(() => this.#n.clickSync(...this.#clickArgs(count, button, a, b, c)));
  }

  async click(x, y, options) {
    return this.#click(undefined, undefined, x, y, options);
  }

  clickSync(x, y, options) {
    this.#clickSync(undefined, undefined, x, y, options);
  }

  async doubleClick(x, y, options) {
    return this.#click(2, undefined, x, y, options);
  }

  doubleClickSync(x, y, options) {
    this.#clickSync(2, undefined, x, y, options);
  }

  async rightClick(x, y, options) {
    return this.#click(undefined, 1, x, y, options);
  }

  rightClickSync(x, y, options) {
    this.#clickSync(undefined, 1, x, y, options);
  }

  async move(x, y, options) {
    return this.#act(pointOptions(x, y, options), () => {
      const [px, py] = pointArgs(x, y);
      return () => this.#n.move(px, py);
    });
  }

  moveSync(x, y) {
    sync(() => {
      const [px, py] = pointArgs(x, y);
      this.#n.moveSync(px, py);
    });
  }

  // The action methods are `async` only so that every failure, even a wrong receiver, is a
  // rejection; the action itself is queued synchronously, in call order.

  /** `drag(from, to, options)` or `drag([p0, p1, ...], options)`. */
  async drag(from, to, options) {
    const path = Array.isArray(from) ? from : [from, to];
    const o = (Array.isArray(from) ? to : options) || {};
    return this.#perform(o, () => ({ type: 'drag', path, button: wireButton(o.button), durationMs: o.durationMs }));
  }

  async scroll(dx, dy, at, options) {
    return this.#act(options, () => {
      const [x, y] = [at?.x, at?.y];
      return () => this.#n.scroll(dx, dy, x, y);
    });
  }

  scrollSync(dx, dy, at) {
    sync(() => this.#n.scrollSync(dx, dy, at?.x, at?.y));
  }

  async type(text, options) {
    return this.#act(options, () => () => this.#n.type(text));
  }

  typeSync(text) {
    sync(() => this.#n.typeSync(text));
  }

  async key(chord, options) {
    return this.#act(options, () => {
      const text = chordString(chord);
      return () => this.#n.key(text);
    });
  }

  keySync(chord) {
    sync(() => this.#n.keySync(chordString(chord)));
  }

  async keyDown(key, options) {
    return this.#perform(options, () => ({ type: 'key_down', key }));
  }

  async keyUp(key, options) {
    return this.#perform(options, () => ({ type: 'key_up', key }));
  }

  async mouseDown(options) {
    return this.#perform(options, () => ({ type: 'mouse_down', at: options?.at, button: wireButton(options?.button) }));
  }

  async mouseUp(options) {
    return this.#perform(options, () => ({ type: 'mouse_up', at: options?.at, button: wireButton(options?.button) }));
  }

  async cursorPosition(options) {
    const [x, y] = await run(() => this.#n.cursorPosition(), options);
    return { x, y };
  }

  cursorPositionSync() {
    const [x, y] = sync(() => this.#n.cursorPositionSync());
    return { x, y };
  }

  async perform(action, options) {
    return this.#perform(options, () => action);
  }

  performSync(action) {
    sync(() => this.#n.performSync(actionJson(action)));
  }

  async releaseAll(options) {
    return this.#act(options, () => () => this.#n.releaseAll());
  }

  // --- Accessibility -------------------------------------------------------------------------

  async tree(options) {
    return JSON.parse(await run(() => this.#n.tree(bag(options)), options));
  }

  async observe(options) {
    const result = await run(() => this.#n.observe(bag(options)), options);
    const observation = new Observation(this, JSON.parse(result.json), result.frame());
    this.#observation = observation;
    return observation;
  }

  /** The most recent result of `observe()`, which `clickMark` resolves against. */
  get lastObservation() {
    return this.#observation;
  }

  async clickMark(index, options) {
    if (!this.#observation) throw new NotFoundError(`not found: mark ${index} (call observe() first)`);
    return this.#observation.click(index, options);
  }

  #hits(json) {
    return JSON.parse(json).map((hit) => new UIElement(this, hit.element, hit.path, hit.score));
  }

  async find(selector, options) {
    return this.#hits(await run(() => this.#n.find(selector, 0, bag(options)), options));
  }

  async findFirst(selector, options) {
    return this.#hits(await run(() => this.#n.find(selector, 1, bag(options)), options))[0] ?? null;
  }

  async findOne(selector, options) {
    return this.#hits(await run(() => this.#n.find(selector, 2, bag(options)), options))[0];
  }

  async findBest(query, options) {
    const { limit, ...tree } = bag(options) || {};
    return this.#hits(await run(() => this.#n.findBest(query, limit ?? 5, tree), options));
  }

  async elementAt(x, y, options) {
    const json = await run(
      () => {
        const [px, py] = pointArgs(x, y);
        return this.#n.elementAt(px, py);
      },
      pointOptions(x, y, options),
    );
    return new UIElement(this, JSON.parse(json));
  }

  async focusedElement(options) {
    return new UIElement(this, JSON.parse(await run(() => this.#n.focusedElement(), options)));
  }

  async element(target, options) {
    return new UIElement(this, JSON.parse(await run(() => this.#n.element(elementId(target)), options)), target?.path);
  }

  async press(target, action, options) {
    const [name, o] = actionArgs(action, options);
    return this.#perform(o, () => ({ type: 'press', element: elementId(target), action: name }));
  }

  async setValue(target, value, options) {
    return this.#perform(options, () => ({ type: 'set_value', element: elementId(target), value }));
  }

  async focus(target, options) {
    return this.#perform(options, () => ({ type: 'focus', element: elementId(target) }));
  }

  // --- Text recognition ----------------------------------------------------------------------

  async ocr(source, options) {
    const json =
      source instanceof Screenshot
        ? await run(() => this.#n.ocr(source.native), options)
        : await run(() => this.#n.ocr(undefined, bag(source)), options ?? source);
    return JSON.parse(json);
  }

  async findText(query, options) {
    const o = options || {};
    const fold = (s) => (o.caseSensitive ? s : s.toLowerCase());
    const needle = fold(String(query));
    const regions = await this.ocr(o.screenshot ?? o.capture, o.signal ? { signal: o.signal } : undefined);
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

  async apps(options) {
    return JSON.parse(await run(() => this.#n.apps(), options));
  }

  appsSync() {
    return JSON.parse(sync(() => this.#n.appsSync()));
  }

  async frontmostApp(options) {
    return JSON.parse(await run(() => this.#n.frontmostApp(), options));
  }

  async windows(options) {
    return JSON.parse(await run(() => this.#n.windows(), options));
  }

  windowsSync() {
    return JSON.parse(sync(() => this.#n.windowsSync()));
  }

  async launch(app, options) {
    return this.#act(options, () => () => this.#n.launch(app));
  }

  /** Bring an application to the front by pid, or by name / bundle id / path. */
  async activate(app, options) {
    if (typeof app === 'number') return this.#act(options, () => () => this.#n.activate(app));
    await this.#act(options, () => () => this.#n.launch(app));
  }

  async quit(pid, options) {
    return this.#act(options, () => () => this.#n.quit(pid));
  }

  async hide(pid, options) {
    return this.#act(options, () => () => this.#n.hide(pid));
  }

  async unhide(pid, options) {
    return this.#act(options, () => () => this.#n.unhide(pid));
  }

  async focusWindow(id, options) {
    return this.#act(options, () => {
      const window = typeof id === 'number' ? id : id?.id;
      return () => this.#n.focusWindow(window);
    });
  }

  async open(target, options) {
    return this.#act(options, () => () => this.#n.open(target));
  }

  // --- Permissions and daemon ----------------------------------------------------------------

  async permissions(options) {
    return normalizePermissions(await run(() => this.#n.permissions(), options));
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
