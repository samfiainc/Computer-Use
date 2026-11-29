"""Ready-made adapters for LLM providers' computer-use tools.

Each adapter takes the provider's tool-call objects as plain dicts (exactly as the API returns
them, e.g. ``block.model_dump()`` from an SDK) and returns the result dicts to send back. The
work is done natively by the toolkit's ``cu-agent`` executor: screenshots are scaled to the
provider's documented image limits, model coordinates are mapped back to screen points, a
failed action becomes an error result the model can read, and calls that carry safety checks
are declined unless you acknowledge them.

Anthropic (Messages API, ``computer_toolset_20260801`` or the legacy ``computer`` tool)::

    tool = AnthropicComputerTool(computer, model="claude-opus-5-5")
    request["tools"] = [tool.definition()]
    ...
    results = tool.run_turn(response["content"])   # tool_result blocks for the next user turn
    messages.append({"role": "user", "content": results})

OpenAI (Responses API, GA ``computer`` tool)::

    tool = OpenAIComputerTool(computer)
    request["tools"] = [tool.definition()]
    ...
    next_input = tool.run_turn(response["output"])  # computer_call_output items

Keep one adapter per conversation: coordinates refer to the last screenshot it returned.
One-off helpers :func:`execute_anthropic_tool_call` and :func:`execute_openai_computer_call`
keep a cached adapter per computer.
"""

from __future__ import annotations

import weakref
from typing import Any, Dict, Iterable, List, Mapping, Optional, Union

from ._native import Computer, ToolExecutor

__all__ = [
    "AnthropicComputerTool",
    "OpenAIComputerTool",
    "GeminiComputerTool",
    "execute_anthropic_tool_call",
    "execute_openai_computer_call",
]

Json = Dict[str, Any]
Settle = Union[bool, float, None]


def _as_dict(obj: Any) -> Any:
    """Accept SDK objects too (pydantic ``model_dump`` or ``to_dict``)."""
    if isinstance(obj, Mapping):
        return obj
    for method in ("model_dump", "to_dict", "dict"):
        fn = getattr(obj, method, None)
        if callable(fn):
            return fn()
    return obj


class _Tool:
    provider: str = ""

    def __init__(self, computer: Computer, *, model: Optional[str] = None, settle: Settle = True,
                 show_cursor: bool = True, screenshot_after_actions: bool = True) -> None:
        self.computer = computer
        self.executor: ToolExecutor = computer.tool_executor(
            self.provider, model=model, settle=settle, show_cursor=show_cursor,
            screenshot_after_actions=screenshot_after_actions,
        )

    def definition(self, *, zoom: bool = False) -> Json:
        """The ``tools`` entry to send in the request."""
        return self.executor.tool_definition(zoom=zoom)

    def execute(self, call: Any, *, safety_acknowledged: bool = False) -> Json:
        """Run one tool call and return its result dict. Pass ``safety_acknowledged=True``
        only after a human approved the call's safety checks / confirmation request."""
        return self.executor.execute(_as_dict(call), safety_acknowledged=safety_acknowledged)

    __call__ = execute

    def coordinate_space(self) -> Json:
        """``{"bounds": (x, y, w, h), "image_size": (w, h)}`` of the model's coordinates."""
        return self.executor.coordinate_space()


class AnthropicComputerTool(_Tool):
    """Executes Anthropic computer-use ``tool_use`` blocks.

    ``model`` picks the tool version and image limits the docs list for it (default: the
    current GA toolset with the high-resolution image tier).
    """

    provider = "anthropic"

    @property
    def beta_header(self) -> Optional[str]:
        """The ``anthropic-beta`` header the tool version needs (``None`` for the toolset)."""
        return self.executor.beta_header

    @staticmethod
    def is_computer_call(block: Mapping[str, Any]) -> bool:
        """Whether a content block is a computer-use ``tool_use`` (toolset member or legacy)."""
        if block.get("type") != "tool_use":
            return False
        toolset = block.get("toolset_name")
        return toolset == "computer" if toolset is not None else block.get("name") == "computer"

    def execute_batch(self, tool_uses: Iterable[Any]) -> List[Json]:
        """Run a turn's ``tool_use`` blocks in order; after a failure the rest are answered as
        not executed. A fresh screenshot is attached to the last result if the turn did not
        end with one."""
        return self.executor.execute_batch([_as_dict(t) for t in tool_uses])

    def run_turn(self, content: Iterable[Any]) -> List[Json]:
        """Execute every computer ``tool_use`` block in an assistant message's ``content`` and
        return their ``tool_result`` blocks (other blocks are ignored)."""
        blocks = [_as_dict(b) for b in content]
        return self.execute_batch([b for b in blocks if self.is_computer_call(b)])


class OpenAIComputerTool(_Tool):
    """Executes OpenAI Responses API ``computer_call`` items (GA batch ``actions`` or the
    preview's single ``action``) and returns ``computer_call_output`` items with a screenshot.

    OpenAI defines no error shape for computer calls: a failure still returns the screenshot,
    and :meth:`run_turn` adds a user message with the error text.
    """

    provider = "openai"

    def run_turn(self, output: Iterable[Any], *, safety_acknowledged: bool = False) -> List[Json]:
        """Execute every ``computer_call`` in a response's ``output`` and return the items to
        send as the next request's ``input``."""
        items: List[Json] = []
        for raw in output:
            item = _as_dict(raw)
            if item.get("type") != "computer_call":
                continue
            outcome = self.executor.execute_detailed(item, safety_acknowledged=safety_acknowledged)
            items.append(outcome["result"])
            if outcome["error"]:
                items.append({"role": "user",
                              "content": [{"type": "input_text", "text": outcome["error"]}]})
        return items


class GeminiComputerTool(_Tool):
    """Executes Gemini Interactions API ``function_call`` steps of the ``computer_use`` tool
    (desktop environment, 0-999 normalized coordinates) and returns ``function_result``
    items."""

    provider = "gemini"

    def run_turn(self, steps: Iterable[Any], *, safety_acknowledged: bool = False) -> List[Json]:
        """Execute every ``function_call`` step and return the ``function_result`` items."""
        return [
            self.execute(s, safety_acknowledged=safety_acknowledged)
            for s in map(_as_dict, steps)
            if s.get("type") == "function_call"
        ]


_cache: "weakref.WeakKeyDictionary[Computer, Dict[str, _Tool]]" = weakref.WeakKeyDictionary()


def _cached(computer: Computer, cls: type) -> Any:
    tools = _cache.setdefault(computer, {})
    tool = tools.get(cls.provider)
    if tool is None:
        tool = tools[cls.provider] = cls(computer)
    return tool


def execute_anthropic_tool_call(computer: Computer, tool_use: Any, *,
                                safety_acknowledged: bool = False) -> Json:
    """Execute one Anthropic computer ``tool_use`` block on ``computer`` and return the
    ``tool_result`` block (screenshot as a base64 image block where one is produced).

    Uses an adapter cached per computer, so coordinates keep referring to the last screenshot.
    """
    return _cached(computer, AnthropicComputerTool).execute(
        tool_use, safety_acknowledged=safety_acknowledged)


def execute_openai_computer_call(computer: Computer, computer_call: Any, *,
                                 safety_acknowledged: bool = False) -> Json:
    """Execute one OpenAI ``computer_call`` item on ``computer`` and return the
    ``computer_call_output`` item (always with a screenshot)."""
    return _cached(computer, OpenAIComputerTool).execute(
        computer_call, safety_acknowledged=safety_acknowledged)
