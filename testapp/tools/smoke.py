#!/usr/bin/env python3
"""Smoke check for CUTestApp (no Rust, stdlib only).

Launches the built app in the background (never activated), talks to its control socket and
verifies ping/read/clear/query/reset/set_frame/hit_test/row_frame/wait/subscribe/layout, then
quits it. Phase 2 repeats the panel checks in offscreen mode, where windows are ordered in but
fully transparent and click-through. Run via ../smoke.sh, which builds first.

    python3 tools/smoke.py [--hidden-only] [--app PATH]
"""
import json
import os
import socket
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
DEFAULT_APP = os.path.join(ROOT, "build", "CUTestApp.app", "Contents", "MacOS", "CUTestApp")

failures = []


def check(cond, msg):
    if cond:
        print(f"  ok   {msg}")
    else:
        print(f"  FAIL {msg}")
        failures.append(msg)
    return cond


class Client:
    def __init__(self, path, timeout=10.0):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(timeout)
        self.sock.connect(path)
        self.f = self.sock.makefile("rwb")

    def send_raw(self, line):
        self.f.write(line.encode() + b"\n")
        self.f.flush()
        return json.loads(self.f.readline())

    def __call__(self, cmd, **kw):
        return self.send_raw(json.dumps(dict(cmd=cmd, **kw)))

    def readline(self):
        return json.loads(self.f.readline())

    def close(self):
        self.sock.close()


def launch(app, sock_path, *flags):
    proc = subprocess.Popen([app, "--socket", sock_path, *flags],
                            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    deadline = time.time() + 15
    while time.time() < deadline:
        if proc.poll() is not None:
            raise SystemExit(f"app exited early ({proc.returncode}): {proc.stderr.read().decode()}")
        if os.path.exists(sock_path):
            try:
                return proc, Client(sock_path)
            except OSError:
                pass
        time.sleep(0.05)
    proc.kill()
    raise SystemExit("socket never appeared")


def quit_app(proc, c, sock_path):
    r = c("quit")
    check(r.get("ok") is True, "quit acknowledged")
    try:
        proc.wait(timeout=5)
        check(True, "process exited after quit")
    except subprocess.TimeoutExpired:
        proc.kill()
        check(False, "process exited after quit")
    check(not os.path.exists(sock_path), "socket file removed on exit")


def center(r):
    return r["x"] + r["width"] / 2, r["y"] + r["height"] / 2


def phase_hidden(app, sock_path, layout_file):
    print("phase 1: hidden mode")
    proc, c = launch(app, sock_path, "--hidden")
    try:
        r = c("ping", req_id=42)
        check(r.get("ok") and r.get("pid") == proc.pid, "ping returns our pid")
        check(r.get("req_id") == 42, "req_id is echoed")
        check(r.get("window_mode") == "hidden", "window_mode is hidden")

        layout = c("layout")["layout"]
        with open(layout_file) as fh:
            committed = json.load(fh)
        check(layout == committed, "live layout matches layout.json (regenerate with tools/gen_docs.py)")

        ev = c("read")
        types = [e["type"] for e in ev["events"]]
        check("launch" in types, "journal has a launch event")

        # Every control answers query with its documented initial value and frame.
        bad_value, bad_frame = [], []
        for ctl in layout["controls"]:
            q = c("query", id=ctl["id"])
            if not q.get("ok") or q.get("value") != ctl["initial_value"]:
                bad_value.append((ctl["id"], q.get("value"), ctl["initial_value"]))
            if "tab" not in ctl or ctl["tab"] == "first":
                if q.get("frame") != ctl["frame"]:
                    bad_frame.append((ctl["id"], q.get("frame"), ctl["frame"]))
        check(not bad_value, f"query value == initial_value for all {len(layout['controls'])} controls {bad_value[:3]}")
        check(not bad_frame, f"query frame == layout frame {bad_frame[:3]}")
        bad_menu = []
        for m in layout["menus"]:
            q = c("query", id=m["id"])
            if not q.get("ok") or q["extra"]["path"] != m["path"]:
                bad_menu.append(m["id"])
        check(not bad_menu, f"all {len(layout['menus'])} menu items answer query with their path")

        q = c("query", id="no_such_control")
        check(q.get("ok") is False and "unknown id" in q.get("error", ""), "unknown id is an error")
        r = c.send_raw("this is not json")
        check(r.get("ok") is False, "malformed request is an error, connection stays usable")
        check(c("ping").get("ok") is True, "connection still usable after errors")

        # Hit testing at control centres.
        misses = []
        for cid in ["push_button", "checkbox", "radio_b", "popup", "segmented", "text_field", "secure_field",
                    "slider", "stepper", "drag_source", "drop_target", "canvas", "probe", "open_sheet_button",
                    "context_target", "probe_toggle"]:
            frame = next(x for x in layout["controls"] if x["id"] == cid)["frame"]
            x, y = center(frame)
            hit = c("hit_test", x=x, y=y)
            if hit.get("id") != cid:
                misses.append((cid, hit.get("id")))
        check(not misses, f"hit_test at control centres returns the control {misses}")

        # Geometry: window placement and global frames.
        info = c("window_info")
        main = next(w for w in info["windows"] if w["name"] == "main")
        wins = layout["windows"]["main"]
        exp = dict(x=wins["default_content_origin"]["x"], y=wins["default_content_origin"]["y"],
                   width=wins["content_size"]["width"], height=wins["content_size"]["height"])
        check(main["content_frame"] == exp, f"main content frame is the documented default {main['content_frame']}")
        check(info["active"] is False, "app did not activate itself")
        r = c("set_frame", x=300, y=200, width=900, height=700)
        check(r.get("ok") and r["content_frame"] == dict(x=300, y=200, width=900, height=700), "set_frame (content)")
        q = c("query", id="push_button")
        f = q["frame"]
        check(q["screen_frame"] == dict(x=300 + f["x"], y=200 + f["y"], width=f["width"], height=f["height"]),
              "screen_frame = content origin + frame")
        r = c("set_frame", of="window", x=310, y=210, width=950, height=720)
        check(r.get("ok") and r["frame"] == dict(x=310, y=210, width=950, height=720), "set_frame (window)")

        r = c("row_frame", id="table", row=3)
        check(r.get("ok") and r["frame"]["height"] == 20, "row_frame gives a 20-pt row")
        x, y = center(r["frame"])
        check(c("hit_test", x=x, y=y).get("id") == "table", "hit_test inside a table row returns table")
        check(c("row_frame", id="table", row=1000).get("ok") is False, "row_frame out of range is an error")

        # Programmatic changes + reset.
        check(c("probe", enabled=True).get("enabled") is True, "probe can be enabled")
        check(c("query", id="probe_toggle")["value"] is True, "probe_toggle follows probe mode")
        check(c("open", what="sheet").get("ok") is False, "open is refused in hidden mode")

        # wait + subscribe.
        last = c("ping")["last_seq"]
        sub = Client(sock_path)
        head = sub("subscribe", since=last, types=["probe_mode"])
        check(head.get("subscribed") is True, "subscribe acknowledged")
        c("probe", enabled=False)
        e = sub.readline()
        check(e.get("type") == "probe_mode" and e.get("enabled") is False, "subscriber receives new events")
        sub.close()
        w = c("wait", since=last, type="probe_mode", timeout_ms=1000)
        check(w.get("ok") and w["event"]["enabled"] is False, "wait returns the first matching event")
        t0 = time.time()
        w = c("wait", since=c("ping")["last_seq"], type="never", timeout_ms=200)
        check(w.get("error") == "timeout" and 0.15 < time.time() - t0 < 2, "wait times out")

        r = c("clear")
        check(r.get("ok") and c("read")["events"] == [], "clear empties the journal")
        seq_before = r["last_seq"]
        r = c("reset")
        check(r.get("ok") is True, "reset ok")
        ev = c("read")["events"]
        check([e["type"] for e in ev] == ["reset"] and ev[0]["seq"] > seq_before,
              "after reset the journal holds exactly one reset event with a fresh seq")
        info = c("window_info")
        main = next(w for w in info["windows"] if w["name"] == "main")
        check(main["content_frame"] == exp, "reset restores the launch frame")
        check(c("query", id="probe")["value"] == {"color": "idle", "enabled": False, "flips": 0}, "reset restores probe")
        r = c("read", since=ev[0]["seq"])
        check(r["events"] == [], "read since=last seq returns nothing")
        quit_app(proc, c, sock_path)
    finally:
        if proc.poll() is None:
            proc.kill()


def phase_offscreen(app, sock_path):
    print("phase 2: offscreen mode (transparent, click-through windows)")
    proc, c = launch(app, sock_path, "--offscreen")
    try:
        check(c("open", what="sheet").get("ok") is True, "open sheet")
        time.sleep(0.2)
        check(c("query", id="sheet_text_field")["visible"] is True, "sheet is visible")
        check(c("open", what="alert").get("ok") is False, "second sheet refused while one is attached")
        check(c("open", what="second").get("ok") is True, "open second window")
        time.sleep(0.2)
        check(c("query", id="swiftui_button")["visible"] is True, "second window is visible")
        c("probe", enabled=True)
        last = c("ping")["last_seq"]
        flip = c("probe_flip")
        check(flip.get("ok") and flip["color"] == "green", "probe_flip advances the colour")
        w = c("wait", since=last, type="probe", timeout_ms=3000)
        ok = w.get("ok") and w["event"]["draw_ns"] >= w["event"]["event_ts_ns"]
        check(ok, "probe journals draw time after the flip request")
        if ok:
            print(f"       probe: request->draw {w['event']['event_to_draw_ns'] / 1e6:.2f} ms,"
                  f" vsync {'yes' if w['event']['vsync_ns'] else 'none'}")
        c("reset")
        time.sleep(0.2)
        check(c("query", id="sheet_text_field")["visible"] is False, "reset closes the sheet")
        check(c("query", id="swiftui_button")["visible"] is False, "reset closes the second window")
        info = c("window_info")
        check(all(w["visible"] == (w["name"] == "main") for w in info["windows"]),
              "only the main window remains after reset")
        check(info["active"] is False, "app did not activate itself")
        quit_app(proc, c, sock_path)
    finally:
        if proc.poll() is None:
            proc.kill()


def main():
    app = DEFAULT_APP
    args = sys.argv[1:]
    if "--app" in args:
        app = args[args.index("--app") + 1]
    if not os.path.exists(app):
        raise SystemExit(f"no app at {app}; run ./build.sh")
    tmp = tempfile.mkdtemp(prefix="cutestapp.", dir="/tmp")
    sock_path = os.path.join(tmp, "s.sock")
    try:
        phase_hidden(app, sock_path, os.path.join(ROOT, "layout.json"))
        if "--hidden-only" not in args:
            phase_offscreen(app, sock_path)
    finally:
        try:
            os.unlink(sock_path)
        except OSError:
            pass
        os.rmdir(tmp)
    if failures:
        print(f"\nSMOKE FAILED: {len(failures)} check(s)")
        for f in failures:
            print(f"  - {f}")
        sys.exit(1)
    print("\nSMOKE OK")


if __name__ == "__main__":
    main()
