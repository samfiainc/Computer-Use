# CUTestApp control protocol (version 1)

The app listens on a Unix domain stream socket. The path comes from `--socket PATH`, else
`$CU_TESTAPP_SOCKET`, else `/tmp/cu-testapp-<uid>.sock`. The socket is created with mode
0600, any stale file at that path is replaced, and it is removed when the app exits.

## Framing

- Requests and responses are UTF-8 JSON objects, **one per line** (`\n`-terminated).
- Each connection handles its requests in order and answers each with exactly one line. The
  exception is `subscribe`, which turns the connection into an event stream. Open several
  connections if you need concurrency. Each one gets its own thread in the app.
- Every request has `"cmd"`. If a request has `"req_id"` (any JSON value), the response echoes it.
- Every response has `"ok": true|false`. Failures look like `{"ok":false,"error":"..."}`.
- A malformed line gets an error response and the connection stays open.
- Commands that touch the UI run on the app's main thread. If the main thread doesn't respond
  within 10 s, the reply is `"main thread busy"`.

## Coordinates and clocks

- **Global** coordinates: points, origin top-left of the main display, y down (the `cu_core`
  convention). Rects are `{"x","y","width","height"}` (the shape of `cu_core::Rect`).
- **Content** coordinates: points relative to a window's content area, origin top-left.
  `frame` fields and `layout.json` use these.
- `t_ns`, `event_ts_ns`, `recv_ns`, `draw_ns`, `vsync_ns`, `target_ns`: `CLOCK_UPTIME_RAW` in
  ns. This is the same clock as `mach_absolute_time()` converted to ns, `CGEventGetTimestamp`,
  `NSEvent.timestamp` and `CACurrentMediaTime()`.
- `wall_ns`: `CLOCK_REALTIME` in ns, for correlating with logs.

## Commands

| cmd | parameters | response (besides `ok`) |
|---|---|---|
| `ping` | — | `pid`, `version`, `protocol` (1), `bundle_id`, `socket`, `window_mode`, `last_seq`, `t_ns` |
| `read` | `since` (seq, default 0: only entries with `seq > since`), `limit` (default 10000), `type` or `types` (filter), `id` (filter) | `events` (array of journal records, oldest first), `last_seq`, `dropped` (entries lost to the 100k cap), `more` (limit reached) |
| `clear` | — | `cleared` (count), `last_seq` |
| `reset` | `clear_journal` (default true) | `last_seq`. Closes the popover, alert, sheet and second window. Restores every control, scroll position, tab, selection, counter, the menu toggle and the probe to launch state. Puts the main window back at its launch frame and focus back on the content view. Then clears the journal (unless `clear_journal:false`) and appends one `reset` record. Nothing in between is journaled. |
| `query` | `id` | a control description (below) |
| `query_all` | optional `kind`, `container` filters | `controls`: array of control descriptions |
| `layout` | — | `layout`: the same object as `layout.json` |
| `window_info` | — | `pid`, `active`, `windows` (window descriptions), `screens` (`frame`, `visible_frame`, `scale`, `name`, all global), `main_screen_height`, `appearance` |
| `set_frame` | `window` (`main` default, `second`, `sheet`), `x`, `y`, `width`, `height`, `of` (`content` default, or `window`, which includes the title bar) | the window description after the move |
| `hit_test` | `window` (default `main`), `x`, `y` (content coordinates) | `id`: the registered control under the point, or null |
| `row_frame` | `id` (`table` or `outline`), `row` | `frame` (main content coords), `screen_frame` (global), `fully_visible` |
| `open` | `what`: `sheet`, `alert`, `popover`, `second` | — (error in hidden mode, or if a sheet is already attached) |
| `probe` | `enabled` (bool) | `enabled` |
| `probe_flip` | — | `flip`, `color`, `requested_ns`. A `probe` record follows once the colour has been drawn. Error if the probe is off. |
| `wait` | `since` (default 0), `type`/`types`, `id`, `timeout_ms` (default 5000) | `event`: the first matching record with `seq > since`. If none arrives in time, `{"ok":false,"error":"timeout"}`. |
| `subscribe` | `since` (default: current `last_seq`), `type`/`types`, `id` | first a line `{"ok":true,"subscribed":true,"since":N}`, then every matching record as its own line as it is appended, until the client disconnects |
| `quit` | — | replies, then terminates the app |

The pattern for "act, then verify" without races:

```
seq = ping().last_seq           # or the last_seq of any earlier response
<inject the click>
wait(since=seq, type="action", id="push_button", timeout_ms=2000)
```

### Control description (`query`)

```json
{"ok":true,"id":"push_button","kind":"push_button","role":"AXButton","container":"main",
 "window":"main","value":0,"frame":{"x":20,"y":20,"width":120,"height":32},
 "screen_frame":{"x":60,"y":100,"width":120,"height":32},
 "visible":true,"enabled":true,"focused":false}
```

- `frame`: content coordinates of the control's container (null when it can't be measured,
  e.g. a tab child whose tab isn't selected). `screen_frame`: global (null when not in a window).
- `visible`: its window is ordered in, it isn't hidden, and part of it is unclipped.
  `focused`: its window is key and the first responder is this control (or its field editor).
- `extra` (only some kinds): `popup` → `index`. `segmented` → `label`. `table` → `rows`,
  `row_height`, `first_visible_row`. `outline` → `rows`, `expanded` (paths). `drop_target` →
  `drops`. `canvas` → `last_hit`. `log_view` → `lines`. `scroll_view` → `document_size`. Menu items → `path`,
  `key_equivalent`, `enabled`.
- `tab` is present for controls inside `tab_view`.

### Window description

`name`, `title`, `number` (the CGWindowID), `frame` and `content_frame` (global), `visible`,
`key`, `main`, `miniaturized`, `occluded`.

## Journal records

Every record has `seq` (strictly increasing for the life of the process; never reused, even
after `clear`/`reset`), `type`, `t_ns` (when it was journaled), and `wall_ns`. Other fields by
type:

| type | fields |
|---|---|
| `launch` | `pid`, `window_mode`, `socket`, `content_frame` |
| `reset` | `cleared` |
| `mouse_down`, `mouse_up` | `button` (`"left"`, `"right"`, `"middle"` or `{"other":n}`), `clicks`, `mods`, `x`,`y` (content coords of `window`), `gx`,`gy` (global), `target` (control under the pointer or null), `window`, `event_ts_ns` |
| `mouse_drag` | same as above without `clicks` |
| `mouse_move` | same as `mouse_drag`. Only with `--log-mouse-moves`. |
| `scroll` | `dx`, `dy` (`scrollingDelta`), `precise`, `phase`, `momentum_phase` (`none`/`may_begin`/`began`/`stationary`/`changed`/`ended`/`cancelled`), `inverted`, location fields, `target`, `mods`, `event_ts_ns` |
| `key_down`, `key_up` | `keycode` (virtual key code), `chars`, `chars_ignoring_mods`, `repeat`, `mods`, `target` (focused control or null), `window`, `event_ts_ns` |
| `flags_changed` | `keycode`, `mods`, `window`, `event_ts_ns` |
| `action` | `id`, `value` (the control's new value, as `query` would return it). Tables also have `name`, outlines `row`. |
| `text_change` | `id`, `value` (full current text; secure fields too) |
| `text_commit` | `id`, `value`: editing ended (focus left, Return, Tab) |
| `focus` | `window`, `id` (focused control or null), `responder` (class name) |
| `window_key` | `window`, `key` (bool) |
| `app_active` | `active` (bool) |
| `window_open`, `window_close` | `window` |
| `window_move`, `window_resize` | `window`, `content_frame` (global) |
| `menu` | `id` (item identifier), `title`, `path` (titles from the top), `menu` (`main`/`context`/`popup`) |
| `menu_open`, `menu_close` | `menu` (top-level title, `context` or `popup`) |
| `sheet_open`, `sheet_close` | `id: "sheet"`. Close also has `result` (`ok`/`cancel`/`abort`) and `value` (the sheet's text field). |
| `alert_open`, `alert_close` | `id: "alert"`. Close also has `result` (`ok`/`cancel`/`other`/`abort`). |
| `popover_open`, `popover_close` | `id: "popover"` |
| `drag_begin` | `id: "drag_source"`, `value` (payload string) |
| `drag_enter`, `drag_exit` | `id: "drop_target"` |
| `drop` | `id: "drop_target"`, `value`, `drops` |
| `drag_end` | `id: "drag_source"`, `operation` (`copy`/`none`), `gx`, `gy` |
| `canvas_click` | `id: "canvas"`, `x`, `y` (canvas-local), `hit` (target name or null), `clicks` |
| `table_double_click` | `id: "table"`, `row` |
| `outline_expand`, `outline_collapse` | `id: "outline"`, `item` (path) |
| `probe_mode` | `id: "probe"`, `enabled` |
| `probe` | `id: "probe"`, `flip`, `color`, `color_hex`, `source` (`input`/`command`), `event_type`, `event_seq` (the input record's seq, when there is one), `event_ts_ns`, `recv_ns`, `draw_ns`, `event_to_draw_ns`, `vsync_ns`, `target_ns`. Superseded flips: `coalesced: true`. |

`mods` has the shape of `cu_core::Modifiers`: only the keys that are set (`cmd`, `shift`,
`alt`, `ctrl`, `fn`), plus `caps_lock`.

Input events are journaled as the app **dequeues** them (an `NSApplication.nextEvent`
override). This includes events consumed by AppKit's nested tracking loops, such as a push
button's mouse-up or a slider drag. A single click on a button therefore produces
`mouse_down` → `mouse_up` → `action`, in that order. An `NSEvent.addLocalMonitorForEvents`
monitor would miss the mouse-up.

## Example session

```
> {"cmd":"reset"}
< {"last_seq":12,"ok":true}
> {"cmd":"query","id":"checkbox"}
< {"container":"main","enabled":true,"focused":false,"frame":{"height":20,"width":160,"x":20,"y":64},"id":"checkbox","kind":"checkbox","ok":true,"role":"AXCheckBox","screen_frame":{"height":20,"width":160,"x":60,"y":144},"value":false,"visible":true,"window":"main"}
  ... click at (100, 154) ...
> {"cmd":"wait","since":12,"type":"action","id":"checkbox"}
< {"ok":true,"event":{"id":"checkbox","seq":15,"t_ns":723015330547750,"type":"action","value":true,"wall_ns":1795968547807222000}}
```

`nc -U /tmp/cu-testapp-$(id -u).sock` works for poking at it by hand.
