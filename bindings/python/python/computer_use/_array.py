"""NumPy / Pillow glue for :class:`computer_use.Screenshot` (imported lazily)."""

from __future__ import annotations

from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from ._native import Screenshot

# Channel indices into native BGRA / RGBA pixels for each requested order.
_ORDERS = {
    "bgra": {"bgra": None, "rgba": [2, 1, 0, 3], "rgb": slice(2, None, -1), "bgr": slice(0, 3)},
    "rgba": {"rgba": None, "bgra": [2, 1, 0, 3], "bgr": slice(2, None, -1), "rgb": slice(0, 3)},
}


def to_numpy(shot: Screenshot, order: str = "native") -> Any:
    try:
        import numpy as np
    except ImportError as e:  # pragma: no cover - exercised only without numpy
        raise ImportError("Screenshot.to_numpy() needs numpy: pip install numpy") from e
    array = np.asarray(shot)  # zero-copy (height, width, 4) view through the buffer protocol
    if order == "native":
        return array
    try:
        index = _ORDERS[shot.format][order]
    except KeyError:
        raise ValueError(f"unknown order {order!r} (native, rgb, rgba, bgr, bgra)") from None
    return array if index is None else array[..., index]


def to_pil(shot: Screenshot) -> Any:
    try:
        from PIL import Image
    except ImportError as e:  # pragma: no cover - exercised only without Pillow
        raise ImportError("Screenshot.to_pil() needs Pillow: pip install pillow") from e
    raw = "BGRA" if shot.format == "bgra" else "RGBA"
    # A flat buffer request yields the raw rows (stride included), decoded in one pass.
    return Image.frombuffer("RGBA", shot.size, shot, "raw", raw, shot.stride, 1)
