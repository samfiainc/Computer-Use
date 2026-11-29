"""Type stubs for :mod:`computer_use.aio` (the coroutine methods are created at run time)."""

from __future__ import annotations

import os
from concurrent.futures import Executor
from types import TracebackType
from typing import Any, Callable, Literal, Mapping, Optional, Sequence, Tuple, Type, TypeVar, Union

from typing_extensions import ParamSpec, Self

from ._native import (
    Actions,
    AppRef,
    CancelToken,
    Computer,
    Element,
    Mock,
    Modifiers,
    Observation,
    Observer,
    PointLike,
    PointTuple,
    RectLike,
    Screenshot,
    Subscription,
    TextMatch,
    ToolExecutor,
    Topic,
    Tree,
)
from ._results import Event, SettleReport, StepResult, Turn, WaitReport

_P = ParamSpec("_P")
_T = TypeVar("_T")

__all__ = ["AsyncComputer", "AsyncObserver"]

async def _next_event(subscription: Subscription) -> Event: ...

class AsyncObserver:
    """A stateful observer whose turns run on its computer's queue."""

    def __init__(self, observer: Observer, executor: Executor) -> None: ...
    @property
    def observer(self) -> Observer:
        """The wrapped synchronous observer."""
    async def observe(self, options: Optional[Mapping[str, Any]] = None, *,
                      format: Literal["outline", "compact", "markdown", "json", "html"] = ...,
                      coords: Literal["none", "point", "frame"] = ...,
                      token_budget: Optional[int] = ..., max_elements: Optional[int] = ...,
                      max_label: int = ..., max_value: int = ..., include_text: bool = ...,
                      include_containers: bool = ..., group_headings: bool = ...,
                      affordances: bool = ..., **render: Any) -> Turn: ...
    async def reset(self) -> None: ...
    async def set_options(self, options: Optional[Mapping[str, Any]] = None, **changes: Any) -> None: ...
    @property
    def turns(self) -> int: ...
    @property
    def last(self) -> Optional[Observation]: ...

class AsyncComputer:
    """An awaitable view of a :class:`computer_use.Computer`: the same methods as coroutines,
    run one at a time, in order, on a private worker thread. Cancelling the awaiting task
    stops a running settle / wait / step."""

    def __init__(self, computer: Optional[Computer] = None, *,
                 executor: Optional[Executor] = None) -> None: ...
    @classmethod
    def system(cls) -> AsyncComputer: ...
    @classmethod
    def mock(cls) -> AsyncComputer: ...
    @classmethod
    async def connect(cls, socket: Union[str, os.PathLike[str], None] = None) -> AsyncComputer: ...
    @property
    def computer(self) -> Computer:
        """The wrapped synchronous computer."""
    @property
    def kind(self) -> Literal["system", "mock", "daemon"]: ...
    @property
    def mock_controls(self) -> Mock: ...
    async def run(self, func: Callable[_P, _T], /, *args: _P.args, **kwargs: _P.kwargs) -> _T:
        """Run any blocking callable on this computer's queue, in order with its other calls."""
    def observer(self, options: Optional[Mapping[str, Any]] = None, *,
                 ocr: Literal["off", "auto", "always"] = ..., screenshot: bool = ...,
                 max_windows: int = ..., **more: Any) -> AsyncObserver: ...
    def tool_executor(self, provider: Literal["anthropic", "openai", "gemini"] = "anthropic", *,
                      model: Optional[str] = None, settle: Union[bool, float, None] = None,
                      show_cursor: bool = True,
                      screenshot_after_actions: bool = True) -> ToolExecutor: ...
    async def step(self, actions: Optional[Actions] = (), *,
                   settle: Union[bool, Mapping[str, Any], None] = True,
                   wait_for: Optional[Mapping[str, Any]] = None,
                   wait: Union[Mapping[str, Any], float, None] = None,
                   observe: Union[bool, Mapping[str, Any], None] = False,
                   observer: Union[Observer, AsyncObserver, None] = None,
                   cancel: Optional[CancelToken] = None,
                   request: Optional[Mapping[str, Any]] = None) -> StepResult: ...
    async def aclose(self) -> None:
        """Release held keys and buttons and stop the worker thread. Idempotent."""
    async def __aenter__(self) -> Self: ...
    async def __aexit__(self, exc_type: Optional[Type[BaseException]],
                        exc: Optional[BaseException], tb: Optional[TracebackType]) -> bool: ...

    # ----- every other Computer method, as a coroutine ------------------------------------
    # screen
    async def displays(self) -> list[dict[str, Any]]: ...
    async def size(self) -> PointTuple: ...
    async def screenshot(self, region: Optional[RectLike] = None, *, window: Optional[int] = None,
                         display: Optional[int] = None, max_dimension: Optional[int] = None,
                         show_cursor: bool = False) -> Screenshot: ...
    async def position(self) -> PointTuple: ...
    # pointer
    async def click(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
                    button: str = "left", clicks: int = 1, modifiers: Modifiers = None) -> None:
        """``clicks`` is 1, 2 (double) or 3 (triple)."""
    async def double_click(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
                           modifiers: Modifiers = None) -> None: ...
    async def triple_click(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
                           modifiers: Modifiers = None) -> None: ...
    async def right_click(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
                          modifiers: Modifiers = None) -> None: ...
    async def middle_click(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
                           modifiers: Modifiers = None) -> None: ...
    async def move(self, x: Union[float, PointLike], y: Optional[float] = None) -> None: ...
    async def mouse_down(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
                         button: str = "left") -> None: ...
    async def mouse_up(self, x: Union[float, PointLike, None] = None, y: Optional[float] = None, *,
                       button: str = "left") -> None: ...
    async def drag(self, start: PointLike, end: PointLike, *, button: str = "left",
                   duration: float = 0.0) -> None: ...
    async def drag_path(self, points: Sequence[PointLike], *, button: str = "left",
                        duration: float = 0.0) -> None: ...
    async def scroll(self, dy: float = 0.0, dx: float = 0.0, *, at: Optional[PointLike] = None) -> None:
        """Positive ``dy`` reveals content further down (points)."""
    # keyboard
    async def type(self, text: str) -> None: ...
    async def key(self, chord: str, *, repeat: int = 1) -> None: ...
    async def hotkey(self, *keys: str) -> None: ...
    async def key_down(self, key: str, *, modifiers: Modifiers = None) -> None:
        """Hold a key. ``modifiers`` are the flags the event carries (they are not pressed)."""
    async def key_up(self, key: str, *, modifiers: Modifiers = None) -> None: ...
    async def release_all(self) -> None: ...
    async def perform(self, action: Union[Mapping[str, Any], Sequence[Mapping[str, Any]]]) -> None: ...
    # accessibility
    async def tree(self, app: Optional[AppRef] = None, *, window: Optional[int] = None,
                   max_depth: Optional[int] = None, max_nodes: Optional[int] = None,
                   visible_only: bool = True, timeout: Optional[float] = None) -> Tree: ...
    async def find(self, selector: str, *, app: Optional[AppRef] = None) -> list[Element]: ...
    async def find_one(self, selector: str, *, app: Optional[AppRef] = None) -> Element: ...
    async def find_first(self, selector: str, *, app: Optional[AppRef] = None) -> Optional[Element]: ...
    async def find_best(self, query: str, *, app: Optional[AppRef] = None,
                        limit: int = 10) -> list[Tuple[Element, float]]: ...
    async def element_at(self, x: Union[float, PointLike], y: Optional[float] = None) -> Element: ...
    async def focused_element(self) -> Element: ...
    async def press(self, element: Union[Element, str], action: Optional[str] = None) -> None: ...
    async def set_value(self, element: Union[Element, str], value: str) -> None: ...
    async def focus(self, element: Union[Element, str]) -> None: ...
    async def observe(self, *, app: Optional[AppRef] = None,
                      profile: Literal["minimal", "balanced", "full"] = "balanced",
                      ocr: Literal["off", "auto", "always"] = "auto", screenshot: bool = False,
                      stabilize: bool = False,
                      options: Optional[Mapping[str, Any]] = None) -> Observation:
        """``options`` patches any other observe option, e.g. ``{"max_windows": 3}``."""
    async def click_mark(self, index: int) -> None:
        """Click mark ``index`` of the most recent observation (``observe()``, an observer
        turn, or a ``step`` that observed)."""
    # settle, wait, step (all stop on ``cancel`` -> CancelledError, and on Ctrl-C)
    async def settle(self, options: Optional[Mapping[str, Any]] = None, *,
                     cancel: Optional[CancelToken] = None, quiet_ms: float = ...,
                     min_wait_ms: float = ..., max_wait_ms: float = ..., reaction_window_ms: float = ...,
                     region: Union[RectLike, None] = ..., crop_capture: bool = ...,
                     capture: Mapping[str, Any] = ..., poll_ms: float = ...,
                     masks: Sequence[RectLike] = ..., ignore_area: float = ...,
                     noise: bool = ...) -> SettleReport:
        """Wait until the screen has been quiet for ``quiet_ms`` (100), at most ``max_wait_ms``
        (3000; running out is ``"outcome": "timeout"``, not an error). ``.screenshot`` is the
        settled screen. Unknown options raise ``InvalidArgumentError``."""
    async def act_and_settle(self, actions: Actions, options: Optional[Mapping[str, Any]] = None, *,
                             cancel: Optional[CancelToken] = None, quiet_ms: float = ...,
                             min_wait_ms: float = ..., max_wait_ms: float = ...,
                             reaction_window_ms: float = ..., region: Union[RectLike, None] = ...,
                             crop_capture: bool = ..., capture: Mapping[str, Any] = ...,
                             poll_ms: float = ..., masks: Sequence[RectLike] = ...,
                             ignore_area: float = ..., noise: bool = ...) -> SettleReport:
        """Perform ``actions`` then settle: ``{"effect": "no_change" | "settled" |
        "unsettled", "performed", "action_ms", "elapsed_ms", "settle"}``."""
    async def wait_for(self, condition: Mapping[str, Any], *, timeout: Optional[float] = None,
                       poll: Optional[float] = None, options: Optional[Mapping[str, Any]] = None,
                       cancel: Optional[CancelToken] = None) -> WaitReport:
        """Wait for a condition dict (``{"type": "element" | "window" | "app" | "text" |
        "screen_change" | "focus_change" | "delay", ...}``). ``timeout`` (seconds, default 5)
        raises ``TimedOutError`` when it passes; ``poll`` is a fixed interval in seconds."""
    async def wait_for_element(self, selector: Union[str, Element],
                               state: Literal["exists", "gone", "enabled", "disabled", "focused", "value"] = "exists",
                               *, value: Optional[TextMatch] = None, timeout: Optional[float] = None,
                               poll: Optional[float] = None,
                               cancel: Optional[CancelToken] = None) -> WaitReport: ...
    async def wait_for_text(self, text: TextMatch, *, region: Optional[RectLike] = None,
                            gone: bool = False, exact: bool = False,
                            min_confidence: Optional[float] = None, timeout: Optional[float] = None,
                            poll: Optional[float] = None,
                            cancel: Optional[CancelToken] = None) -> WaitReport: ...
    async def wait_for_window(self, title: Optional[TextMatch] = None, *, app: Optional[str] = None,
                              state: Literal["exists", "gone", "frontmost"] = "exists",
                              exact: bool = False, timeout: Optional[float] = None,
                              poll: Optional[float] = None,
                              cancel: Optional[CancelToken] = None) -> WaitReport: ...
    async def subscribe(self, topics: Union[Topic, Sequence[Topic]], *, interval: Optional[float] = None,
                        capture: Optional[Mapping[str, Any]] = None,
                        transport: Optional[Literal["auto", "inline", "shm", "none"]] = None) -> Subscription:
        """Daemon events (``UnsupportedError`` unless connected to a daemon). ``interval`` is
        the poll interval in seconds."""
    # apps and windows
    async def apps(self) -> list[dict[str, Any]]: ...
    async def frontmost_app(self) -> dict[str, Any]: ...
    async def windows(self, app: Optional[AppRef] = None) -> list[dict[str, Any]]: ...
    async def launch(self, app: str) -> int: ...
    async def activate(self, app: AppRef) -> None: ...
    async def quit(self, app: AppRef) -> None: ...
    async def hide(self, app: AppRef) -> None: ...
    async def unhide(self, app: AppRef) -> None: ...
    async def focus_window(self, window: int) -> None: ...
    async def open(self, target: str) -> None: ...
    # OCR
    async def ocr(self, region: Optional[RectLike] = None) -> list[dict[str, Any]]: ...
    async def find_text(self, text: str, *, region: Optional[RectLike] = None, exact: bool = False,
                        case_sensitive: bool = False) -> list[dict[str, Any]]: ...
    # misc
    async def permissions(self) -> dict[str, Optional[bool]]: ...
