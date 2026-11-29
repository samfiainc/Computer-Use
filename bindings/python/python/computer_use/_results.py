"""Result objects of the blocking helpers (settle, wait-for, step, observer turns, events).

Each one *is* a plain ``dict`` holding the toolkit's JSON report unchanged — so it can be
logged, compared and ``json.dumps``-ed as is — with two additions: the report's keys can also
be read as attributes (``report.outcome``), and the Python objects that do not fit in JSON hang
off it as attributes: ``screenshot`` (the frame the call captured, if any) and ``observation``.
"""

from __future__ import annotations

from typing import TYPE_CHECKING, Any, Dict, List, Optional

if TYPE_CHECKING:
    from ._native import Observation, Screenshot

__all__ = ["Report", "SettleReport", "WaitReport", "StepResult", "Turn", "Event"]


class Report(Dict[str, Any]):
    """A JSON report (a ``dict``) whose keys are also attributes.

    Attributes:
        screenshot: The frame captured by the call, or ``None``.
        observation: The :class:`~computer_use.Observation` made by the call, or ``None``.
    """

    screenshot: Optional["Screenshot"]
    observation: Optional["Observation"]

    def __init__(self, *args: Any, **kwargs: Any) -> None:
        super().__init__(*args, **kwargs)
        self.screenshot = None
        self.observation = None

    def __getattr__(self, name: str) -> Any:
        # Only reached when normal attribute lookup fails: fall back to the report's keys.
        if not name.startswith("_"):
            try:
                return self[name]
            except KeyError:
                pass
        raise AttributeError(f"{type(self).__name__!r} report has no key or attribute {name!r}")

    @property
    def report(self) -> Dict[str, Any]:
        """The report as a new plain ``dict`` (without the attached objects)."""
        return dict(self)

    def __repr__(self) -> str:
        extras = "".join(f", {name}={value!r}" for name in ("screenshot", "observation")
                         if (value := self.__dict__.get(name)) is not None)
        return f"{type(self).__name__}({dict.__repr__(self)}{extras})"


class SettleReport(Report):
    """What ``Computer.settle()`` / ``Computer.act_and_settle()`` return.

    ``settle()``: ``{"outcome": "stable" | "timeout", "elapsed_ms", "changed", "net_changed",
    "changed_bounds", "changed_rects", "changed_fraction", "noise_rects", "samples", ...}``.
    ``act_and_settle()``: ``{"effect": "no_change" | "settled" | "unsettled", "performed",
    "action_ms", "elapsed_ms", "settle": {...}}``. ``screenshot`` is the settled screen.
    """

    if TYPE_CHECKING:
        outcome: str
        effect: str
        performed: int
        elapsed_ms: float
        changed: bool
        net_changed: bool
        settle: Optional[Dict[str, Any]]


class WaitReport(Report):
    """What ``Computer.wait_for()`` returns: ``{"elapsed_ms", "polls", "value"}``, where
    ``value`` is the matched element / window / app / text region as a dict, the changed
    rectangles for a screen change, the newly focused element for a focus change, and ``None``
    for ``gone`` states and delays."""

    if TYPE_CHECKING:
        elapsed_ms: float
        polls: int
        value: Any


class StepResult(Report):
    """What ``Computer.step()`` returns: ``{"performed", "effect", "settle", "waited",
    "observation"}`` (the last three ``None`` when that stage was skipped; ``["observation"]``
    is the turn summary dict). ``.observation`` is the :class:`~computer_use.Observation`
    object and ``.screenshot`` the settled screen, when there are any."""

    if TYPE_CHECKING:
        performed: int
        effect: str
        settle: Optional[Dict[str, Any]]
        waited: Optional[Dict[str, Any]]


class Turn(Report):
    """One turn of an ``Observer``: ``{"text", "tokens", "full", "turn", "marks", "delta"}``.

    ``text`` is the full observation on the first turn (or when a delta would not be smaller),
    otherwise only what changed; ``marks`` lists the mark numbers on screen; ``delta`` is
    ``None`` on a first turn. ``.observation`` is the :class:`~computer_use.Observation`
    (``turn.observation.click(3)``), ``.screenshot`` its frame when the observer captures one.
    """

    if TYPE_CHECKING:
        text: str
        tokens: int
        full: bool
        turn: int
        marks: List[int]
        delta: Optional[Dict[str, Any]]

    def __str__(self) -> str:
        return str(self.get("text", ""))


class Event(Report):
    """One daemon notification: ``{"seq", "event", "data"}``, e.g. ``{"seq": 3, "event":
    "focus_changed", "data": {"app": {...}}}``. A gap in ``seq`` means the daemon dropped
    events. ``.screenshot`` holds the pixels of a ``frame`` event when its transport delivers
    them."""

    if TYPE_CHECKING:
        seq: int
        event: str
        data: Any
