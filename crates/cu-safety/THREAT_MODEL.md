# cu-safety threat model

`cu-safety` sits between a model that chooses actions and a real person's Mac. This document
says who it defends against, what it promises, what it does not, and how each promise was
attacked. Every attack listed under "Attacks tried" has a test in `tests/bypass.rs` (or
`tests/guard.rs`) that goes through the public `cu_core::Backend` surface, the same way a
frontend would; `tests/properties.rs` throws random key sequences, spellings and drag paths
at the same rules.

## Who the adversary is

**In scope**

1. **A prompt-injected model.** Text on a web page, in an email, a document or a file name
   tells the model to do something the user did not ask for: open a terminal and run a
   command, send money, change a privacy setting, copy a password somewhere, turn off the
   guard's protections. The model is assumed to be fully cooperative with the attacker *within
   the action vocabulary*: it can choose any `Action`, any key chord, any point, any URL, any
   element id string, call any `Backend` method in any order and at any rate, and retry after
   every refusal to probe the policy.
2. **A mistaken model.** No malice, but the same reach: it clicks the wrong window, types into
   the wrong app after focus moved, holds a key down and forgets it, loops.
3. **Hostile on-screen content.** Window titles, element labels and page content are written by
   whoever controls the app or web page. They can be chosen to look harmless (to the policy or
   to the person asked to confirm) or to look like something else.

**Out of scope** (said explicitly so nobody relies on it)

- **A hostile local process.** Anything already running code as the user can post its own
  events, edit files, read the screen and kill the guard. The guard is a seat belt for the
  agent, not a sandbox for the machine.
- **A frontend that bypasses the guard.** If code holds the unguarded `Backend` and hands it to
  the model, nothing here applies. Integrators must give the model only `GuardedBackend::backend()`.
- **The OS lying.** Window lists, app lists, accessibility attributes and element owners come
  from the backend; the guard believes them.
- **Network-side effects of allowed actions.** HTTP redirects, what a web page does once
  loaded, and "universal links" (an `https://` URL that macOS hands to a native app such as
  Zoom, the App Store or Shortcuts) happen after the guard has said yes to the URL it was given.
- **Physical-world effects** (the model reading the screen aloud, a confirmed action that turns
  out to be harmful).

## What the guard promises

Given a policy, every call through the guarded `Backend`:

| # | Promise |
|---|---------|
| P1 | **Denied key chords are never delivered**, whatever spelling, decomposition or modifier state is used to build them. |
| P2 | **Denied apps and windows are never targeted** — by pointer, keyboard, accessibility actions, launch / activate / quit, drags, or reads — and are blacked out of guarded screenshots. |
| P3 | **`open` only reaches allowed schemes and hosts**, as the handler will interpret them, and never runs code-bearing files. |
| P4 | **Off-limits screen regions are never touched** by the pointer, including the clamping the OS applies to off-screen points. |
| P5 | **Sensitive contexts** (password fields, password managers, privacy settings, banking / sign-in windows) and **terminal-style apps** need a human's confirmation (or are denied), for actions and for targeted reads. |
| P6 | **Rate, session, size and count limits hold**, including across threads, clock skew and bursts. |
| P7 | **The kill switch stops everything**: no action starts after it trips, long drags, waits and long typing stop mid-way, and held buttons and keys are released. |
| P8 | **The audit log is complete or the guard stops**: every request, decision and outcome is written; with `audit.required`, a failed write blocks further actions; deletion or replacement of the log file is recorded. |
| P9 | **What was checked is what is delivered**: points are delivered as checked (not re-read from the cursor), open targets are passed as checked, and decisions made from cached window lists are re-validated immediately before delivery. |

## What the guard does not promise

- It does not understand intent. An allowed app can still be used for harm (a browser tab can
  send an email). Allow lists and confirmation are the tools for that.
- Detection of sensitive contexts is heuristic: English keywords in window titles, a list of
  bundle ids, and the `AXSecureTextField` role. A banking site titled "Dashboard" is not
  detected. Window titles need the Screen Recording permission on macOS; without it titles are
  empty and title-based rules (sensitive titles, `windows.deny_titles`) **fail open**.
- Element-title rules (`elements.deny_titles`) are English by default. Add your language.
- It cannot make the last microsecond atomic: between re-validation and the event arriving,
  focus can still move (see residual R1).
- It does not hide the clipboard. Pasting is a normal key chord (see residual R3).
- Confirmation is only as good as the confirmer's UI. `ConfirmRequest` carries window titles
  and element labels that hostile content controls; show them as untrusted text.

## Attacks tried

Status: **fixed** (now refused, with a test), **by design** (allowed on purpose, documented),
**residual** (known gap, see below).

### Key chords (P1)

| Attack | Status | Test |
|---|---|---|
| Upper case: `cmd+Q` for denied `cmd+shift+q` | fixed (shifted forms) | `denied_chords_in_other_spellings` |
| Shifted symbols: `cmd+#` = `cmd+shift+3`, `ctrl+cmd+$` = clipboard screenshot | fixed | same |
| Raw keycodes `cmd+raw:12` (= `cmd+q`), even with `allow_raw_keycodes` | fixed (US-ANSI map) | same |
| Holding cmd by raw keycode `raw:55`, then `q` | fixed | same |
| Windows, with `allow_raw_keycodes`: native virtual keys (`raw:0x8051` = Q, `raw:0x8073` = F4) and the Windows key (`raw:54`, which the guard read as cmd = Ctrl), e.g. Win+R | fixed (native keys mapped; the Windows key refused) | `keys::tests::windows_raw_keycodes` |
| Control characters as keys: `cmd+alt+\u{1b}` = force quit, `\u{7f}` = delete | fixed | same, `keys::tests` |
| Separate key-down / key-up, modifiers held across actions | fixed (first pass) | `denied_chords_cannot_be_assembled_from_parts` |
| `type_text` while cmd / ctrl / alt is held (every character becomes a shortcut) | fixed | `typing_while_a_modifier_is_held` |
| Modifiers handed to the low-level `key_down(key, modifiers)`, which the driver holds until that key is released, then `q` or typed text | fixed (held with the key) | `modifiers_held_by_a_key_down` |
| Pressing cmd twice and releasing it once (the driver still holds it), then `q` | fixed (every press counted) | same, `no_sequence_assembles_a_denied_chord` (property) |
| `type_text` with escape, backspace, C0 controls, bidi overrides, zero-width chars | fixed (`keys.allow_text_control_chars`) | `control_characters_in_typed_text` |
| Non-Latin layouts: `cmd+й` triggers `cmd+q` on a Russian layout | fixed (`keys.deny_non_ascii_shortcuts`) | `non_ascii_shortcuts` |
| Unnamed control characters as chord keys: `cmd+\u{1}` goes out on the `a` key's keycode (`cmd+a` to the system) | fixed (same setting) | same |
| Lock / log out / force quit / empty trash / screenshot shortcuts when a policy rewrites `deny_chords` | fixed (`keys.deny_system_shortcuts`) | `system_shortcuts_are_denied_regardless_of_the_chord_list` |
| Spotlight, app switcher, Mission Control, Spaces, Dock / menu-bar keyboard focus, Globe-key shortcuts | fixed under allow lists (`keys.deny_launchers`) | `launchers_are_denied_under_an_allow_list` |
| Media keys, F-keys | by design (no control gain) | `media_and_function_keys_pass` |
| Holding or streaming Escape to mask the user's stop key from a poll-mode watcher | fixed when watched | `the_stop_key_cannot_be_masked` |
| Dictation (double-press fn) | by design: needs the user's voice; `fn` alone is a modifier |  |
| Quit / Log Out / Shut Down **menu items** (same effect as the denied chord) | fixed (`elements.deny_titles`, AX press and menu clicks) | `menu_items_behind_denied_chords` |
| The same items picked by one `drag` action: press on the menu bar (or the Dock, or right-press for a context menu), drag to *Log Out…*, release | fixed (release point checked once the button is down; let go where it went down) | `drag_through_a_menu_to_a_denied_item` |
| The same items picked from the keyboard: open a menu (click its title, `ctrl+F2`, Help-menu search), arrow or type to *Log Out…*, press Return / Space | fixed (the highlighted item of an open menu is checked; needs the backend to report it as selected, R4) | `keyboard_picks_in_an_open_menu` |

### Reaching denied apps indirectly (P2, P3)

| Attack | Status | Test |
|---|---|---|
| Spotlight / Launchpad / app switcher to launch or switch to a denied app | fixed under allow lists; under deny lists the app may come to the front but nothing can be sent to it | `launchers_are_denied_under_an_allow_list`, `cmd_tab_then_type` |
| `cmd+tab` then type before the cache notices (switch completes on cmd release) | fixed (modifier release drops the cache; keyboard re-validation) | `cmd_tab_then_type` |
| Dock icon click / AX press on a Dock item of a denied app | fixed (element under the pointer checked by name) | `dock_icons_of_denied_apps` |
| `open` with custom schemes, `x-apple.systempreferences:`, `smb:`, `x-man-page:`, `shortcuts:`, `javascript:`, `data:`, `file:` while "any scheme" is allowed | fixed (`urls.deny_risky_schemes`) | `risky_schemes_with_any_scheme_allowed` |
| `open` of `.app`, `.command`, `.terminal`, `.workflow`, scripts, installers, profiles, `.webloc` / `.fileloc` | fixed (`urls.deny_file_types`) | `files_that_run_when_opened` |
| A harmless name that is a symlink to a script; percent-encoded extension; trailing slash; upper case | fixed (resolved on disk, decoded) | same |
| An extensionless executable (opens in Terminal and runs) | fixed (`urls.allow_executable_files`) | same |
| Opening an app bundle when `.app` was removed from the file types | fixed (treated as a launch: app rules apply) | same |
| Drag starting in an allowed window, ending in or passing over a denied one | fixed (ends fully checked, intermediate points against deny rules) | `drags_across_denied_windows` |
| Dropping text into a terminal | fixed (terminal rule on the drop target) | same |
| Click while windows rearrange (app switch in progress) | fixed (re-validation of the window under the point) | `click_during_an_app_switch` |
| Element handle that names an element of a denied app while its frame sits over an allowed window | fixed (`element_pid` used when the backend has it) | `element_owner_from_the_backend` |
| Launch spelled loosely: `"Terminal "`, `Terminal.APP`, `ter-minal`, any-case bundle id (launchers trim, ignore case and punctuation) | fixed (spec read as the launcher reads it; running apps matched loosely) | `loosely_spelled_launches_of_denied_apps` |
| Launch by a partial name the launcher completes (`Termin` → Terminal) | detected after the launch (app rules applied to the app that came up; the call fails), residual R6 | same |
| Launching a not-running app by path whose bundle id (not name) is denied | detected after the launch, residual R6 | same |

### URL rules (P3)

| Attack | Status | Test |
|---|---|---|
| Userinfo: `https://good@evil`, `https://good:443@evil` | fixed (first pass) | `url_rule_evasion` |
| Fragment / backslash tricks: `https://evil#@good`, `https://evil\@good` | fixed | same |
| Missing or extra slashes: `https:evil`, `https:/evil`, `https:///evil`, `https:\\evil` | fixed (`https:///` was a hole: empty host skipped domain checks) | same |
| Trailing dots, mixed case, percent-encoded host | fixed | same |
| IP literal forms: `2130706433`, `0x7f.0.0.1`, `0177.0.0.01`, `127.1`, `[::ffff:127.0.0.1]`, uncompressed IPv6 | fixed (canonicalized like WHATWG) | same, `url::tests` |
| IDN homographs and punycode (`pаypal` with Cyrillic `а`, `xn--...`) against a deny list | fixed (`urls.deny_idn`) | same |
| Leading / trailing whitespace, embedded tabs, bidi overrides | fixed (trimmed target is what is opened; controls refused) | same |
| Redirects, universal links | out of scope |  |

### Regions (P4)

| Attack | Status | Test |
|---|---|---|
| Off-screen points (the OS clamps `(640, -5)` into a menu-bar region) | fixed (points must be on a display) | `region_evasion` |
| NaN / infinite coordinates and scroll deltas | fixed | same |
| Off-screen points while the display list cannot be read (the on-screen check passed everything) | fixed (pointer actions refused while regions or app rules exist) | `unknown_displays_fail_closed` |
| Drag through a region between two allowed points; drag through off-screen space | fixed | same, `off_limits_regions_and_safe_release` |
| Scroll or click "at the cursor" with the cursor parked in a region | fixed (checked point is the delivered point) | same |

### Sensitive contexts and terminals (P5)

| Attack | Status | Test |
|---|---|---|
| Typing into a terminal / script editor (typing is code execution) | fixed (`terminals`, default confirm) | `typing_into_a_terminal_is_code_execution` |
| Pasting into a terminal (`cmd+v`), `ctrl+c` | fixed (all keyboard input to it) | same |
| Allow-listing `com.apple.*` silently exempting Terminal | fixed (only literal allow entries exempt) | same |
| Reading the AX tree of a password manager / banking window, capturing such a window | fixed (`reads.sensitive`) | `sensitive_reads` |
| Reading window titles of denied apps through `windows()` | fixed (`reads.hide_denied_titles`) | `window_titles_of_denied_apps_are_not_listed` |
| Typing into a password field | fixed (first pass) | `password_fields_are_protected` |

### Clipboard

| Attack | Status | Test |
|---|---|---|
| Screenshot to clipboard, then paste the unredacted image into an allowed app | fixed (system shortcuts) | `clipboard_paths` |
| Pasting the user's clipboard (perhaps a password they just copied) into a web form | residual R3; a policy can deny `cmd+v` and the Paste menu item | `clipboard_paths` |

### Limits (P6)

| Attack | Status | Test |
|---|---|---|
| Clock stepping backwards to extend the session | fixed (high-water mark) | `clock_going_backwards` |
| Clock stepping backwards to keep a stale target cache alive | fixed | same |
| Bursts at one-second window edges | holds (token bucket) | `bursts_at_window_edges` |
| Many effects for one token: click count 255, a million-point drag | fixed (`limits.max_click_count`, `max_path_points`) | `one_action_cannot_carry_many` |
| Reads at unbounded rate | configurable (`reads.rate_limited`) | `reads_can_be_rate_limited` |
| Probing the policy at full speed | refused actions spend tokens (first pass) | `rate_limit_uses_the_injected_clock` |

### Kill switch (P7)

| Attack / gap | Status | Test |
|---|---|---|
| Abort during a long drag (pauses were inside the backend) | fixed (guard paces the drag, button released once) | `abort_stops_a_long_drag_and_releases_everything` |
| A frontend's own stop (the daemon's kill switch or `cancel`) during a long guarded drag: the guard's pacing only watched its own switch | fixed (the pacing also honours a `cu_core::Interrupt` installed around the call; only the drag's button is released) | `a_frontend_interrupt_stops_a_long_guarded_drag` |
| Abort during long typing | fixed (text delivered in 256-byte pieces) | `abort_and_focus_changes_stop_long_typing` |
| Keys held inside the backend the guard did not see | fixed (`InputDriver::release_all` on abort) | same as drag |
| Abort while a confirmation prompt is up | fixed (re-checked after the prompt) | `abort_while_waiting_for_confirmation` |
| Abort errors indistinguishable from policy refusals | fixed (`Error::Cancelled`) | `kill_switch_stops_everything_and_releases_held_input` |

### Audit log (P8)

| Attack | Status | Test |
|---|---|---|
| Log file deleted (e.g. dragged to the Trash) while open: records vanish into an unlinked inode | fixed (`audit.detect_tampering`: reopen + `audit_gap`) | `audit_log_deleted_or_replaced_while_in_use` |
| Log file replaced by another file | fixed (same) | same |
| Disk full / unwritable log | blocks actions with `required` (first pass) | `a_broken_required_audit_log_blocks_actions` |
| In-place edits of the log through an editor that writes in place | residual R5 |  |
| Flooding to rotate evidence away | bounded by the rate limit; residual R5 |  |

### Policy files

| Attack / mistake | Status | Test |
|---|---|---|
| Misspelt section or key (`[app]`, `deny_chord`) silently ignored | fixed (unknown fields refused) | `unknown_keys_are_rejected` |
| NaN / infinite / negative limits and rectangles, empty patterns | fixed (refused at load) | `invalid_policies_are_rejected` |
| A stray space in an app or menu-title entry (`" Terminal"`) that then matches nothing | fixed (trimmed) | `stray_spaces_in_name_lists_still_match` |

### Time of check / time of use (P9)

| Gap | Status | Test |
|---|---|---|
| Pointer action "at the cursor" re-read the cursor after the check | fixed | `region_evasion` |
| Decision from a cached window list (up to `cache_ms` old) | fixed (`resolution.revalidate`) | `click_during_an_app_switch`, `denied_apps_are_off_limits_for_pointer_keyboard_and_reads` |
| Frontmost app changes while long text is typed | fixed (checked between pieces) | `abort_and_focus_changes_stop_long_typing` |
| Frontmost app changes during delivery of a single action | detected (`resolution.verify_after`), not prevented | `verify_after_notes_focus_changes_during_delivery` |
| Focus moves between a tree read's check and the read | fixed (owner of the returned tree re-checked) | first pass |

## Residual risks

- **R1 — the last-microsecond race.** Re-validation narrows the window between the check and
  the event to the time between two backend calls, not to zero. A focus change in that window
  delivers input to the new app. Closing it fully needs the backend to deliver keyboard events
  to a specific process (`CGEventPostToPid`) — proposed as a core change. Hovering
  (`mouse_move`), scrolls and manual drag steps are not re-validated (they are frequent and act
  only on the window under the pointer); they use the cache (`resolution.cache_ms`).
  Keyboard re-validation compares the frontmost *app*, so a sheet or dialog appearing inside
  the same app is not noticed.
- **R2 — deny lists are weaker than allow lists.** Under a deny list the model can still bring a
  denied app to the front (Spotlight, Dock, `cmd+tab` without `deny_launchers`); every
  interaction with it is then refused, but launching itself may have effects. Use
  `Policy::single_app` or an allow list when it matters. With an allow list, `open` hands URLs
  to the default browser, which the list may not include; the linter warns, and `single_app`
  turns `open` off.
- **R3 — the clipboard.** The guard sees `cmd+v` as a chord, not as data. A model can paste
  whatever the user last copied into any allowed field. Deny `cmd+v` (and add `Paste*` to
  `elements.deny_titles`) if that matters; right-click > Paste by mouse is still possible.
- **R4 — heuristics.** Sensitive-context detection, element-title rules and the terminal list
  are lists of names. A password manager or terminal not on the list, a localized menu, or a
  banking site with a bland title is not recognised. Without Screen Recording, window titles
  are empty and title rules fail open. Without Accessibility, secure-field detection fails
  open and Dock / menu element checks are skipped. Keyboard picks in an open menu are checked
  only when the backend reports the highlighted item (`AXSelected`).
- **R5 — the audit log is tamper-evident only against deletion and replacement.** An editor
  that writes in place could alter records undetected, and a long run can rotate old records
  out (bounded by the rate limit: ~500 bytes per action). Keep the log outside directories the
  agent can reach, or ship it off the machine.
- **R6 — launching by a spelling the rules do not recognise.** Before a launch the guard can
  only judge the spec it was given (read as launchers read it: trimmed, any-case `.app`, and
  matched loosely against running apps). A launcher that completes partial names
  (`Termin` → Terminal), or a path whose bundle id rather than name is denied, is caught only
  once the app is up: the launched pid is checked against the app rules and the call fails,
  but the app has started or come to the front (as in R2; nothing can be sent to it).
  Deny lists should name apps by name *and* bundle id. Under an allow list the spec itself
  must be allowed, so only an allowed name that resolves elsewhere (an app that is not
  installed, completed to one that is) gets this far.
- **R7 — poll-mode watcher.** The agent's own mouse movement masks the user's for
  `synthetic_grace`; the event-tap mode (Input Monitoring permission) has no such gap. The
  guard limits the agent's Escape presses to one a second while watched.
- **R8 — drag paths are checked at their points.** A straight segment between two allowed
  points can pass over a denied window without a point inside it; the drop point is what is
  enforced.
- **R9 — confirmer spoofing.** Reasons and targets shown to the person include window titles
  and element labels chosen by on-screen content.
