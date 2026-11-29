"""Replay the cross-language conformance vectors through the public Python API.

The vectors (`crates/cu-ffi/conformance/vectors.json`, format in the README next to it) are
shared with the Rust reference, the C ABI and the Node binding: every runner must produce the
same mock event sequences and the same outputs. Nothing here touches the real machine; every
case runs on a fresh `Computer.mock()`.

The file is found relative to the repository, or through `CU_CONFORMANCE_VECTORS` when the
suite runs against an installed wheel / sdist outside the checkout
(`scripts/verify-artifacts.sh` sets it). Without either, the module is skipped.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
from typing import Any, Callable, Dict, Optional

import pytest

import computer_use as cu

ENV = "CU_CONFORMANCE_VECTORS"
KNOWN_VERSIONS = {1}


def _vectors_path() -> Optional[Path]:
    override = os.environ.get(ENV)
    if override:
        path = Path(override)
        if not path.is_file():  # asked for explicitly: a wrong path must not pass as a skip
            raise FileNotFoundError(f"{ENV}={override} does not exist")
        return path
    here = Path(__file__).resolve()
    for parent in here.parents:
        candidate = parent / "crates" / "cu-ffi" / "conformance" / "vectors.json"
        if candidate.is_file():
            return candidate
    return None


PATH = _vectors_path()
if PATH is None:
    pytest.skip(
        f"conformance vectors not found (not inside the repository); set {ENV} to "
        "crates/cu-ffi/conformance/vectors.json to run them",
        allow_module_level=True,
    )
DOC = json.loads(PATH.read_text(encoding="utf-8"))
CASES = DOC.get("cases", []) if DOC.get("version") in KNOWN_VERSIONS else []


def same(a: Any, b: Any) -> bool:
    """JSON equality with numbers compared by value (`1` equals `1.0`); bools are not numbers."""
    if isinstance(a, bool) or isinstance(b, bool):
        return isinstance(a, bool) and isinstance(b, bool) and a == b
    if isinstance(a, (int, float)) and isinstance(b, (int, float)):
        return a == b
    if isinstance(a, dict) and isinstance(b, dict):
        return a.keys() == b.keys() and all(same(v, b[k]) for k, v in a.items())
    if isinstance(a, (list, tuple)) and isinstance(b, (list, tuple)):
        return len(a) == len(b) and all(same(x, y) for x, y in zip(a, b))
    return type(a) is type(b) and a == b


def _xy(point: Dict[str, float]) -> tuple:
    return (point["x"], point["y"])


STEP_KEYWORDS = {"actions", "settle", "wait_for", "wait", "observe"}


class Case:
    """The state one case's steps share: a fresh mock, and what earlier steps left behind."""

    def __init__(self) -> None:
        self.computer = cu.Computer.mock()
        self.mock = self.computer.mock_controls
        self.observer: Optional[cu.Observer] = None
        self.last: Optional[cu.Observation] = None
        self.frames: Dict[str, cu.Screenshot] = {}

    def run(self, step: Dict[str, Any]) -> Any:
        op = step["op"]
        handler: Optional[Callable[[Dict[str, Any]], Any]] = getattr(self, f"op_{op}", None)
        if handler is None:
            pytest.fail(f"unknown op {op!r}: this runner must be taught every operation")
        return handler(step)

    def need_observer(self) -> cu.Observer:
        if self.observer is None:
            raise cu.InvalidArgumentError("no observer")
        return self.observer

    def frame(self, step: Dict[str, Any], key: str) -> cu.Screenshot:
        try:
            return self.frames[step[key]]
        except KeyError:
            raise cu.InvalidArgumentError(f"no frame named {step.get(key)!r}") from None

    # ----- input primitives: the typed methods ------------------------------------------------

    def op_click(self, s):
        self.computer.click(s.get("x", 0), s.get("y", 0), button=s.get("button", "left"),
                            clicks=s.get("count", 1), modifiers=s.get("modifiers"))

    def op_mouse_move(self, s):
        self.computer.move(s.get("x", 0), s.get("y", 0))

    def op_scroll(self, s):
        at = s.get("at")
        self.computer.scroll(dy=s.get("dy", 0), dx=s.get("dx", 0), at=None if at is None else _xy(at))

    def op_drag(self, s):
        self.computer.drag_path([_xy(p) for p in s["path"]], button=s.get("button", "left"),
                                duration=s.get("duration_ms", 0) / 1000)

    def op_type_text(self, s):
        self.computer.type(s["text"])

    def op_key(self, s):
        self.computer.key(s["chord"])

    def op_key_down(self, s):
        self.computer.key_down(s["key"], modifiers=s.get("modifiers"))

    def op_key_up(self, s):
        self.computer.key_up(s["key"], modifiers=s.get("modifiers"))

    def op_release_all(self, s):
        self.computer.release_all()

    def op_perform(self, s):
        self.computer.perform(s["action"])

    def op_batch(self, s):
        stop = s.get("stop_on_error", True)
        steps, completed, failed = [], 0, False
        for action in s["actions"]:
            if stop and failed:
                steps.append({"status": "skipped"})
                continue
            try:
                self.computer.perform(action)
            except cu.ComputerUseError as error:
                failed = True
                steps.append({"status": "error", "code": error.code})
            else:
                completed += 1
                steps.append({"status": "ok"})
        return {"completed": completed, "steps": steps}

    # ----- the mock ---------------------------------------------------------------------------

    def op_take_events(self, s):
        return self.mock.canonical_events(take=True)

    def op_clear_events(self, s):
        self.mock.clear_events()

    def op_event_count(self, s):
        return len(self.mock.events())

    def op_release_all_count(self, s):
        return self.mock.release_all_count()

    def op_set_trusted(self, s):
        self.mock.set_trusted(s.get("trusted", True))

    def op_set_tree(self, s):
        self.mock.set_tree(s["tree"])

    def op_set_text(self, s):
        self.mock.set_text(s["regions"])

    # ----- looking ----------------------------------------------------------------------------

    def op_query(self, s):
        return [{"role": e.role, "label": e.label, "id": e.id} for e in self.computer.find(s["selector"])]

    def op_observe(self, s):
        observation = self.computer.observe(options=s.get("options"))
        render = s.get("render")
        text = observation.text() if render is None else observation.text(options=render)
        self.last = observation
        return {"text": text, "marks": [m["index"] for m in observation.marks]}

    def op_click_mark(self, s):
        self.computer.click_mark(s["index"])

    def op_observer_new(self, s):
        self.observer = self.computer.observer(s.get("options"))

    def op_observer_observe(self, s):
        turn = self.need_observer().observe(s.get("render"))
        self.last = turn.observation
        return dict(turn)

    def op_observer_reset(self, s):
        self.need_observer().reset()

    # ----- waiting ----------------------------------------------------------------------------

    def op_settle(self, s):
        report = self.computer.settle(s.get("options"))
        return {key: report[key] for key in ("outcome", "changed", "net_changed")}

    def op_act_and_settle(self, s):
        report = self.computer.act_and_settle(s["actions"], s.get("options"))
        return {key: report[key] for key in ("effect", "performed")}

    def op_wait_for(self, s):
        return {"value": self.computer.wait_for(s["condition"], options=s.get("options"))["value"]}

    def op_step(self, s):
        observer = self.need_observer() if s.get("observer") else None
        request = s["request"]
        if set(request) <= STEP_KEYWORDS:
            # The Pythonic form, whenever the request can be spelled with keyword arguments.
            result = self.computer.step(request.get("actions"), observer=observer,
                                        **{k: v for k, v in request.items() if k != "actions"})
        else:
            result = self.computer.step(request=request, observer=observer)
        if result.observation is not None:
            self.last = result.observation
        waited = result["waited"]
        return {"performed": result["performed"], "effect": result["effect"],
                "waited": None if waited is None else {"value": waited["value"]},
                "observation": result["observation"]}

    # ----- frames -----------------------------------------------------------------------------

    def op_capture(self, s):
        shot = self.computer.screenshot()
        self.frames[s["as"]] = shot
        return {"width": shot.width, "height": shot.height}

    def op_annotate(self, s):
        self.frames[s["as"]] = self.frame(s, "frame").annotate(s.get("marks"), s.get("style"))

    def op_annotate_observation(self, s):
        if self.last is None:
            raise cu.InvalidArgumentError("no observation yet")
        self.frames[s["as"]] = self.frame(s, "frame").annotate(self.last, s.get("style"))

    def op_hash(self, s):
        return self.frame(s, "frame").content_hash()

    def op_diff(self, s):
        return self.frame(s, "a").diff(self.frame(s, "b"), s.get("options"))


def test_vector_file_is_a_known_version():
    assert DOC.get("version") in KNOWN_VERSIONS, (
        f"{PATH} is version {DOC.get('version')!r}; this runner knows {sorted(KNOWN_VERSIONS)}")
    assert DOC["version"] == cu.BRIDGE_VERSION
    assert sum(len(case["steps"]) for case in CASES) > 50, "the vector file looks truncated"


@pytest.mark.parametrize("case", CASES, ids=[case["name"] for case in CASES])
def test_conformance(case):
    state = Case()
    failures = []
    for index, step in enumerate(case["steps"]):
        label = f"step {index} ({step['op']})"
        want_error = step.get("expect_error")
        try:
            got = state.run(step)
        except cu.ComputerUseError as error:
            if want_error != error.code:
                wanted = f"error {want_error}" if want_error else json.dumps(step.get("expect"))
                failures.append(f"{label}: got error {error.code} ({error}), expected {wanted}")
            continue
        if want_error is not None:
            failures.append(f"{label}: got {json.dumps(got)}, expected error {want_error}")
        elif "expect" in step and not same(got, step["expect"]):
            failures.append(f"{label}: got {json.dumps(got)}, expected {json.dumps(step['expect'])}")
    assert not failures, f"{case['name']}: {len(failures)} mismatches:\n" + "\n".join(failures)
