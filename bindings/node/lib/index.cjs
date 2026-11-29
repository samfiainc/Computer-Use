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

/**
 * `value` as JSON for the native layer, strictly: a number JSON cannot carry (NaN, Infinity)
 * would silently become `null`, which the toolkit reads as "use the default", so it is
 * refused here, as is anything `JSON.stringify` cannot represent (BigInt, cycles, nesting
 * deeper than the stack).
 */
function strictJson(value, what) {
  let json;
  try {
    json = JSON.stringify(value, (key, v) => {
      if (typeof v === 'number' && !Number.isFinite(v)) {
        throw new InvalidArgumentError(`invalid argument: ${what}${key ? ` (${key})` : ''} must be a finite number, got ${v}`);
      }
      return v;
    });
  } catch (error) {
    if (error instanceof InvalidArgumentError) throw error;
    throw new InvalidArgumentError(`invalid argument: ${what} cannot be serialized: ${error.message}`, { cause: error });
  }
  if (json === undefined) throw new InvalidArgumentError(`invalid argument: ${what} cannot be serialized`);
  return json;
}

/**
 * An options bag for a toolkit operation as JSON, without its `signal`; `undefined` (all
 * defaults) when there is none. Keys are camelCase here and re-keyed to the toolkit's
 * snake_case by the native layer, which also accepts snake_case as is.
 */
function optionsJson(options, what) {
  if (options == null) return undefined;
  if (typeof options !== 'object' || Array.isArray(options)) {
    throw new InvalidArgumentError(`invalid argument: ${what} must be an object, got ${Array.isArray(options) ? 'an array' : typeof options}`);
  }
  return strictJson(withoutSignal(options, what), what);
}

/** A shallow copy of an options bag without `signal` (and, for a step, without `observer`). */
function withoutSignal(options, what) {
  try {
    const { signal, observer, ...rest } = options;
    return rest;
  } catch (error) {
    // A getter that throws, a revoked Proxy.
    throw new InvalidArgumentError(`invalid argument: ${what} cannot be read: ${reasonText(error)}`, { cause: error });
  }
}

function actionsJson(actions) {
  if (!Array.isArray(actions)) throw new InvalidArgumentError('invalid argument: actions must be an array of actions');
  return strictJson(actions, 'actions');
}

/** A short text for a native cancellation, from whatever an AbortSignal was aborted with. */
function reasonText(reason) {
  try {
    return reason instanceof Error ? reason.message : String(reason);
  } catch {
    return 'aborted';
  }
}

/**
 * For a call whose native work can be cancelled: the token to pass to the native layer and
 * the `onAbort` hook that fires it. Both are `undefined` when the call has no signal.
 */
function cancellation(options) {
  if (signalOf(options) === undefined) return [undefined, undefined];
  const token = new native.NativeCancel();
  return [token, (reason) => token.cancel(reasonText(reason))];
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

  #annotate(marks, style, sync) {
    const styleJson = optionsJson(style, 'style');
    const source = marks instanceof Observation ? marks : marks?.observation instanceof Observation ? marks.observation : null;
    if (source) {
      const handle = source.native;
      return sync ? this.#frame.annotateObservationSync(handle, styleJson) : this.#frame.annotateObservation(handle, styleJson);
    }
    if (!Array.isArray(marks)) {
      throw new InvalidArgumentError('invalid argument: marks must be an array of { rect, label } or an Observation');
    }
    const marksJson = strictJson(marks, 'marks');
    return sync ? this.#frame.annotateSync(marksJson, styleJson) : this.#frame.annotate(marksJson, styleJson);
  }

  #other(other) {
    if (!(other instanceof Screenshot)) throw new InvalidArgumentError('invalid argument: expected a Screenshot to compare with');
    return other.native;
  }

  async annotate(marks, style, options) {
    const call = options ?? style;
    return new Screenshot(await run(() => this.#annotate(marks, style, false), call), this.#computer);
  }

  annotateSync(marks, style) {
    return new Screenshot(sync(() => this.#annotate(marks, style, true)), this.#computer);
  }

  async diff(other, options) {
    return JSON.parse(await run(() => this.#frame.diff(this.#other(other), optionsJson(options, 'diff options')), options));
  }

  diffSync(other, options) {
    return JSON.parse(sync(() => this.#frame.diffSync(this.#other(other), optionsJson(options, 'diff options'))));
  }

  async contentHash(options) {
    return run(() => this.#frame.contentHash(), options);
  }

  contentHashSync() {
    return sync(() => this.#frame.contentHashSync());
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
  #marks;

  /** @internal */
  constructor(computer, payload, frame, marks) {
    this.#computer = computer;
    this.#marks = marks;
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

  /** @internal The native marks, for `Screenshot.annotate`. */
  get native() {
    return this.#marks;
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

/** An `Observation` out of a native observation package. */
function observationOf(computer, nativeObservation) {
  return new Observation(computer, JSON.parse(nativeObservation.json), nativeObservation.frame(), nativeObservation.marks());
}

// What `Computer.step` needs from an `Observer` it is handed: its native half and a way to
// record the turn the step made.
const OBSERVERS = new WeakMap();

/**
 * Observes turn after turn: mark numbers stay stable while an element stays on screen, and
 * every turn after the first renders as a delta when that is shorter. See
 * {@link Computer.observer}.
 */
class Observer {
  #n;
  #host;
  #turns = 0;
  #last = null;
  // Bumped by reset(), so a turn that was in flight across a reset does not resurrect state.
  #epoch = 0;

  /** @internal */
  constructor(nativeObserver, host) {
    this.#n = nativeObserver;
    this.#host = host;
    OBSERVERS.set(this, {
      native: nativeObserver,
      host,
      epoch: () => this.#epoch,
      record: (epoch, summary, observation) => this.#record(epoch, summary, observation),
    });
  }

  #record(epoch, summary, observation) {
    // Turns made at once finish in any order: the latest turn is the highest-numbered one.
    if (epoch === this.#epoch && summary.turn > this.#turns) {
      this.#turns = summary.turn;
      this.#last = observation;
    }
    this.#host.seen(observation);
    return { ...summary, observation };
  }

  async observe(renderOptions, options) {
    const call = options ?? renderOptions;
    const [token, onAbort] = cancellation(call);
    const epoch = this.#epoch;
    const report = await run(() => this.#n.observe(optionsJson(renderOptions, 'render options'), token), call, onAbort);
    return this.#record(epoch, JSON.parse(report.json), observationOf(this.#host.computer, report.observation()));
  }

  reset() {
    this.#n.reset();
    this.#epoch++;
    this.#turns = 0;
    this.#last = null;
  }

  setOptions(options) {
    sync(() => this.#n.setOptions(optionsJson(options ?? {}, 'observe options')));
  }

  get turns() {
    return this.#turns;
  }

  get last() {
    return this.#last;
  }

  get [Symbol.toStringTag]() {
    return 'Observer';
  }
}

const DONE = Object.freeze({ value: undefined, done: true });
// Removes the abort listener of a subscription that was garbage collected without close().
const SUBSCRIPTION_SIGNALS = new FinalizationRegistry(({ signal, onabort }) => signal.removeEventListener('abort', onabort));

// The state of a subscription lives apart from the `Subscription` object, because the native
// wake-up callback has to reach it and that callback is a garbage-collection root for as long
// as the reader thread runs. The state therefore points at the native subscription only
// while a `next()` is pending (`native`); an idle, abandoned subscription stays collectable,
// and collecting it closes the daemon connection and ends its thread.
function subscriptionState(computer) {
  return { computer, waiters: [], done: false, failure: null, native: null, timer: null, cleanup: null };
}

function subscriptionIdle(state) {
  if (state.timer !== null) clearInterval(state.timer);
  state.timer = null;
  state.native = null;
}

/** End a subscription: with `failure`, the oldest pending (or else the next) `next()` rejects once. */
function subscriptionFinish(state, native, failure) {
  if (state.done) return;
  state.done = true;
  const waiters = state.waiters.splice(0);
  if (failure) {
    if (waiters.length) waiters.shift().reject(failure.error);
    else state.failure = failure;
  }
  for (const waiter of waiters) waiter.resolve(DONE);
  subscriptionIdle(state);
  if (state.cleanup) state.cleanup();
  state.cleanup = null;
  if (native) {
    try {
      native.close();
    } catch {
      // Closing is best effort; the finalizer closes it again.
    }
  }
}

/** The native wake-up: hand every answer that arrived to the `next()` that asked for it. */
function subscriptionDrain(state) {
  const native = state.native;
  if (!native) return;
  while (state.waiters.length) {
    let answer;
    try {
      answer = native.take();
    } catch (error) {
      subscriptionFinish(state, native, { error: convert(error) });
      return;
    }
    if (answer == null) return;
    const json = answer.json;
    if (json == null) {
      subscriptionFinish(state, native);
      return;
    }
    let event;
    try {
      event = JSON.parse(json);
      const frame = answer.frame();
      if (frame) event.screenshot = new Screenshot(frame, state.computer);
    } catch (error) {
      subscriptionFinish(state, native, { error: convert(error) });
      return;
    }
    state.waiters.shift().resolve({ value: event, done: false });
  }
  subscriptionIdle(state);
}

/**
 * Events pushed by a daemon, as an async iterator. See {@link Computer.subscribe}.
 */
class Subscription {
  #native = null;
  #state;

  /** @internal */
  constructor(computer, nativeComputer, request, signal) {
    const state = subscriptionState(computer);
    this.#state = state;
    if (signal !== undefined && signal.aborted) {
      // Nothing is opened; the first next() reports why.
      state.done = true;
      state.failure = { error: abortReason(signal) };
      return;
    }
    const nativeSubscription = sync(() =>
      nativeComputer.subscribe(strictJson(request, 'subscribe request'), () => {
        try {
          subscriptionDrain(state);
        } catch {
          // Nothing may escape into the native caller.
        }
      }),
    );
    this.#native = nativeSubscription;
    if (signal !== undefined) {
      const weak = new WeakRef(nativeSubscription);
      const onabort = () => subscriptionFinish(state, weak.deref(), { error: abortReason(signal) });
      signal.addEventListener('abort', onabort, { once: true });
      // Nothing reachable from `state` may point back at this object (see above), so the
      // registration is cancelled through a token of its own.
      const registration = {};
      state.cleanup = () => {
        signal.removeEventListener('abort', onabort);
        SUBSCRIPTION_SIGNALS.unregister(registration);
      };
      SUBSCRIPTION_SIGNALS.register(this, { signal, onabort }, registration);
    }
  }

  next() {
    const state = this.#state;
    if (state.failure) {
      const { error } = state.failure;
      state.failure = null;
      return Promise.reject(error);
    }
    if (state.done) return Promise.resolve(DONE);
    return new Promise((resolve, reject) => {
      state.waiters.push({ resolve, reject });
      state.native = this.#native;
      // A pending next() is the one thing about a subscription that keeps the process alive.
      if (state.timer === null) state.timer = setInterval(noop, 0x7fffffff);
      let asked = false;
      try {
        asked = this.#native.request();
      } catch {
        // Treated as closed.
      }
      if (!asked) subscriptionFinish(state, this.#native);
    });
  }

  return() {
    this.close();
    return Promise.resolve(DONE);
  }

  close() {
    this.#state.failure = null;
    if (this.#state.done) return;
    subscriptionFinish(this.#state, this.#native);
  }

  get closed() {
    return this.#state.done;
  }

  [Symbol.asyncIterator]() {
    return this;
  }

  get [Symbol.toStringTag]() {
    return 'Subscription';
  }
}

// Node.js 18.17 has no Symbol.asyncDispose.
if (typeof Symbol.asyncDispose === 'symbol') {
  Object.defineProperty(Subscription.prototype, Symbol.asyncDispose, {
    value() {
      return this.return().then(noop);
    },
    writable: true,
    configurable: true,
  });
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

  setKillSwitch(engaged, reason) {
    sync(() => this.#daemon.setKillSwitch(engaged === true, reason == null ? undefined : String(reason)));
  }

  notify(topic) {
    sync(() => this.#daemon.notify(topic));
  }
}

// Node.js 18.17 has no Symbol.asyncDispose; defining the method in the class body there would
// create one that is literally named "undefined".
if (typeof Symbol.asyncDispose === 'symbol') {
  Object.defineProperty(Daemon.prototype, Symbol.asyncDispose, {
    value() {
      return this.stop();
    },
    writable: true,
    configurable: true,
  });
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

  setTree(tree) {
    sync(() => this.#n.mockSetTree(strictJson(tree, 'tree')));
  }

  setText(regions) {
    sync(() => this.#n.mockSetText(strictJson(regions, 'text regions')));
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
  #act(options, prepare, onAbort) {
    return run(
      () => {
        const signal = signalOf(options);
        const go = prepare();
        const turn = this.#tail.then(() => {
          if (signal !== undefined && signal.aborted) throw abortReason(signal);
          return go();
        });
        this.#tail = turn.then(noop, noop);
        return turn;
      },
      options,
      onAbort,
    );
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

  #keyEvent(key, options, down) {
    if (options?.modifiers == null) return this.#perform(options, () => ({ type: down ? 'key_down' : 'key_up', key }));
    return this.#act(options, () => {
      const modifiers = modifierString(options.modifiers);
      return () => this.#n.keyEvent(key, modifiers, down);
    });
  }

  async keyDown(key, options) {
    return this.#keyEvent(key, options, true);
  }

  async keyUp(key, options) {
    return this.#keyEvent(key, options, false);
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
    const observation = observationOf(this, result);
    this.#observation = observation;
    return observation;
  }

  observer(options) {
    const nativeObserver = sync(() => this.#n.observer(optionsJson(options, 'observe options')));
    return new Observer(nativeObserver, {
      computer: this,
      seen: (observation) => {
        this.#observation = observation;
      },
    });
  }

  // --- Waiting, and acting in one call -------------------------------------------------------

  #settled(report) {
    const frame = report.frame();
    return { ...JSON.parse(report.json), screenshot: frame ? new Screenshot(frame, this) : null };
  }

  async settle(options) {
    const [token, onAbort] = cancellation(options);
    return this.#settled(await run(() => this.#n.settle(optionsJson(options, 'settle options'), token), options, onAbort));
  }

  async actAndSettle(actions, options) {
    const [token, onAbort] = cancellation(options);
    const report = await this.#act(
      options,
      () => {
        const [actionsText, optionsText] = [actionsJson(actions), optionsJson(options, 'settle options')];
        return () => this.#n.actAndSettle(actionsText, optionsText, token);
      },
      onAbort,
    );
    return this.#settled(report);
  }

  async waitFor(condition, options) {
    const [token, onAbort] = cancellation(options);
    const json = await run(
      () => {
        if (condition == null || typeof condition !== 'object' || Array.isArray(condition)) {
          throw new InvalidArgumentError('invalid argument: condition must be an object with a type');
        }
        return this.#n.waitFor(strictJson(condition, 'condition'), optionsJson(options, 'wait options'), token);
      },
      options,
      onAbort,
    );
    return JSON.parse(json);
  }

  async waitForElement(selector, options) {
    const { state, value, signal, ...wait } = bag(options) ?? {};
    const matcher = typeof selector === 'string' ? { selector } : selector;
    if (matcher == null || typeof matcher !== 'object') {
      throw new InvalidArgumentError('invalid argument: expected a selector string or an element matcher');
    }
    const waited = await this.waitFor({ ...matcher, type: 'element', state, value }, { ...wait, signal });
    return waited.value ? new UIElement(this, waited.value) : null;
  }

  async step(actions, options) {
    // `step(actions, options)`, or `step(request)` with the actions inside the request.
    const request = Array.isArray(actions) || actions == null ? { ...bag(options), actions: actions ?? [] } : actions;
    if (typeof request !== 'object') {
      throw new InvalidArgumentError('invalid argument: step takes an array of actions and options, or one request object');
    }
    const [token, onAbort] = cancellation(request);
    let internals;
    let epoch;
    const report = await this.#act(
      request,
      () => {
        const wire = withoutSignal(request, 'step request');
        const observer = request.observer;
        if (observer != null) {
          internals = OBSERVERS.get(observer);
          if (!internals || internals.host.computer !== this) {
            throw new InvalidArgumentError('invalid argument: observer must come from this computer\'s observer()');
          }
          epoch = internals.epoch();
        }
        const text = strictJson(wire, 'step request');
        return () => this.#n.step(text, internals?.native, token);
      },
      onAbort,
    );
    const result = this.#settled(report);
    const made = report.observation();
    if (made) {
      const observation = observationOf(this, made);
      if (internals) result.observation = internals.record(epoch, result.observation, observation);
      else {
        this.#observation = observation;
        result.observation = { ...result.observation, observation };
      }
    }
    return result;
  }

  // --- Daemon events -------------------------------------------------------------------------

  subscribe(topics, options) {
    return new Subscription(this, this.#n, topics, signalOf(options));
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
  Observer,
  Subscription,
  Daemon,
  FIT_PRESETS,
  fitSize,
  defaultSocketPath,
  ...errors,
  ...adapters,
};
delete module.exports.convert;
