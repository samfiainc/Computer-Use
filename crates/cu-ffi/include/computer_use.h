/*
 * computer_use.h — C API of the computer-use toolkit (crate cu-ffi).
 *
 * GENERATED FILE, DO NOT EDIT. Regenerate with crates/cu-ffi/scripts/generate-header.sh.
 *
 * Conventions
 *   Status      Every fallible function returns cu_status_t: CU_OK (0) or a CU_ERR_* value.
 *               Results come back through out-parameters. After a failure,
 *               cu_last_error_code() / cu_last_error_message() describe it (per thread).
 *   Handles     cu_computer_t, cu_frame_t, cu_tree_t, cu_matches_t, cu_observation_t,
 *               cu_text_regions_t, cu_cancel_t, cu_observer_t and cu_events_t are opaque;
 *               release each with its *_destroy function.
 *               Destroy functions accept NULL. Destroying a handle twice, or using it after
 *               destroying it, is undefined behaviour.
 *   Strings     NUL-terminated UTF-8. Strings you pass are borrowed for the call. Strings
 *               returned through a `char **` are yours: release them with cu_string_free().
 *               `const char *` results and struct fields are borrowed; never free them.
 *   Buffers     cu_buffer_t is filled by the library and released with cu_buffer_free(),
 *               which may safely be called twice on the same struct.
 *   Threads     Every handle may be used from any thread, and from several at once. Only
 *               destruction must be exclusive.
 *   Panics      Internal failures never unwind into your code; they return CU_ERR_PANIC
 *               and leave the handle usable. A library built with panic=abort (a plain
 *               `cargo build --release`; scripts/install.sh builds with unwinding) ends
 *               the process instead: cu_panic_aborts() says which one you loaded.
 *   Cancelling  Blocking calls take an optional cu_cancel_t; cu_cancel_fire() from another
 *               thread makes them return CU_ERR_CANCELLED promptly.
 *   Flags       Flag arguments are uint8_t: 0 is false, any other value is true. A C bool
 *               may be passed as is (identical by-value ABI on every supported target).
 *               bool fields of option structs you fill are read as bytes the same way.
 *               bool values the library writes (struct fields, bool * out-parameters)
 *               are always 0 or 1.
 *   Numbers     Coordinates and sizes must be finite; NaN and infinities are
 *               CU_ERR_INVALID_ARGUMENT before any input is sent.
 *   Coordinates Global logical points, origin top-left of the main display, y down.
 *               Pixels only appear inside frames.
 */

#ifndef COMPUTER_USE_H
#define COMPUTER_USE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/**
 * Version of this C ABI. Bumped only when an existing function, struct or constant changes
 * incompatibly; additions keep the number. Compare with `cu_abi_version()` at load time.
 */
#define CU_ABI_VERSION 1

/**
 * A cancellation token. Create one with `cu_cancel_create`, pass it to any blocking call
 * that takes a `cancel` argument, and call `cu_cancel_fire` from another thread (a signal
 * handler's helper thread, a UI "stop" button) to make that call return `CU_ERR_CANCELLED`
 * promptly. Released with `cu_cancel_destroy`.
 *
 * Thread-safety: `cu_cancel_fire` and `cu_cancel_is_fired` may be called from any thread
 * while other threads are blocked in calls using the token. Firing is sticky: a fired token
 * cancels every later call it is passed to, so use a new token per operation.
 * `cu_cancel_destroy` must not run while a call using the token is in progress.
 */
typedef struct cu_cancel_t cu_cancel_t;

/**
 * A computer to observe and control. Created by `cu_computer_create_*`, released with
 * `cu_computer_destroy`.
 *
 * Thread-safety: fully thread-safe. Any number of threads may call any function on the same
 * handle at once; the only rule is that `cu_computer_destroy` must not run while another
 * call on that handle is in progress. Frames, trees and other objects obtained from a
 * computer own their data and may outlive it.
 */
typedef struct cu_computer_t cu_computer_t;

/**
 * A stream of events pushed by a daemon: new frames, focus changes, app launches and
 * exits, kill-switch changes. Created by `cu_subscribe`; released with `cu_events_destroy`.
 *
 * Thread-safety: `cu_events_next` may be called from any thread (concurrent readers take
 * turns); `cu_events_close` may be called from any thread to unblock a reader.
 * `cu_events_destroy` must not race with other calls on the same handle.
 */
typedef struct cu_events_t cu_events_t;

/**
 * An immutable captured image. Created by `cu_capture`, `cu_frame_create` or
 * `cu_frame_clone`; released with `cu_frame_destroy`.
 *
 * Thread-safety: immutable, so any number of threads may read the same frame at once.
 * `cu_frame_destroy` must not race with other calls on the same handle. A frame owns (a share
 * of) its pixels and stays valid after the computer that produced it is destroyed.
 */
typedef struct cu_frame_t cu_frame_t;

/**
 * The result list of a query. Created by `cu_tree_query`, `cu_tree_find` or `cu_query`;
 * released with `cu_matches_destroy`.
 *
 * Thread-safety: immutable; concurrent reads are fine, `cu_matches_destroy` must not race
 * with them. The list owns copies of everything it exposes, so it may outlive its tree.
 */
typedef struct cu_matches_t cu_matches_t;

/**
 * One observation of the screen: the frontmost app, its windows, and numbered marks for
 * everything an agent can act on. Created by `cu_observe` or `cu_tree_observe`; released
 * with `cu_observation_destroy`.
 *
 * Thread-safety: immutable; concurrent reads are fine, `cu_observation_destroy` must not
 * race with them. It owns its data and may outlive the computer and tree it came from.
 */
typedef struct cu_observation_t cu_observation_t;

/**
 * Observes repeatedly, keeping mark numbers stable across turns: an element keeps its
 * number for as long as it stays on screen, retired numbers are never reused, and each turn
 * after the first can be rendered as just what changed. Created by `cu_observer_create`;
 * released with `cu_observer_destroy`.
 *
 * Thread-safety: turns from several threads are serialized; `cu_observer_destroy` must not
 * race with other calls on the same handle. An observer is not tied to one computer, but
 * its numbering only makes sense against one.
 */
typedef struct cu_observer_t cu_observer_t;

/**
 * Text found in a frame. Created by `cu_recognize_text`; released with
 * `cu_text_regions_destroy`.
 *
 * Thread-safety: immutable; concurrent reads are fine, destroy must not race with them.
 */
typedef struct cu_text_regions_t cu_text_regions_t;

/**
 * A snapshot of an application's accessibility tree. Created by `cu_tree_capture` or
 * `cu_tree_from_json`; released with `cu_tree_destroy`.
 *
 * Thread-safety: immutable, so any number of threads may query the same tree at once.
 * `cu_tree_destroy` must not race with other calls on the same handle. A tree owns its data
 * and stays valid after its computer is destroyed; the element ids inside it are only
 * meaningful to the computer that produced it, and only until the UI changes.
 */
typedef struct cu_tree_t cu_tree_t;

/**
 * Result of every fallible call: `CU_OK` (0) or one of the `CU_ERR_*` values.
 */
typedef int32_t cu_status_t;

/**
 * A byte buffer allocated by the library (encoded images).
 *
 * Ownership: filled in by functions such as `cu_frame_encode_png`; release it with
 * `cu_buffer_free`, which also resets the struct so a second free is harmless. A zeroed
 * struct (`{0}`) is a valid empty buffer. Do not modify the fields or free `data` yourself.
 */
typedef struct {
  /**
   * First byte, or NULL when empty.
   */
  uint8_t *data;
  /**
   * Number of valid bytes at `data`.
   */
  size_t len;
  /**
   * Allocation size; internal, needed to free the buffer.
   */
  size_t capacity;
} cu_buffer_t;

/**
 * What to capture: one of the `CU_CAPTURE_*` values.
 */
typedef uint32_t cu_capture_target_t;

/**
 * An axis-aligned rectangle in global logical points.
 */
typedef struct {
  double x;
  double y;
  double width;
  double height;
} cu_rect_t;

/**
 * Options for `cu_capture`. Initialise with `cu_capture_options_init`, then change fields.
 */
typedef struct {
  cu_capture_target_t target;
  /**
   * Display or window id, for `CU_CAPTURE_DISPLAY` / `CU_CAPTURE_WINDOW`.
   */
  uint32_t id;
  /**
   * Region in global points, for `CU_CAPTURE_REGION`.
   */
  cu_rect_t region;
  /**
   * Downscale so neither dimension exceeds this many pixels; 0 keeps native resolution.
   */
  uint32_t max_dimension;
  /**
   * Accept a cached frame no older than this many milliseconds; 0 forces a fresh capture.
   */
  uint32_t max_age_ms;
  /**
   * Draw the mouse cursor into the frame.
   */
  bool show_cursor;
} cu_capture_options_t;

/**
 * Which accessibility tree to read: one of the `CU_TREE_*` values.
 */
typedef uint32_t cu_tree_target_t;

/**
 * Options for `cu_tree_capture`. Initialise with `cu_tree_options_init`, then change fields.
 */
typedef struct {
  cu_tree_target_t target;
  /**
   * Process id, for `CU_TREE_APP`.
   */
  int32_t pid;
  /**
   * Window id, for `CU_TREE_WINDOW`.
   */
  uint32_t window_id;
  /**
   * Stop descending below this depth; 0 means no limit.
   */
  uint32_t max_depth;
  /**
   * Stop after this many elements; 0 means no limit.
   */
  uint32_t max_nodes;
  /**
   * Give up and return a partial tree after this long; 0 means no limit.
   */
  uint32_t timeout_ms;
  /**
   * Skip elements entirely outside their window or the screen (default true).
   */
  bool visible_only;
} cu_tree_options_t;

/**
 * Which backend a computer handle drives: one of the `CU_BACKEND_*` values.
 */
typedef uint32_t cu_backend_kind_t;

/**
 * One attached display.
 */
typedef struct {
  /**
   * Display id, usable as `cu_capture_options_t.id` with `CU_CAPTURE_DISPLAY`.
   */
  uint32_t id;
  /**
   * Bounds in global points.
   */
  cu_rect_t bounds;
  /**
   * Pixels per point (2.0 on Retina).
   */
  double scale;
  /**
   * True for the display that holds the menu bar and the coordinate origin.
   */
  bool is_main;
} cu_display_t;

/**
 * Byte order of a frame's pixels: one of the `CU_PIXEL_FORMAT_*` values. Both are 4 bytes per pixel.
 */
typedef uint32_t cu_pixel_format_t;

/**
 * Everything about a frame, including a pointer straight into its pixel buffer.
 */
typedef struct {
  /**
   * The pixels: `height` rows of `stride` bytes, 4 bytes per pixel in `format` order.
   * Borrowed from the frame — valid until `cu_frame_destroy` on that handle; never free or
   * write through it.
   */
  const uint8_t *data;
  /**
   * Number of readable bytes at `data` (at least `stride * (height - 1) + width * 4`).
   */
  size_t len;
  /**
   * Bytes per row; may exceed `width * 4` because of row padding.
   */
  size_t stride;
  /**
   * Width in pixels.
   */
  uint32_t width;
  /**
   * Height in pixels.
   */
  uint32_t height;
  cu_pixel_format_t format;
  /**
   * The region of the global point space this frame covers.
   */
  cu_rect_t bounds;
  /**
   * Horizontal pixels per point (2.0 for a native Retina capture).
   */
  double scale_x;
  /**
   * Vertical pixels per point.
   */
  double scale_y;
  /**
   * Capture counter from the backend; equal values mean the same frame.
   */
  uint64_t sequence;
  /**
   * Capture time, milliseconds since the Unix epoch.
   */
  uint64_t captured_at_ms;
} cu_frame_info_t;

/**
 * A location in global logical points (not pixels); origin top-left of the main display, y down.
 */
typedef struct {
  double x;
  double y;
} cu_point_t;

/**
 * An encoded image format: one of the `CU_IMAGE_*` values.
 */
typedef uint32_t cu_image_format_t;

/**
 * A mouse button: one of the `CU_BUTTON_*` values, or 3 and up for extra buttons by index
 * (3 = back, 4 = forward on most mice; at most 255).
 */
typedef uint32_t cu_button_t;

/**
 * Held modifier keys: a bitwise OR of `CU_MOD_*` values (0 for none).
 */
typedef uint32_t cu_modifiers_t;

/**
 * Facts about a tree snapshot.
 */
typedef struct {
  /**
   * Number of elements in the snapshot.
   */
  size_t node_count;
  /**
   * Process id of the application the tree belongs to.
   */
  int32_t pid;
  /**
   * True when a depth, node or time limit cut the walk short.
   */
  bool truncated;
} cu_tree_info_t;

/**
 * One element found by a query.
 *
 * Ownership: every string is borrowed from the `cu_matches_t` it came from — valid until
 * `cu_matches_destroy`, never to be freed or modified.
 */
typedef struct {
  /**
   * Element id for `cu_element_*` calls and `press` / `set_value` actions; NULL if the
   * backend gave the element no handle.
   */
  const char *element_id;
  /**
   * Accessibility role, e.g. `"AXButton"`.
   */
  const char *role;
  /**
   * Best human-readable label (title, else description, else value); NULL if none.
   */
  const char *label;
  /**
   * Index path of the element inside its tree, e.g. `"/0/1"`; see `cu_tree_selector_for`.
   */
  const char *path;
  /**
   * Frame in global points; zeros unless `has_frame`.
   */
  cu_rect_t frame;
  /**
   * Centre of `frame` — where to click; zeros unless `has_frame`.
   */
  cu_point_t center;
  /**
   * Match confidence in 0..=1 for `cu_tree_find`; always 1 for selector queries.
   */
  float score;
  bool has_frame;
  bool enabled;
  bool focused;
} cu_match_t;

/**
 * Text layout of a rendered observation: one of the `CU_OBSERVE_*` values.
 */
typedef uint32_t cu_observe_format_t;

/**
 * A numbered, actionable element of an observation.
 */
typedef struct {
  /**
   * The number shown in the rendered text, e.g. 12 for `[12] button "Save"`.
   */
  uint32_t index;
  /**
   * Frame in global points; zeros unless `has_frame`.
   */
  cu_rect_t frame;
  /**
   * Where to click, in global points; zeros unless `has_point`.
   */
  cu_point_t point;
  bool has_frame;
  bool has_point;
  /**
   * True if the mark has an element id (see `cu_observation_mark_element_id`).
   */
  bool has_element;
  /**
   * True if it can be pressed through accessibility, without moving the mouse.
   */
  bool pressable;
  bool disabled;
  bool focused;
} cu_mark_t;

/**
 * One window, without its strings (use `cu_windows_json` for titles and app names).
 */
typedef struct {
  /**
   * Window id, for `cu_window_focus`, `CU_CAPTURE_WINDOW` and `CU_TREE_WINDOW`.
   */
  uint32_t id;
  /**
   * Process id of the owning application.
   */
  int32_t pid;
  /**
   * Bounds in global points.
   */
  cu_rect_t bounds;
  /**
   * Window layer; 0 is the normal application layer.
   */
  int32_t layer;
  bool on_screen;
} cu_window_t;

/**
 * One run of recognised text.
 *
 * Ownership: `text` is borrowed from its `cu_text_regions_t` — valid until
 * `cu_text_regions_destroy`, never to be freed.
 */
typedef struct {
  /**
   * The text, UTF-8.
   */
  const char *text;
  /**
   * Where it is, in global points (click its centre to click the text).
   */
  cu_rect_t bounds;
  /**
   * Recogniser confidence, 0..=1.
   */
  float confidence;
} cu_text_region_t;

/**
 * Success.
 */
#define CU_OK 0

/**
 * A macOS privacy permission (Screen Recording, Accessibility, ...) is missing.
 */
#define CU_ERR_PERMISSION_DENIED 1

/**
 * The window, app, display, element or selector match does not exist.
 */
#define CU_ERR_NOT_FOUND 2

/**
 * The operation did not finish in time.
 */
#define CU_ERR_TIMEOUT 3

/**
 * Not available on this platform, backend or build.
 */
#define CU_ERR_UNSUPPORTED 4

/**
 * A NULL pointer, wrong handle type, invalid UTF-8, malformed JSON or out-of-range value.
 */
#define CU_ERR_INVALID_ARGUMENT 5

/**
 * The element id no longer refers to a live UI element; take a new tree.
 */
#define CU_ERR_STALE_ELEMENT 6

/**
 * A safety policy refused the action.
 */
#define CU_ERR_BLOCKED 7

/**
 * The operation was cancelled.
 */
#define CU_ERR_CANCELLED 8

/**
 * The operating system reported an error.
 */
#define CU_ERR_PLATFORM 9

/**
 * An I/O error, e.g. the daemon socket could not be reached.
 */
#define CU_ERR_IO 10

/**
 * Any other failure.
 */
#define CU_ERR_OTHER 11

/**
 * A bug inside the library: a Rust panic was caught at the boundary. The handle that was
 * being used is still safe to destroy.
 */
#define CU_ERR_PANIC 12

#define CU_BUTTON_LEFT 0

#define CU_BUTTON_RIGHT 1

#define CU_BUTTON_MIDDLE 2

#define CU_MOD_NONE 0

#define CU_MOD_CMD 1

#define CU_MOD_SHIFT 2

#define CU_MOD_ALT 4

#define CU_MOD_CTRL 8

#define CU_MOD_FN 16

/**
 * B, G, R, A — what macOS captures natively.
 */
#define CU_PIXEL_FORMAT_BGRA8 0

/**
 * R, G, B, A.
 */
#define CU_PIXEL_FORMAT_RGBA8 1

/**
 * The main display. `id` and `region` are ignored.
 */
#define CU_CAPTURE_MAIN_DISPLAY 0

/**
 * The display whose id is in `id`.
 */
#define CU_CAPTURE_DISPLAY 1

/**
 * The window whose id is in `id`.
 */
#define CU_CAPTURE_WINDOW 2

/**
 * The rectangle in `region` (global points).
 */
#define CU_CAPTURE_REGION 3

/**
 * The frontmost application.
 */
#define CU_TREE_FOCUSED_APP 0

/**
 * The application whose process id is in `pid`.
 */
#define CU_TREE_APP 1

/**
 * The window whose id is in `window_id`.
 */
#define CU_TREE_WINDOW 2

/**
 * The real machine, in-process.
 */
#define CU_BACKEND_SYSTEM 0

/**
 * An in-memory fake computer that records input instead of sending it.
 */
#define CU_BACKEND_MOCK 1

/**
 * A `cu-daemon` process reached over a local socket or TCP.
 */
#define CU_BACKEND_DAEMON 2

/**
 * Lossless PNG, tuned for speed.
 */
#define CU_IMAGE_PNG 0

/**
 * JPEG with 4:2:0 chroma at the requested quality.
 */
#define CU_IMAGE_JPEG 1

/**
 * QOI: lossless, larger than PNG, cheapest to produce.
 */
#define CU_IMAGE_QOI 2

/**
 * Lossless WebP: smallest lossless output, slowest.
 */
#define CU_IMAGE_WEBP 3

/**
 * Indented tree, `[12] button "Save" (focused)`. The default; structure plus targets.
 */
#define CU_OBSERVE_OUTLINE 0

/**
 * One tab-separated line per element. Fewest tokens.
 */
#define CU_OBSERVE_COMPACT 1

/**
 * A Markdown table.
 */
#define CU_OBSERVE_MARKDOWN 2

/**
 * One short-keyed JSON object per line.
 */
#define CU_OBSERVE_JSON 3

/**
 * HTML-like tags, `<button id=12>Save</button>`.
 */
#define CU_OBSERVE_HTML 4

#ifdef __cplusplus
extern "C" {
#endif // __cplusplus

/**
 * Status of the most recent failed call on the calling thread, or `CU_OK` if none failed yet.
 *
 * Successful calls do not reset it (like `errno`): read it only right after a call returned
 * non-zero. Thread-safe; each thread has its own last error.
 */
cu_status_t cu_last_error_status(void);

/**
 * Stable machine-readable code of the calling thread's last error: `"permission_denied"`,
 * `"not_found"`, `"timeout"`, `"unsupported"`, `"invalid_argument"`, `"stale_element"`,
 * `"blocked"`, `"cancelled"`, `"platform"`, `"io"`, `"other"`, `"panic"`, or `"ok"`.
 *
 * Ownership: the returned string is static. Never free it; it stays valid forever.
 */
const char *cu_last_error_code(void);

/**
 * Human-readable message of the calling thread's last error (empty string if none).
 *
 * Ownership: borrowed from thread-local storage. Do not free it. It is valid until the next
 * failing `cu_*` call or `cu_clear_error` on the same thread; copy it to keep it longer.
 */
const char *cu_last_error_message(void);

/**
 * Reset the calling thread's last error to `CU_OK` / `"ok"` / `""`. Thread-safe.
 */
void cu_clear_error(void);

/**
 * The code string for any status value (`"ok"` for `CU_OK`, `"other"` for unknown values).
 *
 * Ownership: static; never free it. Thread-safe.
 */
const char *cu_status_code(cu_status_t status);

/**
 * Free a string returned through a `char **out` parameter. NULL is ignored.
 *
 * Ownership: consumes `s`; it must not be used or freed again. Only pass strings this library
 * allocated: never the borrowed strings from `cu_last_error_*`, `cu_version` or `cu_match_t`.
 * Thread-safe: may be called from any thread.
 */
void cu_string_free(char *s);

/**
 * Free a buffer's bytes and reset it to empty. NULL and already-freed buffers are ignored, so
 * calling this twice on the same struct is safe.
 *
 * Thread-safe for distinct buffers; do not free one buffer from two threads at once.
 */
void cu_buffer_free(cu_buffer_t *buffer);

/**
 * Set `options` to the defaults: main display, native resolution, fresh capture, no cursor.
 *
 * Thread-safe. NULL is ignored.
 */
void cu_capture_options_init(cu_capture_options_t *options);

/**
 * Set `options` to the defaults: frontmost app, no depth/node/time limits, visible elements only.
 *
 * Thread-safe. NULL is ignored.
 */
void cu_tree_options_init(cu_tree_options_t *options);

/**
 * The ABI version this library was built with (`CU_ABI_VERSION` of its header).
 *
 * Thread-safe; never fails. A mismatch with the `CU_ABI_VERSION` you compiled against means
 * the header and the library are from incompatible releases.
 */
uint32_t cu_abi_version(void);

/**
 * The library's semantic version, e.g. `"0.1.0"`.
 *
 * Ownership: static string; never free it. Thread-safe; never fails.
 */
const char *cu_version(void);

/**
 * Create a computer backed by the real machine (macOS only).
 *
 * Cheap: starts no capture stream and shows no permission dialog. Missing permissions surface
 * later as `CU_ERR_PERMISSION_DENIED` from the calls that need them. Returns
 * `CU_ERR_UNSUPPORTED` on other platforms or when the library was built without the `system`
 * feature.
 *
 * Ownership: on success `*out` receives a new handle the caller must pass to
 * `cu_computer_destroy`; on failure `*out` is NULL. Thread-safe.
 */
cu_status_t cu_computer_create_system(cu_computer_t **out);

/**
 * Create a fake computer: one 1280x800 @2x display, one app ("MockApp") with a window
 * holding a text field and an OK button. Input is recorded, not sent anywhere; inspect it
 * with `cu_mock_take_events_json`. Use it to test your integration without touching a machine.
 *
 * Ownership: `*out` receives a new handle for `cu_computer_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_computer_create_mock(cu_computer_t **out);

/**
 * Connect to a running `cu-daemon` over its Unix socket and drive the machine through it.
 *
 * `socket_path` is UTF-8; NULL selects the default path (the `CU_DAEMON_SOCKET` environment
 * variable, else the per-user default). Frames arrive through shared memory where possible.
 * Fails with `CU_ERR_IO` when no daemon is listening, `CU_ERR_UNSUPPORTED` off Unix.
 *
 * Ownership: `socket_path` is borrowed for the call. `*out` receives a new handle for
 * `cu_computer_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_computer_create_daemon(const char *socket_path, cu_computer_t **out);

/**
 * Connect to a `cu-daemon` that has its TCP listener enabled.
 *
 * `address` is `"ip:port"` (e.g. `"127.0.0.1:7878"`); `token` is the daemon's access token.
 *
 * Ownership: both strings are borrowed for the call. `*out` receives a new handle for
 * `cu_computer_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_computer_create_daemon_tcp(const char *address,
                                          const char *token,
                                          cu_computer_t **out);

/**
 * Destroy a computer handle. NULL is ignored.
 *
 * Keys or buttons you pressed with `cu_key_down` / `cu_mouse_down` and never released are not
 * released for you: call `cu_release_all` first if that may be the case.
 * Ownership: consumes the handle; using it afterwards is undefined behaviour. Must not race
 * with any other call on the same handle.
 */
void cu_computer_destroy(cu_computer_t *computer);

/**
 * Which backend `computer` drives (`CU_BACKEND_*`), written to `*out`. Thread-safe.
 */
cu_status_t cu_computer_kind(const cu_computer_t *computer, cu_backend_kind_t *out);

/**
 * Whether text recognition is available on `computer`, written to `*out`. Thread-safe.
 */
cu_status_t cu_computer_has_ocr(const cu_computer_t *computer, bool *out);

/**
 * Mock only: number of input events recorded so far, written to `*out`.
 *
 * Returns `CU_ERR_INVALID_ARGUMENT` if `computer` is not a mock. Thread-safe.
 */
cu_status_t cu_mock_event_count(const cu_computer_t *computer, size_t *out);

/**
 * Mock only: remove and return every recorded input event, oldest first, as a JSON array of
 * objects such as `{"type":"mouse_down","x":10.0,"y":20.0,"button":"left","click_count":1,
 * "modifiers":{}}` or `{"type":"type_text","text":"hi"}`.
 *
 * Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
 */
cu_status_t cu_mock_take_events_json(const cu_computer_t *computer, char **out);

/**
 * Mock only: discard every recorded input event (cheaper than `cu_mock_take_events_json`
 * when the events are not needed). Thread-safe.
 */
cu_status_t cu_mock_clear_events(const cu_computer_t *computer);

/**
 * Mock only: the recorded input events in their canonical shape — exactly the serde form of
 * `cu_core::mock::InputEvent`, which the Python and Node bindings also expose and the
 * conformance vectors compare: `[{"event":"mouse_move","data":{"x":10.0,"y":20.0}},
 * {"event":"mouse_down","data":{"at":{"x":10.0,"y":20.0},"button":"left","click_count":1,
 * "modifiers":{}}},{"event":"type_text","data":"hi"}]`. With `take` non-zero the events are
 * removed as well. (`cu_mock_take_events_json` keeps its older flat shape.)
 *
 * `take` is a flag byte: 0 is false, any other value is true (a C `bool` converts as usual).
 *
 * Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
 */
cu_status_t cu_mock_events_json(const cu_computer_t *computer, uint8_t take, char **out);

/**
 * Mock only: how many times `cu_release_all` (or a `release_all` from any other path) has
 * run on this computer, written to `*out`. Kept apart from the event log so exact
 * event-sequence checks are not disturbed by cleanup calls. Thread-safe.
 */
cu_status_t cu_mock_release_all_count(const cu_computer_t *computer, uint64_t *out);

/**
 * Mock only: simulate the Accessibility permission being granted (`trusted` non-zero) or
 * revoked (0), to exercise `CU_ERR_PERMISSION_DENIED` handling. `trusted` is a flag byte: any
 * non-zero value is true (a C `bool` converts as usual). Thread-safe.
 */
cu_status_t cu_mock_set_trusted(const cu_computer_t *computer, uint8_t trusted);

/**
 * Mock only: replace the accessibility tree with `tree_json`, in the format `cu_tree_json`
 * produces (`{"pid":1,"app_name":"App","root":{"id":"e1","role":"AXWindow","children":[...]}}`).
 *
 * Ownership: `tree_json` is borrowed for the call. Thread-safe.
 */
cu_status_t cu_mock_set_tree_json(const cu_computer_t *computer, const char *tree_json);

/**
 * Mock only: replace what OCR "finds" with `regions_json`, an array of
 * `{"text":"OK","bounds":{"x":0,"y":0,"width":10,"height":10},"confidence":1.0}`.
 *
 * Ownership: `regions_json` is borrowed for the call. Thread-safe.
 */
cu_status_t cu_mock_set_text_json(const cu_computer_t *computer, const char *regions_json);

/**
 * Mock only: make every later capture return the pixels of `frame`.
 *
 * Ownership: `frame` is borrowed; the mock shares its pixel buffer, so the handle can be
 * destroyed right after the call. Thread-safe.
 */
cu_status_t cu_mock_set_frame(const cu_computer_t *computer, const cu_frame_t *frame);

/**
 * List the attached displays.
 *
 * Writes up to `capacity` entries to `out` and the total number of displays to `*count`, so
 * a first call with `capacity` 0 (and `out` NULL) sizes the array. Use `cu_displays_json` for
 * display names.
 *
 * Ownership: `out` is caller storage for `capacity` structs; `count` may be NULL if not
 * wanted. Thread-safe.
 */
cu_status_t cu_displays(const cu_computer_t *computer,
                        cu_display_t *out,
                        size_t capacity,
                        size_t *count);

/**
 * The attached displays as a JSON array:
 * `[{"id":1,"bounds":{"x":0,"y":0,"width":1280,"height":800},"scale":2.0,"is_main":true,"name":"..."}]`.
 *
 * Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
 */
cu_status_t cu_displays_json(const cu_computer_t *computer,
                             char **out);

/**
 * Capture the screen, a display, a window or a region into a new frame.
 *
 * `options` may be NULL for the defaults (main display, native resolution). Needs the Screen
 * Recording permission on a real machine (`CU_ERR_PERMISSION_DENIED` otherwise).
 *
 * Ownership: `options` is borrowed for the call. `*out` receives a new frame for
 * `cu_frame_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_capture(const cu_computer_t *computer,
                       const cu_capture_options_t *options,
                       cu_frame_t **out);

/**
 * Build a frame from your own pixels, e.g. to encode or run OCR on an image you already have.
 *
 * `pixels` holds `height` rows of `stride` bytes (`stride >= width * 4`; the last row may
 * stop after `width * 4` bytes), in `format` order. `bounds` is the region of the global
 * point space the image covers; pass `{0, 0, width, height}` for a plain image.
 *
 * Ownership: the pixels are copied; `pixels` is only borrowed for the call. `*out` receives
 * a new frame for `cu_frame_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_frame_create(const uint8_t *pixels,
                            size_t len,
                            uint32_t width,
                            uint32_t height,
                            size_t stride,
                            cu_pixel_format_t format,
                            cu_rect_t bounds,
                            cu_frame_t **out);

/**
 * Make a second handle to the same frame. Cheap: the pixels are shared, not copied.
 *
 * Ownership: `*out` receives a new handle that needs its own `cu_frame_destroy`. Thread-safe.
 */
cu_status_t cu_frame_clone(const cu_frame_t *frame, cu_frame_t **out);

/**
 * Destroy a frame handle. NULL is ignored.
 *
 * Ownership: consumes the handle and invalidates every `cu_frame_info_t.data` pointer obtained
 * from it. Must not race with other calls on the same handle.
 */
void cu_frame_destroy(cu_frame_t *frame);

/**
 * Describe a frame and get zero-copy access to its pixels.
 *
 * Ownership: `info->data` points into the frame; it is valid until `cu_frame_destroy` on this
 * handle and must not be freed or written. No allocation, no copy. Thread-safe.
 */
cu_status_t cu_frame_info(const cu_frame_t *frame, cu_frame_info_t *info);

/**
 * Map a pixel coordinate in `frame` to the global point it shows, e.g. to click where a
 * vision model pointed. Thread-safe.
 */
cu_status_t cu_frame_pixel_to_point(const cu_frame_t *frame,
                                    double pixel_x,
                                    double pixel_y,
                                    cu_point_t *out);

/**
 * Map a global point to pixel coordinates in `frame` (out of range if the point is outside
 * the frame's bounds). Either out-parameter may be NULL. Thread-safe.
 */
cu_status_t cu_frame_point_to_pixel(const cu_frame_t *frame,
                                    cu_point_t point,
                                    double *pixel_x,
                                    double *pixel_y);

/**
 * Encode a frame as an image file in memory.
 *
 * `format` is a `CU_IMAGE_*` value. `quality` applies to JPEG only: 1..=100, or 0 for the
 * default (80). `max_dimension` downscales first so neither side exceeds that many pixels;
 * 0 keeps the frame's size. Encoding uses a thread pool internally.
 *
 * Ownership: on success `*out` owns the encoded bytes; release with `cu_buffer_free`. On
 * failure `*out` is left empty. Thread-safe.
 */
cu_status_t cu_frame_encode(const cu_frame_t *frame,
                            cu_image_format_t format,
                            uint32_t quality,
                            uint32_t max_dimension,
                            cu_buffer_t *out);

/**
 * Encode a frame as PNG at its own size. Shorthand for `cu_frame_encode(frame, CU_IMAGE_PNG, 0, 0, out)`.
 *
 * Ownership: `*out` owns the bytes; release with `cu_buffer_free`. Thread-safe.
 */
cu_status_t cu_frame_encode_png(const cu_frame_t *frame,
                                cu_buffer_t *out);

/**
 * Encode a frame as JPEG at its own size; `quality` is 1..=100, or 0 for the default (80).
 *
 * Ownership: `*out` owns the bytes; release with `cu_buffer_free`. Thread-safe.
 */
cu_status_t cu_frame_encode_jpeg(const cu_frame_t *frame, uint32_t quality, cu_buffer_t *out);

/**
 * Current cursor location in global points, written to `*out`. Thread-safe.
 */
cu_status_t cu_cursor_position(const cu_computer_t *computer, cu_point_t *out);

/**
 * Move the cursor to (`x`, `y`) in global points. Thread-safe.
 */
cu_status_t cu_mouse_move(const cu_computer_t *computer, double x, double y);

/**
 * Move to (`x`, `y`) and click there: `count` is 1 (single), 2 (double) or 3 (triple);
 * `modifiers` is a `CU_MOD_*` bitmask held during the click. Thread-safe.
 */
cu_status_t cu_click(const cu_computer_t *computer,
                     double x,
                     double y,
                     cu_button_t button,
                     uint32_t count,
                     cu_modifiers_t modifiers);

/**
 * Press a mouse button at (`x`, `y`) without releasing it. `click_count` is 1 for the first
 * press of a multi-click, 2 for the second, and so on. Pair with `cu_mouse_up`. Thread-safe.
 */
cu_status_t cu_mouse_down(const cu_computer_t *computer,
                          double x,
                          double y,
                          cu_button_t button,
                          uint32_t click_count,
                          cu_modifiers_t modifiers);

/**
 * Release a mouse button at (`x`, `y`); arguments as for `cu_mouse_down`. Thread-safe.
 */
cu_status_t cu_mouse_up(const cu_computer_t *computer,
                        double x,
                        double y,
                        cu_button_t button,
                        uint32_t click_count,
                        cu_modifiers_t modifiers);

/**
 * Move to (`x`, `y`) with `button` held, between `cu_mouse_down` and `cu_mouse_up`. Thread-safe.
 */
cu_status_t cu_mouse_drag_to(const cu_computer_t *computer, double x, double y, cu_button_t button);

/**
 * Drag: press at `path[0]`, move through the remaining points, release at the last one. The
 * button is released even if a move fails. `duration_ms` is the total time to spend moving;
 * 0 means as fast as possible.
 *
 * Ownership: `path` is caller storage for `count` points (at least 1), borrowed for the call.
 * Thread-safe.
 */
cu_status_t cu_drag(const cu_computer_t *computer,
                    const cu_point_t *path,
                    size_t count,
                    cu_button_t button,
                    uint32_t duration_ms);

/**
 * Scroll by (`dx`, `dy`) points. Positive `dy` reveals content further down, positive `dx`
 * content further right. `at` is where to scroll, or NULL for under the cursor.
 *
 * Ownership: `at` is borrowed for the call. Thread-safe.
 */
cu_status_t cu_scroll(const cu_computer_t *computer, const cu_point_t *at, double dx, double dy);

/**
 * Type `text` (UTF-8) as Unicode, independent of the keyboard layout.
 *
 * Ownership: `text` is borrowed for the call. Thread-safe.
 */
cu_status_t cu_type_text(const cu_computer_t *computer, const char *text);

/**
 * Press and release a key chord given as text: `"return"`, `"cmd+c"`, `"ctrl+shift+tab"`,
 * `"f5"`. Key names are case-insensitive and accept common aliases (`"enter"`, `"esc"`,
 * `"option"`, `"super"`).
 *
 * Ownership: `chord` is borrowed for the call. Thread-safe.
 */
cu_status_t cu_key(const cu_computer_t *computer, const char *chord);

/**
 * Press a key (named as in `cu_key`, without modifiers in the name) and keep it down, with
 * the `CU_MOD_*` flags in `modifiers` set on the event. Pair with `cu_key_up`.
 *
 * Ownership: `key` is borrowed for the call. Thread-safe.
 */
cu_status_t cu_key_down(const cu_computer_t *computer, const char *key, cu_modifiers_t modifiers);

/**
 * Release a key pressed with `cu_key_down`; arguments as for `cu_key_down`. Thread-safe.
 */
cu_status_t cu_key_up(const cu_computer_t *computer, const char *key, cu_modifiers_t modifiers);

/**
 * Release every key and mouse button this computer's input driver is still holding. Call it
 * when your agent stops or is interrupted. Thread-safe.
 */
cu_status_t cu_release_all(const cu_computer_t *computer);

/**
 * Execute one action given as JSON — the same vocabulary the MCP server, CLI and daemon use:
 *
 * ```json
 * {"type":"click","at":{"x":10,"y":20},"button":"left","count":2}
 * {"type":"type_text","text":"hello"}
 * {"type":"key","chord":"cmd+s"}
 * {"type":"scroll","dy":120}
 * {"type":"drag","path":[{"x":0,"y":0},{"x":50,"y":50}],"duration_ms":200}
 * {"type":"press","element":"<element id>"}
 * {"type":"set_value","element":"<element id>","value":"text"}
 * {"type":"wait","ms":100}
 * ```
 *
 * Also `mouse_move`, `mouse_down`, `mouse_up`, `key_down`, `key_up`, `focus`.
 *
 * Ownership: `action_json` is borrowed for the call. Thread-safe.
 */
cu_status_t cu_perform(const cu_computer_t *computer, const char *action_json);

/**
 * Execute several actions in order. `actions_json` is a JSON array of the objects
 * `cu_perform` accepts.
 *
 * With `stop_on_error` non-zero, execution stops at the first failing action and the rest are
 * skipped; with 0 every action is attempted. `stop_on_error` is a flag byte: any non-zero
 * value is true (a C `bool` converts as usual). The return value is `CU_OK` only if every
 * action succeeded; otherwise it is the status of the first failure, which is also the
 * thread's last error. Against a daemon backend the batch is sent in a single round trip.
 *
 * `report_json` (optional, may be NULL) receives one entry per action:
 * `{"completed":1,"steps":[{"status":"ok"},{"status":"error","code":"stale_element",
 * "message":"..."},{"status":"skipped"}]}` — it is written whenever the actions were parsed,
 * including when the call returns an error. `completed` (optional, may be NULL) receives the
 * number of actions that succeeded.
 *
 * Ownership: `actions_json` is borrowed for the call; `*report_json` is a string to release
 * with `cu_string_free`. Thread-safe; actions from concurrent batches on an in-process
 * backend may interleave.
 */
cu_status_t cu_perform_batch(const cu_computer_t *computer,
                             const char *actions_json,
                             uint8_t stop_on_error,
                             char **report_json,
                             size_t *completed);

/**
 * Whether this process may use the accessibility API, written to `*out`. On a real Mac that
 * is the Accessibility permission in System Settings. Never prompts. Thread-safe.
 */
cu_status_t cu_ax_is_trusted(const cu_computer_t *computer, bool *out);

/**
 * Read an accessibility tree into a snapshot.
 *
 * `options` may be NULL for the defaults (frontmost app, visible elements, no limits).
 * Needs the Accessibility permission on a real machine.
 *
 * Ownership: `options` is borrowed for the call. `*out` receives a new tree for
 * `cu_tree_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_tree_capture(const cu_computer_t *computer,
                            const cu_tree_options_t *options,
                            cu_tree_t **out);

/**
 * Build a tree snapshot from JSON in the format `cu_tree_json` produces, e.g. one saved
 * earlier or received from another process, to query it offline.
 *
 * Ownership: `json` is borrowed for the call. `*out` receives a new tree for
 * `cu_tree_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_tree_from_json(const char *json, cu_tree_t **out);

/**
 * Destroy a tree handle. NULL is ignored.
 *
 * Ownership: consumes the handle. Must not race with other calls on the same handle.
 */
void cu_tree_destroy(cu_tree_t *tree);

/**
 * Node count, owning pid and truncation flag of a tree, written to `*out`. Thread-safe.
 */
cu_status_t cu_tree_info(const cu_tree_t *tree, cu_tree_info_t *out);

/**
 * The whole tree as JSON:
 * `{"pid":4242,"app_name":"MockApp","root":{"id":"...","role":"AXApplication","title":"...",
 * "frame":{"x":0,"y":0,"width":10,"height":10},"enabled":true,"actions":["AXPress"],
 * "children":[...]},"truncated":false}`.
 *
 * This is the raw tree and can be large; prefer `cu_observation_text` for something to show
 * a language model.
 *
 * Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
 */
cu_status_t cu_tree_json(const cu_tree_t *tree, char **out);

/**
 * Find every element matching a selector, in document order.
 *
 * Selectors read like CSS for accessibility trees: `button[title="OK"]:enabled`,
 * `window[title~="mock"] textfield`, `#identifier`, `"Label"`, `button:nth(2)`. No match is
 * not an error: the list is simply empty. A malformed selector is `CU_ERR_INVALID_ARGUMENT`
 * with the position of the problem in the message.
 *
 * Ownership: `selector` is borrowed for the call. `*out` receives a new list for
 * `cu_matches_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_tree_query(const cu_tree_t *tree, const char *selector, cu_matches_t **out);

/**
 * Rank a tree's elements against a loose description such as `"ok button"` or `"search"`,
 * best first, each with a `score` in 0..=1. `limit` caps the number of results (0 = 10).
 *
 * Ownership: `description` is borrowed for the call. `*out` receives a new list for
 * `cu_matches_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_tree_find(const cu_tree_t *tree,
                         const char *description,
                         size_t limit,
                         cu_matches_t **out);

/**
 * Generate a selector that matches exactly the element at `path` (a `cu_match_t.path`) in
 * this tree — a stable way to find the same element again in a later snapshot.
 *
 * Ownership: `path` is borrowed for the call; `*out` receives a string to release with
 * `cu_string_free`. Returns `CU_ERR_NOT_FOUND` if the path does not exist. Thread-safe.
 */
cu_status_t cu_tree_selector_for(const cu_tree_t *tree, const char *path, char **out);

/**
 * Read the frontmost application's tree and run a selector against it in one call. See
 * `cu_tree_query`; use `cu_tree_capture` + `cu_tree_query` to run several queries against
 * one snapshot.
 *
 * Ownership: `selector` is borrowed for the call. `*out` receives a new list for
 * `cu_matches_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_query(const cu_computer_t *computer, const char *selector, cu_matches_t **out);

/**
 * Number of entries in a match list, written to `*out`. Thread-safe.
 */
cu_status_t cu_matches_count(const cu_matches_t *matches, size_t *out);

/**
 * Copy entry `index` (0-based) of a match list into `*out`.
 *
 * Ownership: the strings in `*out` are borrowed from `matches` and valid until
 * `cu_matches_destroy`. Returns `CU_ERR_INVALID_ARGUMENT` if `index` is out of range.
 * Thread-safe.
 */
cu_status_t cu_matches_get(const cu_matches_t *matches, size_t index, cu_match_t *out);

/**
 * Destroy a match list. NULL is ignored.
 *
 * Ownership: consumes the handle and invalidates every string obtained through
 * `cu_matches_get` on it. Must not race with other calls on the same handle.
 */
void cu_matches_destroy(cu_matches_t *matches);

/**
 * Re-read one element by id as JSON (same shape as a node of `cu_tree_json`, without
 * children). Returns `CU_ERR_STALE_ELEMENT` if the element is gone.
 *
 * Ownership: `element_id` is borrowed; `*out` receives a string for `cu_string_free`. Thread-safe.
 */
cu_status_t cu_element_json(const cu_computer_t *computer, const char *element_id, char **out);

/**
 * The current frame of an element in global points, written to `*out`. Returns
 * `CU_ERR_NOT_FOUND` if the element has no frame, `CU_ERR_STALE_ELEMENT` if it is gone.
 *
 * Ownership: `element_id` is borrowed for the call. Thread-safe.
 */
cu_status_t cu_element_frame(const cu_computer_t *computer, const char *element_id, cu_rect_t *out);

/**
 * The deepest element at a global point, as JSON (no children).
 *
 * Ownership: `*out` receives a string for `cu_string_free`. Thread-safe.
 */
cu_status_t cu_element_at_json(const cu_computer_t *computer, double x, double y, char **out);

/**
 * The element with keyboard focus, as JSON (no children). `CU_ERR_NOT_FOUND` if nothing is focused.
 *
 * Ownership: `*out` receives a string for `cu_string_free`. Thread-safe.
 */
cu_status_t cu_focused_element_json(const cu_computer_t *computer, char **out);

/**
 * Press an element (the `AXPress` accessibility action) without moving the mouse.
 *
 * Ownership: `element_id` is borrowed for the call. Thread-safe.
 */
cu_status_t cu_element_press(const cu_computer_t *computer, const char *element_id);

/**
 * Perform a named accessibility action on an element, e.g. `"AXShowMenu"`, `"AXIncrement"`.
 * The actions an element supports are listed in its JSON. `CU_ERR_UNSUPPORTED` if it has no
 * such action.
 *
 * Ownership: both strings are borrowed for the call. Thread-safe.
 */
cu_status_t cu_element_perform(const cu_computer_t *computer,
                               const char *element_id,
                               const char *action);

/**
 * Set an element's value through accessibility (e.g. replace a text field's contents).
 *
 * Ownership: both strings are borrowed for the call. Thread-safe.
 */
cu_status_t cu_element_set_value(const cu_computer_t *computer,
                                 const char *element_id,
                                 const char *value);

/**
 * Give an element keyboard focus through accessibility.
 *
 * Ownership: `element_id` is borrowed for the call. Thread-safe.
 */
cu_status_t cu_element_focus(const cu_computer_t *computer, const char *element_id);

/**
 * Observe the machine: read the frontmost app's accessibility tree, prune it, number the
 * interactive elements, and fall back to OCR when the tree is poor.
 *
 * Missing permissions do not fail the call; the observation then carries less and says why
 * in its notes. `options_json` may be NULL for the balanced defaults, or a JSON object
 * overriding only the fields you care about, e.g. `{"ocr":"off"}`, `{"screenshot":true}`,
 * `{"max_windows":3,"tree":{"max_depth":40}}`.
 *
 * Ownership: `options_json` is borrowed for the call. `*out` receives a new observation for
 * `cu_observation_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_observe(const cu_computer_t *computer,
                       const char *options_json,
                       cu_observation_t **out);

/**
 * Build an observation from a tree snapshot alone (no backend calls, no OCR), e.g. to
 * render a tree you captured earlier. `options_json` as for `cu_observe`.
 *
 * Ownership: `options_json` is borrowed for the call. `*out` receives a new observation for
 * `cu_observation_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_tree_observe(const cu_tree_t *tree,
                            const char *options_json,
                            cu_observation_t **out);

/**
 * Destroy an observation. NULL is ignored.
 *
 * Ownership: consumes the handle. Must not race with other calls on the same handle.
 */
void cu_observation_destroy(cu_observation_t *observation);

/**
 * Render an observation as compact text for a language model:
 *
 * ```text
 * app: MockApp
 * windows: "Mock Window"
 * window "Mock Window"
 *   [1] textfield "Name"
 *   [2] button "OK"
 * ```
 *
 * `format` is a `CU_OBSERVE_*` value. `token_budget` keeps the output under roughly that many
 * tokens by dropping the least relevant elements (0 = no limit). `with_coordinates` non-zero
 * adds each mark's click point in global points; it is a flag byte, any non-zero value is
 * true (a C `bool` converts as usual). The bracketed numbers are mark indices for
 * `cu_observation_mark` and `cu_observation_click`.
 *
 * Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
 */
cu_status_t cu_observation_text(const cu_observation_t *observation,
                                cu_observe_format_t format,
                                size_t token_budget,
                                uint8_t with_coordinates,
                                char **out);

/**
 * Render with full control. `options_json` overrides fields of the default render options,
 * e.g. `{"format":"compact","coords":"frame","max_label":40,"max_elements":50,
 * "token_budget":800,"include_text":true}`. The result is JSON:
 * `{"text":"...","tokens":123,"marks_shown":10,"marks_total":12,...}`.
 *
 * Ownership: `options_json` is borrowed (NULL = defaults); `*out` receives a string to
 * release with `cu_string_free`. Thread-safe.
 */
cu_status_t cu_observation_render_json(const cu_observation_t *observation,
                                       const char *options_json,
                                       char **out);

/**
 * The whole observation as JSON: app, windows, focused element, every mark with its role,
 * label, frame, click point and element id, plus timings and notes. For programs; use
 * `cu_observation_text` for models.
 *
 * Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
 */
cu_status_t cu_observation_json(const cu_observation_t *observation, char **out);

/**
 * Number of marks in an observation, written to `*out`. Mark indices are not necessarily
 * `0..count`; enumerate them with `cu_observation_mark_at`. Thread-safe.
 */
cu_status_t cu_observation_mark_count(const cu_observation_t *observation, size_t *out);

/**
 * Look up the mark a model referred to by number (the `[12]` in the rendered text).
 * Returns `CU_ERR_NOT_FOUND` if there is no such mark. Thread-safe.
 */
cu_status_t cu_observation_mark(const cu_observation_t *observation,
                                uint32_t index,
                                cu_mark_t *out);

/**
 * The `position`-th mark in reading order (0-based, below `cu_observation_mark_count`), for
 * enumerating marks. Returns `CU_ERR_INVALID_ARGUMENT` if out of range. Thread-safe.
 */
cu_status_t cu_observation_mark_at(const cu_observation_t *observation,
                                   size_t position,
                                   cu_mark_t *out);

/**
 * The element id behind mark `index`, for `cu_element_*` calls. `*out` is set to NULL (and
 * the call still succeeds) when the mark has none, e.g. text found only by OCR.
 *
 * Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
 */
cu_status_t cu_observation_mark_element_id(const cu_observation_t *observation,
                                           uint32_t index,
                                           char **out);

/**
 * Act on "click 12": perform the best action for mark `index` on `computer` — an
 * accessibility press when the element supports it (no mouse movement), otherwise a click at
 * its point. `computer` should be the one the observation was taken from.
 *
 * Returns `CU_ERR_NOT_FOUND` for an unknown mark and `CU_ERR_UNSUPPORTED` for one that has
 * neither an element nor a point. Thread-safe.
 */
cu_status_t cu_observation_click(const cu_computer_t *computer,
                                 const cu_observation_t *observation,
                                 uint32_t index);

/**
 * Running applications as a JSON array:
 * `[{"pid":4242,"name":"MockApp","bundle_id":"com.example.MockApp","path":"/Applications/MockApp.app","active":true,"hidden":false}]`.
 *
 * Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
 */
cu_status_t cu_apps_json(const cu_computer_t *computer,
                         char **out);

/**
 * The frontmost application as a JSON object (one entry of `cu_apps_json`).
 *
 * Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
 */
cu_status_t cu_frontmost_app_json(const cu_computer_t *computer, char **out);

/**
 * Process id of the frontmost application, written to `*out`. Thread-safe.
 */
cu_status_t cu_frontmost_app_pid(const cu_computer_t *computer, int32_t *out);

/**
 * All windows, front to back, as a JSON array:
 * `[{"id":1,"pid":4242,"app_name":"MockApp","title":"Mock Window","bounds":{...},"layer":0,"on_screen":true}]`.
 *
 * Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
 */
cu_status_t cu_windows_json(const cu_computer_t *computer,
                            char **out);

/**
 * All windows, front to back, as structs. Writes up to `capacity` entries to `out` and the
 * total number of windows to `*count`; call with `capacity` 0 (and `out` NULL) to size the array.
 *
 * Ownership: `out` is caller storage for `capacity` structs; `count` may be NULL. Thread-safe.
 */
cu_status_t cu_windows(const cu_computer_t *computer,
                       cu_window_t *out,
                       size_t capacity,
                       size_t *count);

/**
 * Launch an application (or bring it forward if already running) by bundle id, name or path.
 * Its process id is written to `*pid` (may be NULL).
 *
 * Ownership: `app` is borrowed for the call. Thread-safe.
 */
cu_status_t cu_app_launch(const cu_computer_t *computer, const char *app, int32_t *pid);

/**
 * Bring the application with process id `pid` to the front. Thread-safe.
 */
cu_status_t cu_app_activate(const cu_computer_t *computer, int32_t pid);

/**
 * Ask the application with process id `pid` to quit. Thread-safe.
 */
cu_status_t cu_app_quit(const cu_computer_t *computer, int32_t pid);

/**
 * Hide the application with process id `pid`. `CU_ERR_UNSUPPORTED` on backends without it.
 * Thread-safe.
 */
cu_status_t cu_app_hide(const cu_computer_t *computer, int32_t pid);

/**
 * Unhide the application with process id `pid`. `CU_ERR_UNSUPPORTED` on backends without it.
 * Thread-safe.
 */
cu_status_t cu_app_unhide(const cu_computer_t *computer, int32_t pid);

/**
 * Raise the window with id `window_id` and make it key. Thread-safe.
 */
cu_status_t cu_window_focus(const cu_computer_t *computer, uint32_t window_id);

/**
 * Open a URL or file path with its default handler.
 *
 * Ownership: `target` is borrowed for the call. Thread-safe.
 */
cu_status_t cu_open(const cu_computer_t *computer, const char *target);

/**
 * Recognise the text in `frame`. Returns `CU_ERR_UNSUPPORTED` when the computer has no text
 * recogniser (see `cu_computer_has_ocr`).
 *
 * Ownership: `*out` receives a new list for `cu_text_regions_destroy`; NULL on failure.
 * Thread-safe.
 */
cu_status_t cu_recognize_text(const cu_computer_t *computer,
                              const cu_frame_t *frame,
                              cu_text_regions_t **out);

/**
 * Recognise the text in `frame` and return it as a JSON array:
 * `[{"text":"OK","bounds":{"x":330,"y":408,"width":20,"height":14},"confidence":1.0}]`.
 *
 * Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
 */
cu_status_t cu_recognize_text_json(const cu_computer_t *computer,
                                   const cu_frame_t *frame,
                                   char **out);

/**
 * Number of text regions in a list, written to `*out`. Thread-safe.
 */
cu_status_t cu_text_regions_count(const cu_text_regions_t *regions, size_t *out);

/**
 * Copy entry `index` (0-based) of a text list into `*out`.
 *
 * Ownership: `out->text` is borrowed from `regions`, valid until `cu_text_regions_destroy`.
 * Returns `CU_ERR_INVALID_ARGUMENT` if `index` is out of range. Thread-safe.
 */
cu_status_t cu_text_regions_get(const cu_text_regions_t *regions,
                                size_t index,
                                cu_text_region_t *out);

/**
 * Destroy a text list. NULL is ignored.
 *
 * Ownership: consumes the handle and invalidates every `text` pointer obtained from it.
 */
void cu_text_regions_destroy(cu_text_regions_t *regions);

/**
 * Version of the JSON vocabulary of the functions in this section (`cu_bridge::BRIDGE_VERSION`),
 * and of the conformance vectors that pin it.
 *
 * Thread-safe; never fails.
 */
uint32_t cu_bridge_version(void);

/**
 * Create a cancellation token.
 *
 * Ownership: `*out` receives a new handle for `cu_cancel_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_cancel_create(cu_cancel_t **out);

/**
 * Fire a token: every call blocked under it returns `CU_ERR_CANCELLED` promptly, and every
 * later call it is passed to fails the same way without doing anything. `reason` (may be
 * NULL) ends up in the error message; the first reason given wins.
 *
 * Ownership: `reason` is borrowed for the call. Thread-safe, including against calls that
 * are using the token.
 */
cu_status_t cu_cancel_fire(const cu_cancel_t *cancel, const char *reason);

/**
 * Whether a token has been fired, written to `*out`. Thread-safe.
 */
cu_status_t cu_cancel_is_fired(const cu_cancel_t *cancel, bool *out);

/**
 * Destroy a cancellation token. NULL is ignored.
 *
 * Ownership: consumes the handle. Must not run while a call that was passed the token is
 * still in progress (fire it, wait for the call to return, then destroy).
 */
void cu_cancel_destroy(cu_cancel_t *cancel);

/**
 * Wait until the screen has been quiet for a short period.
 *
 * `options_json` (NULL = defaults): `{"quiet_ms":100,"min_wait_ms":0,"max_wait_ms":3000,
 * "reaction_window_ms":0,"region":{"x":0,"y":0,"width":100,"height":100},"poll_ms":10,
 * "capture":{"max_dimension":640},"masks":[...],"ignore_area":0,"noise":true}`.
 *
 * `report_json` (optional, may be NULL) receives `{"outcome":"stable"|"timeout",
 * "elapsed_ms":..,"changed":..,"net_changed":..,"changed_bounds":..,"changed_rects":[..],
 * "changed_fraction":..,"samples":..}`. Running out of `max_wait_ms` is not an error: the
 * outcome says so. `frame` (optional, may be NULL) receives the last frame captured — after
 * a stable outcome that is the settled screen, so there is no need to capture again.
 *
 * Returns `CU_ERR_CANCELLED` when `cancel` (may be NULL) fires, and
 * `CU_ERR_PERMISSION_DENIED` when the screen cannot be captured.
 *
 * Ownership: strings are borrowed for the call; `*report_json` is released with
 * `cu_string_free`, `*frame` with `cu_frame_destroy` (it may be NULL even on success).
 * Thread-safe.
 */
cu_status_t cu_settle(const cu_computer_t *computer,
                      const char *options_json,
                      const cu_cancel_t *cancel,
                      char **report_json,
                      cu_frame_t **frame);

/**
 * Perform `actions_json` (a JSON array of the objects `cu_perform` accepts), then wait for
 * the screen to settle — and say whether anything happened.
 *
 * `options_json` as for `cu_settle`, with a 250 ms `reaction_window_ms` by default.
 * `report_json` (optional) receives `{"effect":"no_change"|"settled"|"unsettled",
 * "performed":n,"action_ms":..,"elapsed_ms":..,"settle":{...}}`: `no_change` means the
 * action probably had no effect. `frame` (optional) receives the settled screen.
 *
 * An action that fails returns its error; earlier actions were performed. Malformed options
 * are reported before any input is sent. `CU_ERR_CANCELLED` when `cancel` fires (waits
 * inside the batch are interruptible; input already sent stays sent).
 *
 * Ownership: as for `cu_settle`. Thread-safe.
 */
cu_status_t cu_act_and_settle(const cu_computer_t *computer,
                              const char *actions_json,
                              const char *options_json,
                              const cu_cancel_t *cancel,
                              char **report_json,
                              cu_frame_t **frame);

/**
 * Wait for a condition, with a deadline and cancellation.
 *
 * `condition_json` is one of:
 *
 * ```json
 * {"type":"element","selector":"button[title=\"OK\"]","state":"enabled"}
 * {"type":"element","id":"<element id>","state":"gone"}
 * {"type":"element","label":"Name","state":"value","value":{"contains":"sam"}}
 * {"type":"window","title":"Save","app":"TextEdit","state":"exists"}
 * {"type":"app","name":"TextEdit","state":"frontmost"}
 * {"type":"text","text":"Submit","gone":false}
 * {"type":"screen_change","region":{"x":0,"y":0,"width":100,"height":100}}
 * {"type":"focus_change"}
 * {"type":"delay","ms":250}
 * ```
 *
 * Element states: `exists` (default), `gone`, `enabled`, `disabled`, `focused`, `value`;
 * window states: `exists`, `gone`, `frontmost`; app states: `running`, `gone`, `frontmost`.
 * `options_json` (NULL = defaults): `{"timeout_ms":5000,"poll_ms":<fixed interval>}`.
 *
 * `result_json` (optional, may be NULL) receives `{"elapsed_ms":..,"polls":n,"value":..}`
 * where `value` is the matched element, window, app or text region (`null` for `gone`
 * states and `delay`).
 *
 * Returns `CU_ERR_TIMEOUT` when the deadline passes, `CU_ERR_CANCELLED` when `cancel` (may
 * be NULL) fires, `CU_ERR_INVALID_ARGUMENT` for a malformed condition (before any waiting).
 *
 * Ownership: strings are borrowed for the call; `*result_json` is released with
 * `cu_string_free`. Thread-safe.
 */
cu_status_t cu_wait_for(const cu_computer_t *computer,
                        const char *condition_json,
                        const char *options_json,
                        const cu_cancel_t *cancel,
                        char **result_json);

/**
 * Create a stateful observer. `options_json` (NULL = balanced defaults) overrides observe
 * options as for `cu_observe`, e.g. `{"ocr":"off"}`.
 *
 * Ownership: `options_json` is borrowed for the call. `*out` receives a new handle for
 * `cu_observer_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_observer_create(const char *options_json, cu_observer_t **out);

/**
 * Observe one turn through `computer` and render it.
 *
 * `render_json` (NULL = outline defaults) is render options as for
 * `cu_observation_render_json`. `turn_json` (optional, may be NULL) receives
 * `{"text":"...","tokens":n,"full":bool,"turn":n,"marks":[indices],"delta":{...}|null}`:
 * `text` is the full observation on the first turn (or when a delta would not be smaller),
 * otherwise only the changes; `delta` lists appeared / disappeared / changed marks.
 * `observation` (optional, may be NULL) receives the observation itself, for
 * `cu_observation_mark` and `cu_observation_click`.
 *
 * Ownership: `render_json` is borrowed; `*turn_json` is released with `cu_string_free`,
 * `*observation` with `cu_observation_destroy`. Thread-safe.
 */
cu_status_t cu_observer_observe(const cu_observer_t *observer,
                                const cu_computer_t *computer,
                                const char *render_json,
                                char **turn_json,
                                cu_observation_t **observation);

/**
 * Number of turns observed since creation or the last `cu_observer_reset`, written to `*out`.
 * Thread-safe.
 */
cu_status_t cu_observer_turns(const cu_observer_t *observer, uint64_t *out);

/**
 * Forget everything: the next turn is a first turn and numbering starts over. Call it when
 * the agent's context is cleared, since old numbers then mean nothing to it. Thread-safe.
 */
cu_status_t cu_observer_reset(const cu_observer_t *observer);

/**
 * Destroy an observer. NULL is ignored.
 *
 * Ownership: consumes the handle. Must not race with other calls on the same handle.
 */
void cu_observer_destroy(cu_observer_t *observer);

/**
 * The agent step in one call: perform actions, wait for the UI to react, and observe.
 *
 * `request_json`:
 *
 * ```json
 * {"actions":[{"type":"click","at":{"x":10,"y":20}},{"type":"type_text","text":"hi"}],
 *  "settle":true,
 *  "wait_for":{"type":"element","selector":"button[title=\"Done\"]"},
 *  "wait":{"timeout_ms":2000},
 *  "observe":{"format":"outline","token_budget":800,"options":{"ocr":"off"}}}
 * ```
 *
 * Every key is optional. `settle` is `true` (default), `false`, or settle options;
 * `wait_for` / `wait` are a `cu_wait_for` condition and its options; `observe` is `false`
 * (default), `true`, or render options plus an optional `options` object of observe
 * options. With an `observer` (may be NULL) the observation is a turn of that observer —
 * stable numbers and deltas — and `observe.options` must be absent. The whole request is
 * validated before the first action runs.
 *
 * `report_json` (optional) receives `{"performed":n,"effect":"no_change"|"settled"|
 * "unsettled"|"performed","settle":{..}|null,"waited":{..}|null,"observation":{"text":..,
 * "tokens":n,"full":bool,"turn":n,"marks":[..],"delta":..}|null}`. `observation` (optional)
 * receives the observation, `frame` (optional) the settled screen; each stays NULL when the
 * step produced none.
 *
 * A failing action, a wait that times out, or a fired `cancel` (may be NULL) is returned as
 * that error; earlier stages have already happened.
 *
 * Ownership: `request_json` is borrowed; `*report_json` is released with `cu_string_free`,
 * `*observation` with `cu_observation_destroy`, `*frame` with `cu_frame_destroy`. Thread-safe.
 */
cu_status_t cu_step(const cu_computer_t *computer,
                    const cu_observer_t *observer,
                    const char *request_json,
                    const cu_cancel_t *cancel,
                    char **report_json,
                    cu_observation_t **observation,
                    cu_frame_t **frame);

/**
 * Draw a set-of-marks overlay on a copy of `frame`: an outline and a numbered tag per mark,
 * so a vision model can say "click 12" about the picture.
 *
 * `marks_json` is an array of `{"rect":{"x":..,"y":..,"width":..,"height":..},"label":"12"}`
 * with rectangles in global points. `style_json` (NULL = defaults):
 * `{"thickness":1.5,"font_scale":2,"fill_alpha":0,"palette":["#e61928",[20,110,240]]}`.
 * Marks entirely outside the frame are not drawn.
 *
 * Ownership: both strings are borrowed; `frame` is unchanged. `*out` receives a new frame
 * for `cu_frame_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_frame_annotate(const cu_frame_t *frame,
                              const char *marks_json,
                              const char *style_json,
                              cu_frame_t **out);

/**
 * `cu_frame_annotate` with the marks of an observation: every mark that has a frame is
 * outlined and tagged with its number.
 *
 * Ownership: as for `cu_frame_annotate`. Thread-safe.
 */
cu_status_t cu_frame_annotate_observation(const cu_frame_t *frame,
                                          const cu_observation_t *observation,
                                          const char *style_json,
                                          cu_frame_t **out);

/**
 * What changed between two frames of the same size and format, as JSON:
 * `{"identical":false,"changed_fraction":0.01,"changed_tiles":4,"total_tiles":400,
 * "rects":[{"x":0,"y":0,"width":64,"height":32}],"bounding":{...},"bounds":{...}}` —
 * `rects` and `bounding` in pixels, `bounds` in global points (through `b`).
 *
 * `options_json` (NULL = defaults): `{"tile":32,"tolerance":0,"max_rects":8,"merge_slack":0.25}`.
 * Frames of different size or format are `CU_ERR_INVALID_ARGUMENT`.
 *
 * Ownership: `options_json` is borrowed; `*out` receives a string to release with
 * `cu_string_free`. Thread-safe.
 */
cu_status_t cu_frame_diff_json(const cu_frame_t *a,
                               const cu_frame_t *b,
                               const char *options_json,
                               char **out);

/**
 * A 64-bit hash of a frame's pixels (size, format and every visible byte; row padding,
 * bounds and timestamps do not count), written to `*out`. Equal pictures hash equal across
 * processes and languages; the other bindings print it as 16 lowercase hex digits
 * (`"%016llx"`). Thread-safe.
 */
cu_status_t cu_frame_content_hash(const cu_frame_t *frame, uint64_t *out);

/**
 * Whether two frames show exactly the same pixels (false when size or format differ),
 * written to `*out`. Thread-safe.
 */
cu_status_t cu_frame_equal(const cu_frame_t *a, const cu_frame_t *b, bool *out);

/**
 * Subscribe to events from the daemon behind `computer` (a `CU_BACKEND_DAEMON` computer;
 * anything else is `CU_ERR_UNSUPPORTED`). The subscription uses its own connection.
 *
 * `request_json` is an array of topics, `["frames","focus","apps","kill_switch"]`, or
 * `{"topics":[...],"interval_ms":0,"capture":{...},"transport":"auto"}`.
 *
 * Ownership: `request_json` is borrowed for the call. `*out` receives a new handle for
 * `cu_events_destroy`; NULL on failure. Thread-safe.
 */
cu_status_t cu_subscribe(const cu_computer_t *computer,
                         const char *request_json,
                         cu_events_t **out);

/**
 * Wait for the next event.
 *
 * `timeout_ms` is how long to wait; a negative value waits until an event arrives, the
 * stream is closed or `cancel` (may be NULL) fires. `*event_json` receives
 * `{"seq":3,"event":"focus_changed","data":{"app":{...}}}` (events: `frame`,
 * `focus_changed`, `app_launched`, `app_terminated`, `kill_switch`, `shutdown`; a gap in
 * `seq` means the daemon dropped events) — or NULL, with `CU_OK`, when the timeout passed
 * or the stream is closed (`cu_events_is_closed` tells which). `frame` (optional, may be
 * NULL) receives the pixels of a `frame` event when the subscription's transport delivers
 * them.
 *
 * Returns `CU_ERR_CANCELLED` when `cancel` fires and `CU_ERR_IO` once when the daemon goes
 * away (the stream is closed after that).
 *
 * Ownership: `*event_json` is released with `cu_string_free`, `*frame` with
 * `cu_frame_destroy`. Thread-safe.
 */
cu_status_t cu_events_next(const cu_events_t *events,
                           int64_t timeout_ms,
                           const cu_cancel_t *cancel,
                           char **event_json,
                           cu_frame_t **frame);

/**
 * Stop an event stream: a blocked `cu_events_next` returns `CU_OK` with a NULL event within
 * about 50 ms, and later calls return at once. Idempotent. Thread-safe, including against a
 * reader blocked on the same handle.
 */
cu_status_t cu_events_close(const cu_events_t *events);

/**
 * Whether an event stream has ended (closed by `cu_events_close` or by the daemon going
 * away), written to `*out`. Thread-safe.
 */
cu_status_t cu_events_is_closed(const cu_events_t *events, bool *out);

/**
 * Destroy an event stream, ending the daemon-side subscription. NULL is ignored.
 *
 * Ownership: consumes the handle. Must not race with other calls on the same handle: close
 * it and let readers return first.
 */
void cu_events_destroy(cu_events_t *events);

/**
 * 0 when this library was built to catch Rust panics (`CU_ERR_PANIC`), 1 when it was built
 * with `panic = "abort"` and a panic would end the process. See the README's section on
 * panics. Thread-safe; never fails.
 */
uint32_t cu_panic_aborts(void);

/**
 * Deliberately panic inside the library, so an embedder can check what its build does
 * with a panic. In a library built with unwinding (the default for `scripts/install.sh`)
 * this returns `CU_ERR_PANIC` and the thread's last error says
 * `internal panic: cu_selftest_panic`; in one built with `panic = "abort"` it terminates the
 * process — check `cu_panic_aborts()` first. No other effect. Thread-safe.
 */
cu_status_t cu_selftest_panic(void);

#ifdef __cplusplus
}  // extern "C"
#endif  // __cplusplus

#endif  /* COMPUTER_USE_H */
