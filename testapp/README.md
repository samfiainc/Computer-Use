# CUTestApp — deterministic fixture app

A native macOS app (AppKit plus one SwiftUI window) with a known UI, so end-to-end tests and
benchmarks can do things like "click the button at X and check it registered" or "measure the
time from an input event to the changed pixels" without touching anyone's real apps.

- Every control has a stable accessibility identifier, a fixed frame and documented behaviour
  (tables below, machine-readable copy in [`layout.json`](layout.json)).
- Every user-visible interaction goes into an **event journal** with high-resolution
  timestamps. The journal is shown in a log pane and served over a **Unix domain socket** as
  JSON lines, along with commands to read and clear it, reset the UI, query any control,
  move or resize windows, and hit-test points. See [`PROTOCOL.md`](PROTOCOL.md).
- A **latency probe** view changes colour on every input event and reports when it was drawn.

It is not part of the Cargo workspace. You only need the Xcode command-line toolchain.

## Build, run, check

```sh
testapp/build.sh            # -> testapp/build/CUTestApp.app (incremental; --force to rebuild)
testapp/smoke.sh            # build, launch in the background, check the socket protocol, quit
python3 testapp/tools/gen_docs.py   # regenerate layout.json and the tables in this file
```

Launch without stealing focus (the app never activates itself unless you pass `--activate`):

```sh
open -g -n testapp/build/CUTestApp.app --args --socket /tmp/cu-testapp.sock
# or exec the binary directly, which makes the pid easy to get:
testapp/build/CUTestApp.app/Contents/MacOS/CUTestApp --hidden --socket /tmp/cu-testapp.sock &
```

| flag | meaning |
|---|---|
| `--origin X,Y` | main window content top-left in global points (default `40,80`) |
| `--size W,H` | main window content size (default `1100,760`) |
| `--frame X,Y,W,H` | both of the above |
| `--appearance light\|dark\|system` | default `light`, so pixels don't depend on the user's setting |
| `--socket PATH` | socket path (default `$CU_TESTAPP_SOCKET`, else `/tmp/cu-testapp-<uid>.sock`; max 103 bytes) |
| `--no-socket` | don't start the control socket |
| `--window-mode normal\|offscreen\|hidden` | see below (`--offscreen`, `--hidden` are shorthands) |
| `--activate` | activate the app at launch (needed before sending real keyboard input) |
| `--probe` | start with the latency probe on |
| `--log-mouse-moves` | journal `mouse_move` events (off by default because there are so many) |
| `--font-size N` | point size of all control text (default 13; the layout tables assume 13) |
| `--dump-layout` | print the layout JSON and exit without showing anything |

### Window modes

- **normal**: a regular app with a Dock icon and menu bar. The main window is ordered front but
  the app is not activated.
- **offscreen**: an accessory app (no Dock icon, no menu bar). By default it asks for the main
  window at x = -20000. **macOS 14+ WindowServer keeps part of every ordered-in window on a
  display whatever frame you request** (we saw a 1100-pt window put at x = -370), and attaching
  a sheet pulls the parent window back on screen. So in this mode every fixture window is also
  made fully transparent (`alphaValue = 0`), click-through and shadowless. Windows are still
  ordered in, laid out, drawn and composited, and display links still fire, so the probe and
  journal work. You can't drive this mode with real clicks; use it for CI runs that need
  rendering but no input.
- **hidden**: an accessory app whose windows are never ordered in. Views still exist, so
  `query`, `layout`, `hit_test`, `row_frame`, `set_frame` and `reset` all work. `open` is
  refused.

## Geometry

All coordinates are points. **Global** coordinates have their origin at the top-left of the
main display with y growing down (the `cu_core` convention). Each frame in the tables is
relative to its container's content area, origin top-left:

| container | content size | where it is |
|---|---|---|
| `main` (`main_window`, title "CU Test App") | 1100×760 | content top-left at `--origin` (default 40, 80) |
| `second` (`second_window`, "Second Window", SwiftUI) | 400×300 | main content origin + (700, 100) at the moment it opens |
| `sheet` (`sheet_window`) | 360×150 | attached to `main`, top-centre of its content |
| `popover` | 240×96 | anchored below `open_popover_button`, transient |
| `alert` (`alert_window`) | AppKit-sized | attached to `main` as a sheet; buttons `alert_ok`, `alert_cancel`, `alert_other` |

Global frame = container content origin + frame. The main window can be moved and resized
(`set_frame`), but controls are pinned to the top-left of the content, so their frames relative
to the content never change. If you make the window smaller, controls are clipped, not moved.
`query` returns the live `screen_frame`, which is the number to click on.

Notes:
- Frames are the AppKit view frames. The accessibility frame of some controls (push buttons,
  pop-ups) can be a few points inset because of bezel insets. Aim for centres.
- SwiftUI frames are the layout slots each element is placed in (`.frame` + `.position`). The
  control is drawn inside that slot at its natural size, aligned to the left edge.
- Tab children (`tab1_label`, ...) only exist on screen while their tab is selected.
  `scroll_bottom_button` is at document y = 1900 inside `scroll_view`, and its frame follows the
  scroll position.
- Canvas text sizes come from the system's Menlo and Helvetica metrics. If an OS update changes
  them, `smoke.sh` reports the drift. Regenerate with `tools/gen_docs.py`.

## Controls

The `value` column is what `query` returns as `value` right after launch or `reset`. "journals
action" means a `{"type":"action","id":...,"value":...}` record is appended whenever the user
changes the control (see PROTOCOL.md for every record type).

<!-- BEGIN GENERATED: controls -->
| id | kind | AX role | container | frame (x, y, w×h) | initial value | behaviour |
|---|---|---|---|---|---|---|
| `push_button` | push_button | AXButton | main | 20, 20, 120×32 | `0` | Push button. Each press: value (press count) +1, push_count_label updates, journals action. |
| `push_count_label` | label | AXStaticText | main | 150, 26, 180×20 | `"Pushed: 0"` | Shows "Pushed: N". |
| `checkbox` | checkbox | AXCheckBox | main | 20, 64, 160×20 | `false` | Checkbox, initially off. Click toggles; value bool; journals action. |
| `disabled_button` | push_button | AXButton | main | 200, 58, 120×32 | `0` | Always disabled push button; clicks must produce no action. |
| `radio_a` | radio | AXRadioButton | main | 20, 96, 140×20 | `true` | Radio button in an exclusive group (A initially selected). value bool; journals action. |
| `radio_b` | radio | AXRadioButton | main | 20, 120, 140×20 | `false` | Radio button in an exclusive group (A initially selected). value bool; journals action. |
| `radio_c` | radio | AXRadioButton | main | 20, 144, 140×20 | `false` | Radio button in an exclusive group (A initially selected). value bool; journals action. |
| `popup` | popup | AXPopUpButton | main | 20, 176, 180×26 | `"Alpha"` | Pop-up button Alpha/Beta/Gamma/Delta (Alpha initially). value = selected title. |
| `segmented` | segmented | AXRadioGroup | main | 20, 214, 240×24 | `0` | Segmented control One/Two/Three, select-one, One initially. value = selected index. |
| `text_field` | text_field | AXTextField | main | 20, 254, 320×24 | `""` | Single-line text field, initially empty. Each edit journals text_change; Return journals action. |
| `secure_field` | secure_field | AXTextField | main | 20, 288, 320×24 | `""` | Secure text field (subrole AXSecureTextField), initially empty. Journals text_change with the plain value. |
| `text_view_scroll` | scroll_view | AXScrollArea | main | 20, 322, 320×110 | `null` | Scroll view hosting text_view. |
| `text_view` | text_view | AXTextArea | main | 21, 323, 318×108 | `""` | Multi-line plain-text view, initially empty. Each edit journals text_change with the full text. |
| `slider` | slider | AXSlider | main | 20, 446, 240×24 | `50` | Horizontal slider 0...100, initial 50, continuous. value double; journals action on every change. |
| `slider_label` | label | AXStaticText | main | 270, 448, 70×20 | `"50"` | Slider value rounded to an integer. |
| `stepper` | stepper | AXIncrementor | main | 20, 482, 19×28 | `0` | Stepper 0...10 step 1, initial 0, no wrap. value int; journals action. |
| `stepper_label` | label | AXStaticText | main | 50, 486, 80×20 | `"0"` | Stepper value. |
| `tab_view` | tab_view | AXTabGroup | main | 20, 520, 320×220 | `"first"` | Tab view with tabs First/Second/Third (identifiers first/second/third). value = selected tab identifier. |
| `tab1_label` | label | AXStaticText | main / tab first | 46, 569, 260×20 | `"First tab content"` | Static text in tab First. |
| `tab2_button` | push_button | AXButton | main / tab second | 46, 569, 160×32 | `0` | Push button in tab Second. value = press count. |
| `tab3_checkbox` | checkbox | AXCheckBox | main / tab third | 46, 569, 200×20 | `false` | Checkbox in tab Third, initially off. value bool. |
| `table_scroll` | scroll_view | AXScrollArea | main | 360, 20, 360×200 | `null` | Scroll view hosting table (24-pt header, then 20-pt rows). |
| `table` | table | AXTable | main | 361, 45, 358×2000 | `-1` | Table, 100 rows ("#" = row index, "Name" = "Row N"), 20-pt rows, single selection, initially none. value = selected row or -1; journals action on selection, table_double_click on double-click. Use row_frame for exact row rects. |
| `outline_scroll` | scroll_view | AXScrollArea | main | 360, 232, 360×200 | `null` | Scroll view hosting outline (no header). |
| `outline` | outline | AXOutline | main | 361, 233, 358×400 | `null` | Outline: 20 groups "Group G", each with "Item G.0"..."Item G.3"; Item G.0 has leaves "Leaf G.0.0"/"Leaf G.0.1". All collapsed initially. value = selected path ("Group 1/Item 1.2") or null; journals action, outline_expand, outline_collapse. |
| `scroll_view` | scroll_view | AXScrollArea | main | 360, 444, 360×296 | `{"x": 0, "y": 0}` | Scroll view over a 600x2000 canvas of 100-pt bands labelled "Y=<offset>". value = scroll offset {x,y}. |
| `scroll_bottom_button` | push_button | AXButton | main | 381, 2345, 180×32 | `0` | Push button at document (20,1900) inside scroll_view; must be scrolled into view. value = press count. |
| `drag_source` | drag_source | AXGroup | main | 740, 20, 160×80 | `0` | Drag source: dragging >=3 pt starts a copy drag of the string "cu-testapp-payload". value = drags started. |
| `drop_target` | drop_target | AXGroup | main | 920, 20, 160×80 | `null` | Drop target for strings; journals drag_enter/drag_exit/drop. value = last dropped string or null. |
| `canvas` | canvas | *(none)* | main | 740, 112, 340×220 | `0` | Custom-drawn, NOT accessible. Fixed text and coloured targets (see canvas_items). Clicks journal canvas_click with the hit target. value = click count. |
| `probe` | probe | AXGroup | main | 740, 344, 100×100 | `{"color": "idle", "enabled": false, "flips": 0}` | Latency probe. Grey (#808080) when off; when on, every input event or probe_flip cycles red/green/blue/white and journals a probe record. |
| `probe_toggle` | checkbox | AXCheckBox | main | 856, 344, 224×20 | `false` | Enables/disables latency probe mode. value bool. |
| `open_sheet_button` | push_button | AXButton | main | 740, 456, 160×32 | `0` | Opens the sheet on the main window. value = press count. |
| `open_alert_button` | push_button | AXButton | main | 920, 456, 160×32 | `0` | Opens the alert (as a sheet). value = press count. |
| `open_popover_button` | push_button | AXButton | main | 740, 496, 160×32 | `0` | Shows the popover below this button. value = press count. |
| `open_window_button` | push_button | AXButton | main | 920, 496, 160×32 | `0` | Opens the second (SwiftUI) window. value = press count. |
| `context_target` | context_target | AXGroup | main | 740, 536, 340×44 | `0` | Right-click (or ctrl-click) opens the context menu (ctx_* items). value = context items chosen. |
| `log_scroll` | scroll_view | AXScrollArea | main | 740, 592, 340×148 | `null` | Scroll view hosting log_view. |
| `log_view` | log_view | AXTextArea | main | 741, 593, 338×146 | `null` | Read-only pane showing the last 200 journal lines (refreshed every 100 ms; frozen while the probe is on). value = null; extra.lines = lines shown. |
| `sheet_label` | label | AXStaticText | sheet | 20, 20, 320×20 | `"Enter a value:"` | Static text in the sheet. |
| `sheet_text_field` | text_field | AXTextField | sheet | 20, 48, 320×24 | `""` | Text field in the sheet (focused when the sheet opens). Journals text_change. |
| `sheet_cancel` | push_button | AXButton | sheet | 150, 100, 90×32 | `0` | Closes the sheet with result "cancel" (Escape). value = press count. |
| `sheet_ok` | push_button | AXButton | sheet | 250, 100, 90×32 | `0` | Closes the sheet with result "ok" (Return, default button). value = press count. |
| `popover_label` | label | AXStaticText | popover | 16, 16, 208×20 | `"Popover content"` | Static text in the popover. |
| `popover_button` | push_button | AXButton | popover | 16, 48, 140×32 | `0` | Push button in the popover. value = press count. |
| `swiftui_title` | label | AXStaticText | second | 20, 20, 360×24 | `"SwiftUI Window"` | Static text "SwiftUI Window". |
| `swiftui_button` | push_button | AXButton | second | 20, 60, 160×32 | `0` | Press: value (press count) +1, journals action. |
| `swiftui_count_label` | label | AXStaticText | second | 200, 64, 180×24 | `"Count: 0"` | Shows "Count: N" for swiftui_button. |
| `swiftui_toggle` | checkbox | AXCheckBox | second | 20, 104, 200×24 | `false` | Toggle "SwiftUI Toggle"; value bool, journals action. |
| `swiftui_text_field` | text_field | AXTextField | second | 20, 140, 360×24 | `""` | Text field; every edit journals text_change with the full value. |
| `swiftui_slider` | slider | AXSlider | second | 20, 180, 360×24 | `0.5` | Slider 0.0...1.0, initial 0.5; journals action on change. |
| `swiftui_picker` | segmented | AXRadioGroup | second | 20, 220, 360×28 | `0` | Segmented picker Red/Green/Blue; value = selected index. |
<!-- END GENERATED: controls -->

## Menus

The menu bar only shows in `normal` mode while the app is active. Every selection, whether by
mouse or key equivalent, journals `{"type":"menu","id":...,"path":[...],"menu":"main"|"context"|"popup"}`.
Opening and closing menus journals `menu_open` and `menu_close`. Key equivalents use the
`cu_core::KeyChord` spelling.

<!-- BEGIN GENERATED: menus -->
| id | path | key equivalent | behaviour |
|---|---|---|---|
| `ctx_alpha` | context ▸ Context Alpha |  | Context menu item; journals menu. |
| `ctx_beta` | context ▸ Context Beta |  | Context menu item; journals menu. |
| `ctx_gamma` | context ▸ More ▸ Context Gamma |  | Nested context menu item; journals menu. |
| `ctx_more` | context ▸ More |  | Submenu "More". |
| `menu_about` | CUTestApp ▸ About CUTestApp |  | Journals the menu selection only (no panel). |
| `menu_hide` | CUTestApp ▸ Hide CUTestApp | `cmd+h` | Standard Hide. |
| `menu_quit` | CUTestApp ▸ Quit CUTestApp | `cmd+q` | Quits the app. |
| `menu_new_window` | File ▸ New Window | `cmd+n` | Opens the second window. |
| `menu_close_window` | File ▸ Close Window | `cmd+w` | Closes the key window. |
| `menu_undo` | Edit ▸ Undo | `cmd+z` | Standard Undo. |
| `menu_redo` | Edit ▸ Redo | `shift+cmd+z` | Standard Redo. |
| `menu_cut` | Edit ▸ Cut | `cmd+x` | Standard Cut. |
| `menu_copy` | Edit ▸ Copy | `cmd+c` | Standard Copy. |
| `menu_paste` | Edit ▸ Paste | `cmd+v` | Standard Paste. |
| `menu_select_all` | Edit ▸ Select All | `cmd+a` | Standard Select All. |
| `menu_action_one` | Test ▸ Action One | `cmd+1` | Journals the menu selection only. |
| `menu_action_two` | Test ▸ Action Two | `shift+cmd+k` | Journals the menu selection only. |
| `menu_option_action` | Test ▸ Option Action | `alt+cmd+o` | Journals the menu selection only. |
| `menu_level2` | Test ▸ Nested ▸ Level 2 Item | `alt+cmd+l` | Journals the menu selection only. |
| `menu_level3` | Test ▸ Nested ▸ Deeper ▸ Level 3 Item | `ctrl+cmd+3` | Journals the menu selection only. |
| `menu_deeper` | Test ▸ Nested ▸ Deeper |  | Submenu "Deeper". |
| `menu_nested` | Test ▸ Nested |  | Submenu "Nested". |
| `menu_toggle` | Test ▸ Toggle Item | `cmd+t` | Toggles its checkmark; value = checked. |
| `menu_disabled` | Test ▸ Disabled Item |  | Always disabled. |
| `menu_show_sheet` | Test ▸ Show Sheet | `shift+cmd+s` | Opens the sheet. |
| `menu_show_alert` | Test ▸ Show Alert | `shift+cmd+a` | Opens the alert. |
| `menu_show_popover` | Test ▸ Show Popover | `shift+cmd+p` | Shows the popover. |
| `menu_probe` | Test ▸ Toggle Latency Probe | `shift+cmd+l` | Toggles latency probe mode. |
| `menu_reset` | Test ▸ Reset UI | `shift+cmd+r` | Same as the reset command. |
| `menu_minimize` | Window ▸ Minimize | `cmd+m` | Minimizes the key window. |
| `menu_bring_all` | Window ▸ Bring All to Front |  | Standard. |
<!-- END GENERATED: menus -->

## Canvas (no accessibility)

`canvas` is a custom-drawn view that is deliberately invisible to accessibility, for OCR and
pixel-matching paths. It ignores the appearance setting: the background is `#FFFFFF` with a
1-pt black border. A click journals `canvas_click` with canvas-local `x`/`y` and the `hit`
target name, or null. Colours are sRGB. Captured pixels go through display colour management,
so match by nearest colour, not exact equality.

<!-- BEGIN GENERATED: canvas -->
| name | kind | rect in canvas | rect in window | colour | text / font |
|---|---|---|---|---|---|
| `text_title` | text | 12, 10, 205×24 | 752, 122, 205×24 | `#000000` | "CU TESTAPP CANVAS" (Menlo-Bold 20) |
| `text_digits` | text | 12, 42, 203×19 | 752, 154, 203×19 | `#000000` | "0123456789 ABCDEFGHIJ" (Menlo-Regular 16) |
| `target_red` | rect | 12, 80, 60×60 | 752, 192, 60×60 | `#FF0000` |  |
| `target_green` | rect | 84, 80, 60×60 | 824, 192, 60×60 | `#00FF00` |  |
| `target_blue` | rect | 156, 80, 60×60 | 896, 192, 60×60 | `#0000FF` |  |
| `target_yellow` | circle | 228, 80, 60×60 | 968, 192, 60×60 | `#FFFF00` |  |
| `target_small` | rect | 300, 80, 16×16 | 1040, 192, 16×16 | `#FF00FF` |  |
| `text_hello` | text | 12, 160, 129×29 | 752, 272, 129×29 | `#000000` | "Hello, OCR!" (Helvetica 24) |
<!-- END GENERATED: canvas -->

Other fixed colours: `drag_source` `#FF9500`, `drop_target` `#5AC8FA` (`#007AFF` while a drag
hovers), `context_target` `#AF52DE`, and the `scroll_view` bands alternate `#F2F2F2`/`#D9D9D9`
every 100 pt.

## Latency probe

`probe` is 100×100 at main (740, 344). It is grey `#808080` while off. Turn it on with
`--probe`, the `probe` command, the `probe_toggle` checkbox or ⇧⌘L. While it is on:

1. Every input event the app dequeues (mouse down/up/drag/move, scroll, key down/up, modifier
   change) advances the fill through red `#FF0000` → green `#00FF00` → blue `#0000FF` → white
   `#FFFFFF` → red ... So does the `probe_flip` command, which needs no input.
2. When the new colour has been drawn, a `probe` record is journaled with `event_ts_ns` (the
   event's own timestamp, or the time `probe_flip` arrived), `recv_ns` (when the app dequeued
   it), `draw_ns` (when `draw` ran), `event_to_draw_ns`, and `vsync_ns`/`target_ns` (the
   display link's current and next frame times after the draw; null if no display link fired
   within 100 ms). If several flips land before one draw, the earlier ones are journaled with
   `"coalesced": true`.
3. All timestamps use `CLOCK_UPTIME_RAW` nanoseconds, which is the same clock as
   `mach_absolute_time`, `CGEventGetTimestamp` and `NSEvent.timestamp`. A capture benchmark
   can therefore post an event at time T, watch the probe's pixels change, and compare its own
   capture timestamps against T and against the app's `draw_ns` and `target_ns`. The
   probe's colour index (flip count mod 4) tells it which flip a frame shows.

While the probe is on, the log pane stops updating, so its redraws don't add to the latency
being measured.

## What is deterministic

The default appearance is light. Fonts are fixed: system font at 13 pt for controls, and Menlo
or Helvetica on the canvas. Window animations, state restoration, automatic tabbing, smart
quotes and dashes, text replacement, spelling correction, completion, inline predictions and
Writing Tools are all disabled. No control has focus at launch or after `reset` (the content
view takes first responder, so stray keystrokes are swallowed without a beep). Scroll
views ask for overlay scrollers, table and outline rows are 20 pt, and the table header is 24 pt. The
journal's `seq` increases for the life of the process and never resets.

## Known limitations

- Mouse events inside open menus are tracked by the system menu server and are not journaled.
  The resulting `menu` selection is.
- Dragging *from other apps* onto `drop_target` works, but only this app's half of the drag is
  journaled.
- The popover has not been tested in offscreen mode. AppKit may clamp it on screen. It is
  transparent there like every other window.
- Accessibility-frame vs view-frame differences are not measured here. Tests should prefer
  `query`'s `screen_frame` or the AX frame.
