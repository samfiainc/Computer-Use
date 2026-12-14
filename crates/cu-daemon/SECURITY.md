# cu-daemon security notes

The daemon holds macOS privacy grants (Screen Recording, Accessibility) and lends them to
whoever connects. This document says who that is, what the daemon defends against, how, and
what it deliberately does not defend against. `PROTOCOL.md` is the wire contract; the code
referred to is under `src/`.

## Threat model

| Party | Trusted? | What they can do |
|---|---|---|
| Processes of the daemon's own user, on the Unix socket | **Yes, fully** | Everything the protocol offers: see the screen, type, click, launch apps. |
| Other local users | No | Nothing: they can neither connect, nor impersonate the daemon, nor read frames. |
| TCP peers with the token | Yes, as above, minus shared memory and `shutdown` | Everything else. |
| TCP peers without the token | No | Occupy at most `max_tcp_connections` slots for `handshake_timeout` each. |
| A buggy (not malicious) same-user client | Partly | Must not be able to take the daemon down or starve other clients. |

The first row is the important caveat. **The daemon is a permission proxy**: any process
running as the user — including one that macOS itself would not allow to record the screen or
post events — can do both through the socket. That is the point of the daemon (grant once, use
from any language), and it is why it should only run while it is wanted (`idle_timeout`, no
LaunchAgent unless the user installs one). Per-application access control (verifying the
connecting binary's code signature from its audit token) is not implemented; see "Not
defended" below.

## Local transport

* **Socket directory** (`net::prepare_socket_dir`). Created `0700` if missing. An existing
  directory must not be a symlink (whoever owns the link could re-point it), must belong to
  the user — or be a root-owned sticky directory such as `/tmp`, where others cannot replace
  our files — and must not be group- or world-writable.
* **Socket** (`net::bind_private_socket`). Bound under a random temporary name in the same
  directory, `chmod 0600`, then `rename`d into place: there is no instant at which the socket
  exists with looser permissions (a plain `bind` + `chmod` leaves a window governed by the
  umask). A stale socket from a dead daemon is replaced; anything else at the path — a regular
  file, a directory, someone else's socket — is refused, never deleted.
* **Peer check, server side.** Every Unix connection's peer uid is read with `getpeereid`
  (macOS, BSD) / `SO_PEERCRED` (Linux) and must equal the daemon's effective uid. The kernel
  records these credentials at `connect(2)`; the peer cannot forge them.
* **Peer check, client side.** The Rust client (`client.rs`) and the Python client check the
  *daemon's* uid the same way before sending anything. Without it, anyone able to create the
  socket path first (the `/tmp/cu-<uid>` fallback, a planted directory) could pose as the
  daemon, receive typed text and feed the agent fake screens. If the Rust client cannot read
  the peer's credentials at all (a daemon that refuses a connection may already have closed
  it), it believes only a refusal (`fatal`) and rejects a `hello_ok`; its hello carries no
  secret. Node and Go cannot read peer credentials from their standard libraries; their clients check the socket file's owner and
  directory permissions instead, which is weaker (a check-then-connect race).
* **Single instance** (`net::InstanceLock`). An exclusive `flock` on `<socket>.lock`, opened
  with `O_NOFOLLOW` and required to be a regular file owned by the user, so a planted symlink
  cannot make the daemon truncate another file. The kernel drops the lock if the daemon dies.
* **Bookkeeping files** (`<socket>.shm`) are written `0600` and read back with `O_NOFOLLOW |
  O_NONBLOCK`, and must be regular files owned by the user; the lock file is opened the same
  way. In a shared sticky directory another user can plant these names, but a symlink is not
  followed and a FIFO is refused instead of blocking the daemon.

### Windows

The local transport is an `AF_UNIX` socket (`sys::windows`), so the structure above carries
over, with these differences:

* **Socket directory.** Created with a protected DACL (`D:P(A;OICI;GA;;;<user SID>)(A;OICI;GA;;;SY)`):
  nothing inherited, only the user and SYSTEM. An existing directory must not be a reparse
  point (symlink or junction); its ACL is not inspected, so a directory the user points
  `CU_DAEMON_SOCKET` at keeps whatever ACL it has — the peer checks below still apply.
* **Socket.** A plain `bind` (no rename dance: the directory is private). A stale socket file
  (a reparse point) left by a dead daemon is replaced; a regular file or directory is refused.
* **Peer checks, both sides.** `SIO_AF_UNIX_GETPEERPID` gives the peer's process id as recorded
  by the kernel at connect time; the process is opened with `PROCESS_QUERY_LIMITED_INFORMATION`
  and its token's user SID must equal ours. A process this user may not inspect counts as
  another user. (A pid can be reused once the peer exits; the window is the time between the
  peer's exit and the check, and a new process of another user would still fail the check.)
* **Single instance.** `<socket>.lock` held open without write sharing; the holder's pid is
  readable by others. Bookkeeping files are opened with `FILE_FLAG_OPEN_REPARSE_POINT` and
  refused if they are reparse points.
* **Shared memory.** A named file mapping in the session's `Local\` namespace with the same
  private DACL, created only if the name did not exist (`ERROR_ALREADY_EXISTS` is a retry with a
  new random name). Readers trust the name because it came from a daemon whose identity they
  just checked.
* **Shutdown.** Winsock's `shutdown` does not wake a thread blocked in `recv`, so the daemon also
  cancels pending I/O on each connection's socket (`CancelIoEx`).

## Shared memory

* **Name**: `/cu-<pid>-<64 random bits from getentropy>`. Unguessable, so nobody can
  pre-create it to make delivery fail, and nobody can open it by guessing. Created with
  `O_CREAT | O_EXCL` and mode `0600`; after creation the daemon `fstat`s it and refuses an
  object that is not its own and private.
* **Readers** (Rust `shm::ShmReader`, Python) map only an object owned by their own uid with no
  group/other permission bits, validate the header, and bounds-check every reference against
  the ring geometry before touching memory. Torn reads are detected by the slot seqlock and
  discarded.
* **Unlinking.** On graceful shutdown (`ServerHandle::shutdown`, idle timeout, a client's
  `shutdown`) and when the ring is dropped. A daemon that is killed (`SIGKILL`, or a panic in a
  `panic = "abort"` build, which skips destructors) leaves the object behind; the next daemon on
  the same socket path reads `<socket>.shm` and unlinks it at startup. Until then it is a `0600`
  object whose pages are only committed where frames were written. The library installs no
  signal handlers: a host that wants `SIGTERM` to clean up calls `ServerHandle::shutdown`.

## TCP

* Off by default. `TcpConfig.token` must be at least 16 bytes; binding a non-loopback address
  requires `allow_non_loopback`.
* The token is compared in constant time with respect to the presented bytes *and their
  length* (`net::constant_time_eq` always walks the expected token).
* **The stream is not encrypted.** The token, screen contents and everything typed cross the
  wire in the clear. Use it on loopback, or on a host-only virtual network you control; to
  reach a daemon on another machine, forward its Unix socket over SSH instead.
* Unauthenticated connections are capped separately (`max_tcp_connections`, default 8) so that
  they cannot use up `max_connections` and lock out local clients. TCP clients never get shared
  memory and may not stop the daemon.

## Resource limits (buggy same-user clients)

| Concern | Defence |
|---|---|
| Huge frames | Header limits before the handshake (64 KiB, no blob) and after (16 MiB payload, 256 MiB blob, both advertised in `hello_ok`); violations end the connection with `fatal`. |
| Memory pinned by a stalled upload | Blob memory on the server grows as bytes arrive (`FrameReader::for_untrusted_peer`), so announcing 256 MiB and sending nothing costs nothing. Read buffers that one large message grew are released afterwards. |
| Decode amplification | The binary decoder charges every collection and string against a budget of 16 bytes per payload byte + 1 MiB (`codec::client_budget`); a payload of 2-byte `wait` actions cannot become gigabytes of `Vec<Action>`. The lenient JSON retry (for omitted `params`) only runs on payloads up to 64 KiB. JSON nesting is bounded by serde_json (128), binary element trees by an explicit 512-level limit and an iterative decoder. |
| Connection floods | `max_connections` (64), `max_tcp_connections` (8), `handshake_timeout` (5 s) — a deadline for the whole hello, not a per-read timeout, so a peer dribbling a byte at a time is cut off on time too. |
| Slow readers | Events are queued per connection and written by that connection's thread only; a client that stops reading delays nobody else and is disconnected after `write_timeout` (5 s). The queue is bounded (`max_queued_events`, `max_queued_blob_bytes`); frame events are dropped first, visible as `seq` gaps. |
| Subscription floods | `max_subscriptions` per connection (16), `min_event_interval` (2 ms); subscribers with identical capture options share one capture per tick. |
| Cancel floods | Pending cancel ids live in a hash set (previously a vector scanned per message). |
| Abandoned long requests | A client that disconnects during a `batch` or wait has it stopped at the next step instead of holding the input lock on behalf of nobody (detected with a zero-byte send, so half-closed clients that still read are unaffected). A lone `wait` does not take the input lock at all. |
| Held keys | Engaging the kill switch and shutting down call `InputDriver::release_all`; `release_all` is allowed while the kill switch is engaged. |
| A drag in progress | A timed drag (`drag`, or a `drag` action in `perform`, `batch` or `act_and_observe`) is still one `InputDriver::drag` call, so wrapping backends see what they always did (cu-safety checks the whole path, cu-record records one drag), but it runs inside a `cu_core::Interrupt` on a helper thread while the connection thread watches for `cancel` and hang-ups. The kill switch and shutdown trip it directly, before `release_all`. The drag stops before its next move (pauses are taken in 2 ms slices), releases its button where the pointer got to, and returns, freeing the input lock: about 1-2 ms for the kill switch and 2-5 ms for a `cancel` round trip in the mock-backed tests (`kill_switch_stops_a_drag_mid_path_and_frees_the_input_lock`, `cancel_stops_a_drag_mid_path_and_frees_the_input_lock`, `daemon_kill_switch_stops_a_guarded_recorded_drag_mid_path`). A `cancel` releases only the drag's own button; the kill switch still releases everything. |

## Verification

* `tests/fuzz.rs` — deterministic mutation fuzzing: every message in both encodings mutated
  40 000 times (bit flips, boundary bytes, inflated varints, splices, truncation, repeated
  chunks) through every decoder; 5 000 damaged multi-frame streams through both frame readers;
  150 connections of mutated traffic against a live daemon, which must keep answering. A
  dedicated test shows the allocation budget rejecting an amplifying payload that an
  unbudgeted decode accepts.
* `tests/robustness.rs` — hostile bytes before and after the handshake, connection limits,
  socket permissions, single instance, stale shared memory, TCP token handling.
* `tests/features.rs` — slow-reader isolation, subscription and TCP caps, abandoned batches.
* `src/net.rs` unit tests — planted symlinks (socket directory, lock file, bookkeeping file)
  are refused and their targets untouched; the socket is never visible with loose
  permissions; a regular file at the socket path is not clobbered.

## Review log

Problems found in the review of the first version, all fixed unless marked:

1. An event could be written after the `unsubscribe` answer (activity check and write were not
   atomic with unsubscribe) — the failing `unsubscribe_stops_delivery` test.
2. A subscription's first event (e.g. the initial focus state) could precede the `subscribed`
   answer; the Rust client then discarded it.
3. The `apps` baseline was taken lazily by the watcher, so launches right after subscribing
   could go unreported.
4. A subscription activated while the watcher was busy was not noticed until the watcher's next
   timeout (a lost wake-up), delaying the first event by up to the interval.
5. Event sequence numbers were assigned outside the write lock, so concurrent producers could
   put them on the wire out of order.
6. The socket-directory check followed symlinks.
7. The socket was `bind`-then-`chmod`ed, leaving a window with umask-governed permissions; and
   whatever was at the socket path was deleted, regular files included.
8. The lock file and the `.shm` note were opened following symlinks (the lock file was then
   truncated): a symlink attack in a shared sticky directory.
9. Clients did not verify the daemon's identity.
10. Shared-memory names were predictable (pid and clock), so other users could pre-create
    them; clients mapped whatever object the name resolved to.
11. The token comparison returned early on a length mismatch.
12. Unauthenticated TCP connections shared the connection cap with local clients.
13. Blob memory was allocated in full from the header before any data arrived; read buffers
    never shrank.
14. Binary decoding could amplify a 16 MiB payload into ~0.5 GB; the lenient JSON retry parsed
    any failing payload into a `serde_json::Value`.
15. The watcher wrote events synchronously, so one slow reader stalled every subscriber.
16. Subscriptions per connection were unbounded and could poll every millisecond.
17. Cancel ids were kept in a vector scanned per message.
18. A disconnected client's batch kept running with the input lock held; a lone wait took the
    input lock.
19. The kill switch and shutdown did not release held keys and buttons.
20. A refused client reported `EPIPE` instead of the daemon's reason (flaky
    `connection_limit_is_enforced`).

Found in a later review of the IPC surface, all fixed:

21. The handshake timeout was a per-read socket timeout, so a peer sending its hello a byte
    at a time (up to the 64 KiB handshake limit) kept its slot indefinitely — for TCP, without
    ever presenting a token, locking out real TCP clients. The hello now has one deadline
    (`a_hello_dribbled_byte_by_byte_is_cut_off_at_the_deadline`).
22. The Rust client carried on with the handshake when reading the daemon's peer credentials
    failed, so the identity check failed open. It now accepts only a refusal from a daemon
    whose uid it could not read (`a_daemon_of_unknown_identity_is_believed_only_when_it_refuses`).
23. With the socket directly in a shared sticky directory (`CU_DAEMON_SOCKET=/tmp/x.sock`, which
    the directory check allows), another user could plant `<socket>.shm` as a FIFO: the daemon
    read the note at startup with a plain blocking open (hanging `Server::bind`), and writing it
    on first capture would have hung that connection and every later frame request behind the
    ring's initialisation. Both now open with `O_NOFOLLOW | O_NONBLOCK` and require a regular
    file of the user's (`planted_fifos_and_links_are_refused_without_blocking`).

Previously listed as not defended, now fixed:

24. The kill switch and `cancel` could not stop a drag already in progress: `InputDriver::drag`
    is one backend call that sleeps between points for up to `duration_ms`, so the pointer kept
    moving to the end of the path with the input lock held (the kill switch only released the
    button). Timed drags now run inside a `cu_core::Interrupt` that the kill switch, shutdown,
    `cancel` and a hang-up trip; see "A drag in progress" above.

## Not defended

* **Same-user processes** are trusted completely (see the threat model). They can also open the
  `0600` shared-memory ring read-write if they learn its name (it is only ever sent to
  connected clients and cannot be listed on macOS) and corrupt or truncate it; a client mapping
  a truncated ring takes `SIGBUS`. A same-user attacker has easier ways to do harm.
* **Per-application access control.** `getpeereid` yields a uid, not an application. A future
  revision could read the peer's audit token (`LOCAL_PEERTOKEN`) and check its code signature
  against an allowlist.
* **Network attackers on a TCP transport** see and can tamper with everything (no TLS).
* **Denial of service by another local user** who pre-creates `/tmp/cu-<uid>` when the daemon
  falls back to it (no usable `HOME`): the daemon refuses the directory and does not start, and
  clients refuse to talk to an impostor.
* **Drags in backends that ignore `cu_core::Interrupt`.** Stopping a drag part way needs the
  backend's own `drag` to pace with `Interrupt::sleep` or check `Interrupt::interrupted`.
  cu-input's driver, cu-core's default `drag` and cu-safety's guard do; a backend that sends a
  whole drag in one go elsewhere (cu-osworld's guest and VNC drivers, or another daemon behind
  a `cu_daemon::Client`) still runs it to the end, with only `release_all` (kill switch) to
  cut it short.
* **Input-lock fairness.** A same-user client may hold the input lock for as long as its batch
  says (a long `wait` inside a `batch`); the kill switch and `cancel` stop it between steps.
