"""Turning a failed import of the native extension into an actionable message."""

from __future__ import annotations

import platform
import sys
from typing import Optional, Tuple

#: The system backend links ScreenCaptureKit, which first shipped in macOS 12.3.
MIN_MACOS: Tuple[int, int] = (12, 3)


def explain_import_error(error: ImportError, *, system: Optional[str] = None,
                         mac_version: Optional[str] = None) -> ImportError:
    """Return a clearer ``ImportError`` when the cause is a macOS older than 12.3 (where the
    dynamic loader reports a missing ScreenCaptureKit library); otherwise return ``error``."""
    system = sys.platform if system is None else system
    if system != "darwin":
        return error
    version = platform.mac_ver()[0] if mac_version is None else mac_version
    try:
        parts = tuple(int(p) for p in version.split(".")[:2])
    except ValueError:
        return error
    if not parts or (parts + (0,))[:2] >= MIN_MACOS:
        return error
    needed = ".".join(map(str, MIN_MACOS))
    return ImportError(
        f"computer-use needs macOS {needed} or later (this is macOS {version}): "
        f"its screen capture is built on ScreenCaptureKit. Original error: {error}"
    )
