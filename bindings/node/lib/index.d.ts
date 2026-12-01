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
 * - The waiting calls ({@link Computer.settle}, {@link Computer.actAndSettle},
 *   {@link Computer.waitFor}, {@link Computer.step}, {@link Observer.observe}) go further: an
 *   abort **cancels the native work** within milliseconds, so the thread it ran on is free
 *   again. Input that a cancelled `actAndSettle` or `step` had already performed stays
 *   performed.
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
  /**
   * A copy of this screenshot with a set-of-marks overlay: an outline and a numbered tag per
   * mark, so a model can say "click 12" about the picture. Pass an {@link Observation} (or an
   * {@link ObserverTurn}) to draw its marks, or your own `{ rect, label }` boxes in global
   * points. Outlines are clipped to the frame; this screenshot is not modified. Runs off the
   * event loop.
   * @throws {InvalidArgumentError} on malformed marks or style, or an empty frame.
   */
  annotate(marks: Observation | ObserverTurn | readonly AnnotationMark[], style?: AnnotateStyle & CallOptions, options?: CallOptions): Promise<Screenshot>;
  annotateSync(marks: Observation | ObserverTurn | readonly AnnotationMark[], style?: AnnotateStyle): Screenshot;
  /**
   * What changed between this screenshot and `other` (same size and format required), tile
   * by tile. Runs off the event loop.
   * @throws {InvalidArgumentError} when the two differ in size or format.
   */
  diff(other: Screenshot, options?: DiffOptions & CallOptions): Promise<FrameDiff>;
  diffSync(other: Screenshot, options?: DiffOptions): FrameDiff;
  /**
   * A 64-bit hash of the pixels (size, format and every visible byte; row padding and
   * metadata do not count) as 16 lowercase hex digits. Equal screenshots hash equal, across
   * processes and across the Rust, C, Python and Node surfaces. Not cryptographic.
   */
  contentHash(options?: CallOptions): Promise<string>;
  contentHashSync(): string;
}

/** One box of a set-of-marks overlay. */
export interface AnnotationMark {
  /** Where to draw, in global points. */
  rect: Rect;
  /** The tag text (at most 64 bytes). Defaults to `index`, then to the mark's position in the list. */
  label?: string | number;
  index?: number;
}

/** A colour as `"#rrggbb"`, `"#rrggbbaa"`, `[r, g, b]` or `[r, g, b, a]` (0-255). */
export type AnnotationColor = string | readonly [number, number, number] | readonly [number, number, number, number];

export interface AnnotateStyle {
  /** Outline thickness in points (at most 64). */
  thickness?: number;
  /** Tag text size, 1-16; chosen from the frame's scale when omitted. */
  fontScale?: number;
  /** Opacity of a fill inside each box, 0 (none, the default) to 255. */
  fillAlpha?: number;
  /** Colours cycled through the marks (1-256 of them). */
  palette?: readonly AnnotationColor[];
}

export interface DiffOptions {
  /** Tile edge in pixels, 1-4096 (default 32). */
  tile?: number;
  /** Per-channel difference that still counts as equal, 0-255 (default 0). */
  tolerance?: number;
  /** Report at most this many rectangles, 1-1024 (default 8). */
  maxRects?: number;
  /** How readily neighbouring changed areas are merged into one rectangle (default 0.25). */
  mergeSlack?: number;
}

/** A rectangle in the pixels of a screenshot. */
export interface PixelRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface FrameDiff {
  identical: boolean;
  /** Share of the tiles that changed, 0-1. */
  changedFraction: number;
  changedTiles: number;
  totalTiles: number;
  /** Where the change is, in pixels. */
  rects: PixelRect[];
  /** Bounding box of all change in pixels; null when identical. */
  bounding: PixelRect | null;
  /** {@link bounding} in global points (through the second screenshot's bounds); null when identical. */
  bounds: Rect | null;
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

export interface KeyOptions extends CallOptions {
  /**
   * Modifier flags on the key event itself, e.g. `a` with `['shift']` while Shift is held.
   * Without it the event carries no flags.
   */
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

// --- Waiting, stateful observation and steps -----------------------------------------------------
//
// The option objects in this section are the toolkit's own (the same ones the C and Python
// bindings take), spelled in camelCase here. snake_case keys (`quiet_ms`) are accepted as
// well. They are strict: a wrong type, a NaN, or (for settle, wait, condition, step, style
// and diff options) an unknown key is an InvalidArgumentError before anything happens.
// Render and observer options patch a larger settings object, where an unknown key is
// ignored. Durations are milliseconds; one day at most.

/** Capture options in the toolkit's wire shape, as the nested `capture` of other options. */
export interface WireCaptureOptions {
  /** What to capture (default the main display). */
  target?: 'main_display' | { display: number } | { window: number } | { region: Rect };
  maxDimension?: number;
  showCursor?: boolean;
  maxAgeMs?: number;
}

/** Tree options in the toolkit's wire shape, as the nested `tree` of {@link ObserverOptions}. */
export interface WireTreeOptions {
  /** Whose tree to read (default the frontmost application). */
  target?: 'focused_app' | { app: number } | { window: number };
  maxDepth?: number | null;
  maxNodes?: number | null;
  visibleOnly?: boolean;
  timeoutMs?: number;
}

export interface SettleOptions extends CallOptions {
  /** The screen counts as settled once nothing changed for this long (default 100). */
  quietMs?: number;
  /** Never return before this long has passed (default 0). */
  minWaitMs?: number;
  /** Give up, with `outcome: 'timeout'`, after this long (default 3000). */
  maxWaitMs?: number;
  /**
   * Keep watching at least this long for a first change before concluding that nothing
   * happened (default 0 for {@link Computer.settle}, 250 after actions).
   */
  reactionWindowMs?: number;
  /** Watch only this region, in global points. */
  region?: Rect;
  /** Capture only the watched region rather than the display (default true). */
  cropCapture?: boolean;
  capture?: WireCaptureOptions;
  /** Sample at this fixed interval instead of the adaptive default. */
  pollMs?: number;
  /** Regions whose change is ignored (a clock, a video), in global points. */
  masks?: readonly Rect[];
  /** Ignore change smaller than this many square points. */
  ignoreArea?: number;
  /** Write off perpetually changing spots such as spinners and carets (default true). */
  noise?: boolean;
}

/** What a settle saw. */
export interface SettleReport {
  /** `timeout`: `maxWaitMs` passed before the screen went quiet. Not an error. */
  outcome: 'stable' | 'timeout';
  elapsedMs: number;
  /** Significant change was seen at some point. */
  changed: boolean;
  /** The final frame differs from the first one; `changed && !netChanged` means it changed back. */
  netChanged: boolean;
  firstChangeAfterMs: number | null;
  lastChangeAfterMs: number | null;
  /** How long the screen had been quiet at the last sample. */
  quietForMs: number;
  /** Bounding box of all significant change, in global points. */
  changedBounds: Rect | null;
  /** Where it changed: up to eight rectangles in global points. */
  changedRects: Rect[];
  /** Share of the watched area that changed, 0-1. */
  changedFraction: number;
  /** Regions written off as noise. */
  noiseRects: Rect[];
  /** Frames captured. */
  samples: number;
}

/** A {@link SettleReport} plus the last frame captured: after `stable`, the settled screen. */
export interface Settled extends SettleReport {
  screenshot: Screenshot | null;
}

/** `no_change`: nothing on screen reacted. `unsettled`: it was still changing at the deadline. */
export type ActEffect = 'no_change' | 'settled' | 'unsettled';

export interface ActAndSettleReport {
  effect: ActEffect;
  /** How many of the actions were performed. */
  performed: number;
  actionMs: number;
  elapsedMs: number;
  settle: SettleReport | null;
  /** The settled screen. */
  screenshot: Screenshot | null;
}

/** How text is matched: a string is a case-insensitive substring. */
export type TextMatcher = string | { exact: string } | { contains: string } | { containsIgnoreCase: string };

/** Which element: a selector, an id, a role with a title, or a label. Exactly one of the four. */
export type ElementMatcher = { selector: string } | { id: string } | { role: string; title: string } | { label: string };

export type ElementState = 'exists' | 'gone' | 'enabled' | 'disabled' | 'focused' | 'value';

/** What {@link Computer.waitFor} waits for. */
export type WaitCondition =
  | ({ type: 'element'; state?: ElementState; /** For `state: 'value'`. */ value?: TextMatcher } & ElementMatcher)
  | {
      type: 'window';
      title?: TextMatcher;
      app?: string;
      pid?: number;
      id?: number;
      includeOffscreen?: boolean;
      state?: 'exists' | 'gone' | 'frontmost';
    }
  | ({ type: 'app'; state?: 'running' | 'gone' | 'frontmost' } & ({ name: string } | { bundleId: string } | { pid: number }))
  | { type: 'text'; text: TextMatcher; region?: Rect; /** Wait for it to disappear. */ gone?: boolean; minConfidence?: number }
  | { type: 'screen_change'; region?: Rect; minArea?: number; masks?: readonly Rect[] }
  | { type: 'focus_change' }
  | { type: 'delay'; ms: number };

export interface WaitOptions extends CallOptions {
  /** Reject with {@link TimeoutError} after this long (default 5000). */
  timeoutMs?: number;
  /** Check at this fixed interval instead of the adaptive default. */
  pollMs?: number;
}

/**
 * The result of a wait. `value` is what matched: the element ({@link ElementData} without
 * children), {@link WindowInfo}, {@link AppInfo}, {@link TextRegion}, the changed rectangles
 * for `screen_change`, the newly focused element for `focus_change`; `null` for `gone`
 * states and `delay`.
 */
export interface Waited<T = unknown> {
  elapsedMs: number;
  polls: number;
  value: T;
}

export interface WaitForElementOptions extends WaitOptions {
  /** Default `exists`. */
  state?: ElementState;
  /** The value to wait for, with `state: 'value'`. */
  value?: TextMatcher;
}

/** How a turn or an observation is rendered. Defaults depend on `format`. */
export interface RenderOptions {
  format?: ObserveFormat;
  /** Include non-interactive text and headings. */
  includeText?: boolean;
  /** Include structural containers (tree formats only). */
  includeContainers?: boolean;
  coords?: 'none' | 'point' | 'frame';
  /** Truncate labels / values to this many characters. */
  maxLabel?: number;
  maxValue?: number;
  maxElements?: number | null;
  tokenBudget?: number | null;
  /** Head each run of elements with its window and region (flat formats). */
  groupHeadings?: boolean;
  /** Add the "what can I do here" lines after the header. */
  affordances?: boolean;
}

/** What an {@link Observer} looks at. Patches the toolkit's defaults at any depth. */
export interface ObserverOptions {
  /** When to run OCR (default `auto`). */
  ocr?: 'off' | 'auto' | 'always';
  /** Capture a screenshot every turn, returned on the turn's observation. */
  screenshot?: boolean;
  capture?: WireCaptureOptions;
  tree?: WireTreeOptions;
  /** Keep at most this many windows in the summary (default 8). */
  maxWindows?: number;
  /** The toolkit's other observe settings (`prune`, `marks`, `fuse`, ...), in its wire shape. */
  [setting: string]: unknown;
}

/** What changed between two turns of an {@link Observer}. */
export interface ObservationDelta {
  /** New marks, with their numbers. */
  appeared: Omit<Mark, 'action'>[];
  /** Marks that are gone, with their old numbers. */
  disappeared: Omit<Mark, 'action'>[];
  changed: Record<string, unknown>[];
  /** Surviving marks whose number changed: `[old, new]`. */
  renumbered: [number, number][];
  /** `[previous, current]` descriptions when focus moved. */
  focus: [string | null, string | null] | null;
  textAppeared: string[];
  textDisappeared: string[];
  /** Marks present and identical in both turns. */
  unchanged: number;
  /** App or window switches. */
  context: string[];
}

/** One turn of an {@link Observer}. */
export interface ObserverTurn {
  /** What to show the model: the full observation on the first turn (or when a delta would not be shorter), otherwise only what changed. */
  text: string;
  /** Estimated tokens of {@link text}. */
  tokens: number;
  /** Whether {@link text} is a full observation rather than a delta. */
  full: boolean;
  /** 1 for the first turn since creation or {@link Observer.reset}. */
  turn: number;
  /** The numbers of every mark now on screen. */
  marks: number[];
  /** Null on a first turn. */
  delta: ObservationDelta | null;
  /**
   * The whole observation behind this turn, with the stable numbers: `observation.text` is
   * always the full rendering, `observation.click(n)` acts on a mark.
   */
  observation: Observation;
}

/**
 * Observes turn after turn. A mark keeps its number for as long as its element stays on
 * screen (retired numbers are not reused), and each turn after the first is rendered as a
 * delta when that is the shorter message. Create one with {@link Computer.observer}.
 */
export class Observer {
  private constructor();
  /**
   * Observe and render one turn. Also becomes the computer's {@link Computer.lastObservation},
   * so {@link Computer.clickMark} works on its numbers. Missing permissions do not reject: the
   * observation carries less and says why in its notes. An aborted call may still have
   * consumed a turn.
   */
  observe(render?: RenderOptions & CallOptions, options?: CallOptions): Promise<ObserverTurn>;
  /**
   * Forget everything: the next turn is a first turn and numbering starts over. Call it when
   * the model's context is cleared, since the old numbers then mean nothing to it. Never
   * blocks: a turn in flight finishes with the old numbering.
   */
  reset(): void;
  /** Patch the observe options for later turns; numbering continues. */
  setOptions(options: ObserverOptions): void;
  /** Turns completed since creation or the last {@link reset}. */
  readonly turns: number;
  /** The observation of the latest turn, or null before the first. */
  readonly last: Observation | null;
}

export interface StepOptions extends CallOptions {
  /**
   * Wait for the screen to react and settle after the actions: `true` (default) with the
   * after-action defaults, an object for your own, `false` to skip (also the way to act when
   * the screen cannot be captured).
   */
  settle?: boolean | Omit<SettleOptions, 'signal'>;
  /** Then wait for this condition; a timeout rejects with {@link TimeoutError}. */
  waitFor?: WaitCondition;
  /** Deadline and polling of {@link waitFor}. */
  wait?: Omit<WaitOptions, 'signal'>;
  /**
   * Then observe: `true` with defaults, or render options, plus `options` to patch what is
   * observed (not together with {@link observer}, which has its own).
   */
  observe?: boolean | (RenderOptions & { options?: ObserverOptions });
  /** Make the observation a turn of this observer: stable numbers and deltas across steps. */
  observer?: Observer;
}

/** {@link Computer.step} with everything in one object. */
export interface StepRequest extends StepOptions {
  actions?: readonly Action[];
}

export interface StepResult {
  /** How many actions were performed. */
  performed: number;
  /** `performed` when no settle ran. */
  effect: ActEffect | 'performed';
  settle: SettleReport | null;
  waited: Waited | null;
  /** The observation as a turn (turn 1, full, unless an observer was given); null unless asked for. */
  observation: ObserverTurn | null;
  /** The settled screen, or the observation's screenshot when its options asked for one. */
  screenshot: Screenshot | null;
}

// --- Daemon events -------------------------------------------------------------------------------

export type EventTopic = 'frames' | 'focus' | 'apps' | 'kill_switch';

export interface SubscribeRequest {
  topics: readonly EventTopic[];
  /** Poll interval for `frames`, `focus` and `apps`; 0 or omitted is the daemon's default. */
  intervalMs?: number;
  /** What `frames` captures. */
  capture?: WireCaptureOptions;
  /**
   * How frame events carry pixels: `auto` (default: shared memory when the daemon grants it,
   * otherwise metadata only), `inline` (over the socket), `shm`, or `none` (metadata only).
   */
  transport?: 'auto' | 'inline' | 'shm' | 'none';
}

interface EventBase {
  /** Per-subscription counter from 1; a gap means the daemon dropped events you did not read in time. */
  seq: number;
}

/** One event pushed by the daemon. */
export type DaemonEvent = EventBase &
  (
    | {
        event: 'frame';
        data: { frameId: number; width: number; height: number; stride: number; format: 'bgra8' | 'rgba8'; bounds: Rect; sequence: number; [key: string]: unknown };
        /** The pixels, when the transport delivers them. */
        screenshot?: Screenshot;
      }
    | { event: 'focus_changed' | 'app_launched' | 'app_terminated'; data: { app: AppInfo } }
    | { event: 'kill_switch'; data: { engaged: boolean; reason?: string } }
    | { event: 'shutdown'; data: { reason: string } }
  );

/**
 * Events from a daemon as an async iterator: `for await (const event of subscription)`.
 * Leaving the loop (`break`, `return`, a throw) closes it. See {@link Computer.subscribe} for
 * its lifetime rules.
 */
export class Subscription implements AsyncIterableIterator<DaemonEvent> {
  private constructor();
  /**
   * The next event. Rejects once with the error that ended the stream (the daemon went away:
   * {@link IoError}; the signal aborted: its reason), and resolves `{ done: true }` ever after.
   */
  next(): Promise<IteratorResult<DaemonEvent, undefined>>;
  /** Close; what `break` calls. */
  return(): Promise<IteratorResult<DaemonEvent, undefined>>;
  /** End the subscription and its daemon connection. Pending `next()` calls resolve `{ done: true }`. Idempotent. */
  close(): void;
  /** True once closed or ended. */
  readonly closed: boolean;
  [Symbol.asyncIterator](): this;
  /** `await using subscription = computer.subscribe(...)`. Absent on Node.js 18.17. */
  [Symbol.asyncDispose](): Promise<void>;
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
  /** Replace the accessibility tree the mock reports (the shape {@link Computer.tree} returns). */
  setTree(tree: Tree): void;
  /** Replace the text the mock's OCR finds. */
  setText(regions: readonly TextRegion[]): void;
}

/** A daemon hosted by this process; see {@link Computer.serve}. */
export class Daemon {
  private constructor();
  /** The Unix socket other processes connect to. */
  readonly socketPath: string;
  /** Shut down gracefully; resolves once the daemon has stopped. Safe to call twice. */
  stop(options?: CallOptions): Promise<void>;
  /**
   * Engage or release the kill switch: while engaged, the daemon refuses every request that
   * would change the machine (its clients see a {@link CancelledError}, "kill switch
   * engaged"), and `kill_switch` subscribers are told. Wire it to a hotkey or a stop button.
   * Does nothing once the daemon has stopped.
   */
  setKillSwitch(engaged: boolean, reason?: string): void;
  /**
   * Tell subscribers of a topic to look now rather than at their next poll: call it from
   * whatever already notices the change in your process. An event is only sent if something
   * did change.
   */
  notify(topic: 'frames' | 'focus' | 'apps'): void;
  [Symbol.asyncDispose](): Promise<void>;
}

/** Where a daemon listens, and {@link Computer.connect} looks, when no path is given. */
export function defaultSocketPath(): string;

// --- Computer ------------------------------------------------------------------------------------

/** A computer to observe and control. */
export class Computer {
  private constructor();

  /**
   * The real machine. Never shows a permission prompt. Linux connects its X11 helper during
   * construction; macOS/Windows permission errors surface from calls that need them.
   * @throws {UnsupportedError} when the platform or desktop session is unsupported.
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
  /** Press a key without releasing it. `modifiers` sets the modifier flags the event carries. */
  keyDown(key: string, options?: KeyOptions): Promise<void>;
  keyUp(key: string, options?: KeyOptions): Promise<void>;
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
  /**
   * The most recent observation, which {@link clickMark} resolves against: from
   * {@link observe}, from a turn of one of this computer's observers, or from a {@link step}.
   */
  readonly lastObservation: Observation | null;
  /**
   * A stateful observer: stable mark numbers across turns, and deltas instead of repeating
   * the whole screen to the model every turn.
   * @throws {InvalidArgumentError} on unknown or malformed options.
   */
  observer(options?: ObserverOptions): Observer;

  // Waiting
  /**
   * Wait until the screen has been quiet for `quietMs`. Running out of `maxWaitMs` is not an
   * error (`outcome` says so). Needs screen capture. Aborting cancels the native wait.
   */
  settle(options?: SettleOptions): Promise<Settled>;
  /**
   * Perform the actions in order, then wait for the screen to react and settle. Part of the
   * action queue, like every other input call. An action that fails rejects with its error
   * (earlier ones were performed). Aborting cancels at the next action boundary or mid-settle:
   * what was performed stays performed.
   */
  actAndSettle(actions: readonly Action[], options?: SettleOptions): Promise<ActAndSettleReport>;
  /**
   * Wait for a condition, with a deadline.
   * @throws {TimeoutError} when `timeoutMs` (default 5000) passes first,
   * {@link InvalidArgumentError} for a malformed condition (before any waiting).
   */
  waitFor(condition: WaitCondition, options?: WaitOptions): Promise<Waited>;
  /**
   * {@link waitFor} for an element, by selector (or another {@link ElementMatcher}). Resolves
   * to the element, or to null when waiting for it to be `gone`.
   */
  waitForElement(selector: string | ElementMatcher, options?: WaitForElementOptions): Promise<UIElement | null>;
  /**
   * One agent step in one call: perform the actions, wait for the UI (settle, then an
   * optional condition), and observe. Everything is validated before the first action, so a
   * typo costs no input. Part of the action queue. Aborting cancels the native work at
   * whichever stage it is in.
   */
  step(actions?: readonly Action[] | null, options?: StepOptions): Promise<StepResult>;
  step(request: StepRequest): Promise<StepResult>;

  // Daemon events
  /**
   * Subscribe to events of the daemon this computer is connected to. Returns at once; the
   * connection is made when the first event is asked for, and a failure to connect is
   * reported by that `next()`.
   *
   * Lifetime: each subscription reads on a thread of its own (never the libuv pool). A
   * pending `next()` (a running `for await`) keeps the process alive, like any pending
   * read; a subscription nobody is waiting on does not. Close it (`break`, `close()`,
   * `await using`) when done; one that is dropped without closing is closed by the garbage
   * collector, eventually. Events you do not ask for in time are dropped by the daemon, and
   * `seq` shows the gap.
   *
   * `signal` ends the subscription: the pending (or else the next) `next()` rejects with its
   * reason.
   * @throws {UnsupportedError} unless this computer came from {@link Computer.connect} /
   * {@link Computer.connectTcp}; {@link InvalidArgumentError} for unknown topics.
   */
  subscribe(topics: readonly EventTopic[] | SubscribeRequest, options?: CallOptions): Subscription;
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
