"""Facts about the installed package that packaging mistakes would break."""

from __future__ import annotations

import importlib.metadata
import importlib.resources

import computer_use as cu
from computer_use import _compat, _native


def test_version_matches_the_distribution_metadata():
    assert cu.__version__ == _native.__version__ == importlib.metadata.version("computer-use")


def test_typing_marker_and_stubs_ship_with_the_package():
    files = importlib.resources.files("computer_use")
    assert files.joinpath("py.typed").is_file()
    stub = files.joinpath("_native.pyi").read_text()
    for name in ("class Computer", "class Screenshot", "def canonical_events", "class PanicException"):
        assert name in stub


def test_everything_exported_exists():
    for name in cu.__all__:
        assert getattr(cu, name) is not None
    # Every public class and function of the extension is re-exported or deliberately private.
    public = {n for n in dir(_native) if not n.startswith("_")}
    assert public - set(cu.__all__) == {"PanicException"}


def test_stub_covers_every_public_native_method():
    stub = importlib.resources.files("computer_use").joinpath("_native.pyi").read_text()
    missing = []
    for cls in (cu.Computer, cu.Screenshot, cu.Tree, cu.Element, cu.Observation, cu.ToolExecutor,
                cu.Mock, cu.MockDaemon):
        body = stub.split(f"class {cls.__name__}")[1].split("\nclass ")[0]
        for name in dir(cls):
            if name.startswith("_"):
                continue
            if f"def {name}(" not in body:
                missing.append(f"{cls.__name__}.{name}")
    assert missing == []


def test_old_macos_import_failure_is_explained():
    loader_error = ImportError("dlopen(...): Library not loaded: .../ScreenCaptureKit")
    explained = _compat.explain_import_error(loader_error, system="darwin", mac_version="12.2.1")
    assert explained is not loader_error
    assert "macOS 12.3 or later" in str(explained) and "12.2.1" in str(explained)
    assert "ScreenCaptureKit" in str(explained)
    for version in ("11.7", "10.15.7", "12.0"):
        assert _compat.explain_import_error(loader_error, system="darwin", mac_version=version) \
            is not loader_error
    # Anything else is passed through untouched.
    for system, version in (("darwin", "12.3"), ("darwin", "12.3.1"), ("darwin", "15.1"),
                            ("darwin", "26.0"), ("darwin", ""), ("darwin", "weird"),
                            ("linux", "11.0")):
        assert _compat.explain_import_error(loader_error, system=system, mac_version=version) \
            is loader_error
