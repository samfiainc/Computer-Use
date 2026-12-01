"""Exceptions raised by :mod:`computer_use`.

Every error from the native toolkit is a :class:`ComputerUseError`. Each subclass also derives
from the closest built-in exception, so generic handlers keep working::

    try:
        computer.tree()
    except PermissionError:          # also catches PermissionDeniedError
        ...

``code`` is the toolkit's stable machine-readable error code (the same string the daemon and
FFI layers use).
"""

from __future__ import annotations

__all__ = [
    "ComputerUseError",
    "PermissionDeniedError",
    "NotFoundError",
    "StaleElementError",
    "TimedOutError",
    "UnsupportedError",
    "InvalidArgumentError",
    "BlockedError",
    "CancelledError",
    "PlatformError",
    "ComputerUseIOError",
    "InternalError",
]


class ComputerUseError(Exception):
    """Base class of every error raised by the toolkit.

    Attributes:
        message: Human-readable description.
        code: Stable machine-readable code, e.g. ``"not_found"``.
    """

    code: str = "other"

    def __init__(self, message: str = "") -> None:
        super().__init__(message)
        self.message = message


class PermissionDeniedError(ComputerUseError, PermissionError):
    """A macOS privacy permission is missing.

    Attributes:
        permission: ``"accessibility"``, ``"screen_recording"``, ``"input_monitoring"`` or
            ``"automation"``. Grant it in System Settings > Privacy & Security.
    """

    code = "permission_denied"
    permission: str = ""


class NotFoundError(ComputerUseError, LookupError):
    """No app, window, element, display or text matched."""

    code = "not_found"


class StaleElementError(ComputerUseError, LookupError):
    """An element handle no longer refers to a live UI element; query the tree again."""

    code = "stale_element"


class TimedOutError(ComputerUseError, TimeoutError):
    """An operation did not finish in time.

    Attributes:
        seconds: How long was waited.
    """

    code = "timeout"
    seconds: float = 0.0


class UnsupportedError(ComputerUseError, NotImplementedError):
    """The backend cannot do this (e.g. an unsupported system platform or no OCR engine)."""

    code = "unsupported"


class InvalidArgumentError(ComputerUseError, ValueError):
    """An argument was malformed: unknown key name, bad selector, empty region, ..."""

    code = "invalid_argument"


class BlockedError(ComputerUseError):
    """A safety policy refused the action."""

    code = "blocked"


class CancelledError(ComputerUseError):
    """The operation was cancelled (kill switch, client cancel, interrupt)."""

    code = "cancelled"


class PlatformError(ComputerUseError):
    """An operating-system call failed.

    Attributes:
        platform_code: The OS status code.
    """

    code = "platform"
    platform_code: int = 0


class ComputerUseIOError(ComputerUseError, OSError):
    """An I/O error, e.g. the daemon socket closed.

    Attributes:
        errno: The OS error number when the failure came from a system call, else ``None``.
    """

    code = "io"


class InternalError(ComputerUseError):
    """A bug in the toolkit: Rust code panicked while serving the call.

    The panic was contained: the interpreter keeps running and the objects involved stay
    usable (the failed call had no defined effect). Please report it with the message.
    """

    code = "panic"


def __getattr__(name: str) -> type:
    # ``PanicException`` is PyO3's own class for a panic in the binding glue itself (outside
    # the toolkit work that :class:`InternalError` covers). It derives from ``BaseException``,
    # so ``except Exception`` does not catch it. Resolved lazily to keep this module importable
    # without the native extension.
    if name == "PanicException":
        from ._native import PanicException

        return PanicException
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
