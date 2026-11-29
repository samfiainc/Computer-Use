"""Type stubs for the native extension ``computer_use._native``."""

from __future__ import annotations

import os
from types import TracebackType
from typing import Any, AsyncIterator, Awaitable, Iterator, Literal, Mapping, Optional, Sequence, Tuple, Type, Union

from typing_extensions import Buffer, Self

from ._results import Event, SettleReport, StepResult, Turn, WaitReport

__version__: str
#: Version of the JSON vocabulary (settle / wait / step options and reports) shared with the C
#: and Node bindings, and of the conformance vectors that pin it.
BRIDGE_VERSION: int

RectTuple = Tuple[float, float, float, float]
PointTuple = Tuple[float, float]
#: A point: ``(x, y)``, ``[x, y]``, ``{"x": .., "y": ..}``, an object with ``x``/``y``, or an
#: :class:`Element` (its centre).
PointLike = Union[PointTuple, Sequence[float], Mapping[str, float], "Element", Any]
RectLike = Union[RectTuple, Sequence[float], Mapping[str, float]]
Modifiers = Union[str, Sequence[str], None]
AppRef = Union[int, str]
Json = Any
#: One action dict of the toolkit's vocabulary, e.g. ``{"type": "click", "at": {"x": 1, "y": 2}}``.
ActionDict = Mapping[str, Any]
Actions = Union[ActionDict, Sequence[ActionDict]]
#: A text matcher: a string (case-insensitive containment) or ``{"exact" | "contains" |
#: "contains_ignore_case": text}``.
TextMatch = Union[str, Mapping[str, str]]
#: A daemon event topic.
Topic = Literal["frames", "focus", "apps", "kill_switch"]

class CancelToken:
    """Cancels blocking calls: pass it as ``cancel=`` to ``settle``, ``act_and_settle``,
    ``wait_for`` (and its helpers), ``step`` or ``Subscription.next`` and call ``cancel()``
    from any thread; the blocked call raises ``CancelledError`` within milliseconds.
    Cancellation is sticky: later calls given the token raise at once."""

    def __init__(self) -> None: ...
    def cancel(self, reason: str = "") -> None:
        """Cancel every call under this token, running or future. The first reason wins and
        ends up in the error message. Idempotent; thread-safe."""
    @property
    def cancelled(self) -> bool: ...
    @property
    def reason(self) -> Optional[str]:
        """The reason of the first ``cancel()``, or ``None`` while not cancelled."""
    def child(self) -> CancelToken:
        """A new token that is cancelled when this one is, but not the other way round."""

def fit_size(width: int, height: int, *, max_dimension: Optional[int] = None,
             max_pixels: Optional[int] = None) -> Tuple[int, int]:
    """The largest size within the limits that keeps the aspect ratio (never enlarges)."""

class PanicException(BaseException):
    """PyO3's exception for a Rust panic in the binding layer itself. Panics inside toolkit
    work are raised as :class:`computer_use.errors.InternalError` instead."""

def _panic_for_tests(release_gil: bool, *, poison: Optional[Computer] = None) -> None:
    """Test-only: panic on purpose (see ``tests/test_panics.py``). Not public API."""

def _raise_for_tests(kind: str) -> None:
    """Test-only: raise the exception a toolkit error kind maps to. Not public API."""

class Screenshot(Buffer):
    """A captured screen image. Supports the buffer protocol: ``memoryview(shot)`` /
    ``numpy.asarray(shot)`` is a zero-copy read-only ``(height, width, 4)`` view in ``format``
    channel order; a flat request yields the raw rows including ``stride`` padding."""

    @property
    def width(self) -> int: ...
    @property
    def height(self) -> int: ...
    @property
    def size(self) -> Tuple[int, int]:
        """``(width, height)`` in pixels."""
    @property
    def stride(self) -> int:
        """Bytes per row (may exceed ``width * 4``)."""
    @property
    def format(self) -> Literal["bgra", "rgba"]: ...
    @property
    def bounds(self) -> RectTuple:
        """Screen region covered, in global points."""
    @property
    def scale(self) -> float:
        """Pixels per point."""
    @property
    def sequence(self) -> int: ...
    @property
    def captured_at(self) -> float:
        """Unix timestamp in seconds."""
    def png(self, compression: Union[str, int, None] = None) -> bytes:
        """PNG bytes; ``compression`` is ``"fast"`` (default), ``"none"``, ``"small"`` or 1-9."""
    def jpeg(self, quality: int = 80) -> bytes: ...
    def encode(self, format: str = "png", *, quality: int = 80,
               max_dimension: Optional[int] = None) -> bytes:
        """Encode as png, jpeg, qoi or webp, optionally shrinking first."""
    def base64(self, format: str = "png", *, quality: int = 80) -> str: ...
    def data_url(self, format: str = "png", *, quality: int = 80) -> str: ...
    def save(self, path: Union[str, os.PathLike[str]], format: Optional[str] = None, *,
             quality: int = 80) -> None: ...
    def resize(self, width: int, height: int) -> Screenshot: ...
    def fit(self, *, max_dimension: Optional[int] = None, max_pixels: Optional[int] = None,
            points: bool = False) -> Screenshot:
        """Shrink to satisfy every limit; ``points=True`` caps at one pixel per point."""
    def crop(self, x: float, y: float, width: float, height: float) -> Screenshot:
        """Crop to a region in global points."""
    def pixel(self, x: int, y: int) -> Tuple[int, int, int, int]:
        """``(r, g, b, a)`` at pixel coordinates."""
    def tobytes(self) -> bytes:
        """Tightly packed pixels in ``format`` order (a copy)."""
    def rgba(self) -> bytes:
        """Tightly packed RGBA pixels (a converted copy)."""
    def pixel_to_point(self, x: float, y: float) -> PointTuple: ...
    def point_to_pixel(self, x: float, y: float) -> PointTuple: ...
    def to_numpy(self, order: Literal["native", "rgb", "rgba", "bgr", "bgra"] = "native") -> Any:
        """NumPy array ``(height, width, channels)``; ``"native"`` is zero-copy. Needs numpy."""
    def to_pil(self) -> Any:
        """``PIL.Image.Image`` in RGBA mode. Needs Pillow."""
    def annotate(self, marks: Union[Observation, Sequence[Mapping[str, Any]]],
                 style: Optional[Mapping[str, Any]] = None, *, thickness: float = ...,
                 font_scale: int = ..., fill_alpha: int = ...,
                 palette: Sequence[Union[str, Sequence[int]]] = ...) -> Screenshot:
        """A copy with a set-of-marks overlay: an outline and a label tag per mark. ``marks``
        is an :class:`Observation` or a list of ``{"rect": {x, y, width, height}, "label":
        "12"}`` dicts in global points (``Observation.overlay()`` items fit as they are)."""
    def diff(self, other: Screenshot, options: Optional[Mapping[str, Any]] = None, *,
             tile: int = ..., tolerance: int = ..., max_rects: int = ...,
             merge_slack: float = ...) -> dict[str, Any]:
        """What changed versus ``other`` (same size and format): ``{"identical",
        "changed_fraction", "changed_tiles", "total_tiles", "rects", "bounding", "bounds"}``;
        ``rects`` / ``bounding`` in pixels, ``bounds`` in global points."""
    def content_hash(self) -> str:
        """64-bit hash of the pixels as 16 lowercase hex digits; equal images hash equal
        across processes and language bindings."""
    def same_pixels(self, other: Screenshot) -> bool:
        """Whether ``other`` shows exactly the same pixels (``==`` stays identity)."""
    def __buffer__(self, flags: int, /) -> memoryview: ...

class Element:
    """One UI element in an accessibility snapshot; attributes are read on access."""

    @property
    def id(self) -> Optional[str]: ...
    @property
    def role(self) -> str: ...
    @property
    def subrole(self) -> Optional[str]: ...
    @property
    def title(self) -> Optional[str]: ...
    @property
    def value(self) -> Optional[str]: ...
    @property
    def description(self) -> Optional[str]: ...
    @property
    def identifier(self) -> Optional[str]: ...
    @property
    def label(self) -> Optional[str]: ...
    @property
    def frame(self) -> Optional[RectTuple]: ...
    @property
    def center(self) -> Optional[PointTuple]: ...
    @property
    def enabled(self) -> bool: ...
    @property
    def focused(self) -> bool: ...
    @property
    def selected(self) -> bool: ...
    @property
    def actions(self) -> list[str]: ...
    @property
    def children(self) -> list[Element]: ...
    @property
    def path(self) -> str: ...
    def selector(self) -> Optional[str]:
        """A selector matching only this element within its snapshot."""
    def find(self, selector: str) -> list[Element]: ...
    def find_one(self, selector: str) -> Element: ...
    def find_first(self, selector: str) -> Optional[Element]: ...
    def find_best(self, query: str, limit: int = 10) -> list[Tuple[Element, float]]: ...
    def walk(self) -> list[Element]: ...
    def press(self, action: Optional[str] = None) -> None:
        """Accessibility action (default ``AXPress``), no mouse movement."""
    def set_value(self, value: str) -> None: ...
    def focus(self) -> None: ...
    def click(self, button: str = "left", clicks: int = 1) -> None:
        """Synthetic click at the frame centre."""
    def refresh(self) -> Element:
        """Re-read the live element; raises ``StaleElementError`` if it is gone."""
    def to_dict(self, recursive: bool = True) -> dict[str, Any]: ...
    def __len__(self) -> int: ...
    def __getitem__(self, index: int) -> Element: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class Tree:
    """An accessibility snapshot of one application."""

    @property
    def pid(self) -> int: ...
    @property
    def app_name(self) -> str: ...
    @property
    def truncated(self) -> bool: ...
    @property
    def root(self) -> Element: ...
    def find(self, selector: str) -> list[Element]: ...
    def find_one(self, selector: str) -> Element: ...
    def find_first(self, selector: str) -> Optional[Element]: ...
    def find_best(self, query: str, limit: int = 10) -> list[Tuple[Element, float]]: ...
    def walk(self) -> list[Element]: ...
    def to_dict(self) -> dict[str, Any]: ...
    def __len__(self) -> int: ...
    def __iter__(self) -> Iterator[Element]: ...

class Observation:
    """Compact LLM-ready snapshot with numbered marks; ``str(obs)`` is the outline text."""

    @property
    def marks(self) -> list[dict[str, Any]]: ...
    @property
    def app(self) -> Optional[dict[str, Any]]: ...
    @property
    def windows(self) -> list[dict[str, Any]]: ...
    @property
    def focused(self) -> Optional[dict[str, Any]]: ...
    @property
    def notes(self) -> list[str]: ...
    @property
    def timings(self) -> dict[str, int]: ...
    @property
    def stats(self) -> dict[str, Any]: ...
    @property
    def screenshot(self) -> Optional[Screenshot]: ...
    def text(self, format: Literal["outline", "compact", "markdown", "json", "html"] = "outline", *,
             budget: Optional[int] = None,
             coords: Literal["none", "point", "frame"] = "none",
             options: Optional[Mapping[str, Any]] = None) -> str:
        """Render as text. ``options`` is a dict of further render options (``max_elements``,
        ``max_label``, ``include_text``, ``affordances``, ...); its ``format`` / ``coords`` /
        ``token_budget`` win over the arguments."""
    def render(self, format: str = "outline", *, budget: Optional[int] = None,
               coords: str = "none", options: Optional[Mapping[str, Any]] = None) -> dict[str, Any]: ...
    def mark(self, index: int) -> Optional[dict[str, Any]]: ...
    def find_mark(self, text: str) -> Optional[dict[str, Any]]: ...
    def click(self, index: int) -> None: ...
    def click_action(self, index: int) -> Optional[dict[str, Any]]: ...
    def overlay(self) -> list[dict[str, Any]]: ...
    def diff(self, previous: Observation) -> str: ...
    def delta(self, previous: Observation) -> dict[str, Any]: ...
    def to_dict(self) -> dict[str, Any]: ...
    def __len__(self) -> int: ...

class Observer:
    """A stateful observer (``Computer.observer()``): mark numbers stay with their element from
    turn to turn, and each turn after the first is a delta when that is shorter. Thread-safe;
    turns from several threads run one after another."""

    def observe(self, options: Optional[Mapping[str, Any]] = None, *,
                format: Literal["outline", "compact", "markdown", "json", "html"] = ...,
                coords: Literal["none", "point", "frame"] = ..., token_budget: Optional[int] = ...,
                max_elements: Optional[int] = ..., max_label: int = ..., max_value: int = ...,
                include_text: bool = ..., include_containers: bool = ...,
                group_headings: bool = ..., affordances: bool = ..., **render: Any) -> Turn:
        """Observe now. Returns the :class:`Turn` dict ``{"text", "tokens", "full", "turn",
        "marks", "delta"}`` with ``.observation`` (which ``Computer.click_mark()`` then uses)
        and ``.screenshot``. Keyword arguments (or one dict) are render options."""
    def reset(self) -> None:
        """Forget everything: the next turn is a first turn and numbering starts over."""
    @property
    def turns(self) -> int:
        """Turns since creation or the last ``reset()``."""
    @property
    def last(self) -> Optional[Observation]:
        """The latest observation, or ``None`` before the first turn."""
    def set_options(self, options: Optional[Mapping[str, Any]] = None, **changes: Any) -> None:
        """Change the observe options for later turns; numbering continues."""

class Subscription:
    """Daemon events (``Computer.subscribe()``): ``for event in sub``, ``async for event in
    sub``, or ``sub.next(timeout)``. A context manager; ``close()`` works from any thread."""

    def next(self, timeout: Optional[float] = None, *,
             cancel: Optional[CancelToken] = None) -> Optional[Event]:
        """The next event, waiting up to ``timeout`` seconds (``None``: indefinitely). ``None``
        when the timeout passes or the stream is closed. ``CancelledError`` when ``cancel``
        fires; Ctrl-C interrupts."""
    def close(self) -> None:
        """Stop the stream; a blocked reader returns within about 50 ms. Idempotent."""
    @property
    def closed(self) -> bool: ...
    def __iter__(self) -> Iterator[Event]: ...
    def __next__(self) -> Event: ...
    def __aiter__(self) -> AsyncIterator[Event]: ...
    def __anext__(self) -> Awaitable[Event]: ...
    def __enter__(self) -> Self: ...
    def __exit__(self, exc_type: Optional[Type[BaseException]], exc: Optional[BaseException],
                 tb: Optional[TracebackType]) -> bool: ...

class ToolExecutor:
    """Runs provider computer-use tool calls (dicts) and returns provider-shaped results."""

    @property
    def provider(self) -> Literal["anthropic", "openai", "gemini"]: ...
    @property
    def beta_header(self) -> Optional[str]: ...
    def execute(self, call: Mapping[str, Any], *, safety_acknowledged: bool = False) -> dict[str, Any]: ...
    def execute_detailed(self, call: Mapping[str, Any], *,
                         safety_acknowledged: bool = False) -> dict[str, Any]:
        """``{"result": <result dict>, "error": <str or None>}``."""
    def execute_batch(self, calls: Sequence[Mapping[str, Any]]) -> list[dict[str, Any]]: ...
    def tool_definition(self, *, zoom: bool = False) -> dict[str, Any]: ...
    def coordinate_space(self) -> dict[str, Any]: ...

class Mock:
    """Controls for a mock computer."""

    def events(self) -> list[dict[str, Any]]: ...
    def take_events(self) -> list[dict[str, Any]]: ...
    def clear(self) -> None: ...
    def clear_events(self) -> None:
        """Forget the recorded events (same as ``clear()``; ``release_all_count()`` is kept)."""
    def release_all_count(self) -> int:
        """How many times ``release_all()`` reached the mock (it is not recorded as an event)."""
    def canonical_events(self, take: bool = False) -> list[dict[str, Any]]:
        """Recorded events in the toolkit's canonical JSON shape, shared with the C and Node
        bindings: ``{"event": "mouse_down", "data": {"at": {"x": 10.0, "y": 20.0}, ...}}``.
        ``take=True`` also forgets them."""
    def set_trusted(self, trusted: bool) -> None: ...
    def set_tree(self, tree: Mapping[str, Any]) -> None: ...
    def set_text(self, regions: Sequence[Mapping[str, Any]]) -> None: ...
    def set_windows(self, windows: Sequence[Mapping[str, Any]]) -> None: ...
    def set_apps(self, apps: Sequence[Mapping[str, Any]]) -> None: ...
    def set_screen_size(self, width: int, height: int) -> None:
        """Replace the screen with a ``width`` x ``height`` px test gradient (at most 2^28 px)."""
    def set_screen_pixels(self, data: bytes, width: int, height: int, *,
                          stride: Optional[int] = None,
                          format: Literal["bgra", "rgba"] = "bgra") -> None:
        """Replace the screen with raw pixels: ``height`` rows of ``stride`` bytes (default
        ``width * 4``; the last row may stop after its pixels)."""

class MockDaemon:
    """A mock-backed cu-daemon running in this process (for testing ``Computer.connect``)."""

    def __init__(self, socket: Union[str, os.PathLike[str], None] = None) -> None: ...
    @property
    def socket(self) -> str: ...
    @property
    def mock(self) -> Mock: ...
    def notify(self, change: Literal["frames", "focus", "apps"]) -> None:
        """Tell the daemon something changed, so subscribers hear now rather than at their
        next poll (change what the mock reports first, e.g. ``daemon.mock.set_apps(...)``)."""
    def set_kill_switch(self, engaged: bool, reason: Optional[str] = None) -> None:
        """Engage or release the daemon's kill switch (``kill_switch`` subscribers are told)."""
    def stop(self) -> None: ...
    def __enter__(self) -> Self: ...
    def __exit__(self, exc_type: Optional[Type[BaseException]], exc: Optional[BaseException],
                 tb: Optional[TracebackType]) -> bool: ...

class Computer:
    """A computer to observe and control. Coordinates are global logical points."""

    def __init__(self, backend: Literal["system", "mock", "daemon"] = "system", *,
                 socket: Union[str, os.PathLike[str], None] = None) -> None: ...
    @staticmethod
    def system() -> Computer: ...
    @staticmethod
    def mock() -> Computer: ...
    @staticmethod
    def connect(socket: Union[str, os.PathLike[str], None] = None) -> Computer: ...
    @property
    def kind(self) -> Literal["system", "mock", "daemon"]: ...
    @property
    def mock_controls(self) -> Mock: ...

    # screen
    def displays(self) -> list[dict[str, Any]]: ...
    def size(self) -> PointTuple: ...
    def screenshot(self, region: Optional[RectLike] = None, *, window: Optional[int] = None,
                   display: Optional[int] = None, max_dimension: Optional[int] = None,
                   show_cursor: bool = False) -> Screenshot: ...
    def position(self) -> PointTuple: ...

    # pointer
    def click(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
              button: str = "left", clicks: int = 1, modifiers: Modifiers = None) -> None:
        """``clicks`` is 1, 2 (double) or 3 (triple)."""
    def double_click(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
                     modifiers: Modifiers = None) -> None: ...
    def triple_click(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
                     modifiers: Modifiers = None) -> None: ...
    def right_click(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
                    modifiers: Modifiers = None) -> None: ...
    def middle_click(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
                     modifiers: Modifiers = None) -> None: ...
    def move(self, x: Union[float, PointLike], y: Optional[float] = None) -> None: ...
    def mouse_down(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
                   button: str = "left") -> None: ...
    def mouse_up(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
                 button: str = "left") -> None: ...
    def drag(self, start: PointLike, end: PointLike, *, button: str = "left",
             duration: float = 0.0) -> None: ...
    def drag_path(self, points: Sequence[PointLike], *, button: str = "left",
                  duration: float = 0.0) -> None: ...
    def scroll(self, dy: float = 0.0, dx: float = 0.0, *, at: Optional[PointLike] = None) -> None:
        """Positive ``dy`` reveals content further down (points)."""

    # keyboard
    def type(self, text: str) -> None: ...
    def key(self, chord: str, *, repeat: int = 1) -> None: ...
    def hotkey(self, *keys: str) -> None: ...
    def key_down(self, key: str, *, modifiers: Modifiers = None) -> None:
        """Hold a key. ``modifiers`` are the flags the event carries (they are not pressed)."""
    def key_up(self, key: str, *, modifiers: Modifiers = None) -> None: ...
    def release_all(self) -> None: ...
    def perform(self, action: Union[Mapping[str, Any], Sequence[Mapping[str, Any]]]) -> None: ...

    # accessibility
    def tree(self, app: Optional[AppRef] = None, *, window: Optional[int] = None,
             max_depth: Optional[int] = None, max_nodes: Optional[int] = None,
             visible_only: bool = True, timeout: Optional[float] = None) -> Tree: ...
    def find(self, selector: str, *, app: Optional[AppRef] = None) -> list[Element]: ...
    def find_one(self, selector: str, *, app: Optional[AppRef] = None) -> Element: ...
    def find_first(self, selector: str, *, app: Optional[AppRef] = None) -> Optional[Element]: ...
    def find_best(self, query: str, *, app: Optional[AppRef] = None,
                  limit: int = 10) -> list[Tuple[Element, float]]: ...
    def element_at(self, x: Union[float, PointLike], y: Optional[float] = None) -> Element: ...
    def focused_element(self) -> Element: ...
    def press(self, element: Union[Element, str], action: Optional[str] = None) -> None: ...
    def set_value(self, element: Union[Element, str], value: str) -> None: ...
    def focus(self, element: Union[Element, str]) -> None: ...
    def observe(self, *, app: Optional[AppRef] = None,
                profile: Literal["minimal", "balanced", "full"] = "balanced",
                ocr: Literal["off", "auto", "always"] = "auto", screenshot: bool = False,
                stabilize: bool = False,
                options: Optional[Mapping[str, Any]] = None) -> Observation:
        """``options`` patches any other observe option, e.g. ``{"max_windows": 3}``."""
    def click_mark(self, index: int) -> None:
        """Click mark ``index`` of the most recent observation (``observe()``, an observer
        turn, or a ``step`` that observed)."""

    # settle, wait, step (all stop on ``cancel`` -> CancelledError, and on Ctrl-C)
    def settle(self, options: Optional[Mapping[str, Any]] = None, *,
               cancel: Optional[CancelToken] = None, quiet_ms: float = ...,
               min_wait_ms: float = ..., max_wait_ms: float = ..., reaction_window_ms: float = ...,
               region: Union[RectLike, None] = ..., crop_capture: bool = ...,
               capture: Mapping[str, Any] = ..., poll_ms: float = ...,
               masks: Sequence[RectLike] = ..., ignore_area: float = ...,
               noise: bool = ...) -> SettleReport:
        """Wait until the screen has been quiet for ``quiet_ms`` (100), at most ``max_wait_ms``
        (3000; running out is ``"outcome": "timeout"``, not an error). ``.screenshot`` is the
        settled screen. Unknown options raise ``InvalidArgumentError``."""
    def act_and_settle(self, actions: Actions, options: Optional[Mapping[str, Any]] = None, *,
                       cancel: Optional[CancelToken] = None, quiet_ms: float = ...,
                       min_wait_ms: float = ..., max_wait_ms: float = ...,
                       reaction_window_ms: float = ..., region: Union[RectLike, None] = ...,
                       crop_capture: bool = ..., capture: Mapping[str, Any] = ...,
                       poll_ms: float = ..., masks: Sequence[RectLike] = ...,
                       ignore_area: float = ..., noise: bool = ...) -> SettleReport:
        """Perform ``actions`` then settle: ``{"effect": "no_change" | "settled" |
        "unsettled", "performed", "action_ms", "elapsed_ms", "settle"}``."""
    def wait_for(self, condition: Mapping[str, Any], *, timeout: Optional[float] = None,
                 poll: Optional[float] = None, options: Optional[Mapping[str, Any]] = None,
                 cancel: Optional[CancelToken] = None) -> WaitReport:
        """Wait for a condition dict (``{"type": "element" | "window" | "app" | "text" |
        "screen_change" | "focus_change" | "delay", ...}``). ``timeout`` (seconds, default 5)
        raises ``TimedOutError`` when it passes; ``poll`` is a fixed interval in seconds."""
    def wait_for_element(self, selector: Union[str, Element],
                         state: Literal["exists", "gone", "enabled", "disabled", "focused", "value"] = "exists",
                         *, value: Optional[TextMatch] = None, timeout: Optional[float] = None,
                         poll: Optional[float] = None,
                         cancel: Optional[CancelToken] = None) -> WaitReport: ...
    def wait_for_text(self, text: TextMatch, *, region: Optional[RectLike] = None,
                      gone: bool = False, exact: bool = False,
                      min_confidence: Optional[float] = None, timeout: Optional[float] = None,
                      poll: Optional[float] = None,
                      cancel: Optional[CancelToken] = None) -> WaitReport: ...
    def wait_for_window(self, title: Optional[TextMatch] = None, *, app: Optional[str] = None,
                        state: Literal["exists", "gone", "frontmost"] = "exists",
                        exact: bool = False, timeout: Optional[float] = None,
                        poll: Optional[float] = None,
                        cancel: Optional[CancelToken] = None) -> WaitReport: ...
    def step(self, actions: Optional[Actions] = (), *,
             settle: Union[bool, Mapping[str, Any], None] = True,
             wait_for: Optional[Mapping[str, Any]] = None,
             wait: Union[Mapping[str, Any], float, None] = None,
             observe: Union[bool, Mapping[str, Any], None] = False,
             observer: Optional[Observer] = None, cancel: Optional[CancelToken] = None,
             request: Optional[Mapping[str, Any]] = None) -> StepResult:
        """Act, wait for the UI, and look, in one call. Returns ``{"performed", "effect",
        "settle", "waited", "observation"}`` with ``.observation`` and ``.screenshot``.
        ``request`` is the whole step as one dict instead of the other arguments."""
    def observer(self, options: Optional[Mapping[str, Any]] = None, *,
                 ocr: Literal["off", "auto", "always"] = ..., screenshot: bool = ...,
                 max_windows: int = ..., **more: Any) -> Observer:
        """A stateful :class:`Observer`; keyword arguments (or one dict) patch the observe
        options."""
    def subscribe(self, topics: Union[Topic, Sequence[Topic]], *, interval: Optional[float] = None,
                  capture: Optional[Mapping[str, Any]] = None,
                  transport: Optional[Literal["auto", "inline", "shm", "none"]] = None) -> Subscription:
        """Daemon events (``UnsupportedError`` unless connected to a daemon). ``interval`` is
        the poll interval in seconds."""

    # apps and windows
    def apps(self) -> list[dict[str, Any]]: ...
    def frontmost_app(self) -> dict[str, Any]: ...
    def windows(self, app: Optional[AppRef] = None) -> list[dict[str, Any]]: ...
    def launch(self, app: str) -> int: ...
    def activate(self, app: AppRef) -> None: ...
    def quit(self, app: AppRef) -> None: ...
    def hide(self, app: AppRef) -> None: ...
    def unhide(self, app: AppRef) -> None: ...
    def focus_window(self, window: int) -> None: ...
    def open(self, target: str) -> None: ...

    # OCR
    def ocr(self, region: Optional[RectLike] = None) -> list[dict[str, Any]]: ...
    def find_text(self, text: str, *, region: Optional[RectLike] = None, exact: bool = False,
                  case_sensitive: bool = False) -> list[dict[str, Any]]: ...

    # misc
    def permissions(self) -> dict[str, Optional[bool]]: ...
    def tool_executor(self, provider: Literal["anthropic", "openai", "gemini"] = "anthropic", *,
                      model: Optional[str] = None, settle: Union[bool, float, None] = None,
                      show_cursor: bool = True,
                      screenshot_after_actions: bool = True) -> ToolExecutor: ...
    def __enter__(self) -> Self: ...
    def __exit__(self, exc_type: Optional[Type[BaseException]], exc: Optional[BaseException],
                 tb: Optional[TracebackType]) -> bool: ...
