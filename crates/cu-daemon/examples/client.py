#!/usr/bin/env python3
"""A complete cu-daemon client using only the Python standard library.

It speaks the JSON encoding of the protocol (see ../PROTOCOL.md): every method, pipelining,
cancellation, event subscriptions, shared-memory frames (read straight out of the daemon's ring,
so a 2560x1600 capture is one small round trip), inline frames and uploads, and the TCP
transport with its token.

    python3 client.py [socket-path]             # prints a short tour of the daemon
    python3 client.py --selftest socket-path    # exercises everything (used by the test suite)

Use `Daemon` from your own code:

    d = Daemon()                                 # the default socket, or Daemon(path)
    d.click(at={"x": 320, "y": 415})             # any method, by name, with keyword params
    info, pixels = d.screenshot()                # pixels: BGRA bytes, info["stride"] per row
    sub = d.subscribe(["focus"])                 # events arrive on this connection
    event = d.next_event(timeout=1.0)

Security: on the Unix socket the client checks that the daemon runs as the same user (peer
credentials) and maps only a shared-memory ring that is private to that user.
"""

import json
import mmap
import os
import select
import socket
import struct
import sys
import time

MAGIC = 0xC5
JSON = 1
HEADER = struct.Struct("<BBHII")  # magic, encoding, reserved, payload length, blob length
PROTOCOL = 1
CAPABILITIES = (
    "shm", "events", "batch", "cancel", "ocr", "kill_switch",
    "release_all", "element_pid", "app_visibility", "act_and_observe", "screen_permission",
    "permissions",
)
# Methods added after the first release, and the capability each needs.
GATED = {
    "release_all": "release_all",
    "element_pid": "element_pid",
    "hide": "app_visibility",
    "unhide": "app_visibility",
    "act_and_observe": "act_and_observe",
    "screen_permission": "screen_permission",
    "permissions": "permissions",
}
METHODS = (
    "ping", "version", "stats", "subscribe", "unsubscribe", "set_kill_switch", "shutdown",
    "displays", "capture",
    "cursor_position", "mouse_move", "mouse_down", "mouse_up", "mouse_drag_to", "scroll",
    "key_down", "key_up", "type_text", "click", "key_chord", "drag", "perform", "batch",
    "is_trusted", "tree", "element_at", "focused_element", "element", "perform_action",
    "set_value", "focus",
    "running_apps", "frontmost_app", "windows", "launch", "activate", "quit", "focus_window",
    "open", "recognize",
    "release_all", "element_pid", "hide", "unhide", "act_and_observe", "screen_permission",
    "permissions",
)


def default_socket_path():
    if os.environ.get("CU_DAEMON_SOCKET"):
        return os.environ["CU_DAEMON_SOCKET"]
    candidates = []
    if os.environ.get("XDG_RUNTIME_DIR"):
        candidates.append(os.path.join(os.environ["XDG_RUNTIME_DIR"], "cu", "daemon.sock"))
    if os.environ.get("HOME"):
        candidates.append(os.path.join(os.environ["HOME"], ".cu", "run", "daemon.sock"))
    for path in candidates:
        if len(os.fsencode(path)) <= 103:
            return path
    return "/tmp/cu-%d/daemon.sock" % os.geteuid()


class DaemonError(Exception):
    """An `error` response or a `fatal`. `code` is the stable part (`not_found`, `blocked`...)."""

    def __init__(self, error):
        super().__init__("%s: %s" % (error["code"], error["message"]))
        self.code = error["code"]
        self.error = error


def peer_uid(sock):
    """The effective uid of the process at the other end of a Unix socket, or None."""
    if sys.platform == "darwin":
        # getsockopt(SOL_LOCAL=0, LOCAL_PEERCRED=1) -> struct xucred {u_int version; uid_t uid; ...}
        raw = sock.getsockopt(0, 1, 76)
        return struct.unpack_from("<II", raw)[1]
    if hasattr(socket, "SO_PEERCRED"):
        raw = sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
        return struct.unpack("3i", raw)[1]
    return None


class Daemon:
    """One connection. Not thread-safe; open one per thread."""

    def __init__(self, path=None, tcp=None, token=None, capabilities=CAPABILITIES, client="python-example"):
        if tcp:
            self.sock = socket.create_connection(tcp)
            self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        else:
            self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            self.sock.connect(path or default_socket_path())
            uid = peer_uid(self.sock)
            if uid is not None and uid != os.geteuid():
                self.sock.close()
                raise PermissionError("the daemon socket is served by uid %d, not by this user" % uid)
        self.next_id = 0
        self.events = []  # events that arrived while waiting for a response
        self.pending = {}  # responses that arrived while waiting for another one
        self._ring = None  # (name, mmap) of the daemon's shared-memory ring
        hello = {"type": "hello", "protocol_min": PROTOCOL, "protocol_max": PROTOCOL,
                 "client": client, "capabilities": list(capabilities)}
        if token is not None:
            hello["token"] = token
        self.send(hello)
        self.hello, _ = self.recv()
        if self.hello["type"] != "hello_ok":
            raise DaemonError(self.hello.get("error", {"code": "protocol_error", "message": "no hello_ok"}))
        self.capabilities = set(self.hello["capabilities"])

    def close(self):
        self.sock.close()
        if self._ring:
            self._ring[1].close()
            self._ring = None

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()

    # -- framing ---------------------------------------------------------------------------

    def send(self, message, blob=b""):
        payload = json.dumps(message, separators=(",", ":")).encode()
        self.sock.sendall(HEADER.pack(MAGIC, JSON, 0, len(payload), len(blob)) + payload + bytes(blob))

    def _read(self, n):
        buf = bytearray(n)
        view, got = memoryview(buf), 0
        while got < n:
            read = self.sock.recv_into(view[got:])
            if read == 0:
                raise ConnectionError("the daemon closed the connection")
            got += read
        return buf

    def recv(self):
        magic, encoding, _, payload_len, blob_len = HEADER.unpack(self._read(HEADER.size))
        if magic != MAGIC or encoding != JSON:
            raise ConnectionError("unexpected frame header")
        message = json.loads(self._read(payload_len))
        blob = self._read(blob_len) if blob_len else None
        if message["type"] == "fatal":
            raise DaemonError(message["error"])
        return message, blob

    def _pump(self):
        """Read one message and file it: events to `events`, answers to `pending`."""
        message, blob = self.recv()
        if message["type"] == "event":
            self.events.append((message, blob))
        elif "id" in message:
            self.pending[message["id"]] = (message, blob)

    # -- requests --------------------------------------------------------------------------

    def submit(self, method, params=None, blob=b""):
        """Send a request without waiting; returns its id (for `wait`, `cancel`)."""
        if method in GATED and GATED[method] not in self.capabilities:
            raise DaemonError({"code": "unsupported",
                               "message": "%s needs the capability %s" % (method, GATED[method])})
        self.next_id += 1
        message = {"type": "request", "id": self.next_id, "method": method}
        if params is not None:
            message["params"] = params
        self.send(message, blob)
        return self.next_id

    def cancel(self, request_id):
        self.send({"type": "cancel", "id": request_id})

    def wait(self, request_id):
        """The (result, blob) of request `request_id`; raises DaemonError for an error reply."""
        while request_id not in self.pending:
            self._pump()
        reply, blob = self.pending.pop(request_id)
        if reply["type"] == "error":
            raise DaemonError(reply["error"])
        return reply.get("result"), blob

    def call_with_blob(self, method, params=None, blob=b""):
        return self.wait(self.submit(method, params, blob))

    def call(self, method, **params):
        """`d.call("click", at={"x": 1, "y": 2})` returns the response's `result`."""
        return self.call_with_blob(method, params or None)[0]

    def __getattr__(self, name):
        if name in METHODS:
            return lambda **params: self.call(name, **params)
        raise AttributeError(name)

    def pipeline(self, calls):
        """Send [(method, params), ...] in one write; returns the raw replies in order."""
        out = bytearray()
        ids = []
        for method, params in calls:
            self.next_id += 1
            ids.append(self.next_id)
            payload = json.dumps({"type": "request", "id": self.next_id, "method": method,
                                  "params": params}).encode()
            out += HEADER.pack(MAGIC, JSON, 0, len(payload), 0) + payload
        self.sock.sendall(out)
        replies = []
        for request_id in ids:
            while request_id not in self.pending:
                self._pump()
            replies.append(self.pending.pop(request_id)[0])
        return replies

    def batch(self, actions, stop_on_error=True):
        return self.call("batch", actions=actions, stop_on_error=stop_on_error)

    def act_and_observe(self, actions, until=None, timeout_ms=0, capture=None, transport="auto"):
        """Actions, a server-side wait for `until`, and a capture, in one round trip.
        Returns (observation, pixels or None)."""
        params = {"actions": actions, "timeout_ms": timeout_ms, "transport": transport,
                  "capture": {} if capture is None else capture}
        if until is not None:
            params["until"] = until
        result, blob = self.call_with_blob("act_and_observe", params)
        pixels = self._pixels(result.get("frame"), blob) if result.get("frame") else None
        return result, pixels

    # -- events ----------------------------------------------------------------------------

    def subscribe(self, topics, interval_ms=0, capture=None, transport="auto"):
        """Returns the subscription id; events then arrive via `next_event`."""
        params = {"topics": list(topics), "interval_ms": interval_ms, "transport": transport}
        if capture is not None:
            params["capture"] = capture
        return self.call("subscribe", **params)["subscription"]

    def next_event(self, timeout=None):
        """The next (event message, pixels or None), or None after `timeout` seconds."""
        deadline = None if timeout is None else time.monotonic() + timeout
        while not self.events:
            left = None if deadline is None else deadline - time.monotonic()
            if left is not None and left <= 0:
                return None
            ready, _, _ = select.select([self.sock], [], [], left)
            if ready:
                self._pump()
        message, blob = self.events.pop(0)
        pixels = None
        if message["event"] == "frame" and message["data"]["data"] != "none":
            pixels = self._pixels(message["data"], blob)
        return message, pixels

    # -- frames ----------------------------------------------------------------------------

    def _map(self, name):
        if self._ring and self._ring[0] == name:
            return self._ring[1]
        import _posixshmem  # what multiprocessing.shared_memory is built on

        fd = _posixshmem.shm_open(name, os.O_RDONLY, mode=0)
        try:
            st = os.fstat(fd)
            if st.st_uid != os.geteuid() or st.st_mode & 0o077:
                raise PermissionError("shared-memory ring %s is not private to this user" % name)
            ring = mmap.mmap(fd, st.st_size, mmap.MAP_SHARED, mmap.PROT_READ)
        finally:
            os.close(fd)
        if ring[:8] != b"CUSHM\0\0\x01":
            raise ConnectionError("not a cu-daemon frame ring")
        if self._ring:
            self._ring[1].close()
        self._ring = (name, ring)
        return ring

    def read_shared(self, ref):
        """The pixels a shared-memory reference points at, or None if the slot was recycled."""
        ring = self._map(ref["name"])
        slots, = struct.unpack_from("<I", ring, 12)
        capacity, data_offset, stride = struct.unpack_from("<QQQ", ring, 16)
        if ref["slot"] >= slots or ref["len"] > capacity or ref["offset"] != data_offset + ref["slot"] * stride:
            raise ConnectionError("shared-memory reference does not match the ring")
        seq_at = 64 + 64 * ref["slot"]
        if struct.unpack_from("<Q", ring, seq_at)[0] != ref["seq"]:
            return None
        pixels = ring[ref["offset"]: ref["offset"] + ref["len"]]
        if struct.unpack_from("<Q", ring, seq_at)[0] != ref["seq"]:
            return None
        return pixels

    def _pixels(self, info, blob):
        data = info["data"]
        if data == "none":
            return None
        if "inline" in data:
            return bytes(blob)
        return self.read_shared(data["shm"])

    def screenshot(self, **options):
        """Returns (FrameInfo, pixel bytes)."""
        for transport in ("auto", "inline"):
            info, blob = self.call_with_blob("capture", {"options": options, "transport": transport})
            pixels = self._pixels(info, blob)
            if pixels is not None:
                return info, pixels
        raise ConnectionError("no pixels")

    def recognize_pixels(self, info, pixels):
        """OCR of pixels this process holds: uploaded as the request's blob."""
        frame = dict(info, data={"inline": {"len": len(pixels)}})
        return self.call_with_blob("recognize", {"source": {"inline": frame}}, pixels)[0]


def tour(path):
    d = Daemon(path)
    report = {"hello": d.hello}
    report["version"] = d.call("version")["version"]
    report["cursor"] = d.call("cursor_position")
    report["displays"] = len(d.call("displays"))
    info, pixels = d.screenshot()
    report["frame"] = {
        "size": [info["width"], info["height"]],
        "transport": "shm" if "shm" in info["data"] else "inline",
        "bytes": len(pixels),
        "first_pixel_bgra": list(pixels[:4]),
        "checksum": sum(pixels[:: 4099]) & 0xFFFFFFFF,
    }
    report["tree_root"] = d.call("tree", options={"max_depth": 3})["root"]["role"]
    report["windows"] = [w["title"] for w in d.call("windows")]
    try:
        d.call("element", id="no-such-element")
    except DaemonError as e:
        report["error_code"] = e.code
    replies = d.pipeline([("cursor_position", {})] * 3)
    report["pipelined"] = [r["kind"] for r in replies]
    d.close()
    return report


def selftest(path, tcp_port=None, token=None):
    """Every part of the protocol, against a daemon backed by the mock computer."""
    r = {}
    d = Daemon(path)
    r["capabilities"] = sorted(d.capabilities)
    r["methods_known"] = sorted(set(d.version()["methods"]) - set(METHODS)) == []
    # Every method that only observes, by name.
    r["observed"] = {
        "ping": "time_us" in d.ping(),
        "stats": d.stats()["connections"] >= 1,
        "displays": d.displays()[0]["is_main"],
        "cursor_position": d.cursor_position(),
        "is_trusted": d.is_trusted(),
        "tree": d.tree(options={"max_depth": 2})["app_name"],
        "element_at": d.element_at(point={"x": 310, "y": 410})["role"],
        "element": d.element(id="mock:ok")["title"],
        "element_pid": d.element_pid(id="mock:ok"),
        "running_apps": len(d.running_apps()),
        "frontmost_app": d.frontmost_app()["name"],
        "windows": d.windows()[0]["title"],
    }
    try:
        d.focused_element()
    except DaemonError as e:
        r["observed"]["focused_element"] = e.code
    # Every method that changes the (mock) machine.
    d.mouse_move(to={"x": 1, "y": 2})
    d.mouse_down(at={"x": 1, "y": 2})
    d.mouse_drag_to(to={"x": 3, "y": 4})
    d.mouse_up(at={"x": 3, "y": 4})
    d.scroll(dy=5)
    d.key_down(key="shift")
    d.key_up(key="shift")
    d.type_text(text="hi")
    d.click(at={"x": 5, "y": 6}, count=2)
    d.key_chord(chord="cmd+a")
    d.drag(path=[{"x": 0, "y": 0}, {"x": 9, "y": 9}])
    d.perform(action={"type": "scroll", "dx": 1})
    d.perform_action(id="mock:ok", action="AXPress")
    d.set_value(id="mock:field", value="Sam")
    d.focus(id="mock:field")
    r["focused_after"] = d.focused_element()["value"]
    d.activate(pid=4242)
    d.focus_window(id=1)
    d.open(target="https://example.com")
    r["launch"] = d.launch(app="MockApp")
    d.release_all()
    try:
        d.hide(pid=4242)
    except DaemonError as e:
        r["hide"] = e.code  # the mock leaves hide unsupported
    r["batch"] = d.batch([{"type": "click", "at": {"x": 1, "y": 1}},
                          {"type": "press", "element": "gone"},
                          {"type": "type_text", "text": "skipped"}])
    obs, pixels = d.act_and_observe([{"type": "key", "chord": "return"}],
                                    until={"type": "frame_stable", "quiet_ms": 10}, timeout_ms=2000)
    r["observe"] = {"completed": obs["batch"]["completed"], "met": obs["wait"]["met"],
                    "pixels": len(pixels) if pixels is not None else None}
    # Frames: shared memory, inline, metadata only; OCR three ways.
    info, shm_pixels = d.screenshot()
    r["shm"] = "shm" in info["data"]
    r["ocr_frame_id"] = [t["text"] for t in d.recognize(source={"frame_id": info["frame_id"]})]
    inline, blob = d.call_with_blob("capture", {"transport": "inline"})
    r["inline_equal"] = bytes(blob) == bytes(shm_pixels)
    r["metadata_only"] = d.call("capture", transport="none")["data"]
    r["ocr_capture"] = [t["text"] for t in d.recognize(source={"capture": {}})]
    small = dict(inline, width=4, height=2, stride=16)
    r["ocr_upload"] = [t["text"] for t in d.recognize_pixels(small, bytes(32))]
    # Errors keep their codes; a bad request does not end the connection.
    try:
        d.call("teleport")
    except DaemonError as e:
        r["invalid_request"] = e.code
    # Cancellation of a running wait.
    wait = d.submit("perform", {"action": {"type": "wait", "ms": 30000}})
    started = time.monotonic()
    d.cancel(wait)
    try:
        d.wait(wait)
    except DaemonError as e:
        r["cancelled"] = [e.code, time.monotonic() - started < 5]
    # Pipelining.
    r["pipelined"] = [x["kind"] for x in d.pipeline([("ping", {}), ("cursor_position", {})])]
    # Events: focus and app changes, kill switch, unsubscribe.
    sub = d.subscribe(["focus", "kill_switch"], interval_ms=5)
    first, _ = d.next_event(timeout=5)
    r["first_event"] = [first["event"], first["subscription"] == sub, first["seq"]]
    d.set_kill_switch(engaged=True, reason="selftest")
    while True:
        event, _ = d.next_event(timeout=5)
        if event["event"] == "kill_switch":
            r["kill_event"] = event["data"]
            break
    try:
        d.click(at={"x": 1, "y": 1})
    except DaemonError as e:
        r["blocked"] = e.code
    d.release_all()  # allowed while the kill switch is engaged
    d.set_kill_switch(engaged=False)
    d.unsubscribe(subscription=sub)
    d.events.clear()
    frames = d.subscribe(["frames"], interval_ms=5)
    event, pixels = d.next_event(timeout=5)
    r["frame_event"] = [event["event"], event["subscription"] == frames, pixels is not None and len(pixels)]
    d.close()
    # TCP with the token: no shared memory, pixels inline.
    if tcp_port:
        t = Daemon(tcp=("127.0.0.1", tcp_port), token=token)
        info, pixels = t.screenshot()
        r["tcp"] = ["shm" in t.capabilities, "inline" in info["data"], len(pixels)]
        t.close()
        try:
            Daemon(tcp=("127.0.0.1", tcp_port), token="wrong")
        except DaemonError as e:
            r["tcp_bad_token"] = e.code
    return r


def main():
    args = sys.argv[1:]
    if args and args[0] == "--selftest":
        port = int(args[2]) if len(args) > 2 else None
        token = args[3] if len(args) > 3 else None
        print(json.dumps(selftest(args[1], port, token)))
    else:
        print(json.dumps(tour(args[0] if args else None)))


if __name__ == "__main__":
    main()
