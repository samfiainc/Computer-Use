#!/usr/bin/env python3
"""OSWorld guest and local Linux helper for cu-osworld.

Runs inside an OSWorld Ubuntu guest through /execute, or as a persistent local Linux helper:

    python3 /tmp/cu_guest_<hash>.py '<json request>'
    python3 -u -c '<helper source>' --serve

A request is {"ops": [op, ...]}; each op is {"op": name, ...}. Ops run in order and stop at the
first failure. The reply, on stdout, is a JSON list with one {"ok": true, "result": ...} or
{"ok": false, "kind": ..., "error": ...} per op that ran. Several ops in one request are how the
Rust side batches operations into a single transport round trip.

Optional Python dependencies are imported only by the operations that need them.
"""
import json
import os
import subprocess
import sys
import time
import base64
import io

NS = {
    "st": "https://accessibility.ubuntu.example.org/ns/state",
    "attr": "https://accessibility.ubuntu.example.org/ns/attributes",
    "cp": "https://accessibility.ubuntu.example.org/ns/component",
    "doc": "https://accessibility.ubuntu.example.org/ns/document",
    "docattr": "https://accessibility.ubuntu.example.org/ns/document/attributes",
    "txt": "https://accessibility.ubuntu.example.org/ns/text",
    "val": "https://accessibility.ubuntu.example.org/ns/value",
    "act": "https://accessibility.ubuntu.example.org/ns/action",
}


class OpError(Exception):
    def __init__(self, kind, message):
        super().__init__(message)
        self.kind = kind


# --- X11: windows, cursor, screen -----------------------------------------------------------

_display = None
LOCAL_SERVE = False
_held_keys = set()
_held_buttons = set()


def xdisplay():
    global _display
    if _display is None:
        from Xlib import display
        _display = display.Display()
    return _display


def _prop(win, name):
    from Xlib import X
    d = xdisplay()
    try:
        p = win.get_full_property(d.intern_atom(name), X.AnyPropertyType)
    except Exception:
        return None
    return None if p is None else p.value


def _text(value):
    if value is None:
        return ""
    if isinstance(value, bytes):
        return value.decode("utf-8", "replace")
    return str(value)


def _atoms(win, name):
    d = xdisplay()
    out = []
    for a in (_prop(win, name) or []):
        try:
            out.append(d.get_atom_name(int(a)))
        except Exception:
            pass
    return out


def active_window_id():
    v = _prop(xdisplay().screen().root, "_NET_ACTIVE_WINDOW")
    return int(v[0]) if v is not None and len(v) else 0


def list_windows():
    """Top-level windows, front to back."""
    d = xdisplay()
    root = d.screen().root
    stack = _prop(root, "_NET_CLIENT_LIST_STACKING")
    if stack is None:
        stack = _prop(root, "_NET_CLIENT_LIST") or []
    active = active_window_id()
    out = []
    for wid in reversed([int(w) for w in stack]):
        try:
            win = d.create_resource_object("window", wid)
            geom = win.get_geometry()
            pos = win.translate_coords(root, 0, 0)
            x, y, w, h = -pos.x, -pos.y, geom.width, geom.height
            ext = _prop(win, "_GTK_FRAME_EXTENTS")  # client-side shadows: left, right, top, bottom
            if ext is not None and len(ext) == 4:
                x, y, w, h = x + ext[0], y + ext[2], w - ext[0] - ext[1], h - ext[2] - ext[3]
            pid = _prop(win, "_NET_WM_PID")
            cls = win.get_wm_class() or ("", "")
            title = _text(_prop(win, "_NET_WM_NAME")) or _text(win.get_wm_name())
            types = _atoms(win, "_NET_WM_WINDOW_TYPE")
            states = _atoms(win, "_NET_WM_STATE")
            out.append({
                "id": wid,
                "pid": int(pid[0]) if pid is not None and len(pid) else 0,
                "class": cls[1] or cls[0],
                "instance": cls[0],
                "title": title,
                "x": x, "y": y, "width": w, "height": h,
                "type": (types[0] if types else "_NET_WM_WINDOW_TYPE_NORMAL").replace("_NET_WM_WINDOW_TYPE_", "").lower(),
                "hidden": "_NET_WM_STATE_HIDDEN" in states,
                "active": wid == active,
            })
        except Exception:
            continue
    return out


def op_windows(op):
    return list_windows()


def op_cursor(op):
    p = xdisplay().screen().root.query_pointer()
    return [p.root_x, p.root_y]


def op_screen(op):
    s = xdisplay().screen()
    return [s.width_in_pixels, s.height_in_pixels]


def op_screenshot(op):
    try:
        from PIL import ImageGrab
        image = ImageGrab.grab(xdisplay=os.environ.get("DISPLAY"))
    except Exception as e:
        raise OpError("platform", "local screenshot needs Pillow and an accessible X11 DISPLAY: %s" % e)
    output = io.BytesIO()
    image.save(output, format="PNG", compress_level=1)
    return base64.b64encode(output.getvalue()).decode("ascii")


def _wmctrl(*args):
    r = subprocess.run(["wmctrl", *args], capture_output=True, text=True, timeout=10)
    if r.returncode != 0:
        raise OpError("platform", "wmctrl %s: %s" % (" ".join(args), r.stderr.strip() or r.returncode))


def _windows_of(pid):
    return [w for w in list_windows() if w["pid"] == pid and w["type"] not in ("desktop", "dock")]


def op_focus_window(op):
    wid = int(op["id"])
    if not any(w["id"] == wid for w in list_windows()):
        raise OpError("not_found", "no window with id %d" % wid)
    _wmctrl("-i", "-a", hex(wid))
    return None


def op_activate(op):
    wins = _windows_of(int(op["pid"]))
    if not wins:
        raise OpError("not_found", "pid %s has no windows" % op["pid"])
    _wmctrl("-i", "-a", hex(wins[0]["id"]))
    return None


def op_quit(op):
    pid = int(op["pid"])
    if pid <= 0:
        raise OpError("invalid_argument", "pid must be positive")
    wins = _windows_of(pid)
    if wins:
        for w in wins:
            _wmctrl("-i", "-c", hex(w["id"]))
        return None
    if LOCAL_SERVE:
        raise OpError("not_found", "pid %d has no window; refusing to signal an unverified process" % pid)
    try:
        os.kill(pid, 15)
    except ProcessLookupError:
        raise OpError("not_found", "no process %d" % pid)
    return None


# --- launching ----------------------------------------------------------------------------------

DESKTOP_DIRS = [
    os.path.expanduser("~/.local/share/applications"),
    "/usr/share/applications",
    "/usr/local/share/applications",
    "/var/lib/snapd/desktop/applications",
    "/var/lib/flatpak/exports/share/applications",
]

# What people call the benchmark's applications, mapped to desktop-entry stems to try in order.
ALIASES = {
    "chrome": ["google-chrome", "chromium_chromium", "chromium", "chromium-browser"],
    "google chrome": ["google-chrome", "chromium_chromium", "chromium", "chromium-browser"],
    "google-chrome": ["google-chrome", "chromium_chromium", "chromium", "chromium-browser"],
    "chromium": ["chromium_chromium", "chromium", "chromium-browser", "google-chrome"],
    "browser": ["google-chrome", "chromium_chromium", "chromium", "firefox_firefox", "firefox"],
    "terminal": ["org.gnome.Terminal", "gnome-terminal"],
    "files": ["org.gnome.Nautilus", "nautilus"],
    "file manager": ["org.gnome.Nautilus", "nautilus"],
    "nautilus": ["org.gnome.Nautilus", "nautilus"],
    "settings": ["gnome-control-center", "org.gnome.Settings"],
    "vs code": ["code", "code_code"],
    "vscode": ["code", "code_code"],
    "visual studio code": ["code", "code_code"],
    "writer": ["libreoffice-writer"],
    "calc": ["libreoffice-calc"],
    "impress": ["libreoffice-impress"],
    "draw": ["libreoffice-draw"],
    "libreoffice": ["libreoffice-startcenter"],
    "vlc": ["vlc"],
    "gimp": ["gimp"],
    "thunderbird": ["thunderbird", "thunderbird_thunderbird"],
    "text editor": ["org.gnome.gedit", "gedit", "org.gnome.TextEditor"],
    "gedit": ["org.gnome.gedit", "gedit"],
}


def _desktop_entries():
    entries = {}
    for d in DESKTOP_DIRS:
        try:
            names = sorted(os.listdir(d))
        except OSError:
            continue
        for f in names:
            if not f.endswith(".desktop"):
                continue
            stem = f[:-8]
            if stem in entries:
                continue
            name = generic = exe = ""
            nodisplay = False
            try:
                with open(os.path.join(d, f), encoding="utf-8", errors="replace") as fh:
                    section = ""
                    for line in fh:
                        line = line.strip()
                        if line.startswith("["):
                            section = line
                        elif section == "[Desktop Entry]":
                            if line.startswith("Name=") and not name:
                                name = line[5:]
                            elif line.startswith("GenericName=") and not generic:
                                generic = line[12:]
                            elif line.startswith("Exec=") and not exe:
                                exe = line[5:]
                            elif line == "NoDisplay=true":
                                nodisplay = True
            except OSError:
                continue
            entries[stem] = {"name": name, "generic": generic, "exec": exe, "nodisplay": nodisplay}
    return entries


def find_desktop_entry(app):
    q = app.strip().lower()
    entries = _desktop_entries()
    for stem in ALIASES.get(q, []):
        if stem in entries:
            return stem
    lowered = {stem.lower(): stem for stem in entries}
    if q in lowered:
        return lowered[q]
    shown = [(s, e) for s, e in entries.items() if not e["nodisplay"]]
    for pick in (
        lambda s, e: e["name"].lower() == q,
        lambda s, e: e["generic"].lower() == q,
        lambda s, e: os.path.basename(e["exec"].split(" ")[0]).lower() == q,
        lambda s, e: s.lower().split(".")[-1] == q or s.lower().split("_")[-1] == q,
        lambda s, e: e["name"].lower().startswith(q),
        lambda s, e: q in e["name"].lower(),
    ):
        for s, e in shown:
            if pick(s, e):
                return s
    return None


def _spawn(argv):
    return subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL, start_new_session=True)


def op_launch(op):
    app = op["app"]
    before = {w["id"] for w in list_windows()}
    stem = find_desktop_entry(app)
    if stem is not None:
        # Run the entry's own Exec line (minus its %-field codes). gtk-launch is not used: the
        # control server's environment has no XDG_DATA_DIRS, so it cannot see snap's entries.
        import shlex
        argv = [a for a in shlex.split(_desktop_entries()[stem]["exec"]) if not (len(a) == 2 and a[0] == "%")]
        if not argv:
            raise OpError("platform", "desktop entry %s has no Exec line" % stem)
        proc = _spawn(argv)
    else:
        from shutil import which
        cmd = app.strip().split(" ")[0]
        if not which(cmd):
            raise OpError("not_found", "no application named %r (no desktop entry or command)" % app)
        proc = _spawn(app.strip().split(" "))
    deadline = time.time() + float(op.get("wait", 8.0))
    while time.time() < deadline:
        time.sleep(0.25)
        for w in list_windows():
            if w["id"] not in before and w["type"] not in ("desktop", "dock"):
                # GNOME does not focus a window whose launcher gave no startup notification
                # (it shows "... is ready" instead); a launched app is meant to be in front.
                try:
                    _wmctrl("-i", "-a", hex(w["id"]))
                except Exception:
                    pass
                return {"pid": w["pid"] or proc.pid, "window": w["id"], "entry": stem}
    return {"pid": proc.pid, "window": 0, "entry": stem}


def _running_browser():
    """The launcher of a browser that has a window open, front-most first; None if there is none."""
    from shutil import which
    names = (("chromium", ("chromium", "chromium-browser")), ("chrome", ("google-chrome", "google-chrome-stable")),
             ("firefox", ("firefox",)))
    try:
        windows = list_windows()
    except Exception:
        return None
    for w in windows:
        cls = ("%s %s" % (w.get("class", ""), w.get("instance", ""))).lower()
        for key, commands in names:
            if key in cls:
                for cmd in commands:
                    if which(cmd):
                        return cmd
    return None


def op_open(op):
    target = op["target"]
    # A web address goes to the browser the user already has open (as a new tab); xdg-open would
    # start the system default, which may be a different browser.
    browser = _running_browser() if target.lower().startswith(("http://", "https://")) else None
    _spawn([browser, target] if browser else ["xdg-open", target])
    return None


# --- input --------------------------------------------------------------------------------------

_pag = None


def pag():
    global _pag
    if _pag is None:
        try:
            import pyautogui
        except Exception as e:
            raise OpError("platform", "Linux input requires pyautogui: %s" % e)
        pyautogui.FAILSAFE = LOCAL_SERVE
        pyautogui.PAUSE = 0 if LOCAL_SERVE else 0.02
        # The same shift-character table OSWorld's controller patches in: on the image's
        # keymap "<" is produced without shift.
        linux_shift = '~!@#$%^&*()_+{}|:">?'
        pyautogui.isShiftCharacter = lambda c: c.isupper() or c in linux_shift
        _pag = pyautogui
    return _pag


def _typable(ch):
    import pyautogui._pyautogui_x11 as x11
    return ch in ("\n", "\t") or (ch in x11.keyboardMapping and x11.keyboardMapping[ch] not in (None, 0)
                                  and len(ch) == 1 and 0x20 <= ord(ch) < 0x7F)


def _type_unicode(ch):
    """Type one character that has no key on the layout: borrow an unused keycode for it."""
    from Xlib import X
    from Xlib.ext import xtest
    d = xdisplay()
    cp = ord(ch)
    keysym = cp if cp < 0x100 else (0x01000000 | cp)
    lo, hi = d.display.info.min_keycode, d.display.info.max_keycode
    mapping = d.get_keyboard_mapping(lo, hi - lo + 1)
    spare = None
    for i in range(len(mapping) - 1, -1, -1):
        if all(k == 0 for k in mapping[i]):
            spare = lo + i
            break
    if spare is None:
        raise OpError("unsupported", "no spare keycode to type %r" % ch)
    width = len(mapping[0])
    d.change_keyboard_mapping(spare, [tuple([keysym] * width)])
    d.sync()
    time.sleep(0.06)  # clients must process the MappingNotify before the key arrives
    xtest.fake_input(d, X.KeyPress, spare)
    xtest.fake_input(d, X.KeyRelease, spare)
    d.sync()
    time.sleep(0.03)
    d.change_keyboard_mapping(spare, [tuple([0] * width)])
    d.sync()


def type_text(text, interval):
    p = pag()
    run = []

    def flush():
        if run:
            p.write("".join(run), interval=interval)
            del run[:]

    for ch in text.replace("\r\n", "\n"):
        if _typable(ch):
            run.append(ch)
        else:
            flush()
            _type_unicode(ch)
    flush()


def _button(name):
    if name not in ("left", "right", "middle"):
        raise OpError("unsupported", "mouse button %r" % name)
    return name


def _mods_down(mods):
    for m in mods:
        pag().keyDown(m)
        if LOCAL_SERVE:
            _held_keys.add(m)


def _mods_up(mods):
    for m in reversed(mods):
        pag().keyUp(m)
        if LOCAL_SERVE:
            _held_keys.discard(m)


def _key(name):
    import pyautogui._pyautogui_x11 as x11
    if name not in x11.keyboardMapping or x11.keyboardMapping[name] in (None, 0):
        raise OpError("unsupported", "key %r has no keycode on this guest" % name)
    return name


def _drag_to(x, y, ms):
    """Move with a button held, in small steps so toolkits see a drag rather than a jump."""
    p = pag()
    x0, y0 = p.position()
    dist = max(abs(x - x0), abs(y - y0))
    steps = max(2, min(40, int(dist / 25) + 1))
    pause = max(0.004, (ms / 1000.0) / steps)
    for i in range(1, steps + 1):
        p.moveTo(x0 + (x - x0) * i / steps, y0 + (y - y0) * i / steps, _pause=False)
        time.sleep(pause)


def run_event(ev):
    p = pag()
    kind = ev[0]
    if kind == "move":
        p.moveTo(ev[1], ev[2])
    elif kind == "click":
        _, x, y, button, count, mods = ev
        _mods_down(mods)
        try:
            p.click(x, y, clicks=count, interval=0.09, button=_button(button))
        finally:
            _mods_up(mods)
    elif kind == "down":
        _, x, y, button, mods = ev
        _mods_down(mods)
        button = _button(button)
        p.mouseDown(x, y, button=button)
        if LOCAL_SERVE:
            _held_buttons.add(button)
    elif kind == "up":
        _, x, y, button, mods = ev
        button = _button(button)
        p.mouseUp(x, y, button=button)
        if LOCAL_SERVE:
            _held_buttons.discard(button)
        _mods_up(mods)
    elif kind == "drag_to":
        _drag_to(ev[1], ev[2], ev[3] if len(ev) > 3 else 120)
    elif kind == "scroll":
        _, x, y, dx, dy = ev
        if x is not None:
            p.moveTo(x, y)
        if dy:
            p.scroll(-int(dy))   # pyautogui: positive scrolls up; ours: positive reveals further down
        if dx:
            p.hscroll(int(dx))
    elif kind == "key_down":
        _mods_down(ev[2])
        key = _key(ev[1])
        p.keyDown(key)
        if LOCAL_SERVE:
            _held_keys.add(key)
    elif kind == "key_up":
        key = _key(ev[1])
        p.keyUp(key)
        if LOCAL_SERVE:
            _held_keys.discard(key)
        _mods_up(ev[2])
    elif kind == "chord":
        _, key, mods = ev
        _key(key)
        _mods_down(mods)
        try:
            p.press(key)
        finally:
            _mods_up(mods)
    elif kind == "type":
        type_text(ev[1], ev[2] if len(ev) > 2 else 0.012)
    elif kind == "sleep":
        time.sleep(ev[1] / 1000.0)
    elif kind == "release_all":
        if LOCAL_SERVE:
            failsafe = p.FAILSAFE
            p.FAILSAFE = False
            try:
                for button in tuple(_held_buttons):
                    p.mouseUp(button=button)
                    _held_buttons.discard(button)
                for key in tuple(_held_keys):
                    p.keyUp(key)
                    _held_keys.discard(key)
            finally:
                p.FAILSAFE = failsafe
            return None
        from Xlib import X
        from Xlib.ext import xtest
        d = xdisplay()
        for b in (1, 2, 3):
            xtest.fake_input(d, X.ButtonRelease, b)
        km = d.query_keymap()
        for kc in range(8, 256):
            if km[kc // 8] & (1 << (kc % 8)):
                xtest.fake_input(d, X.KeyRelease, kc)
        d.sync()
    else:
        raise OpError("invalid_argument", "unknown input event %r" % kind)


def op_input(op):
    for ev in op["events"]:
        run_event(ev)
    return None


# --- accessibility ------------------------------------------------------------------------------

def require_atspi():
    try:
        import pyatspi
    except Exception as e:
        raise OpError("platform", "Linux accessibility requires pyatspi: %s" % e)
    return pyatspi


def require_lxml():
    try:
        import lxml.etree
    except Exception as e:
        raise OpError("platform", "Linux accessibility requires lxml: %s" % e)
    return lxml.etree


def _apps():
    pyatspi = require_atspi()
    desktop = pyatspi.Registry.getDesktop(0)
    out = []
    for i in range(desktop.childCount):
        try:
            app = desktop.getChildAtIndex(i)
            if app is not None:
                out.append(app)
        except Exception:
            continue
    return out


def _app_pid(app):
    try:
        return int(app.get_process_id())
    except Exception:
        return 0


def _find_app(pid):
    for app in _apps():
        if _app_pid(app) == pid:
            return app
    return None


def _shell_app():
    for app in _apps():
        try:
            if app.name == "gnome-shell":
                return app
        except Exception:
            continue
    return None


def _target_app(target):
    """Resolve "active", {"pid": n} or {"window": id} to (accessible application, pid)."""
    wins = list_windows()
    pid = 0
    if target == "active":
        for w in wins:
            if w["active"] and w["type"] != "desktop":
                pid = w["pid"]
        if pid == 0:
            # Bare desktop or the Activities overview: the shell is what has the screen.
            app = _shell_app()
            if app is None:
                raise OpError("not_found", "no active application")
            return app, _app_pid(app)
    elif "pid" in target:
        pid = int(target["pid"])
    else:
        wid = int(target["window"])
        match = [w for w in wins if w["id"] == wid]
        if not match:
            raise OpError("not_found", "no window with id %d" % wid)
        pid = match[0]["pid"]
    app = _find_app(pid)
    if app is None:
        # Some toolkits report a wrapper's pid on the window; fall back to the app whose
        # window is marked active.
        pyatspi = require_atspi()
        for cand in _apps():
            try:
                for i in range(min(cand.childCount, 32)):
                    if cand.getChildAtIndex(i).getState().contains(pyatspi.STATE_ACTIVE):
                        return cand, _app_pid(cand)
            except Exception:
                continue
        raise OpError("not_found", "pid %d exposes no accessibility tree" % pid)
    return app, pid


class Walk:
    def __init__(self, visible_only, max_depth, max_nodes, deadline):
        self.visible_only = visible_only
        self.max_depth = max_depth
        self.max_nodes = max_nodes
        self.deadline = deadline
        self.count = 0
        self.truncated = False

    def node(self, acc, path, depth, in_calc):
        lxml = require_lxml()
        pyatspi = require_atspi()
        self.count += 1
        attrs = {}
        try:
            attrs["name"] = acc.name or ""
        except Exception:
            attrs["name"] = ""
        attrs["path"] = path
        states = set()
        try:
            for st in acc.getState().getStates():
                name = pyatspi.StateType._enum_lookup[st].split("_", 1)[1].lower()
                states.add(name)
                attrs["{%s}%s" % (NS["st"], name)] = "true"
        except Exception:
            pass
        try:
            role = acc.getRoleName().strip()
        except Exception:
            role = ""
        tag = (role or "unknown").replace(" ", "-")
        try:
            desc = acc.description
            if desc:
                attrs["description"] = desc
        except Exception:
            pass
        try:
            for k, v in (acc.get_attributes() or {}).items():
                if k:
                    attrs["{%s}%s" % (NS["attr"], k)] = v
        except Exception:
            pass
        showing = "visible" in states and "showing" in states
        if showing:
            try:
                ext = acc.queryComponent().getExtents(pyatspi.XY_SCREEN)
                attrs["{%s}screencoord" % NS["cp"]] = str((ext.x, ext.y))
                attrs["{%s}size" % NS["cp"]] = str((ext.width, ext.height))
            except Exception:
                pass
        text = ""
        try:
            t = acc.queryText()
            n = t.characterCount
            text = t.getText(0, min(n, 4000)).replace("￼", "").replace("�", "")
        except Exception:
            pass
        try:
            v = acc.queryValue()
            for key, get in (("value", lambda: v.currentValue), ("min", lambda: v.minimumValue),
                             ("max", lambda: v.maximumValue), ("step", lambda: v.minimumIncrement)):
                try:
                    attrs["{%s}%s" % (NS["val"], key)] = str(get())
                except Exception:
                    pass
        except Exception:
            pass
        try:
            a = acc.queryAction()
            for i in range(a.nActions):
                an = a.getName(i).replace(" ", "-")
                if an:
                    attrs["{%s}%s_desc" % (NS["act"], an)] = a.getDescription(i) or ""
        except Exception:
            pass
        try:
            xml = lxml.Element(tag, attrib=attrs, nsmap=NS)
        except ValueError:
            # Control characters or an invalid role name: keep the node, drop what XML rejects.
            clean = {k: "".join(c for c in v if c >= " " or c in "\t\n") for k, v in attrs.items()}
            safe = "".join(c if c.isalnum() or c == "-" else "-" for c in tag) or "unknown"
            xml = lxml.Element(safe if safe[0].isalpha() else "unknown", attrib=clean, nsmap=NS)
        if text:
            try:
                xml.text = text
            except ValueError:
                xml.text = "".join(c for c in text if c >= " " or c in "\t\n")
        if depth >= self.max_depth:
            return xml
        # A subtree that is not on screen (closed menus, other tabs, scrolled-away content) is
        # skipped whole; top-level windows and the application node itself are always entered.
        if self.visible_only and depth >= 2 and not showing:
            return xml
        try:
            n = acc.childCount
        except Exception:
            return xml
        if role == "document spreadsheet":
            in_calc = True
        if in_calc and role == "table" and n > 4096:
            self.calc_table(acc, xml, path, depth)
            return xml
        only_active = False
        if depth == 1 and self.visible_only:
            try:
                only_active = any(
                    acc.getChildAtIndex(i).getState().contains(pyatspi.STATE_ACTIVE) for i in range(min(n, 64)))
            except Exception:
                only_active = False
        for i in range(min(n, 1024)):
            if self.count >= self.max_nodes or time.time() > self.deadline:
                self.truncated = True
                break
            try:
                child = acc.getChildAtIndex(i)
            except Exception:
                continue
            if child is None:
                continue
            if self.visible_only and depth >= 1 and not self.enter(child, depth, only_active):
                continue
            xml.append(self.node(child, "%s/%d" % (path, i), depth + 1, in_calc))
        return xml

    def enter(self, child, depth, only_active):
        """Whether a child is worth a node when only what is on screen was asked for.

        Below a window, anything not showing (items of closed menus, other tabs' pages) is left
        out without being read. Among an application's windows, when one of them is the active
        window the other ordinary frames are left out too: they are behind it, and each can be
        asked for by window id.
        """
        pyatspi = require_atspi()
        try:
            states = child.getState()
            if depth >= 2:
                return states.contains(pyatspi.STATE_SHOWING)
            if only_active and child.getRole() == pyatspi.ROLE_FRAME:
                return states.contains(pyatspi.STATE_ACTIVE)
        except Exception:
            return False
        return True

    def calc_table(self, table, xml, path, depth):
        """A LibreOffice sheet has a child per cell (a million rows); visit only what shows.

        Same scan as the OSWorld server: walk rows from the top, and within a row the columns
        from the first showing one until one is not showing.
        """
        pyatspi = require_atspi()
        try:
            cols = table.queryTable().nColumns
        except Exception:
            cols = 1024
        base = 0
        first_col = None
        for r in range(1048576):
            seen = False
            c = first_col or 0
            while c < cols:
                if self.count >= self.max_nodes or time.time() > self.deadline:
                    self.truncated = True
                    return
                try:
                    cell = table.getChildAtIndex(base + c)
                    showing = cell.getState().contains(pyatspi.STATE_SHOWING)
                except Exception:
                    showing = False
                if showing:
                    if first_col is None:
                        first_col = c
                    seen = True
                    # Empty cells carry nothing but a position; a sheet shows a thousand of them.
                    try:
                        empty = cell.queryText().characterCount == 0
                    except Exception:
                        empty = False
                    if not empty or not self.visible_only:
                        xml.append(self.node(cell, "%s/%d" % (path, base + c), depth + 1, True))
                elif seen or first_col is not None or c >= 500:
                    break
                c += 1
            if (first_col is not None and not seen) or (first_col is None and r >= 500):
                break
            base += cols


def op_tree(op):
    lxml = require_lxml()
    app, pid = _target_app(op.get("target", "active"))
    walk = Walk(bool(op.get("visible_only", True)), int(op.get("max_depth") or 60),
                int(op.get("max_nodes") or 6000), time.time() + float(op.get("timeout") or 20.0))
    root = lxml.Element("desktop-frame", nsmap=NS)
    node = walk.node(app, "", 1, False)
    node.set("pid", str(pid))
    root.append(node)
    if walk.truncated:
        root.set("truncated", "true")
    return lxml.tostring(root, encoding="unicode")


def _resolve(element):
    pid_text, _, path = element.partition(":")
    try:
        pid = int(pid_text)
    except ValueError:
        raise OpError("invalid_argument", "malformed element id %r" % element)
    acc = _find_app(pid)
    if acc is None:
        raise OpError("stale", "application %d is gone" % pid)
    for part in [p for p in path.split("/") if p]:
        try:
            acc = acc.getChildAtIndex(int(part))
        except Exception:
            acc = None
        if acc is None:
            raise OpError("stale", "element %s no longer exists" % element)
    return acc


PRESS_NAMES = ("click", "press", "activate", "jump", "toggle", "open", "select", "do-default", "doDefault")


def op_action(op):
    acc = _resolve(op["element"])
    try:
        a = acc.queryAction()
    except Exception:
        raise OpError("unsupported", "element has no actions")
    names = [a.getName(i) for i in range(a.nActions)]
    want = op.get("action") or "AXPress"
    index = None
    if want == "AXPress":
        for cand in PRESS_NAMES:
            if cand in names:
                index = names.index(cand)
                break
        if index is None and names:
            index = 0
    elif want in names:
        index = names.index(want)
    elif want.replace("-", " ") in names:
        index = names.index(want.replace("-", " "))
    if index is None:
        raise OpError("unsupported", "element does not support %s (has: %s)" % (want, ", ".join(names) or "none"))
    if not a.doAction(index):
        raise OpError("platform", "the application refused action %r" % names[index])
    return names[index]


def op_set_value(op):
    acc = _resolve(op["element"])
    value = op["value"]
    try:
        if acc.queryEditableText().setTextContents(value):
            return "text"
    except Exception:
        pass
    try:
        v = acc.queryValue()
        v.currentValue = float(value)
        return "value"
    except Exception:
        pass
    raise OpError("unsupported", "element is neither editable text nor a numeric value")


def op_focus(op):
    acc = _resolve(op["element"])
    try:
        if acc.queryComponent().grabFocus():
            return None
    except Exception:
        pass
    raise OpError("unsupported", "element cannot take focus")


def op_ping(op):
    if not LOCAL_SERVE:
        return {"version": 1, "display": os.environ.get("DISPLAY", "")}
    if not os.environ.get("DISPLAY"):
        raise OpError("platform", "local Linux helper requires an accessible X11 DISPLAY (DISPLAY is unset)")
    try:
        screen = xdisplay().screen()
    except Exception as e:
        raise OpError("platform", "local helper requires python-xlib and a reachable X11 DISPLAY=%r: %s" % (os.environ.get("DISPLAY", ""), e))
    return {
        "version": 1,
        "display": os.environ.get("DISPLAY", ""),
        "width": screen.width_in_pixels,
        "height": screen.height_in_pixels,
        "pid": os.getpid(),
    }


OPS = {
    "ping": op_ping, "windows": op_windows, "cursor": op_cursor, "screen": op_screen,
    "screenshot": op_screenshot,
    "focus_window": op_focus_window, "activate": op_activate, "quit": op_quit,
    "launch": op_launch, "open": op_open, "input": op_input, "tree": op_tree,
    "action": op_action, "set_value": op_set_value, "focus": op_focus,
}


MAX_REQUEST_BYTES = 64 * 1024 * 1024
MAX_REPLY_BYTES = 256 * 1024 * 1024


def run_request(request):
    out = []
    for op in request.get("ops", []):
        try:
            fn = OPS.get(op.get("op"))
            if fn is None:
                raise OpError("invalid_argument", "unknown op %r" % op.get("op"))
            out.append({"ok": True, "result": fn(op)})
        except OpError as e:
            out.append({"ok": False, "kind": e.kind, "error": str(e)})
            break
        except Exception as e:  # noqa: BLE001 - reported to the caller, never swallowed
            out.append({"ok": False, "kind": "platform", "error": "%s: %s" % (type(e).__name__, e)})
            break
    return out


def serve():
    global LOCAL_SERVE
    LOCAL_SERVE = True
    source = sys.stdin.buffer
    sink = os.fdopen(os.dup(sys.stdout.fileno()), "wb", buffering=0)
    os.dup2(sys.stderr.fileno(), sys.stdout.fileno())
    sys.stdout = sys.stderr
    while True:
        line = source.readline(MAX_REQUEST_BYTES + 1)
        if not line:
            return
        if len(line) > MAX_REQUEST_BYTES and not (len(line) == MAX_REQUEST_BYTES + 1 and line.endswith(b"\n")):
            while line and not line.endswith(b"\n"):
                line = source.readline(MAX_REQUEST_BYTES + 1)
            response = [{"ok": False, "kind": "invalid_argument", "error": "request frame exceeds 64 MiB"}]
        else:
            try:
                response = run_request(json.loads(line))
            except Exception as e:
                response = [{"ok": False, "kind": "invalid_argument", "error": "invalid JSON request: %s" % e}]
        encoded = json.dumps(response, separators=(",", ":")).encode("utf-8")
        if len(encoded) > MAX_REPLY_BYTES:
            encoded = b'[{"ok":false,"kind":"platform","error":"reply frame exceeds 256 MiB"}]'
        sink.write(encoded + b"\n")
        sink.flush()


def main():
    if len(sys.argv) > 1 and sys.argv[1] == "--serve":
        serve()
        return
    request = json.loads(sys.argv[1]) if len(sys.argv) > 1 else json.load(sys.stdin)
    sys.stdout.write(json.dumps(run_request(request)))


if __name__ == "__main__":
    main()
