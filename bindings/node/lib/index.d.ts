/**
 * Fast native computer use for macOS.
 *
 * Coordinates are global logical **points**, origin at the top-left of the main display, y down.
 * Pixels only appear inside a {@link Screenshot}.
 *
 * Asynchronous methods run the native call on the libuv thread pool and never block the event
 * loop. `*Sync` variants run on the calling thread; they exist for calls that normally finish
 * in well under a millisecond.
 */

/// <reference types="node" />

export * from './adapters';

// --- Geometry ------------------------------------------------------------------------------------

export interface Point {
  x: number;
  y: number;
}

export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

// --- Cancellation --------------------------------------------------------------------------------

/**
 * Accepted by every promise-returning call, either as its own trailing argument or as part of
 * the call's options bag.
 *
 * - A signal that is **already aborted** rejects the call with `signal.reason` (an `AbortError`
 *   `DOMException` unless you chose another reason) and nothing is sent to the machine.
 * - A signal that aborts **while the call is pending** rejects the promise at once with
 *   `signal.reason`. For an *action* (input, element actions, app control) that was still
 *   waiting behind earlier actions of the same {@link Computer}, this guarantees it never
 *   runs. For an action or a read that had already been handed to the native layer, the work
 *   cannot be recalled: it runs to completion and its outcome is discarded, so the action
 *   **may have happened**. Actions issued afterwards still wait for it to finish.
 * - No listener stays behind on the signal, so one signal can be reused for any number of calls.
 */
export interface CallOptions {
  signal?: AbortSignal;
}

// --- Errors --------------------------------------------------------------------------------------

/** The stable, machine-readable error codes. */
export type ErrorCode =
  | 'permission_denied'
  | 'not_found'
  | 'timeout'
  | 'unsupported'
  | 'invalid_argument'
  | 'stale_element'
  | 'blocked'
  | 'cancelled'
  | 'platform'
  | 'io'
  | 'ambiguous'
  | 'internal'
  | 'other';

export type Permission = 'screen_recording' | 'accessibility' | 'input_monitoring' | 'automation';

/** Base class of every error raised by the toolkit. Switch on `.code`, not on the message. */
export class ComputerUseError extends Error {
  readonly code: ErrorCode;
  constructor(message: string, code?: ErrorCode, details?: Record<string, unknown>);
}

/** A macOS privacy permission is missing. Grant it in System Settings > Privacy & Security. */
export class PermissionDeniedError extends ComputerUseError {
  static readonly code: 'permission_denied';
  readonly code: 'permission_denied';
  readonly permission: Permission;
  constructor(message: string, details?: Record<string, unknown>);
}
export class NotFoundError extends ComputerUseError {
  static readonly code: 'not_found';
  readonly code: 'not_found';
  constructor(message: string, details?: Record<string, unknown>);
}
export class TimeoutError extends ComputerUseError {
  static readonly code: 'timeout';
  readonly code: 'timeout';
  /** How long the operation waited. */
  readonly timeoutMs: number;
  constructor(message: string, details?: Record<string, unknown>);
}
export class UnsupportedError extends ComputerUseError {
  static readonly code: 'unsupported';
  readonly code: 'unsupported';
  constructor(message: string, details?: Record<string, unknown>);
}
/** A bad argument, including values of the wrong JavaScript type and malformed selectors. */
export class InvalidArgumentError extends ComputerUseError {
  static readonly code: 'invalid_argument';
  readonly code: 'invalid_argument';
  constructor(message: string, details?: Record<string, unknown>);
}
/** The element handle no longer refers to a live UI element; look it up again. */
export class StaleElementError extends ComputerUseError {
  static readonly code: 'stale_element';
  readonly code: 'stale_element';
  constructor(message: string, details?: Record<string, unknown>);
}
/** A safety policy (or an unacknowledged provider safety check) refused the action. */
export class BlockedError extends ComputerUseError {
  static readonly code: 'blocked';
  readonly code: 'blocked';
  constructor(message: string, details?: Record<string, unknown>);
}
export class CancelledError extends ComputerUseError {
  static readonly code: 'cancelled';
  readonly code: 'cancelled';
  constructor(message: string, details?: Record<string, unknown>);
}
export class PlatformError extends ComputerUseError {
  static readonly code: 'platform';
  readonly code: 'platform';
  /** The native status code (an `AXError`, `CGError`, `OSStatus`, ...). */
  readonly platformCode: number;
  constructor(message: string, details?: Record<string, unknown>);
}
export class IoError extends ComputerUseError {
  static readonly code: 'io';
  readonly code: 'io';
  constructor(message: string, details?: Record<string, unknown>);
}
/** A selector that had to match exactly one element matched several. */
export class AmbiguousError extends ComputerUseError {
  static readonly code: 'ambiguous';
  readonly code: 'ambiguous';
  /** Number of matches. */
  readonly count: number;
  constructor(message: string, details?: Record<string, unknown>);
}

/**
 * A bug in the native layer that was contained instead of crashing the process: a Rust panic,
 * or an N-API call that failed unexpectedly. The computer and other objects stay usable.
 * Please report it.
 */
export class InternalError extends ComputerUseError {
  static readonly code: 'internal';
  readonly code: 'internal';
  constructor(message: string, details?: Record<string, unknown>);
}

// --- Screenshots ---------------------------------------------------------------------------------

/** Size limits applied before encoding. Unset limits do not apply; images are never enlarged. */
export interface Fit {
  /** Neither dimension may exceed this many pixels. */
  maxLongEdge?: number;
  /** The shorter dimension may not exceed this many pixels. */
  maxShortEdge?: number;
  /** `width * height` may not exceed this. */
  maxPixels?: number;
  /** Cap on pixels per point; `1` undoes Retina scaling so image coordinates equal point offsets. */
  maxPixelsPerPoint?: number;
}

export type FitPreset = 'claude' | 'claude-high-res' | 'openai' | 'points';

/** The limits behind each {@link FitPreset}. */
export const FIT_PRESETS: Readonly<Record<FitPreset, Readonly<Fit>>>;

/** The size `fit` shrinks a `width` x `height` pixel image to (aspect ratio preserved). */
export function fitSize(
  width: number,
  height: number,
  pixelsPerPoint?: number,
  fit?: Fit | FitPreset,
): { width: number; height: number };

export type ImageFormat = 'png' | 'jpeg' | 'qoi' | 'webp';

export interface EncodeOptions extends CallOptions {
  /** Default `png`. `qoi` is the cheapest to produce; `webp` is lossless and the smallest. */
  format?: ImageFormat;
  /** JPEG quality, 1-100 (default 80). */
  quality?: number;
  /** Shrink before encoding, e.g. to a model's vision budget. */
  fit?: Fit | FitPreset;
  /** Shorthand for `fit: { maxLongEdge }`. */
  maxDimension?: number;
}

export interface EncodedImage {
  data: Buffer;
  /** Width after any `fit`. */
  width: number;
  /** Height after any `fit`. */
  height: number;
  mimeType: string;
}

export interface CaptureOptions extends CallOptions {
  /** Capture this display instead of the main one. */
  display?: number;
  /** Capture one window by id. */
  window?: number;
  /** Capture a region in global points. `display`, `window` and `region` are exclusive. */
  region?: Rect;
  /** Downscale at capture time so neither dimension exceeds this many pixels. */
  maxDimension?: number;
  showCursor?: boolean;
  /** Accept a cached frame no older than this many milliseconds (0 forces a fresh capture). */
  maxAgeMs?: number;
}

/** A captured frame. The pixels stay in native memory and are shared, not copied. */
export class Screenshot {
  private constructor();
  /** Width in pixels. */
  readonly width: number;
  /** Height in pixels. */
  readonly height: number;
  /** Bytes per row of {@link pixels}; may exceed `width * 4` because of row padding. */
  readonly stride: number;
  /** Byte order of {@link pixels}. macOS captures are `bgra8`. */
  readonly format: 'bgra8' | 'rgba8';
  /** The region of the global point space this frame covers. */
  readonly bounds: Rect;
  /** Pixels per point (2 on Retina displays). */
  readonly scale: number;
  /** Capture counter; equal values mean the same frame. */
  readonly sequence: number;
  readonly capturedAt: Date;
  /**
   * The raw pixels as a `Buffer` that aliases the native allocation: no copy is made, and
   * repeated reads return the same object. Row `y` starts at byte `y * stride`; the Buffer is
   * normally `stride * height` bytes, but the last row may stop after its `width * 4` pixel
   * bytes, so do not read padding.
   *
   * The memory is shared with the capture backend, with other screenshots of the same frame
   * (including ones held by other `Computer` objects, by a cache, or by code diffing frames)
   * and with encoders running on other threads. JavaScript cannot be given a read-only
   * Buffer, so nothing stops a write, but **a write corrupts every one of those readers**:
   * treat it as read-only. Use {@link rgba} or `Buffer.from(shot.pixels)` for pixels you can
   * modify.
   *
   * The Buffer keeps the frame's memory alive on its own, after the `Screenshot` and the
   * `Computer` are gone. It is a copy rather than a view when zero-copy is impossible: in
   * runtimes that forbid external buffers (Electron), in a second thread (`worker_threads`)
   * while another thread holds the view of the same frame, and after the view's `ArrayBuffer`
   * was detached. External buffers cannot be transferred to another thread.
   */
  readonly pixels: Buffer;
  /** A tightly packed RGBA copy (`width * height * 4` bytes) that is safe to mutate. */
  rgba(): Buffer;
  /** The pixel at (`x`, `y`) as `[r, g, b, a]`, whatever the stored format. */
  pixelAt(x: number, y: number): [number, number, number, number];
  /** Map a pixel coordinate in this frame to a global point. */
  toPoint(px: number, py: number): Point;
  /** Map a global point to a pixel coordinate in this frame (may be out of range). */
  toPixel(point: Point): Point;
  /** Encode off the event loop (the encoder itself is multi-threaded). */
  encode(options?: EncodeOptions): Promise<EncodedImage>;
  encodeSync(options?: EncodeOptions): EncodedImage;
  png(options?: Omit<EncodeOptions, 'format' | 'quality'>): Promise<Buffer>;
  pngSync(options?: Omit<EncodeOptions, 'format' | 'quality'>): Buffer;
  /** Pass a number for just the quality. */
  jpeg(options?: number | Omit<EncodeOptions, 'format'>, call?: CallOptions): Promise<Buffer>;
  jpegSync(options?: number | Omit<EncodeOptions, 'format'>): Buffer;
  /** Recognize the text in this frame. */
  ocr(options?: CallOptions): Promise<TextRegion[]>;
}

// --- Input ---------------------------------------------------------------------------------------

/** `back` and `forward` are extra buttons 3 and 4; a number selects any button by index. */
export type MouseButton = 'left' | 'right' | 'middle' | 'back' | 'forward' | number;

export type ModifierName = 'cmd' | 'shift' | 'alt' | 'ctrl' | 'fn';

/** Modifier names, as a list or `+`-joined (`"cmd+shift"`). Aliases such as `super`, `option` and `control` work. */
export type ModifiersInput = string | readonly (ModifierName | (string & {}))[];

export interface ClickOptions extends CallOptions {
  button?: MouseButton;
  /** 1 = single (default), 2 = double, 3 = triple. */
  count?: number;
  /** Modifiers held during the click. */
  modifiers?: ModifiersInput;
}

export interface DragOptions extends CallOptions {
  button?: MouseButton;
  /** Total time to spend moving; 0 (default) is as fast as possible. */
  durationMs?: number;
}

export interface MouseButtonOptions extends CallOptions {
  /** Where to press or release; the current cursor position when omitted. */
  at?: Point;
  button?: MouseButton;
}

/** State of the modifier keys on a recorded event; absent flags are false. */
export interface Modifiers {
  cmd?: boolean;
  shift?: boolean;
  alt?: boolean;
  ctrl?: boolean;
  fn?: boolean;
}

type WireButton = 'left' | 'right' | 'middle' | { other: number };

/**
 * The provider-neutral action vocabulary, for {@link Computer.perform}. Element actions go
 * through accessibility; the rest is synthetic input.
 */
export type Action =
  | { type: 'mouse_move'; to: Point }
  | { type: 'click'; at?: Point; button?: WireButton; count?: number; modifiers?: Modifiers }
  | { type: 'mouse_down'; at?: Point; button?: WireButton }
  | { type: 'mouse_up'; at?: Point; button?: WireButton }
  | { type: 'drag'; path: Point[]; button?: WireButton; durationMs?: number }
  | { type: 'scroll'; at?: Point; dx?: number; dy?: number }
  | { type: 'type_text'; text: string }
  | { type: 'key'; chord: string }
  | { type: 'key_down'; key: string }
  | { type: 'key_up'; key: string }
  | { type: 'wait'; ms: number }
  | { type: 'press'; element: string; action?: string }
  | { type: 'set_value'; element: string; value: string }
  | { type: 'focus'; element: string };

// --- Accessibility -------------------------------------------------------------------------------

/** One node of the accessibility tree. */
export interface ElementData {
  /** Opaque handle for element actions; valid until the UI changes underneath it. */
  id: string | null;
  /** Accessibility role, e.g. `AXButton`. */
  role: string;
  subrole?: string;
  title?: string;
  value?: string;
  description?: string;
  /** Developer-assigned identifier (`AXIdentifier`), the most stable thing to select on. */
  identifier?: string;
  /** Frame in global points. */
  frame?: Rect;
  enabled: boolean;
  focused: boolean;
  selected: boolean;
  /** Supported accessibility actions, e.g. `AXPress`. */
  actions?: string[];
  children?: ElementData[];
}

export interface Tree {
  pid: number;
  appName: string;
  root: ElementData;
  /** True when a depth, node or time limit cut the walk short. */
  truncated: boolean;
}

export interface TreeOptions extends CallOptions {
  /** Read this application instead of the frontmost one. */
  pid?: number;
  /** Read one window by id. `pid` and `window` are exclusive. */
  window?: number;
  maxDepth?: number;
  maxNodes?: number;
  /** Skip elements entirely outside their window or the screen (default true). */
  visibleOnly?: boolean;
  /** Return a partial tree after this long (0 = no limit). */
  timeoutMs?: number;
}

/** Anything that names an element: its id, or an object carrying one. */
export type ElementTarget = string | { readonly id: string | null };

/** An element found on screen, with the actions that can be taken on it. */
export class UIElement implements Omit<ElementData, 'children'> {
  private constructor();
  readonly id: string | null;
  readonly role: string;
  readonly subrole?: string;
  readonly title?: string;
  readonly value?: string;
  readonly description?: string;
  readonly identifier?: string;
  readonly frame?: Rect;
  readonly enabled: boolean;
  readonly focused: boolean;
  readonly selected: boolean;
  readonly actions: string[];
  /** Child indices from the tree root to this element (present on `find*` results). */
  readonly path?: number[];
  /** Match confidence in 0..=1 (present on `findBest` results). */
  readonly score?: number;
  /** Title, description or value: whatever names the element. */
  readonly label: string | null;
  /** Centre of the frame, or null when the element has none. */
  readonly center: Point | null;
  /** Click the centre of the element with the mouse. */
  click(options?: ClickOptions): Promise<void>;
  /** Perform an accessibility action (default `AXPress`) without moving the mouse. */
  press(action?: string, options?: CallOptions): Promise<void>;
  press(options: CallOptions): Promise<void>;
  /** Set the element's value through accessibility. */
  setValue(value: string, options?: CallOptions): Promise<void>;
  /** Give the element keyboard focus. */
  focus(options?: CallOptions): Promise<void>;
  /** Re-read the element. Rejects with {@link StaleElementError} when it is gone. */
  refresh(options?: CallOptions): Promise<UIElement>;
}

// --- Observations --------------------------------------------------------------------------------

export type ObserveFormat = 'outline' | 'compact' | 'markdown' | 'json' | 'html';

export interface ObserveOptions extends CallOptions {
  /** How to render {@link Observation.text} (default `outline`). */
  format?: ObserveFormat;
  /** How aggressively to prune the tree (default `balanced`). */
  profile?: 'minimal' | 'balanced' | 'full';
  /** When to run OCR; `auto` (default) only when the accessibility tree is missing or poor. */
  ocr?: 'off' | 'auto' | 'always';
  /** Also capture a screenshot, returned as {@link Observation.screenshot}. */
  screenshot?: boolean;
  /** Append coordinates to each rendered mark. */
  coords?: 'none' | 'point' | 'frame';
  /** Keep at most this many marks in the text. */
  maxElements?: number;
  /** Keep the text under roughly this many tokens. */
  tokenBudget?: number;
  /** Keep the pruned accessibility tree as {@link Observation.tree}. */
  includeTree?: boolean;
  tree?: TreeOptions;
}

/** One actionable element of an observation. */
export interface Mark {
  /** The number shown in the text, for {@link Computer.clickMark}. */
  index: number;
  /** Element kind in snake_case, e.g. `button`, `text_field`. */
  kind: string;
  /** Short role name as rendered, e.g. `button`, `textfield`. */
  role: string;
  label?: string;
  value?: string;
  states?: { disabled?: boolean; focused?: boolean; selected?: boolean; checked?: boolean; expanded?: boolean };
  interaction: string;
  frame?: Rect;
  /** Where a click would land: the centre of the visible part of the frame. */
  point?: Point;
  id?: string;
  identifier?: string;
  /** Can be pressed through accessibility, without moving the mouse. */
  pressable?: boolean;
  /** `ax`, `ocr`, or `ax_ocr` (an accessibility element labelled from OCR). */
  source: 'ax' | 'ocr' | 'ax_ocr';
  confidence?: number;
  node?: number;
  weak?: boolean;
  /** What "click this" means for the mark, or null when it cannot be acted on. */
  action: Action | null;
}

export interface WindowSummary {
  id: number;
  app: string;
  title: string;
  bounds: Rect;
  frontmost: boolean;
}

/** An LLM-ready snapshot of the screen. Never fails as a whole: see {@link notes}. */
export class Observation {
  private constructor();
  /**
   * The rendering to show a model: a short header (app, windows, focus, notes) followed by the
   * elements in the requested format. Marks appear as `[n]` in the outline formats.
   */
  readonly text: string;
  /** Estimated tokens of {@link text}. */
  readonly tokens: number;
  readonly marksShown: number;
  /** Items left out of the text by `maxElements` / `tokenBudget`. */
  readonly omitted: number;
  readonly marks: Mark[];
  readonly app: { pid: number; name: string; bundleId?: string } | null;
  readonly windows: WindowSummary[];
  readonly focused: { role: string; label?: string; value?: string; mark?: number } | null;
  /** The pruned tree, when `includeTree` was set. */
  readonly tree: ElementData | null;
  /** Why parts are missing (permissions, errors) and other caveats. */
  readonly notes: string[];
  /** Wall time per stage in microseconds. */
  readonly timings: Record<string, number>;
  readonly stats: Record<string, unknown>;
  /** The screenshot taken while observing, if one was requested or needed for OCR. */
  readonly screenshot: Screenshot | null;
  mark(index: number): Mark | null;
  /** Act on a mark: an accessibility press when possible, otherwise a click at its point. */
  click(index: number, options?: CallOptions): Promise<void>;
  /** Same as {@link text}. */
  toString(): string;
}

// --- Applications, windows, displays, text -------------------------------------------------------

export interface AppInfo {
  pid: number;
  name: string;
  bundleId?: string;
  path?: string;
  active: boolean;
  hidden: boolean;
}

export interface WindowInfo {
  id: number;
  pid: number;
  appName: string;
  title: string;
  bounds: Rect;
  /** Window layer; 0 is the normal application layer. */
  layer: number;
  onScreen: boolean;
}

export interface DisplayInfo {
  id: number;
  bounds: Rect;
  /** Pixels per point. */
  scale: number;
  isMain: boolean;
  name?: string;
}

/** A run of text found on screen by OCR. */
export interface TextRegion {
  text: string;
  /** Bounds in global points. */
  bounds: Rect;
  /** 0..=1 */
  confidence: number;
}

export interface TextMatch extends TextRegion {
  /** Centre of `bounds`: where to click. */
  center: Point;
}

export interface FindTextOptions extends CallOptions {
  /** Match the whole region text instead of a substring. */
  exact?: boolean;
  caseSensitive?: boolean;
  /** Search this screenshot instead of capturing a new one. */
  screenshot?: Screenshot;
  /** What to capture when no screenshot is given. */
  capture?: CaptureOptions;
}

export interface Permissions {
  accessibility: boolean;
  /** `null` when it cannot be known without capturing (a daemon-connected computer). */
  screenRecording: boolean | null;
}

// --- Mock and daemon -----------------------------------------------------------------------------

/** A low-level input call recorded by a mock computer. */
export type MockEvent =
  | { type: 'mouse_move'; x: number; y: number }
  | { type: 'mouse_down' | 'mouse_up'; x: number; y: number; button: WireButton; clickCount: number; modifiers: Modifiers }
  | { type: 'mouse_drag'; x: number; y: number; button: WireButton }
  | { type: 'scroll'; x: number | null; y: number | null; dx: number; dy: number }
  | { type: 'key_down' | 'key_up'; key: string; modifiers: Modifiers }
  | { type: 'type_text'; text: string }
  | { type: 'element_action'; element: string; action: string }
  | { type: 'set_value'; element: string; value: string }
  | { type: 'focus'; element: string }
  | { type: 'launch'; app: string }
  | { type: 'activate' | 'quit'; pid: number }
  | { type: 'focus_window'; window: number }
  | { type: 'open'; target: string };

type CanonicalModifiers = Modifiers;
type CanonicalClick = { at: Point; button: WireButton; click_count: number; modifiers: CanonicalModifiers };

/**
 * A recorded input call in the toolkit's canonical (serde) form, identical across the Rust,
 * C, Python and Node surfaces: `{ event, data }`, snake_case throughout.
 */
export type CanonicalMockEvent =
  | { event: 'mouse_move'; data: Point }
  | { event: 'mouse_down' | 'mouse_up'; data: CanonicalClick }
  | { event: 'mouse_drag'; data: { to: Point; button: WireButton } }
  | { event: 'scroll'; data: { at: Point | null; dx: number; dy: number } }
  | { event: 'key_down' | 'key_up'; data: { key: string; modifiers: CanonicalModifiers } }
  | { event: 'type_text'; data: string }
  | { event: 'element_action'; data: { id: string; action: string } }
  | { event: 'set_value'; data: { id: string; value: string } }
  | { event: 'focus'; data: string }
  | { event: 'launch' | 'open'; data: string }
  | { event: 'activate' | 'quit' | 'focus_window'; data: number };

/** Inspection hooks of {@link Computer.mock}. */
export interface MockControls {
  /** Everything recorded so far, oldest first. */
  events(): MockEvent[];
  /** Like {@link events}, and clears the log. */
  takeEvents(): MockEvent[];
  /**
   * The same log in the toolkit's canonical form (see {@link CanonicalMockEvent}), oldest
   * first. `take: true` also clears the log.
   */
  canonicalEvents(options?: { take?: boolean }): CanonicalMockEvent[];
  /** Forget everything recorded so far. */
  clearEvents(): void;
  /** How many times `releaseAll()` has run; release calls are not part of the event log. */
  releaseAllCount(): number;
  /** Simulate granting or revoking the Accessibility permission. */
  setTrusted(trusted: boolean): void;
}

/** A daemon hosted by this process; see {@link Computer.serve}. */
export class Daemon {
  private constructor();
  /** The Unix socket other processes connect to. */
  readonly socketPath: string;
  /** Shut down gracefully; resolves once the daemon has stopped. Safe to call twice. */
  stop(options?: CallOptions): Promise<void>;
  [Symbol.asyncDispose](): Promise<void>;
}

/** Where a daemon listens, and {@link Computer.connect} looks, when no path is given. */
export function defaultSocketPath(): string;

// --- Computer ------------------------------------------------------------------------------------

/** A computer to observe and control. */
export class Computer {
  private constructor();

  /**
   * The real machine. Cheap, and never shows a permission prompt: missing permissions surface
   * later as {@link PermissionDeniedError} from the calls that need them.
   * @throws {UnsupportedError} off macOS.
   */
  static system(): Computer;
  /**
   * An in-memory fake for tests: one 1280x800 @2x display, one app with a window holding a
   * text field and an OK button. Input is recorded, not performed; see {@link Computer.mock}.
   */
  static mock(): Computer;
  /**
   * Connect to a running daemon over its Unix socket ({@link defaultSocketPath} when omitted).
   * The daemon holds the macOS permissions and warm caches; frames arrive via shared memory.
   */
  static connect(socketPath?: string): Computer;
  /** Connect to a daemon's token-protected TCP listener, e.g. `"127.0.0.1:7878"`. */
  static connectTcp(address: string, token: string): Computer;

  readonly kind: 'system' | 'mock' | 'daemon';
  /** Whether {@link ocr} is available. */
  readonly hasOcr: boolean;
  /** Present on mock computers only. */
  readonly mock?: MockControls;

  // Screen
  screenshot(options?: CaptureOptions): Promise<Screenshot>;
  screenshotSync(options?: CaptureOptions): Screenshot;
  displays(options?: CallOptions): Promise<DisplayInfo[]>;
  displaysSync(): DisplayInfo[];

  // Pointer. Omit the position to act at the current cursor location.
  //
  // Actions (everything that changes the machine: pointer, keyboard, element actions, app and
  // window control) run strictly in the order they were issued on this Computer, one at a
  // time, whether or not you await them. Reads (screenshot, tree, observe, find, ...) are not
  // part of that queue, and neither are the `*Sync` twins: await an action before reading its
  // effect, and do not mix `*Sync` input with pending asynchronous input.
  click(x: number, y: number, options?: ClickOptions): Promise<void>;
  click(at: Point, options?: ClickOptions): Promise<void>;
  click(options?: ClickOptions): Promise<void>;
  clickSync(x: number, y: number, options?: ClickOptions): void;
  clickSync(at: Point, options?: ClickOptions): void;
  clickSync(options?: ClickOptions): void;
  doubleClick(x: number, y: number, options?: ClickOptions): Promise<void>;
  doubleClick(at: Point, options?: ClickOptions): Promise<void>;
  doubleClick(options?: ClickOptions): Promise<void>;
  doubleClickSync(x: number, y: number, options?: ClickOptions): void;
  doubleClickSync(at: Point, options?: ClickOptions): void;
  doubleClickSync(options?: ClickOptions): void;
  rightClick(x: number, y: number, options?: ClickOptions): Promise<void>;
  rightClick(at: Point, options?: ClickOptions): Promise<void>;
  rightClick(options?: ClickOptions): Promise<void>;
  rightClickSync(x: number, y: number, options?: ClickOptions): void;
  rightClickSync(at: Point, options?: ClickOptions): void;
  rightClickSync(options?: ClickOptions): void;
  move(x: number, y: number, options?: CallOptions): Promise<void>;
  move(to: Point, options?: CallOptions): Promise<void>;
  moveSync(x: number, y: number): void;
  moveSync(to: Point): void;
  /** Press at `from`, move to `to`, release. The button is released even if a move fails. */
  drag(from: Point, to: Point, options?: DragOptions): Promise<void>;
  /** Press at the first point, move through the rest, release at the last. */
  drag(path: readonly Point[], options?: DragOptions): Promise<void>;
  /**
   * Scroll by a delta in points at `at` (or under the cursor). Positive `dy` reveals content
   * further down; positive `dx` reveals content further right.
   */
  scroll(dx: number, dy: number, at?: Point | null, options?: CallOptions): Promise<void>;
  scrollSync(dx: number, dy: number, at?: Point): void;
  mouseDown(options?: MouseButtonOptions): Promise<void>;
  mouseUp(options?: MouseButtonOptions): Promise<void>;
  cursorPosition(options?: CallOptions): Promise<Point>;
  cursorPositionSync(): Point;

  // Keyboard
  /** Type text as Unicode, independent of the keyboard layout. */
  type(text: string, options?: CallOptions): Promise<void>;
  typeSync(text: string): void;
  /**
   * Press and release a key or chord: `"Return"`, `"cmd+shift+a"`, `["cmd", "c"]`. Accepts the
   * spellings model tool schemas produce (`ctrl+c`, `super+space`, `Page_Down`).
   */
  key(chord: string | readonly string[], options?: CallOptions): Promise<void>;
  keySync(chord: string | readonly string[]): void;
  keyDown(key: string, options?: CallOptions): Promise<void>;
  keyUp(key: string, options?: CallOptions): Promise<void>;
  /** Release every key and button the input driver is holding. */
  releaseAll(options?: CallOptions): Promise<void>;

  /** Run any {@link Action}. */
  perform(action: Action, options?: CallOptions): Promise<void>;
  performSync(action: Action): void;

  // Accessibility
  /** The accessibility tree of the frontmost application (or of `pid` / `window`). */
  tree(options?: TreeOptions): Promise<Tree>;
  /** Prune, mark and render what is on screen into a few hundred tokens of text. */
  observe(options?: ObserveOptions): Promise<Observation>;
  /** The most recent {@link observe} result, which {@link clickMark} resolves against. */
  readonly lastObservation: Observation | null;
  /** Act on mark `index` of the most recent {@link observe} result. */
  clickMark(index: number, options?: CallOptions): Promise<void>;
  /**
   * Every element matching a selector such as `window[title~="mock"] button:enabled`, in
   * document order. The language is described in `crates/cu-query/SELECTORS.md`.
   * @throws {InvalidArgumentError} on a malformed selector.
   */
  find(selector: string, options?: TreeOptions): Promise<UIElement[]>;
  /** The first match, or null. */
  findFirst(selector: string, options?: TreeOptions): Promise<UIElement | null>;
  /**
   * Exactly one match.
   * @throws {NotFoundError} when nothing matches, {@link AmbiguousError} when several do.
   */
  findOne(selector: string, options?: TreeOptions): Promise<UIElement>;
  /** Rank elements against a loose description such as `"ok button"`, best first (default 5). */
  findBest(query: string, options?: TreeOptions & { limit?: number }): Promise<UIElement[]>;
  /** The deepest element at a point. */
  elementAt(x: number, y: number, options?: CallOptions): Promise<UIElement>;
  elementAt(at: Point, options?: CallOptions): Promise<UIElement>;
  /** The element with keyboard focus. */
  focusedElement(options?: CallOptions): Promise<UIElement>;
  /** Re-read one element by handle. */
  element(target: ElementTarget, options?: CallOptions): Promise<UIElement>;
  /** Perform an accessibility action (default `AXPress`) without moving the mouse. */
  press(target: ElementTarget, action?: string, options?: CallOptions): Promise<void>;
  press(target: ElementTarget, options: CallOptions): Promise<void>;
  setValue(target: ElementTarget, value: string, options?: CallOptions): Promise<void>;
  focus(target: ElementTarget, options?: CallOptions): Promise<void>;

  // Text recognition
  /** Recognize text in a screenshot, or in a fresh capture. */
  ocr(source?: Screenshot | CaptureOptions, options?: CallOptions): Promise<TextRegion[]>;
  /** OCR regions containing `query` (case-insensitive substring by default). */
  findText(query: string, options?: FindTextOptions): Promise<TextMatch[]>;

  // Applications and windows
  apps(options?: CallOptions): Promise<AppInfo[]>;
  appsSync(): AppInfo[];
  frontmostApp(options?: CallOptions): Promise<AppInfo>;
  /** All windows, front to back. */
  windows(options?: CallOptions): Promise<WindowInfo[]>;
  windowsSync(): WindowInfo[];
  /** Launch (or activate, if running) by bundle id, name or path; resolves to the pid. */
  launch(app: string, options?: CallOptions): Promise<number>;
  /** Bring an application to the front by pid, or by bundle id / name / path. */
  activate(app: number | string, options?: CallOptions): Promise<void>;
  quit(pid: number, options?: CallOptions): Promise<void>;
  hide(pid: number, options?: CallOptions): Promise<void>;
  unhide(pid: number, options?: CallOptions): Promise<void>;
  /** Raise a window and make it key. */
  focusWindow(window: number | { readonly id: number }, options?: CallOptions): Promise<void>;
  /** Open a URL or file path with its default handler. */
  open(target: string, options?: CallOptions): Promise<void>;

  // Permissions and daemon
  /** Which privacy permissions the backend holds. Never prompts. */
  permissions(options?: CallOptions): Promise<Permissions>;
  permissionsSync(): Permissions;
  /** Serve this computer to other processes over a Unix socket. */
  serve(socketPath?: string): Daemon;
}
