"""A pyautogui-compatible subset backed by :class:`computer_use.Computer`.

Switch existing agent code by changing one import::

    import computer_use.pyautogui as pyautogui

    pyautogui.click(100, 200)
    pyautogui.write("hello")
    pyautogui.hotkey("command", "c")

Coordinates are logical points, as with pyautogui on macOS. Behaviour follows pyautogui:

* ``PAUSE`` (default 0.1 s) is slept after every call; set it to 0 for full speed.
* ``FAILSAFE`` (default on) raises :class:`FailSafeException` when the cursor sits in a
  corner listed in ``FAILSAFE_POINTS`` before an action.
* ``scroll(clicks)``: positive scrolls up, as in pyautogui. One click is ``SCROLL_STEP``
  points.
* ``screenshot()`` returns a ``PIL.Image`` (needs Pillow) at native resolution.

By default the functions drive this machine (``Computer.system()``, created on first use). Call
:func:`set_computer` to use another one, e.g. ``set_computer(Computer.mock())`` in tests.
Image-search functions (``locateOnScreen`` and friends) and message boxes are not provided.
"""

from __future__ import annotations

import contextlib
import threading
import time
from collections import namedtuple
from typing import Any, Iterable, Iterator, Optional, Sequence, Union

from ._native import Computer

__all__ = [
    "PAUSE",
    "FAILSAFE",
    "FAILSAFE_POINTS",
    "SCROLL_STEP",
    "KEYBOARD_KEYS",
    "KEY_NAMES",
    "FailSafeException",
    "PyAutoGUIException",
    "Point",
    "Size",
    "set_computer",
    "get_computer",
    "size",
    "position",
    "onScreen",
    "moveTo",
    "moveRel",
    "move",
    "dragTo",
    "dragRel",
    "drag",
    "click",
    "leftClick",
    "rightClick",
    "middleClick",
    "doubleClick",
    "tripleClick",
    "mouseDown",
    "mouseUp",
    "scroll",
    "vscroll",
    "hscroll",
    "write",
    "typewrite",
    "press",
    "keyDown",
    "keyUp",
    "hold",
    "hotkey",
    "isValidKey",
    "screenshot",
    "sleep",
]

PAUSE: float = 0.1
FAILSAFE: bool = True
FAILSAFE_POINTS: list = [(0, 0)]
#: Points scrolled per wheel click.
SCROLL_STEP: float = 10.0

Point = namedtuple("Point", "x y")
Size = namedtuple("Size", "width height")


class PyAutoGUIException(Exception):
    """Base class of this module's own exceptions."""


class FailSafeException(PyAutoGUIException):
    """The cursor was in a fail-safe corner; set ``FAILSAFE = False`` to disable."""


_lock = threading.Lock()
_computer: Optional[Computer] = None


def set_computer(computer: Optional[Computer]) -> None:
    """Use ``computer`` for every function in this module (``None`` resets to the default)."""
    global _computer
    _computer = computer


def get_computer() -> Computer:
    """The computer this module drives, creating ``Computer.system()`` on first use."""
    global _computer
    if _computer is None:
        with _lock:
            if _computer is None:
                _computer = Computer.system()
    return _computer


# pyautogui key names that differ from the toolkit's.
_KEY_ALIASES = {
    "ctrlleft": "ctrl",
    "ctrlright": "ctrl",
    "shiftleft": "shift",
    "shiftright": "shift",
    "altleft": "alt",
    "altright": "alt",
    "optionleft": "alt",
    "optionright": "alt",
    "winleft": "cmd",
    "winright": "cmd",
    "pgup": "page_up",
    "pgdn": "page_down",
    "pageup": "page_up",
    "pagedown": "page_down",
    "volumemute": "mute",
    "volumeup": "volume_up",
    "volumedown": "volume_down",
    "playpause": "play_pause",
    "nexttrack": "next_track",
    "prevtrack": "previous_track",
    "\n": "return",
    "\r": "return",
    "\t": "tab",
    " ": "space",
    "\b": "backspace",
}

_NAMED_KEYS = [
    "enter", "return", "tab", "space", "backspace", "delete", "del", "esc", "escape",
    "up", "down", "left", "right", "home", "end", "pageup", "pagedown", "pgup", "pgdn",
    "capslock", "help", "insert", "command", "cmd", "win", "winleft", "winright", "shift",
    "shiftleft", "shiftright", "option", "optionleft", "optionright", "alt", "altleft",
    "altright", "ctrl", "ctrlleft", "ctrlright", "fn", "volumemute", "volumeup",
    "volumedown", "playpause", "nexttrack", "prevtrack",
] + [f"f{i}" for i in range(1, 25)]

#: Every key name ``press`` / ``keyDown`` / ``hotkey`` accept.
KEYBOARD_KEYS: list = [chr(c) for c in range(32, 127)] + ["\n", "\r", "\t"] + _NAMED_KEYS
KEY_NAMES = KEYBOARD_KEYS


def _key(name: str) -> str:
    if len(name) > 1:
        name = name.lower()
    return _KEY_ALIASES.get(name, name)


def isValidKey(key: str) -> bool:
    """Whether ``key`` is a key name this module understands."""
    return key in KEYBOARD_KEYS or (len(key) > 1 and key.lower() in KEYBOARD_KEYS)


def _failsafe(c: Computer) -> None:
    if FAILSAFE and FAILSAFE_POINTS:
        x, y = c.position()
        for fx, fy in FAILSAFE_POINTS:
            if abs(x - fx) < 1 and abs(y - fy) < 1:
                raise FailSafeException(
                    "PyAutoGUI fail-safe triggered from mouse moving to a corner of the screen. "
                    "To disable this fail-safe, set pyautogui.FAILSAFE to False."
                )


def _do_pause(enabled: bool) -> None:
    if enabled and PAUSE > 0:
        time.sleep(PAUSE)


def _button(button: str) -> str:
    return {"primary": "left", "secondary": "right"}.get(button, button)


def _xy(x: Any, y: Any) -> Optional[tuple]:
    """pyautogui accepts ``(x, y)`` pairs as ``x``; ``None`` means the current position."""
    if x is None and y is None:
        return None
    if y is None and isinstance(x, (tuple, list)) and len(x) >= 2:
        return (float(x[0]), float(x[1]))
    c = get_computer()
    cx, cy = c.position()
    return (cx if x is None else float(x), cy if y is None else float(y))


def _move(c: Computer, to: tuple, duration: float) -> None:
    if duration and duration > 0:
        sx, sy = c.position()
        steps = max(2, int(duration * 60))
        for i in range(1, steps + 1):
            t = i / steps
            c.move(sx + (to[0] - sx) * t, sy + (to[1] - sy) * t)
            time.sleep(duration / steps)
    else:
        c.move(to[0], to[1])


def size() -> Size:
    """Main display size in points."""
    w, h = get_computer().size()
    return Size(int(w), int(h))


def position(x: Optional[float] = None, y: Optional[float] = None) -> Point:
    """Cursor position in points (``x`` / ``y`` override the returned coordinates)."""
    cx, cy = get_computer().position()
    return Point(int(cx if x is None else x), int(cy if y is None else y))


def onScreen(x: Any, y: Optional[float] = None) -> bool:
    """Whether a point lies on the main display."""
    if y is None and isinstance(x, (tuple, list)):
        x, y = x[0], x[1]
    w, h = get_computer().size()
    return 0 <= float(x) < w and 0 <= float(y) < h


def moveTo(x: Any = None, y: Any = None, duration: float = 0.0, tween: Any = None,
           logScreenshot: Any = None, _pause: bool = True) -> None:
    """Move the cursor to ``(x, y)``."""
    c = get_computer()
    _failsafe(c)
    to = _xy(x, y)
    if to is not None:
        _move(c, to, duration)
    _do_pause(_pause)


def moveRel(xOffset: Any = None, yOffset: Optional[float] = None, duration: float = 0.0,
            tween: Any = None, logScreenshot: Any = None, _pause: bool = True) -> None:
    """Move the cursor by an offset."""
    if yOffset is None and isinstance(xOffset, (tuple, list)):
        xOffset, yOffset = xOffset[0], xOffset[1]
    c = get_computer()
    _failsafe(c)
    cx, cy = c.position()
    _move(c, (cx + float(xOffset or 0), cy + float(yOffset or 0)), duration)
    _do_pause(_pause)


move = moveRel


def dragTo(x: Any = None, y: Any = None, duration: float = 0.0, tween: Any = None,
           button: str = "primary", logScreenshot: Any = None, _pause: bool = True,
           mouseDownUp: bool = True) -> None:
    """Drag from the current position to ``(x, y)`` with ``button`` held."""
    c = get_computer()
    _failsafe(c)
    to = _xy(x, y) or c.position()
    if mouseDownUp:
        c.drag(c.position(), to, button=_button(button), duration=duration)
    else:
        _move(c, to, duration)
    _do_pause(_pause)


def dragRel(xOffset: Any = 0, yOffset: float = 0, duration: float = 0.0, tween: Any = None,
            button: str = "primary", logScreenshot: Any = None, _pause: bool = True,
            mouseDownUp: bool = True) -> None:
    """Drag by an offset from the current position."""
    if isinstance(xOffset, (tuple, list)):
        xOffset, yOffset = xOffset[0], xOffset[1]
    cx, cy = get_computer().position()
    dragTo(cx + float(xOffset), cy + float(yOffset), duration=duration, button=button,
           _pause=_pause, mouseDownUp=mouseDownUp)


drag = dragRel


def click(x: Any = None, y: Any = None, clicks: int = 1, interval: float = 0.0,
          button: str = "primary", duration: float = 0.0, tween: Any = None,
          logScreenshot: Any = None, _pause: bool = True) -> None:
    """Click ``clicks`` times at ``(x, y)`` (default: where the cursor is)."""
    c = get_computer()
    _failsafe(c)
    at = _xy(x, y)
    if at is not None and duration:
        _move(c, at, duration)
    b = _button(button)
    if clicks > 1 and (interval or clicks > 3):
        # Separate clicks: asked for by `interval`, and the only way to send more than a
        # triple click.
        for _ in range(clicks):
            c.click(at, button=b)
            if interval:
                time.sleep(interval)
    else:
        c.click(at, button=b, clicks=max(1, int(clicks)))
    _do_pause(_pause)


def leftClick(x: Any = None, y: Any = None, interval: float = 0.0, duration: float = 0.0,
              tween: Any = None, logScreenshot: Any = None, _pause: bool = True) -> None:
    click(x, y, 1, interval, "left", duration, _pause=_pause)


def rightClick(x: Any = None, y: Any = None, interval: float = 0.0, duration: float = 0.0,
               tween: Any = None, logScreenshot: Any = None, _pause: bool = True) -> None:
    click(x, y, 1, interval, "right", duration, _pause=_pause)


def middleClick(x: Any = None, y: Any = None, interval: float = 0.0, duration: float = 0.0,
                tween: Any = None, logScreenshot: Any = None, _pause: bool = True) -> None:
    click(x, y, 1, interval, "middle", duration, _pause=_pause)


def doubleClick(x: Any = None, y: Any = None, interval: float = 0.0, button: str = "left",
                duration: float = 0.0, tween: Any = None, logScreenshot: Any = None,
                _pause: bool = True) -> None:
    click(x, y, 2, interval, button, duration, _pause=_pause)


def tripleClick(x: Any = None, y: Any = None, interval: float = 0.0, button: str = "left",
                duration: float = 0.0, tween: Any = None, logScreenshot: Any = None,
                _pause: bool = True) -> None:
    click(x, y, 3, interval, button, duration, _pause=_pause)


def mouseDown(x: Any = None, y: Any = None, button: str = "primary", duration: float = 0.0,
              tween: Any = None, logScreenshot: Any = None, _pause: bool = True) -> None:
    """Press a mouse button (moving to ``(x, y)`` first if given)."""
    c = get_computer()
    _failsafe(c)
    c.mouse_down(_xy(x, y), button=_button(button))
    _do_pause(_pause)


def mouseUp(x: Any = None, y: Any = None, button: str = "primary", duration: float = 0.0,
            tween: Any = None, logScreenshot: Any = None, _pause: bool = True) -> None:
    """Release a mouse button."""
    c = get_computer()
    _failsafe(c)
    c.mouse_up(_xy(x, y), button=_button(button))
    _do_pause(_pause)


def scroll(clicks: float, x: Any = None, y: Any = None, logScreenshot: Any = None,
           _pause: bool = True) -> None:
    """Scroll vertically; positive ``clicks`` scrolls up (pyautogui convention)."""
    c = get_computer()
    _failsafe(c)
    c.scroll(dy=-float(clicks) * SCROLL_STEP, at=_xy(x, y))
    _do_pause(_pause)


vscroll = scroll


def hscroll(clicks: float, x: Any = None, y: Any = None, logScreenshot: Any = None,
            _pause: bool = True) -> None:
    """Scroll horizontally; positive ``clicks`` scrolls right."""
    c = get_computer()
    _failsafe(c)
    c.scroll(dx=float(clicks) * SCROLL_STEP, at=_xy(x, y))
    _do_pause(_pause)


def write(message: Union[str, Sequence[str]], interval: float = 0.0, logScreenshot: Any = None,
          _pause: bool = True) -> None:
    """Type a string (layout independent), or press each key name of a list."""
    c = get_computer()
    _failsafe(c)
    if isinstance(message, str):
        if interval and interval > 0:
            for ch in message:
                c.type(ch)
                time.sleep(interval)
        else:
            c.type(message)
    else:
        for name in message:
            c.key(_key(name))
            if interval:
                time.sleep(interval)
    _do_pause(_pause)


typewrite = write


def press(keys: Union[str, Iterable[str]], presses: int = 1, interval: float = 0.0,
          logScreenshot: Any = None, _pause: bool = True) -> None:
    """Press and release a key (or each key of a list) ``presses`` times."""
    c = get_computer()
    _failsafe(c)
    names = [keys] if isinstance(keys, str) else list(keys)
    for _ in range(max(1, int(presses))):
        for name in names:
            c.key(_key(name))
            if interval:
                time.sleep(interval)
    _do_pause(_pause)


def keyDown(key: str, logScreenshot: Any = None, _pause: bool = True) -> None:
    """Hold a key down."""
    c = get_computer()
    _failsafe(c)
    c.key_down(_key(key))
    _do_pause(_pause)


def keyUp(key: str, logScreenshot: Any = None, _pause: bool = True) -> None:
    """Release a held key."""
    c = get_computer()
    _failsafe(c)
    c.key_up(_key(key))
    _do_pause(_pause)


@contextlib.contextmanager
def hold(keys: Union[str, Iterable[str]], logScreenshot: Any = None,
         _pause: bool = True) -> Iterator[None]:
    """Context manager holding ``keys`` down for the body of a ``with`` block."""
    names = [keys] if isinstance(keys, str) else list(keys)
    c = get_computer()
    for name in names:
        c.key_down(_key(name))
    try:
        yield
    finally:
        for name in reversed(names):
            c.key_up(_key(name))
        _do_pause(_pause)


def hotkey(*args: str, interval: float = 0.0, logScreenshot: Any = None,
           _pause: bool = True) -> None:
    """Press keys together, e.g. ``hotkey("command", "shift", "4")``."""
    c = get_computer()
    _failsafe(c)
    names = [_key(a) for a in args]
    if interval and interval > 0:
        for name in names:
            c.key_down(name)
            time.sleep(interval)
        for name in reversed(names):
            c.key_up(name)
            time.sleep(interval)
    else:
        c.hotkey(*names)
    _do_pause(_pause)


def screenshot(imageFilename: Optional[str] = None, region: Optional[Sequence[float]] = None) -> Any:
    """Capture the main display (or ``region`` = ``(left, top, width, height)`` in points) as
    a ``PIL.Image``; also saved to ``imageFilename`` when given."""
    shot = get_computer().screenshot(tuple(region) if region is not None else None)
    image = shot.to_pil()
    if imageFilename:
        image.save(imageFilename)
    return image


def sleep(seconds: float) -> None:
    time.sleep(seconds)
