#!/usr/bin/env python3
"""A complete cu-daemon client using only the Python standard library.

It speaks the JSON encoding (see ../PROTOCOL.md) and reads screenshots straight out of the
daemon's shared-memory ring, so a 2560x1600 capture costs one small round trip.

    python3 client.py [socket-path]      # prints a short tour of the daemon

Use `Daemon` from your own code:

    d = Daemon()
    d.call("click", at={"x": 320, "y": 415})
    info, pixels = d.screenshot()        # pixels: BGRA bytes, info["stride"] bytes per row
"""

import json
import mmap
import os
import socket
import struct
import sys

MAGIC = 0xC5
JSON = 1
HEADER = struct.Struct("<BBHII")  # magic, encoding, reserved, payload length, blob length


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
    """An `error` response. `code` is the stable part (`not_found`, `blocked`, ...)."""

    def __init__(self, error):
        super().__init__("%s: %s" % (error["code"], error["message"]))
        self.code = error["code"]
        self.error = error


class Daemon:
    def __init__(self, path=None, capabilities=("shm", "events", "batch", "cancel", "ocr")):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.connect(path or default_socket_path())
        self.next_id = 0
        self.events = []  # events that arrived while waiting for a response
        self._ring = None  # (name, mmap) of the daemon's shared-memory ring
        self.send({"type": "hello", "client": "python-example", "capabilities": list(capabilities)})
        self.hello, _ = self.recv()
        if self.hello["type"] != "hello_ok":
            raise DaemonError(self.hello["error"])

    def close(self):
        self.sock.close()
        if self._ring:
            self._ring[1].close()

    # -- framing ---------------------------------------------------------------------------

    def send(self, message, blob=b""):
        payload = json.dumps(message, separators=(",", ":")).encode()
        self.sock.sendall(HEADER.pack(MAGIC, JSON, 0, len(payload), len(blob)) + payload)
        if blob:
            self.sock.sendall(blob)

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

    # -- requests --------------------------------------------------------------------------

    def call_with_blob(self, method, params=None, blob=b""):
        self.next_id += 1
        message = {"type": "request", "id": self.next_id, "method": method}
        if params is not None:
            message["params"] = params
        self.send(message, blob)
        while True:
            reply, reply_blob = self.recv()
            if reply["type"] == "event":
                self.events.append(reply)
            elif reply.get("id") == self.next_id:
                if reply["type"] == "error":
                    raise DaemonError(reply["error"])
                return reply.get("result"), reply_blob

    def call(self, method, **params):
        """`d.call("click", at={"x": 1, "y": 2})` returns the response's `result`."""
        return self.call_with_blob(method, params or None)[0]

    def pipeline(self, calls):
        """Send [(method, params), ...] in one write; returns the raw replies in order."""
        first = self.next_id + 1
        out = bytearray()
        for method, params in calls:
            self.next_id += 1
            payload = json.dumps({"type": "request", "id": self.next_id, "method": method, "params": params}).encode()
            out += HEADER.pack(MAGIC, JSON, 0, len(payload), 0) + payload
        self.sock.sendall(out)
        replies = []
        while len(replies) < len(calls):
            reply, _ = self.recv()
            if reply.get("id") == first + len(replies):
                replies.append(reply)
        return replies

    # -- frames ----------------------------------------------------------------------------

    def _map(self, name):
        if self._ring and self._ring[0] == name:
            return self._ring[1]
        import _posixshmem  # what multiprocessing.shared_memory is built on

        fd = _posixshmem.shm_open(name, os.O_RDONLY, mode=0)
        try:
            ring = mmap.mmap(fd, os.fstat(fd).st_size, mmap.MAP_SHARED, mmap.PROT_READ)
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
        pixels = ring[ref["offset"] : ref["offset"] + ref["len"]]
        if struct.unpack_from("<Q", ring, seq_at)[0] != ref["seq"]:
            return None
        return pixels

    def screenshot(self, **options):
        """Returns (FrameInfo, pixel bytes)."""
        for transport in ("auto", "inline"):
            info, blob = self.call_with_blob("capture", {"options": options, "transport": transport})
            data = info["data"]
            if "inline" in data:
                return info, bytes(blob)
            pixels = self.read_shared(data["shm"])
            if pixels is not None:
                return info, pixels
        raise ConnectionError("no pixels")


def main():
    d = Daemon(sys.argv[1] if len(sys.argv) > 1 else None)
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
    print(json.dumps(report))
    d.close()


if __name__ == "__main__":
    main()
