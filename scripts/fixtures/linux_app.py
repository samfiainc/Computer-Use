#!/usr/bin/python3
"""Read-only X11/AT-SPI fixture; no input injection or app-control calls."""
import os
import pathlib
import sys

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import GLib, Gtk

window = Gtk.Window(title="Computer-Use Linux fixture")
window.set_default_size(480, 240)
window.connect("destroy", Gtk.main_quit)
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
box.set_border_width(24)
box.pack_start(Gtk.Label(label="Linux accessibility is connected"), True, True, 0)
entry = Gtk.Entry()
entry.set_text("Read-only fixture")
entry.get_accessible().set_name("Harness input")
box.pack_start(entry, True, True, 0)
box.pack_start(Gtk.Button(label="Ready"), True, True, 0)
window.add(box)
window.show_all()


def ready():
    pathlib.Path(sys.argv[1]).write_text(str(os.getpid()))
    return False


GLib.idle_add(ready)
Gtk.main()
