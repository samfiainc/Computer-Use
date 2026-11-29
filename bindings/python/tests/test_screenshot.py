from __future__ import annotations

import base64
import gc
import io

import pytest

import computer_use as cu

np = pytest.importorskip("numpy")


@pytest.fixture
def shot(computer):
    return computer.screenshot()


def expected_rgba(x: int, y: int):
    # MockComputer::test_pattern stores BGRA = (x % 256, y % 256, (x + y) % 256, 255).
    return ((x + y) % 256, y % 256, x % 256, 255)


def test_metadata(shot):
    assert shot.size == (2560, 1600) == (shot.width, shot.height)
    assert shot.stride == 2560 * 4
    assert shot.format == "bgra"
    assert shot.bounds == (0.0, 0.0, 1280.0, 800.0)
    assert shot.scale == 2.0
    assert shot.sequence >= 1
    assert shot.captured_at > 1.6e9
    assert "2560x1600" in repr(shot)


def test_sequence_increases(computer):
    assert computer.screenshot().sequence < computer.screenshot().sequence


def test_pixel_and_coordinate_mapping(shot):
    assert shot.pixel(5, 7) == expected_rgba(5, 7)
    assert shot.pixel_to_point(200, 100) == (100.0, 50.0)
    assert shot.point_to_pixel(100, 50) == (200.0, 100.0)
    with pytest.raises(cu.InvalidArgumentError):
        shot.pixel(2560, 0)


def test_png_round_trip(shot):
    data = shot.png()
    assert data[:8] == b"\x89PNG\r\n\x1a\n"
    PIL = pytest.importorskip("PIL.Image")
    image = PIL.open(io.BytesIO(data))
    assert image.size == (2560, 1600)
    assert image.convert("RGBA").getpixel((300, 17))[:3] == expected_rgba(300, 17)[:3]
    assert shot.png("none")[:4] == b"\x89PNG"
    assert shot.png(3)[:4] == b"\x89PNG"
    with pytest.raises(cu.InvalidArgumentError):
        shot.png("bogus")


def test_other_encodings(shot):
    assert shot.jpeg(60)[:2] == b"\xff\xd8"
    assert shot.encode("qoi")[:4] == b"qoif"
    assert shot.encode("webp")[8:12] == b"WEBP"
    small = shot.encode("png", max_dimension=640)
    PIL = pytest.importorskip("PIL.Image")
    assert PIL.open(io.BytesIO(small)).size == (640, 400)
    with pytest.raises(cu.InvalidArgumentError):
        shot.encode("gif")


def test_base64_and_data_url(shot):
    b64 = shot.base64("jpeg", quality=50)
    assert base64.b64decode(b64)[:2] == b"\xff\xd8"
    url = shot.data_url()
    assert url.startswith("data:image/png;base64,")


def test_save(shot, tmp_path):
    shot.save(tmp_path / "a.png")
    shot.save(str(tmp_path / "b.jpg"))
    shot.save(tmp_path / "c.bin", "qoi")
    assert (tmp_path / "a.png").read_bytes()[:4] == b"\x89PNG"
    assert (tmp_path / "b.jpg").read_bytes()[:2] == b"\xff\xd8"
    assert (tmp_path / "c.bin").read_bytes()[:4] == b"qoif"


def test_resize_fit_crop(shot):
    r = shot.resize(320, 200)
    assert r.size == (320, 200) and r.bounds == shot.bounds
    f = shot.fit(points=True)
    assert f.size == (1280, 800) and f.scale == 1.0
    assert shot.fit(max_dimension=1000).size == (1000, 625)
    assert shot.fit(max_pixels=10_000).width * shot.fit(max_pixels=10_000).height <= 10_000
    assert shot.fit(max_dimension=10_000).size == shot.size  # never enlarges
    c = shot.crop(10, 20, 30, 40)
    assert c.size == (60, 80) and c.bounds == (10.0, 20.0, 30.0, 40.0)
    assert c.pixel(0, 0) == expected_rgba(20, 40)
    with pytest.raises(cu.InvalidArgumentError):
        shot.crop(5000, 5000, 10, 10)
    assert cu.fit_size(2560, 1600, max_dimension=1280) == (1280, 800)


def test_bytes_copies(shot):
    raw = shot.tobytes()
    assert len(raw) == 2560 * 1600 * 4
    assert tuple(raw[4:8]) == (1, 0, 1, 255)  # BGRA of pixel (1, 0)
    rgba = shot.rgba()
    assert tuple(rgba[4 * 3 : 4 * 4]) == expected_rgba(3, 0)


# ----- buffer protocol --------------------------------------------------------------------


def test_memoryview_is_3d_readonly(shot):
    m = memoryview(shot)
    assert m.shape == (1600, 2560, 4)
    assert m.strides == (2560 * 4, 4, 1)
    assert m.readonly and m.format == "B" and m.itemsize == 1
    assert m.nbytes == 2560 * 1600 * 4
    assert [m[7, 5, i] for i in range(4)] == [5, 7, 12, 255]
    with pytest.raises(TypeError):
        m[0, 0, 0] = 1


def test_flat_buffer(shot):
    assert len(bytes(shot)) == 2560 * 1600 * 4


def test_numpy_zero_copy(shot):
    a = np.asarray(shot)
    b = np.asarray(shot)
    assert a.shape == (1600, 2560, 4) and a.dtype == np.uint8
    assert np.shares_memory(a, b)
    assert not a.flags.writeable
    assert a[7, 5].tolist() == [5, 7, 12, 255]
    with pytest.raises(ValueError):
        a[0, 0, 0] = 1


def test_numpy_view_outlives_screenshot(computer):
    a = np.asarray(computer.screenshot())
    gc.collect()
    assert a[3, 2].tolist() == [2, 3, 5, 255]


def test_to_numpy_orders(shot):
    native = shot.to_numpy()
    assert np.shares_memory(native, np.asarray(shot))
    rgb = shot.to_numpy("rgb")
    assert rgb.shape == (1600, 2560, 3)
    assert np.shares_memory(rgb, native)  # reversed-stride view, no copy
    assert rgb[7, 5].tolist() == list(expected_rgba(5, 7)[:3])
    assert shot.to_numpy("rgba")[7, 5].tolist() == list(expected_rgba(5, 7))
    assert shot.to_numpy("bgr")[7, 5].tolist() == [5, 7, 12]
    assert shot.to_numpy("bgra") is not None
    with pytest.raises(ValueError):
        shot.to_numpy("hsv")


def test_to_pil(shot):
    pytest.importorskip("PIL")
    image = shot.to_pil()
    assert image.mode == "RGBA" and image.size == (2560, 1600)
    assert image.getpixel((5, 7)) == expected_rgba(5, 7)


def test_padded_rows(computer):
    # 3x2 pixels, rows padded to 16 bytes; pixel (x, y) = BGRA (x, y, 9, 255), padding 0xEE.
    w, h, stride = 3, 2, 16
    data = bytearray(b"\xee" * stride * h)
    for y in range(h):
        for x in range(w):
            data[y * stride + x * 4 : y * stride + x * 4 + 4] = bytes((x, y, 9, 255))
    computer.mock_controls.set_screen_pixels(bytes(data), w, h, stride=stride)
    shot = computer.screenshot()
    assert shot.stride == 16 and shot.size == (3, 2)
    m = memoryview(shot)
    assert m.shape == (2, 3, 4) and m.strides == (16, 4, 1)
    assert not m.c_contiguous
    assert [m[1, 2, i] for i in range(4)] == [2, 1, 9, 255]
    a = np.asarray(shot)
    assert a[1, 2].tolist() == [2, 1, 9, 255]
    assert np.ascontiguousarray(a).tobytes() == shot.tobytes()
    assert len(shot.tobytes()) == w * h * 4
    assert bytes(shot) == shot.tobytes()  # bytes() asks for the logical (strided) view
    assert shot.pixel(2, 1) == (9, 1, 2, 255)
    assert shot.png()[:4] == b"\x89PNG"
    pytest.importorskip("PIL")
    # Pillow takes a flat (PyBUF_SIMPLE) view: the raw rows, decoded with the stride.
    assert shot.to_pil().getpixel((2, 1)) == (9, 1, 2, 255)


def test_rgba_frames(computer):
    computer.mock_controls.set_screen_pixels(bytes([10, 20, 30, 255] * 4), 2, 2, format="rgba")
    shot = computer.screenshot()
    assert shot.format == "rgba"
    assert shot.pixel(1, 1) == (10, 20, 30, 255)
    assert shot.to_numpy("rgb")[0, 0].tolist() == [10, 20, 30]
    assert shot.to_numpy("bgra")[0, 0].tolist() == [30, 20, 10, 255]
    with pytest.raises(cu.InvalidArgumentError):
        computer.mock_controls.set_screen_pixels(b"123", 2, 2)
