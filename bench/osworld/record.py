#!/usr/bin/env python3
"""Record the OSWorld guest's screen to one video per task, without touching the run.

Reads the VM's display from QEMU's VNC server on the host (a shared, view-only connection: no
guest load, no input sent) and follows the runner's log to know which task is on screen. Each
task gets `results/<run>/videos/<domain>/<id>.mp4` at real-time speed plus a `.json` with the
wall-clock time of the first frame, so `clip.py` can trim it to the agent's own working time.

    .venv/bin/python record.py --run-id full-nogdrive-fable-v3
"""
import argparse
import json
import re
import socket
import struct
import subprocess
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
TASK_LINE = re.compile(r"\[(\d+)/(\d+)\] ([\w-]+)/([0-9a-f-]{36})")


class Screen:
    """A minimal RFB 3.8 client: raw encoding, 32-bit BGRX, no authentication, never sends input."""

    def __init__(self, host: str, port: int):
        self.addr = (host, port)
        self.lock = threading.Lock()
        self.width = self.height = 0
        self.pixels = bytearray()
        self.alive = False

    def _read(self, n: int) -> bytes:
        buf = bytearray()
        while len(buf) < n:
            chunk = self.sock.recv(min(n - len(buf), 1 << 20))
            if not chunk:
                raise ConnectionError("VNC closed")
            buf += chunk
        return bytes(buf)

    def connect(self) -> None:
        self.sock = socket.create_connection(self.addr, timeout=10)
        self._read(12)
        self.sock.sendall(b"RFB 003.008\n")
        types = self._read(self._read(1)[0])
        if 1 not in types:
            raise ConnectionError(f"VNC wants authentication (types {list(types)})")
        self.sock.sendall(b"\x01")
        if struct.unpack(">I", self._read(4))[0] != 0:
            raise ConnectionError("VNC security handshake failed")
        self.sock.sendall(b"\x01")  # shared: do not disconnect other viewers
        w, h = struct.unpack(">HH", self._read(4))
        self._read(16)
        self._read(struct.unpack(">I", self._read(4))[0])
        # SetPixelFormat: 32 bpp, depth 24, little endian, true colour, shifts R16 G8 B0 (BGRX bytes).
        self.sock.sendall(struct.pack(">BxxxBBBBHHHBBBxxx", 0, 32, 24, 0, 1, 255, 255, 255, 16, 8, 0))
        self.sock.sendall(struct.pack(">BxHi", 2, 1, 0))  # SetEncodings: raw only
        with self.lock:
            self.width, self.height = w, h
            self.pixels = bytearray(w * h * 4)
        self.sock.settimeout(30)
        self.alive = True
        self._request(False)

    def _request(self, incremental: bool) -> None:
        self.sock.sendall(struct.pack(">BBHHHH", 3, int(incremental), 0, 0, self.width, self.height))

    def pump(self) -> None:
        """Apply updates until the connection drops."""
        try:
            while True:
                kind = self._read(1)[0]
                if kind == 0:
                    self._read(1)
                    for _ in range(struct.unpack(">H", self._read(2))[0]):
                        x, y, w, h, enc = struct.unpack(">HHHHi", self._read(12))
                        if enc != 0:
                            raise ConnectionError(f"unexpected encoding {enc}")
                        data = self._read(w * h * 4)
                        with self.lock:
                            if x + w <= self.width and y + h <= self.height:
                                row = w * 4
                                for r in range(h):
                                    o = ((y + r) * self.width + x) * 4
                                    self.pixels[o:o + row] = data[r * row:(r + 1) * row]
                    self._request(True)
                elif kind == 1:
                    self._read(5)
                    self._read(struct.unpack(">H", self._read(2))[0] * 6)
                elif kind == 2:
                    pass
                elif kind == 3:
                    self._read(3)
                    self._read(struct.unpack(">I", self._read(4))[0])
                else:
                    raise ConnectionError(f"unknown server message {kind}")
        except (OSError, ConnectionError):
            pass
        finally:
            self.alive = False
            try:
                self.sock.close()
            except OSError:
                pass

    def run_forever(self) -> None:
        while True:
            try:
                self.connect()
                self.pump()
            except (OSError, ConnectionError):
                pass
            time.sleep(2)  # the VM is restarting or not up yet

    def frame(self) -> bytes:
        with self.lock:
            return bytes(self.pixels)


def start_encoder(path: Path, width: int, height: int, fps: int) -> subprocess.Popen:
    path.parent.mkdir(parents=True, exist_ok=True)
    return subprocess.Popen(
        ["ffmpeg", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "bgr0",
         "-s", f"{width}x{height}", "-r", str(fps), "-i", "-",
         "-c:v", "libx264", "-preset", "veryfast", "-crf", "26", "-pix_fmt", "yuv420p",
         "-movflags", "+frag_keyframe+empty_moov", str(path)],
        stdin=subprocess.PIPE)


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--run-id", required=True)
    ap.add_argument("--log", help="runner log to follow (default logs_<run-id>.txt)")
    ap.add_argument("--vnc-port", type=int, default=15900)
    ap.add_argument("--fps", type=int, default=5)
    args = ap.parse_args()
    log = Path(args.log) if args.log else HERE / f"logs_{args.run_id}.txt"
    out = HERE / "results" / args.run_id / "videos"

    screen = Screen("127.0.0.1", args.vnc_port)
    threading.Thread(target=screen.run_forever, daemon=True).start()
    while not screen.width:
        time.sleep(0.5)

    pos = log.stat().st_size  # only tasks that start from now on
    encoder, current, tail = None, None, ""
    next_tick = time.monotonic()
    idle_since = time.time()
    while True:
        with log.open("r", errors="replace") as f:
            f.seek(pos)
            chunk = f.read()
            pos = f.tell()
        if chunk:
            idle_since = time.time()
        tail += chunk
        *lines, tail = tail.split("\n")
        for line in lines:
            m = TASK_LINE.search(line)
            if not m:
                continue
            if encoder:
                encoder.stdin.close()
                encoder.wait()
            domain, task = m.group(3), m.group(4)
            current = out / domain / f"{task}.mp4"
            encoder = start_encoder(current, screen.width, screen.height, args.fps)
            current.with_suffix(".json").write_text(json.dumps(
                {"domain": domain, "id": task, "first_frame_at": time.time(), "fps": args.fps}))
        if encoder:
            try:
                encoder.stdin.write(screen.frame())
            except (BrokenPipeError, ValueError):
                encoder = None
        if time.time() - idle_since > 3600:  # the run is over
            break
        next_tick += 1 / args.fps
        time.sleep(max(0.0, next_tick - time.monotonic()))
    if encoder:
        encoder.stdin.close()
        encoder.wait()


if __name__ == "__main__":
    main()
