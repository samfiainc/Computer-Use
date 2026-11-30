"""Adversarial checks of the zero-copy pixel views: lifetimes, flags, leaks, odd geometries."""

from __future__ import annotations

import ctypes
import gc
import inspect
import sys

import pytest

import computer_use as cu

np = pytest.importorskip("numpy")

if sys.version_info >= (3, 12):
    F = inspect.BufferFlags
else:  # inspect.BufferFlags is 3.12+; these are CPython's PyBUF_* values (stable ABI).
    import enum

    class F(enum.IntFlag):
        SIMPLE = 0x0
        WRITABLE = 0x1
        FORMAT = 0x4
        ND = 0x8
        STRIDES = 0x10 | ND
        C_CONTIGUOUS = 0x20 | STRIDES
        F_CONTIGUOUS = 0x40 | STRIDES
        ANY_CONTIGUOUS = 0x80 | STRIDES
        INDIRECT = 0x100 | STRIDES
        CONTIG = ND | WRITABLE
        CONTIG_RO = ND
        STRIDED = STRIDES | WRITABLE
        STRIDED_RO = STRIDES
        RECORDS = STRIDES | WRITABLE | FORMAT
        RECORDS_RO = STRIDES | FORMAT
        FULL = INDIRECT | WRITABLE | FORMAT
        FULL_RO = INDIRECT | FORMAT


# Python exposes `obj.__buffer__(flags)` from 3.12 on (PEP 688); the abi3 wheel also runs on
# 3.11, where only the C-level checks (via ctypes) and memoryview/numpy can reach the buffer.
needs_dunder_buffer = pytest.mark.skipif(
    sys.version_info < (3, 12), reason="obj.__buffer__ is Python 3.12+"
)


def padded(computer, w=3, h=2, stride=16, short_last_row=False):
    """A frame whose rows carry padding (0xEE); pixel (x, y) = BGRA (x, y, 9, 255)."""
    data = bytearray(b"\xee" * stride * h)
    for y in range(h):
        for x in range(w):
            data[y * stride + x * 4 : y * stride + x * 4 + 4] = bytes((x, y, 9, 255))
    if short_last_row:
        del data[stride * (h - 1) + w * 4 :]
    computer.mock_controls.set_screen_pixels(bytes(data), w, h, stride=stride)
    return computer.screenshot()


def churn(computer):
    """Free what can be freed and recycle the allocator, so a dangling view would show."""
    gc.collect()
    junk = [computer.screenshot().resize(640, 400).tobytes() for _ in range(8)]
    del junk
    gc.collect()


DERIVED = {
    "capture": lambda s: s,
    "crop": lambda s: s.crop(10, 20, 300, 200),
    "resize": lambda s: s.resize(320, 200),
    "fit": lambda s: s.fit(max_dimension=500),
}


@pytest.mark.parametrize("kind", DERIVED)
def test_memoryview_outlives_its_screenshot(computer, kind):
    shot = DERIVED[kind](computer.screenshot())
    expected = shot.tobytes()
    shape = (shot.height, shot.width, 4)
    view = memoryview(shot)
    del shot
    churn(computer)
    assert view.shape == shape and view.strides == (shape[1] * 4, 4, 1)
    assert view.tobytes() == expected  # every byte, read through the exported pointer
    assert bytes(view.obj.tobytes()) == expected  # the exporter is alive and intact
    view.release()


@pytest.mark.parametrize("kind", DERIVED)
@pytest.mark.parametrize("order", ["native", "rgb", "rgba", "bgr", "bgra"])
def test_numpy_array_outlives_its_screenshot(computer, kind, order):
    shot = DERIVED[kind](computer.screenshot())
    array = shot.to_numpy(order)
    expected = array.copy()
    del shot
    churn(computer)
    assert np.array_equal(array, expected)
    # Chained views (a slice of a view of the buffer) keep the pixels alive too.
    tail = array[::2, 1::3]
    expected_tail = expected[::2, 1::3].copy()
    del array
    churn(computer)
    assert np.array_equal(tail, expected_tail)


@needs_dunder_buffer
def test_view_of_padded_frame_outlives_it(computer):
    shot = padded(computer)
    expected = shot.tobytes()
    view, flat = memoryview(shot), shot.__buffer__(F.SIMPLE)
    del shot
    churn(computer)
    assert view.tobytes() == expected
    assert len(flat) == 32  # raw rows, padding included
    assert bytes(flat)[12:16] == b"\xee" * 4 and bytes(flat)[16:20] == bytes((0, 1, 9, 255))


@needs_dunder_buffer
def test_each_view_holds_exactly_one_reference(computer):
    shot = computer.screenshot()
    base = sys.getrefcount(shot)
    views = [memoryview(shot) for _ in range(5)]
    assert sys.getrefcount(shot) == base + 5  # the exporter is pinned by every live view
    arrays = [np.asarray(shot) for _ in range(3)]
    assert sys.getrefcount(shot) == base + 8
    for v in views:
        v.release()
    del arrays
    gc.collect()
    assert sys.getrefcount(shot) == base
    for _ in range(20_000):  # nothing accumulates per view
        memoryview(shot).release()
        shot.__buffer__(F.SIMPLE).release()
    assert sys.getrefcount(shot) == base


@needs_dunder_buffer
def test_failed_requests_do_not_leak_references(computer):
    shot = padded(computer)
    base = sys.getrefcount(shot)
    for _ in range(1000):
        for flags in (F.WRITABLE, F.ND, F.C_CONTIGUOUS, F.F_CONTIGUOUS, F.ANY_CONTIGUOUS, F.FULL):
            with pytest.raises(BufferError):
                shot.__buffer__(flags)
    assert sys.getrefcount(shot) == base


WRITABLE = ["WRITABLE", "CONTIG", "STRIDED", "RECORDS", "FULL"]
READ_ONLY = ["SIMPLE", "FORMAT", "ND", "STRIDES", "C_CONTIGUOUS", "ANY_CONTIGUOUS", "INDIRECT",
             "CONTIG_RO", "STRIDED_RO", "RECORDS_RO", "FULL_RO"]


@needs_dunder_buffer
def test_flags_on_a_contiguous_frame(computer):
    shot = computer.screenshot()
    for name in WRITABLE:
        with pytest.raises(BufferError, match="read-only"):
            shot.__buffer__(getattr(F, name))
    for name in READ_ONLY:
        view = shot.__buffer__(getattr(F, name))
        assert view.readonly and view.itemsize == 1 and view.format == "B"
        assert view.nbytes == 2560 * 1600 * 4
        shaped = getattr(F, name) & F.ND
        assert view.shape == ((1600, 2560, 4) if shaped else (2560 * 1600 * 4,))
        assert view.c_contiguous
    # A (height, width, 4) array is not Fortran-contiguous; claiming so would let a consumer
    # walk it with the wrong strides.
    with pytest.raises(BufferError):
        shot.__buffer__(F.F_CONTIGUOUS)


@needs_dunder_buffer
def test_flags_on_a_padded_frame(computer):
    shot = padded(computer)
    for name in ["ND", "CONTIG_RO", "C_CONTIGUOUS", "F_CONTIGUOUS", "ANY_CONTIGUOUS"]:
        with pytest.raises(BufferError):
            shot.__buffer__(getattr(F, name))
    for name in ["STRIDES", "STRIDED_RO", "RECORDS_RO", "FULL_RO", "INDIRECT"]:
        view = shot.__buffer__(getattr(F, name))
        assert view.shape == (2, 3, 4) and view.strides == (16, 4, 1) and view.nbytes == 24
        assert not view.c_contiguous and not view.f_contiguous
        assert view.tobytes() == shot.tobytes()
    assert not np.asarray(shot).flags.c_contiguous
    assert np.ascontiguousarray(shot).tobytes() == shot.tobytes()
    assert np.asfortranarray(shot).tobytes() == shot.tobytes()


@needs_dunder_buffer
def test_padded_frame_whose_last_row_stops_after_its_pixels(computer):
    shot = padded(computer, short_last_row=True)  # 16 + 12 bytes
    assert shot.stride == 16
    assert memoryview(shot).tobytes() == shot.tobytes() == np.asarray(shot).tobytes()
    assert len(shot.__buffer__(F.SIMPLE)) == 28  # never past the end of the pixel data
    assert shot.pixel(2, 1) == (9, 1, 2, 255)
    assert shot.rgba()[-4:] == bytes((9, 1, 2, 255))
    pytest.importorskip("PIL")
    assert shot.to_pil().getpixel((2, 1)) == (9, 1, 2, 255)


@needs_dunder_buffer
def test_single_pixel_is_contiguous_both_ways(computer):
    computer.mock_controls.set_screen_pixels(bytes([1, 2, 3, 4]), 1, 1)
    shot = computer.screenshot()
    for flags in (F.C_CONTIGUOUS, F.F_CONTIGUOUS, F.ANY_CONTIGUOUS):
        assert shot.__buffer__(flags).tobytes() == bytes([1, 2, 3, 4])


@pytest.mark.parametrize("size", [(0, 0), (0, 5), (5, 0)])
@needs_dunder_buffer
def test_zero_size_frames(computer, size):
    computer.mock_controls.set_screen_size(*size)
    shot = computer.screenshot()
    assert shot.size == size
    view = memoryview(shot)
    assert view.shape == (size[1], size[0], 4) and view.nbytes == 0
    assert bytes(shot) == shot.tobytes() == shot.rgba() == b""
    assert np.asarray(shot).shape == (size[1], size[0], 4)
    assert shot.to_numpy("rgb").size == 0
    for flags in (F.SIMPLE, F.C_CONTIGUOUS, F.F_CONTIGUOUS, F.ANY_CONTIGUOUS):
        assert len(shot.__buffer__(flags).tobytes()) == 0
    with pytest.raises(cu.InvalidArgumentError):
        shot.png()
    with pytest.raises(cu.InvalidArgumentError):
        shot.pixel(0, 0)


def test_zero_size_padded_frame(computer):
    computer.mock_controls.set_screen_pixels(b"\xee" * 32, 0, 2, stride=16)
    shot = computer.screenshot()
    assert memoryview(shot).nbytes == 0 and shot.tobytes() == b""


class _PyBuffer(ctypes.Structure):
    _fields_ = [("buf", ctypes.c_void_p), ("obj", ctypes.c_void_p), ("len", ctypes.c_ssize_t),
                ("itemsize", ctypes.c_ssize_t), ("readonly", ctypes.c_int), ("ndim", ctypes.c_int),
                ("format", ctypes.c_char_p), ("shape", ctypes.POINTER(ctypes.c_ssize_t)),
                ("strides", ctypes.POINTER(ctypes.c_ssize_t)),
                ("suboffsets", ctypes.POINTER(ctypes.c_ssize_t)), ("internal", ctypes.c_void_p)]


def _get_buffer(obj, flags):
    api = ctypes.pythonapi
    api.PyObject_GetBuffer.argtypes = [ctypes.py_object, ctypes.POINTER(_PyBuffer), ctypes.c_int]
    api.PyObject_GetBuffer.restype = ctypes.c_int
    api.PyBuffer_Release.argtypes = [ctypes.POINTER(_PyBuffer)]
    api.PyBuffer_Release.restype = None
    view = _PyBuffer()
    view.obj = 0xDEAD0000  # garbage a consumer might leave in an uninitialised struct
    view.suboffsets = ctypes.cast(0xDEAD0000, ctypes.POINTER(ctypes.c_ssize_t))
    view.internal = 0xDEAD0000
    try:  # ctypes.pythonapi re-raises the pending exception of a failed call
        return api.PyObject_GetBuffer(obj, ctypes.byref(view), int(flags)), view
    except BufferError:
        return -1, view


def test_raw_view_fields(computer):
    """The C-level Py_buffer, as a C consumer sees it."""
    shot = padded(computer)
    base = sys.getrefcount(shot)
    rc, view = _get_buffer(shot, F.FULL_RO)
    assert rc == 0
    assert view.obj == id(shot) and sys.getrefcount(shot) == base + 1
    assert (view.len, view.itemsize, view.readonly, view.ndim, view.format) == (24, 1, 1, 3, b"B")
    assert list(view.shape[0:3]) == [2, 3, 4] and list(view.strides[0:3]) == [16, 4, 1]
    assert not view.suboffsets and view.internal is None
    # shape / strides point into the exporter, so they stay valid while the view pins it.
    held = ctypes.cast(view.shape, ctypes.c_void_p).value
    del shot
    churn(computer)
    assert ctypes.cast(view.shape, ctypes.c_void_p).value == held
    assert list(view.shape[0:3]) == [2, 3, 4] and list(view.strides[0:3]) == [16, 4, 1]
    assert ctypes.string_at(view.buf + 16 + 8, 4) == bytes((2, 1, 9, 255))
    shot = ctypes.cast(view.obj, ctypes.py_object).value
    ctypes.pythonapi.PyBuffer_Release(ctypes.byref(view))
    assert view.obj is None and sys.getrefcount(shot) == base

    rc, view = _get_buffer(shot, F.SIMPLE)
    assert rc == 0 and (view.len, view.ndim) == (32, 1)
    assert not view.shape and not view.strides and view.format is None
    ctypes.pythonapi.PyBuffer_Release(ctypes.byref(view))
    assert sys.getrefcount(shot) == base


def test_failed_request_nulls_view_obj(computer):
    shot = computer.screenshot()
    base = sys.getrefcount(shot)
    rc, view = _get_buffer(shot, F.WRITABLE)
    assert rc == -1
    # The protocol requires obj == NULL after a failure, so that a (redundant but legal)
    # PyBuffer_Release on the failed view is a no-op rather than a decref of garbage.
    assert view.obj is None
    ctypes.pythonapi.PyBuffer_Release(ctypes.byref(view))
    assert sys.getrefcount(shot) == base
