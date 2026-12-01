# cu-daemon wire protocol, revision 1

A long-lived daemon holds the macOS permissions, the warm capture stream and the caches. Clients
in any language connect over a local socket and drive the machine through it. This document is
the complete contract; `src/proto.rs` (messages), `src/codec.rs` (encodings), `src/framing.rs`
(frames) and `src/shm.rs` (shared memory) are the reference implementation, and
`examples/client.py` (Python), `examples/client.ts` (Node) and `examples/client.go` (Go) are
dependency-free single-file clients. `SECURITY.md` describes the threat model.

All integers are little-endian. Coordinates are global logical points, origin top-left of the
main display, y down; pixels only appear inside frames.

## 1. Transport

| Transport | Address | Who may connect |
|---|---|---|
| Unix stream socket (always on) | `$CU_DAEMON_SOCKET`, else `$XDG_RUNTIME_DIR/cu/daemon.sock`, else `$HOME/.cu/run/daemon.sock`, else `/tmp/cu-<uid>/daemon.sock` | Processes of the daemon's own user. The directory must be a real (non-symlink) directory of that user not writable by others, the socket is `0600` from the moment it appears, and the peer's uid is checked (`getpeereid` / `SO_PEERCRED`). |
| TCP (off by default) | A configured address, loopback unless explicitly allowed otherwise | Anyone who presents the configured token in `hello`. No shared memory, no `shutdown`. **The stream is not encrypted**: the token and everything after it (screen contents, typed text) cross the network in the clear. At most `max_tcp_connections` (8) TCP connections at a time. |

Clients should verify the other side too: on the Unix socket, check that the daemon's uid
(peer credentials) is their own before sending anything, so that a socket planted by another
user cannot impersonate the daemon. The Rust and Python clients do this; Node and Go, lacking
the system call in their standard libraries, check the socket file's owner instead.

The fallback to `/tmp/cu-<uid>` applies when there is no `HOME` or the path would exceed the
103-byte limit on Unix socket addresses.

On Windows (10 1803 and later) the same stream socket is an `AF_UNIX` socket at
`%CU_DAEMON_SOCKET%`, else `%LOCALAPPDATA%\cu\run\daemon.sock`, else `%TEMP%\cu\daemon.sock`
(at most 107 bytes). The directory the daemon creates gets a protected DACL granting only the
user and SYSTEM. The peer is identified by process id (`SIO_AF_UNIX_GETPEERPID`) and then by
the user SID of that process's token, on both sides. Framing, messages and every method are
identical; the shared-memory ring is a named file mapping (section 7). Python's standard library
has no `AF_UNIX` on Windows, so a stdlib-only Python client uses the TCP transport there.

## 2. Framing

Every message, in both directions, is one frame:

```
offset  size  field
0       1     magic, 0xC5
1       1     payload encoding: 1 = JSON (UTF-8), 2 = binary
2       2     reserved, zero
4       4     payload length P
8       4     blob length B
12      P     payload: one message in the stated encoding
12+P    B     blob: raw bytes belonging to the message (pixel data), or nothing
```

* A client may mix encodings freely; **a response uses the encoding of its request**. Events use
  the encoding of the connection's `hello`.
* The blob keeps megabytes of pixels out of the encoders: an inline frame is written straight
  from the capture buffer. A message says in its own fields whether it has a blob.
* Limits are announced in `hello_ok` (`max_payload_len`, default 16 MiB, and `max_blob_len`,
  default 256 MiB). Before the handshake the limits are 64 KiB and no blob. A frame that breaks
  the limits, has the wrong magic or an unknown encoding gets a `fatal` and the connection is
  closed.

A binary `ping` with id 1 is 15 bytes on the wire, and its answer 23:

```
> c5 02 00 00  03 00 00 00  00 00 00 00   02 01 00
< c5 02 00 00  0b 00 00 00  00 00 00 00   02 01 01 <8-byte varint: server time in µs>
```

## 3. Messages

JSON shapes are shown; section 9 gives the binary layout of the same messages.

### Client to server

```jsonc
{"type": "hello", "protocol_min": 1, "protocol_max": 1, "client": "my-tool",
 "capabilities": ["shm", "events"], "token": "only-for-tcp"}
{"type": "request", "id": 7, "method": "click", "params": {"at": {"x": 10, "y": 20}}}
{"type": "cancel", "id": 7}
```

### Server to client

```jsonc
{"type": "hello_ok", "protocol": 1, "server": "cu-daemon/0.1.0", "capabilities": ["shm", "events"],
 "session": 3, "pid": 4711, "max_payload_len": 16777216, "max_blob_len": 268435456}
{"type": "response", "id": 7, "kind": "unit"}
{"type": "response", "id": 8, "kind": "point", "result": {"x": 640.0, "y": 400.0}}
{"type": "error", "id": 9, "error": {"code": "not_found", "message": "not found: window 7", "detail": "window 7"}}
{"type": "event", "subscription": 2, "seq": 41, "event": "focus_changed", "data": {"app": {...}}}
{"type": "fatal", "error": {"code": "protocol_error", "message": "bad magic byte 0x47"}}
```

Unknown JSON fields are ignored. In `hello` every field is optional (`{"type":"hello"}` is
valid: protocol 1, no capabilities). In a request, parameters with defaults (section 5) may be
omitted; `params` itself may be omitted when nothing is required, and `"params": {}` is
accepted by methods that take none.

### Handshake and versioning

1. The client's first frame is `hello`, carrying the range of protocol revisions it speaks and
   the capabilities it wants. It must arrive within the handshake timeout (5 s by default).
2. The server answers `hello_ok` with the highest revision both sides speak and the subset of
   capabilities it grants, or `fatal` (`unsupported_version`, `unauthorized`,
   `too_many_connections`, `protocol_error`) followed by closing the connection.

| Capability | Meaning when granted |
|---|---|
| `shm` | Frames may be delivered through shared memory (section 7). Unix socket only. **Required** for the server to ever send a shared-memory reference. |
| `events` | The connection may receive unsolicited `shutdown` events. Subscriptions work regardless. |
| `batch`, `cancel`, `kill_switch` | The server implements these features. |
| `ocr` | The daemon has a text recognizer; `recognize` works. |
| `release_all` | `release_all` is implemented. |
| `element_pid` | `element_pid` is implemented. |
| `app_visibility` | `hide` and `unhide` are implemented. |
| `act_and_observe` | `act_and_observe` is implemented. |
| `screen_permission` | `screen_permission` is implemented. |
| `event_drops` | `stats` includes `events_dropped`. |
| `permissions` | `permissions` is implemented. |

The last seven were added after the first release. A client must not send a method whose
capability was not granted — an older daemon answers it with `invalid_request` — and an old
client never sends them, so mixing versions in either direction is safe.

Revisions are additive within a major revision: new methods, new optional fields, new event
kinds, new error codes. A client must ignore fields and event kinds it does not know. The
binary encoding of an existing message never changes within a revision.

### Requests and responses

* `id` is chosen by the client and echoed. Ids need only be unique among the requests the
  client currently has outstanding.
* Requests on one connection are executed strictly in order and answered in order.
  **Pipelining** is encouraged: write N requests, then read N responses. The server answers a
  pipeline with as few writes as possible.
* Requests from different connections run concurrently, except that everything which changes
  the machine (input, accessibility writes, app control, `batch`) is serialized daemon-wide.
* A request that is well-framed but cannot be decoded (unknown method, bad parameters) is
  answered with `invalid_request` and the connection stays open, provided the request's `id`
  could be read. Anything worse is `fatal`.

### Cancellation

`cancel` asks the server to abandon request `id`. It has no reply of its own:

* if the request is still queued behind another, it answers `error` with code `cancelled` and
  never runs;
* if it is a running `batch`, it stops before the next step (interrupting a `wait` step within
  a few milliseconds) and answers normally with a partial report whose `aborted` is
  `"cancelled"`;
* if it is a running `perform` of a `wait` action, or an `act_and_observe` that is waiting, it
  answers `cancelled`;
* if it is a running `drag` (or `perform` of a `drag` action) with a non-zero `duration_ms`, the
  drag stops within a few milliseconds, before its next move, with its button released where
  the pointer got to, and the request answers `cancelled`; a timed `drag` step inside a `batch`
  or `act_and_observe` stops the same way and the batch reports `"cancelled"`;
* otherwise (already finished, unknown id, or a call that cannot be interrupted) nothing
  happens and the request's normal answer stands.

A client that closes its connection while a `batch`, wait or timed drag is running has the
request stopped at the next step, as if cancelled (a client that only shut down its sending side, and is still
reading, is left alone).

## 4. Errors

```jsonc
{"code": "timeout", "message": "timed out after 1.5s: waiting for element",
 "detail": "waiting for element", "timeout_ms": 1500}
```

`code` is the stable, machine-readable part. `detail`, `permission`
(`screen_recording` | `accessibility` | `input_monitoring` | `automation`), `timeout_ms` and
`platform_code` appear when they apply.

| Code | Meaning |
|---|---|
| `permission_denied` | A macOS privacy permission is missing; see `permission`. |
| `not_found` | No such window, app, display, element at point, subscription... |
| `timeout` | The backend gave up after `timeout_ms`. |
| `unsupported` | Not available here (no OCR, shared memory not negotiated, unsupported AX action). |
| `invalid_argument` | A parameter is out of range or inconsistent. |
| `stale_element` | The element handle no longer refers to a live UI element. |
| `blocked` | Refused by policy: kill switch engaged, shutdown not permitted, ... |
| `platform` | An OS call failed; see `platform_code`. |
| `io`, `other` | Anything else from the backend. |
| `cancelled` | Abandoned: a `cancel`, or the backend itself (`cu_core::Error::Cancelled`). |
| `invalid_request` | The request could not be decoded. |
| `frame_expired` | A `frame_id` is no longer in the daemon's frame cache. |
| `too_large` | A frame exceeds the blob limit. |
| `shutting_down` | The daemon is stopping. |
| `protocol_error`, `unauthorized`, `unsupported_version`, `too_many_connections` | Only in `fatal`. |

The first ten, and `cancelled`, are exactly `cu_core::Error::code()`.

## 5. Methods

`B` is the method's code in the binary encoding. "Changes the machine" methods (marked ✎) are
serialized daemon-wide and refused with `blocked` while the kill switch is engaged; that
error's `detail` begins with `kill switch engaged`. The Rust client reports it as
`cu_core::Error::Cancelled` — the variant `cu_core` (and cu-safety's guard) use for a kill
switch — so an agent loop stops instead of treating it as one refused action.

### Daemon

| B | Method | Params | Result kind |
|---|---|---|---|
| 0 | `ping` | — | `pong` `{time_us}` |
| 1 | `version` | — | `version` `{server, version, protocol, capabilities, methods, pid}` |
| 2 | `stats` | — | `stats` (section 5.1) |
| 3 | `subscribe` | `{topics, interval_ms = 0, capture = {}, transport = "auto"}` | `subscribed` `{subscription}` |
| 4 | `unsubscribe` | `{subscription}` | `unit` |
| 5 | `set_kill_switch` | `{engaged, reason = null}` | `unit` |
| 6 | `shutdown` | — | `unit`, then the daemon exits |

### Screen

| B | Method | Params | Result kind |
|---|---|---|---|
| 10 | `displays` | — | `displays` `[DisplayInfo]` |
| 11 | `capture` | `{options = {}, transport = "auto"}` | `frame` `FrameInfo` (+ pixels, section 6) |
| 12 | `screen_permission` | — | `maybe_bool`: whether the daemon may capture the screen (Screen Recording), checked without prompting; `null` when its backend cannot tell. Capability `screen_permission`. |
| 13 | `permissions` | — | `permissions` `{screen_recording: bool or null, accessibility: bool}`, checked without prompting. Capability `permissions`. |

### Input

| B | Method | Params | Result kind |
|---|---|---|---|
| 20 | `cursor_position` | — | `point` |
| 21 | `mouse_move` ✎ | `{to}` | `unit` |
| 22 | `mouse_down` ✎ | `{at, button = "left", click_count = 1, modifiers = {}}` | `unit` |
| 23 | `mouse_up` ✎ | same as `mouse_down` | `unit` |
| 24 | `mouse_drag_to` ✎ | `{to, button = "left"}` | `unit` |
| 25 | `scroll` ✎ | `{at = null, dx = 0, dy = 0}` | `unit` |
| 26 | `key_down` ✎ | `{key, modifiers = {}}` | `unit` |
| 27 | `key_up` ✎ | `{key, modifiers = {}}` | `unit` |
| 28 | `type_text` ✎ | `{text}` | `unit` |
| 29 | `click` ✎ | `{at, button = "left", count = 1, modifiers = {}}` | `unit` |
| 30 | `key_chord` ✎ | `{chord}` e.g. `"cmd+shift+4"` | `unit` |
| 31 | `drag` ✎ | `{path: [Point], button = "left", duration_ms = 0}` | `unit` |
| 32 | `perform` ✎ | `{action: Action}` | `unit` |
| 33 | `batch` ✎ | `{actions: [Action], stop_on_error = true}` | `batch` (section 5.2) |
| 34 | `release_all` ✎ | — | `unit`. Allowed while the kill switch is engaged. Capability `release_all`. |
| 35 | `act_and_observe` ✎ | section 5.3 | `observation`. ✎ only when it has actions. Capability `act_and_observe`. |

`Action` is the `cu-core` action vocabulary, tagged by `type`: `mouse_move`, `click`,
`mouse_down`, `mouse_up`, `drag`, `scroll`, `type_text`, `key`, `key_down`, `key_up`, `wait`,
`press`, `set_value`, `focus`. Example: `{"type": "click", "at": {"x": 10, "y": 20}, "count": 2}`.

### Accessibility

| B | Method | Params | Result kind |
|---|---|---|---|
| 40 | `is_trusted` | — | `bool` |
| 41 | `tree` | `{options = {}}` (`target`, `max_depth`, `max_nodes`, `visible_only`, `timeout_ms`) | `tree` `{pid, app_name, root, truncated}` |
| 42 | `element_at` | `{point}` | `element` |
| 43 | `focused_element` | — | `element` |
| 44 | `element` | `{id}` | `element` |
| 45 | `perform_action` ✎ | `{id, action}` e.g. `"AXPress"` | `unit` |
| 46 | `set_value` ✎ | `{id, value}` | `unit` |
| 47 | `focus` ✎ | `{id}` | `unit` |
| 48 | `element_pid` | `{id}` | `maybe_pid`: the owning pid, or `null` when the backend cannot tell cheaply. Capability `element_pid`. |

### Applications and windows

| B | Method | Params | Result kind |
|---|---|---|---|
| 50 | `running_apps` | — | `apps` `[AppInfo]` |
| 51 | `frontmost_app` | — | `app` |
| 52 | `windows` | — | `windows` `[WindowInfo]`, front to back |
| 53 | `launch` ✎ | `{app}` bundle id, name or path | `pid` |
| 54 | `activate` ✎ | `{pid}` | `unit` |
| 55 | `quit` ✎ | `{pid}` | `unit` |
| 56 | `focus_window` ✎ | `{id}` | `unit` |
| 57 | `open` ✎ | `{target}` URL or path | `unit` |
| 58 | `hide` ✎ | `{pid}` | `unit`. Capability `app_visibility`. |
| 59 | `unhide` ✎ | `{pid}` | `unit`. Capability `app_visibility`. |

### Text recognition

| B | Method | Params | Result kind |
|---|---|---|---|
| 60 | `recognize` | `{source}` | `text` `[{text, bounds, confidence}]` |

`source` is one of

* `{"capture": CaptureOptions}` — capture and recognize inside the daemon; nothing but text
  crosses the socket. This is the fast path.
* `{"frame_id": N}` — a frame the daemon served recently (it keeps the last two by default);
  `frame_expired` if it is gone.
* `{"inline": FrameInfo}` with `data: {"inline": {"len": L}}` and the pixels as the request's
  blob.

### 5.1 `stats`

`{uptime_ms, connections, connections_total, requests, errors, events_sent, busy_us,
frames_shm, frames_shm_reused, frames_inline, subscriptions, kill_switch, events_dropped}` —
counters since the daemon started; `busy_us` is the total time spent inside request handlers.
`events_dropped` (events discarded because a client fell behind, across all connections) is
present only when capability `event_drops` was granted.

### 5.2 `batch`

The actions run back to back inside the daemon while it holds the input lock, so no other
client's input can land between two steps. The result always has one entry per action:

```jsonc
{"steps": [{"status": "ok", "elapsed_us": 212},
           {"status": "error", "elapsed_us": 35, "error": {"code": "stale_element", ...}},
           {"status": "skipped", "elapsed_us": 0}],
 "completed": 1,
 "aborted": "error"}
```

`aborted` is absent when every step was attempted, otherwise `"error"` (a step failed and
`stop_on_error` was set), `"cancelled"`, `"kill_switch"` or `"shutting_down"`. With
`stop_on_error: false` failures are recorded and the batch carries on. A failing step never
turns the response itself into an `error`; inspect `steps`.

"Atomic" here means uninterleaved and reported as a unit. Input that has been delivered to the
OS cannot be rolled back.

### 5.3 `act_and_observe`

The common agent step — act, wait for the UI to react, look — in one round trip:

```jsonc
{"actions": [Action], "stop_on_error": true,
 "until": {"type": "frame_stable", "quiet_ms": 200},   // optional
 "timeout_ms": 0, "poll_ms": 0,                        // 0: 5000 ms and 10 ms
 "capture": {},                                        // optional CaptureOptions; absent = no capture
 "transport": "auto"}
```

1. `actions` run exactly like a `batch` (under the input lock, uninterleaved).
2. Unless the actions were aborted or failed with `stop_on_error`, the daemon waits for `until`,
   checking every `poll_ms`, at most `timeout_ms`, without holding the input lock:
   * `{"type": "delay", "ms": N}` — just wait;
   * `{"type": "frame_changed", "capture": CaptureOptions}` — the pixels differ from a capture
     taken *before* the actions;
   * `{"type": "frame_stable", "quiet_ms": N, "capture": CaptureOptions}` — no change for `N` ms;
   * `{"type": "focus_changed"}` — the frontmost app differs from before the actions.
3. If `capture` is present, the daemon captures and delivers the frame as `capture` would (the
   last frame a frame condition looked at is reused when the options match).

```jsonc
{"batch": BatchReport, "wait": {"met": true, "waited_us": 48211, "checks": 5}, "frame": FrameInfo}
```

Running out of time is not an error: `wait.met` is `false` and the capture is still taken. A
cancelled, kill-switched or shutting-down batch returns the batch report alone. Changes are
detected with a hash over every pixel; richer settling (animations, element conditions) belongs
to the client.

## 6. Frames

`capture` (and `frames` events) return a `FrameInfo`:

```jsonc
{"frame_id": 12, "width": 2560, "height": 1600, "stride": 10240, "format": "bgra8",
 "bounds": {"x": 0, "y": 0, "width": 1280, "height": 800},
 "captured_at_us": 1800000000123456, "sequence": 977, "data": ...}
```

`stride` is bytes per row and may exceed `width * 4`. `bounds` is the region of the point space
the frame covers, so `width / bounds.width` is the scale factor. `sequence` is the capture
backend's counter: equal values mean the same frame. `frame_id` is the daemon's handle for
`recognize`.

`data` says where the pixels are, as chosen by the request's `transport`:

| `transport` | `data` | Pixels |
|---|---|---|
| `"auto"` (default) | `{"shm": {...}}` if `shm` was granted and the frame fits a slot, else `{"inline": {"len": L}}` | shared memory, or the blob |
| `"inline"` | `{"inline": {"len": L}}` | the frame's blob, `L` bytes |
| `"shm"` | `{"shm": {...}}` or an `unsupported` error | shared memory |
| `"none"` | `"none"` | not sent; useful to ask "did the screen change?" |

For `frames` subscriptions `"auto"` means shared memory when granted and metadata only
otherwise; pixels are pushed through the socket only on an explicit `"inline"`.

## 7. Shared memory

The daemon owns one POSIX shared-memory object, named `/cu-<pid>-<16 random hex digits>`
(unguessable, created with `O_EXCL` and mode `0600`), created the first time a frame is
delivered that way, holding a ring of equally sized slots (4 slots of 64 MiB by default; pages are
committed only when written). A shared-memory reference is

```jsonc
{"name": "/cu-4711-1a2b3c4d", "slot": 2, "seq": 18, "offset": 134234112, "len": 16384000}
```

On Windows the object is a pagefile-backed file mapping named
`Local\cu-<pid>-<16 random hex digits>` (the logon session's namespace), created with a DACL
that grants only the daemon's user and SYSTEM, refused if the name already existed, and reserved
rather than committed (slots are committed as frames are written). Open it with
`OpenFileMappingW(FILE_MAP_READ, FALSE, name)` and `MapViewOfFile` the whole of it; the layout
below is the same. It disappears with its last handle or view; there is nothing to unlink.

Open `name` with `shm_open(name, O_RDONLY)`, `fstat` it for the size — and check that its owner
is your uid and its mode grants nothing to group or others — and `mmap` it read-only and shared. Keep the mapping for the life of the connection; the name changes only when the
daemon restarts. The object is created `0600` and unlinked when the daemon exits (a daemon that
was killed has its object unlinked by the next one).

```
offset  size  field
0       8     magic: the bytes "CUSHM\0\0\x01"
8       4     layout version, 1
12      4     slot count N
16      8     slot capacity in bytes
24      8     offset of slot 0's pixel data
32      8     distance between consecutive slots' pixel data
40      8     total frames published so far
64      64*N  slot headers
...           pixel data, page-aligned (16 KiB)

slot header (64 bytes, slot i at 64 + 64*i):
0   8  sequence      8   8  frame_id      16  8  byte length
24  4  width         28  4  height        32  4  stride     36  4  format (0 = BGRA8, 1 = RGBA8)
```

**Reading a frame.** A slot's sequence number is a seqlock: the daemon makes it odd, writes the
header and pixels, then makes it even. With a reference `r`:

1. Load the sequence of slot `r.slot`. If it is not `r.seq`, the frame is gone.
2. Use the `r.len` bytes at `r.offset` (copy them, or process them in place).
3. Load the sequence again. If it is no longer `r.seq`, the slot was recycled while you were
   reading: discard whatever you derived and capture again.

A frame stays valid until N newer frames have been published, which at 60 fps with the default
ring is about 65 ms; a client that needs it for longer copies it. When the capture backend hands
the daemon the same frame again (same buffer, sequence and timestamp), the daemon answers with
the existing slot and copies nothing.

Validate `slot < N`, `len <= capacity` and `offset == data_offset + slot * stride` before
touching memory.

## 8. Events

`subscribe` returns a subscription id; events for it then arrive on the same connection,
interleaved with responses. Clients that mix calls and events on one connection must skip
`event` frames while waiting for a response; the simplest design is a second connection just
for events.

| Topic | Events | Notes |
|---|---|---|
| `frames` | `frame` (`data`: `FrameInfo`) | Sent when the backend's frame changes, checked every `interval_ms` (default 100). `subscribe` fails if the capture itself fails. |
| `focus` | `focus_changed` `{app}` | Sent once with the current frontmost app, then on every change. |
| `apps` | `app_launched` `{app}`, `app_terminated` `{app}` | |
| `kill_switch` | `kill_switch` `{engaged, reason}` | |
| — | `shutdown` `{reason}` | Broadcast with `subscription` 0 to every connection that asked for `events`, just before the daemon closes it. |

`seq` counts events per subscription from 1; a gap means events were dropped.

Ordering: the `subscribed` answer always precedes the subscription's first event, and no event
of a subscription follows the answer to its `unsubscribe`. The baseline for `apps` is taken
when the subscription is created.

Delivery: events are queued per connection and written by that connection's own thread, so a
slow client delays only itself. The queue is bounded (256 events, 128 MiB of inline pixels by
default); when it is full the oldest *frame* events are dropped first. A client that does not
read its socket for longer than the daemon's write timeout (5 s) is disconnected. A connection
holds at most 16 subscriptions, and `interval_ms` is at least 2.

Polling and push: the daemon polls each subscription at its interval. When the hosting
process reports changes directly (`ServerHandle::notify`, e.g. from a capture stream or a
workspace notification), subscribers are told at once and polling for that topic relaxes to
a one-second safety net. All subscribers with the same capture options share one capture per
check, and one copy into shared memory.

Subscriptions end with `unsubscribe` or with the connection.

### Kill switch

A daemon-wide emergency stop, meant to be wired to a global hotkey by the hosting process. While
engaged, every ✎ method except `release_all` fails with `blocked`, a running `batch` stops
before its next step, a timed drag in progress stops before its next move (its button released
where the pointer got to; the request answers `blocked`), and observation (capture, tree,
queries) keeps working. Engaging it
releases every key and button the input driver holds; so does shutting the daemon down. Any client may engage it with
`set_kill_switch {engaged: true}`; releasing it over the wire is refused unless the daemon was
configured to allow it.

## 9. Binary encoding

The binary payload is a schema-driven concatenation of fields — no field names, no
self-description. Field order is the order shown in this document's tables and below.

| Type | Encoding |
|---|---|
| `u8`, `bool` | one byte (`bool` must be 0 or 1) |
| `u16`, `u32`, `u64` | unsigned LEB128 varint |
| `i32`, `i64` | zigzag, then varint |
| `f32`, `f64` | 4 / 8 bytes IEEE 754, little-endian |
| string | varint byte length, UTF-8 bytes |
| `Option<T>` | `0`, or `1` followed by `T` |
| `[T]` | varint count, then the elements |
| struct | its fields in order |
| enum | one tag byte, then the variant's fields |

Messages:

```
client:  1 hello    { protocol_min u32, protocol_max u32, client str, capabilities [str], token Option<str> }
         2 request  { id u64, method u8 (column B), params in table order }
         3 cancel   { id u64 }
server:  1 hello_ok { protocol u32, server str, capabilities [str], session u64, pid u32,
                      max_payload_len u32, max_blob_len u32 }
         2 response { id u64, kind u8, result }
         3 error    { id u64, WireError }
         4 event    { subscription u64, seq u64, kind u8, data }
         5 fatal    { WireError }
```

Result kinds: `0 unit`, `1 pong {time_us u64}`, `2 version`, `3 stats`, `4 subscribed
{subscription u64}`, `5 displays`, `6 frame`, `7 point`, `8 bool`, `9 tree`, `10 element`,
`11 apps`, `12 app`, `13 windows`, `14 pid (i32)`, `15 text`, `16 batch`, `17 maybe_pid
(Option<i32>)`, `18 observation`, `19 maybe_bool (Option<bool>)`, `20 permissions {screen_recording Option<bool>, accessibility bool}`.

Event kinds: `0 frame {FrameInfo}`, `1 focus_changed {AppInfo}`, `2 app_launched {AppInfo}`,
`3 app_terminated {AppInfo}`, `4 kill_switch {engaged bool, reason Option<str>}`,
`5 shutdown {reason str}`.

Types:

```
Point            x f64, y f64
Rect             x f64, y f64, width f64, height f64
Modifiers        u8 bit set: 1 cmd, 2 shift, 4 alt, 8 ctrl, 16 fn
MouseButton      0 left | 1 right | 2 middle | 3 other, index u8
Key              0 char, code point u32 | 1 function key, n u8 | 2 raw keycode u16
                 | 3 named, canonical name str ("return", "page_down", ...)
KeyChord         Key, Modifiers
PixelFormat      0 bgra8 | 1 rgba8
Permission       0 screen_recording | 1 accessibility | 2 input_monitoring | 3 automation
CaptureTarget    0 main_display | 1 display, id u32 | 2 window, id u32 | 3 region, Rect
CaptureOptions   target, max_dimension Option<u32>, show_cursor bool, max_age_ms u32
TreeTarget       0 focused_app | 1 app, pid i32 | 2 window, id u32
TreeOptions      target, max_depth Option<u32>, max_nodes Option<u32>, visible_only bool, timeout_ms u32
Transport        0 auto | 1 inline | 2 shm | 3 none
Topic            0 frames | 1 focus | 2 apps | 3 kill_switch
Subscribe        topics [Topic], interval_ms u32, capture CaptureOptions, transport Transport
ShmRef           name str, slot u32, seq u64, offset u64, len u64
FrameData        0 none | 1 inline, len u64 | 2 shm, ShmRef
FrameInfo        frame_id u64, width u32, height u32, stride u32, format, bounds Rect,
                 captured_at_us u64, sequence u64, data FrameData
OcrSource        0 capture, CaptureOptions | 1 frame_id u64 | 2 inline, FrameInfo
WireError        code str, message str, detail Option<str>, permission Option<Permission>,
                 timeout_ms Option<u64>, platform_code Option<i64>
StepResult       status (0 ok | 1 error | 2 skipped), error Option<WireError>, elapsed_us u64
BatchReport      steps [StepResult], completed u32, aborted Option<str>
Condition        0 delay {ms u32} | 1 frame_changed {CaptureOptions}
                 | 2 frame_stable {quiet_ms u32, CaptureOptions} | 3 focus_changed
ActAndObserve    actions [Action], stop_on_error bool, until Option<Condition>, timeout_ms u32,
                 poll_ms u32, capture Option<CaptureOptions>, transport Transport
WaitOutcome      met bool, waited_us u64, checks u32
Observation      batch BatchReport, wait Option<WaitOutcome>, frame Option<FrameInfo>
VersionInfo      server str, version str, protocol u32, capabilities [str], methods [str], pid u32
Stats            the first twelve fields of section 5.1 in order (u64/u32 as varints, kill_switch bool),
                 then events_dropped (varint) only with capability event_drops; it is the last
                 field of its message, so a decoder reads it when bytes remain
DisplayInfo      id u32, bounds Rect, scale f64, is_main bool, name Option<str>
WindowInfo       id u32, pid i32, app_name str, title str, bounds Rect, layer i32, on_screen bool
AppInfo          pid i32, name str, bundle_id Option<str>, path Option<str>, active bool, hidden bool
TextRegion       text str, bounds Rect, confidence f32
Tree             pid i32, app_name str, root Element, truncated bool
Element          flags u16, role str, then each field whose flag is set, in flag order:
                   1 id str        2 subrole str    4 title str     8 value str
                   16 description str   32 identifier str   64 frame Rect
                   128 enabled     256 focused      512 selected   (flags only, no bytes)
                   1024 actions [str]   2048 children [Element]
Action           0 mouse_move {to}                    1 click {at Option<Point>, button, count u8, modifiers}
                 2 mouse_down {at Option<Point>, button}   3 mouse_up {at Option<Point>, button}
                 4 drag {path [Point], button, duration_ms u32}
                 5 scroll {at Option<Point>, dx f64, dy f64}   6 type_text {text}
                 7 key {chord}    8 key_down {key}    9 key_up {key}    10 wait {ms u32}
                 11 press {element str, action Option<str>}   12 set_value {element str, value str}
                 13 focus {element str}                255 the action as a JSON string
```

Decoders must reject trailing bytes, lengths that exceed the remaining payload, and element
trees nested deeper than 512 levels. The daemon also refuses a client message whose decoded
form would need more than 16 bytes of memory per payload byte plus 1 MiB (tiny elements such
as 2-byte `wait` actions cannot be inflated into gigabytes). Tag 255 for `Action` exists so an action added to `cu-core`
later can travel before it is assigned a tag.

A note for JSON clients: an accessibility tree nests one object and one array per level, and
many JSON parsers refuse input nested deeper than about 100 levels. Ask for a bounded
`max_depth`, or use the binary encoding for trees.

## 10. A complete session

```
C  {"type":"hello","client":"demo","capabilities":["shm","events"]}
S  {"type":"hello_ok","protocol":1,"server":"cu-daemon/0.1.0","capabilities":["shm","events"],...}
C  {"type":"request","id":1,"method":"capture","params":{}}
S  {"type":"response","id":1,"kind":"frame","result":{"frame_id":1,"width":2560,"height":1600,
     "stride":10240,"format":"bgra8","bounds":{...},"captured_at_us":...,"sequence":1,
     "data":{"shm":{"name":"/cu-4711-1a2b3c4d","slot":0,"seq":2,"offset":16384,"len":16384000}}}}
C  {"type":"request","id":2,"method":"batch","params":{"actions":[
     {"type":"click","at":{"x":320,"y":415}},{"type":"type_text","text":"hello"},
     {"type":"key","chord":"return"}]}}
S  {"type":"response","id":2,"kind":"batch","result":{"steps":[{"status":"ok","elapsed_us":180},
     {"status":"ok","elapsed_us":95},{"status":"ok","elapsed_us":60}],"completed":3}}
```
