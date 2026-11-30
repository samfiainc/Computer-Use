#!/usr/bin/env python3
"""Event recorder for the VNC measurements (examples/vnc_live.rs). Runs inside the guest.

A maximized GTK window: a scrollable text view on top (its text is mirrored to /tmp/cu_rec.txt) and an
event area below. Every key, button, scroll and motion event is appended to /tmp/cu_rec.log as
one JSON object per line, with the guest's clock.
"""
import json
import os
import time

import gi

gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
from gi.repository import Gdk, GLib, Gtk  # noqa: E402

LOG = open("/tmp/cu_rec.log", "w", buffering=1)


def log(**kw):
    kw["t"] = time.time()
    LOG.write(json.dumps(kw) + "\n")


win = Gtk.Window(title="cu-recorder")
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
text = Gtk.TextView()
text.set_wrap_mode(Gtk.WrapMode.CHAR)
buf = text.get_buffer()


def changed(b):
    # Replace the file in one step: the host reads it while typing is still going on.
    with open("/tmp/cu_rec.txt.new", "w") as f:
        f.write(b.get_text(b.get_start_iter(), b.get_end_iter(), True))
    os.replace("/tmp/cu_rec.txt.new", "/tmp/cu_rec.txt")


buf.connect("changed", changed)
area = Gtk.DrawingArea()
area.set_can_focus(True)
area.add_events(Gdk.EventMask.BUTTON_PRESS_MASK | Gdk.EventMask.BUTTON_RELEASE_MASK | Gdk.EventMask.SCROLL_MASK
                | Gdk.EventMask.POINTER_MOTION_MASK | Gdk.EventMask.KEY_PRESS_MASK | Gdk.EventMask.KEY_RELEASE_MASK)
state = {"flash": False}


def draw(_w, cr):
    cr.set_source_rgb(*((0.9, 0.2, 0.2) if state["flash"] else (0.2, 0.3, 0.9)))
    cr.paint()


def press(_w, ev):
    log(kind="press", button=ev.button, type=int(ev.type), x=ev.x_root, y=ev.y_root, state=int(ev.state))
    if ev.type == Gdk.EventType.BUTTON_PRESS:
        area.grab_focus()
        state["flash"] = not state["flash"]
        area.queue_draw()


area.connect("draw", draw)
area.connect("button-press-event", press)
area.connect("button-release-event",
             lambda _w, ev: log(kind="release", button=ev.button, x=ev.x_root, y=ev.y_root, state=int(ev.state)))
area.connect("scroll-event", lambda _w, ev: log(kind="scroll", direction=int(ev.direction), dx=ev.delta_x,
                                                dy=ev.delta_y, x=ev.x_root, y=ev.y_root))
area.connect("motion-notify-event", lambda _w, ev: log(kind="motion", x=ev.x_root, y=ev.y_root, state=int(ev.state)))


def key(_w, ev):
    log(kind="key", name=Gdk.keyval_name(ev.keyval), state=int(ev.state))
    return True  # keep Tab and the arrows from moving the focus away


area.connect("key-press-event", key)
area.connect("key-release-event",
             lambda _w, ev: log(kind="keyup", name=Gdk.keyval_name(ev.keyval), state=int(ev.state)))
scroller = Gtk.ScrolledWindow()
scroller.set_size_request(-1, 300)
scroller.add(text)
box.pack_start(scroller, False, False, 0)
box.pack_start(area, True, True, 0)
win.add(box)
win.connect("destroy", Gtk.main_quit)
win.maximize()
win.show_all()


def geometry():
    _, ox, oy = win.get_window().get_origin()
    for name, widget in (("text", text), ("area", area)):
        x, y = widget.translate_coordinates(win, 0, 0)
        a = widget.get_allocation()
        log(kind="geom", widget=name, x=ox + x, y=oy + y, w=a.width, h=a.height)
    return False


GLib.timeout_add(700, geometry)
Gtk.main()
