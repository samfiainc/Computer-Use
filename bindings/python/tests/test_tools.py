"""Provider tool adapters, executed against the mock (schemas per crates/cu-agent/PROVIDERS.md)."""

from __future__ import annotations

import base64
import io

import pytest

import computer_use as cu
from computer_use.tools import (
    AnthropicComputerTool,
    GeminiComputerTool,
    OpenAIComputerTool,
    execute_anthropic_tool_call,
    execute_openai_computer_call,
)


def member(name, id="toolu_1", **input):
    return {"type": "tool_use", "id": id, "name": name, "toolset_name": "computer", "input": input}


def png_size(b64: str):
    PIL = pytest.importorskip("PIL.Image")
    return PIL.open(io.BytesIO(base64.b64decode(b64))).size


@pytest.fixture
def anthropic(computer):
    return AnthropicComputerTool(computer, settle=False)


def test_anthropic_definition(computer, anthropic):
    assert anthropic.definition() == {"type": "computer_toolset_20260801",
                                      "configs": {"zoom": {"enabled": False}}}
    assert anthropic.definition(zoom=True) == {"type": "computer_toolset_20260801"}
    assert anthropic.beta_header is None
    legacy = AnthropicComputerTool(computer, model="claude-opus-4-6", settle=False)
    d = legacy.definition()
    assert d["type"] == "computer_20251124" and d["name"] == "computer"
    assert (d["display_width_px"], d["display_height_px"]) == (1280, 800)
    assert legacy.beta_header == "computer-use-2025-11-24"


def test_anthropic_click_maps_coordinates(computer, anthropic, events):
    result = anthropic.execute(member("left_click", coordinate=[640, 400]))
    assert result == {"type": "tool_result", "tool_use_id": "toolu_1", "toolset_name": "computer",
                      "content": [{"type": "text", "text": "OK"}]}
    e = events()
    # The 1280x800 pt mock is sent as a 1280x800 image: pixel (640, 400) is point 640.5, 400.5.
    assert e[0] == {"type": "mouse_move", "to": (640.5, 400.5)}
    assert anthropic.coordinate_space() == {"bounds": (0.0, 0.0, 1280.0, 800.0), "image_size": (1280, 800)}


def test_anthropic_screenshot_block(anthropic):
    result = anthropic(member("screenshot"))
    image = result["content"][0]
    assert image["type"] == "image" and image["source"]["media_type"] == "image/png"
    assert png_size(image["source"]["data"]) == (1280, 800)


def test_anthropic_batch(anthropic, events):
    content = [
        {"type": "text", "text": "Typing now."},
        member("type", id="a", text="hello"),
        member("key", id="b", text="ctrl+s"),
        {"type": "tool_use", "id": "x", "name": "my_tool", "input": {}},  # not computer use
    ]
    results = anthropic.run_turn(content)
    assert [r["tool_use_id"] for r in results] == ["a", "b"]
    assert results[0]["content"] == [{"type": "text", "text": "OK"}]
    # The last result of a turn that did not end with a screenshot gets one attached.
    assert results[1]["content"][-1]["type"] == "image"
    kinds = [e["type"] for e in events()]
    assert kinds == ["type_text", "key_down", "key_up"]


def test_anthropic_batch_stops_at_failure(anthropic, events):
    results = anthropic.execute_batch([
        member("key", id="a", text="nosuchkey+x"),
        member("type", id="b", text="never"),
    ])
    assert results[0]["is_error"] is True and "unknown key" in results[0]["content"]
    assert results[1]["is_error"] is True
    assert results[1]["content"] == "Not executed: an earlier computer action in this turn failed."
    assert events() == []


def test_anthropic_other_actions(anthropic, events):
    anthropic.execute(member("mouse_move", coordinate=[10, 20]))
    assert anthropic.execute(member("cursor_position"))["content"][0]["text"] == "X=10, Y=20"
    anthropic.execute(member("scroll", coordinate=[100, 100], scroll_direction="down", scroll_amount=3))
    anthropic.execute(member("double_click", coordinate=[5, 5], text="shift"))
    anthropic.execute(member("left_click_drag", start_coordinate=[1, 1], coordinate=[50, 50]))
    kinds = [e["type"] for e in events()]
    assert "scroll" in kinds and "mouse_drag" in kinds
    assert kinds.count("mouse_down") == 3


def test_anthropic_legacy_call(computer, events):
    tool = AnthropicComputerTool(computer, model="claude-opus-4-6", settle=False)
    result = tool.execute({"type": "tool_use", "id": "l", "name": "computer",
                           "input": {"action": "left_click", "coordinate": [1, 1]}})
    assert result["tool_use_id"] == "l" and "toolset_name" not in result
    assert events()[0]["type"] == "mouse_move"


def test_anthropic_malformed_call(anthropic):
    with pytest.raises(cu.InvalidArgumentError):
        anthropic.execute({"type": "tool_use"})


def test_openai(computer, events):
    tool = OpenAIComputerTool(computer, settle=False)
    assert tool.definition() == {"type": "computer"}
    call = {"type": "computer_call", "id": "cu_1", "call_id": "call_1", "status": "completed",
            "pending_safety_checks": [],
            "actions": [{"type": "click", "x": 100, "y": 50, "button": "left"},
                        {"type": "type", "text": "hi"},
                        {"type": "keypress", "keys": ["CTRL", "A"]}]}
    items = tool.run_turn([{"type": "reasoning", "summary": []}, call])
    assert len(items) == 1
    out = items[0]
    assert out["type"] == "computer_call_output" and out["call_id"] == "call_1"
    assert out["output"]["type"] == "computer_screenshot"
    assert out["output"]["image_url"].startswith("data:image/png;base64,")
    kinds = [e["type"] for e in events()]
    assert kinds[:3] == ["mouse_move", "mouse_down", "mouse_up"]
    assert "type_text" in kinds and kinds.count("key_down") >= 1


def test_openai_error_message(computer):
    tool = OpenAIComputerTool(computer, settle=False)
    items = tool.run_turn([{"type": "computer_call", "call_id": "c2",
                            "actions": [{"type": "explode"}]}])
    assert items[0]["type"] == "computer_call_output"
    assert items[1]["role"] == "user" and "explode" in items[1]["content"][0]["text"]


def test_openai_safety_checks(computer, events):
    tool = OpenAIComputerTool(computer, settle=False)
    call = {"type": "computer_call", "call_id": "c3",
            "pending_safety_checks": [{"id": "sc_1", "code": "malicious_instructions", "message": "?"}],
            "actions": [{"type": "click", "x": 1, "y": 1}]}
    declined = tool.executor.execute_detailed(call)
    assert declined["error"] and "confirmation" in declined["error"]
    assert events() == []
    approved = tool.execute(call, safety_acknowledged=True)
    assert approved["acknowledged_safety_checks"][0]["id"] == "sc_1"
    assert events()[0]["type"] == "mouse_move"


def test_openai_function_call_passthrough(computer):
    tool = OpenAIComputerTool(computer, settle=False)
    out = tool.execute({"type": "function_call", "call_id": "f1", "name": "lookup", "arguments": "{}"})
    assert out["type"] == "function_call_output" and out["call_id"] == "f1"


def test_gemini(computer, events):
    tool = GeminiComputerTool(computer, settle=False)
    assert tool.definition() == {"type": "computer_use", "environment": "desktop"}
    results = tool.run_turn([
        {"type": "model_output", "content": []},
        {"type": "function_call", "id": "g1", "name": "click", "arguments": {"x": 500, "y": 500}},
    ])
    assert len(results) == 1 and results[0]["call_id"] == "g1"
    move = events()[0]
    assert move["type"] == "mouse_move"
    assert move["to"] == pytest.approx((640.64, 400.4), abs=1.0)  # centre of the 1000x1000 grid


def test_one_off_helpers(computer, events):
    r = execute_anthropic_tool_call(computer, member("left_click", coordinate=[1, 1]))
    assert r["type"] == "tool_result"
    o = execute_openai_computer_call(computer, {"type": "computer_call", "call_id": "z",
                                                "actions": [{"type": "wait"}]})
    assert o["call_id"] == "z"
    # Cached per computer: the same executor keeps the coordinate map.
    from computer_use import tools
    assert tools._cached(computer, AnthropicComputerTool) is tools._cached(computer, AnthropicComputerTool)


def test_sdk_objects_are_accepted(anthropic):
    class Block:
        def model_dump(self):
            return member("screenshot", id="sdk")
    assert anthropic.execute(Block())["tool_use_id"] == "sdk"


def test_tool_executor_direct(computer):
    ex = computer.tool_executor("openai", settle=0.0)
    assert ex.provider == "openai" and "openai" in repr(ex)
    with pytest.raises(cu.InvalidArgumentError):
        computer.tool_executor("clippy")
    with pytest.raises(cu.InvalidArgumentError):
        computer.tool_executor("anthropic", settle=-1.0)
