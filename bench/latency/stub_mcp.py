#!/usr/bin/env python3
"""A tiny stdio MCP server whose tools answer instantly, for measuring the driver's own latency.

Tools
  click(x, y)    -> short text, or the screenshot image when STUB_RESULT=image
  screenshot()   -> the screenshot image (STUB_IMAGE, default ./screenshot.jpg)

Environment
  STUB_RESULT    text (default) | image   what `click` returns
  STUB_IMAGE     path of the JPEG to return
  STUB_LOG       if set, append one JSON line per call: {"name", "args", "t_in", "t_out"}
                 (wall-clock seconds; t_out is taken after the response is flushed)

Speaks newline-delimited JSON-RPC 2.0 (MCP stdio transport), stdlib only.
"""
import base64
import json
import os
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
RESULT = os.environ.get("STUB_RESULT", "text")
IMAGE_B64 = None
LOG = os.environ.get("STUB_LOG")

TOOLS = [
    {
        "name": "click",
        "description": "Click at a screen point (logical pixels, origin top-left).",
        "inputSchema": {
            "type": "object",
            "properties": {"x": {"type": "integer"}, "y": {"type": "integer"}},
            "required": ["x", "y"],
        },
    },
    {
        "name": "screenshot",
        "description": "Capture the whole screen as a JPEG.",
        "inputSchema": {"type": "object", "properties": {}},
    },
]


def image_block() -> dict:
    global IMAGE_B64
    if IMAGE_B64 is None:
        path = Path(os.environ.get("STUB_IMAGE", HERE / "screenshot.jpg"))
        IMAGE_B64 = base64.b64encode(path.read_bytes()).decode()
    return {"type": "image", "data": IMAGE_B64, "mimeType": "image/jpeg"}


def call(name: str, args: dict) -> dict:
    if name == "click":
        if RESULT == "image":
            content = [{"type": "text", "text": f"clicked ({args.get('x')}, {args.get('y')})"}, image_block()]
        else:
            content = [{"type": "text", "text": f"clicked ({args.get('x')}, {args.get('y')}); focused: Text Editor"}]
        return {"content": content}
    if name == "screenshot":
        return {"content": [image_block()]}
    return {"content": [{"type": "text", "text": f"unknown tool {name}"}], "isError": True}


def main() -> None:
    out = sys.stdout
    log = open(LOG, "a", buffering=1) if LOG else None
    for line in sys.stdin:
        if not line.strip():
            continue
        msg = json.loads(line)
        mid = msg.get("id")
        method = msg.get("method")
        if mid is None:          # notification
            continue
        t_in = time.time()
        if method == "initialize":
            result = {
                "protocolVersion": msg.get("params", {}).get("protocolVersion", "2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "stub", "version": "1.0"},
            }
        elif method == "tools/list":
            result = {"tools": TOOLS}
        elif method == "tools/call":
            p = msg.get("params", {})
            result = call(p.get("name", ""), p.get("arguments") or {})
        elif method == "ping":
            result = {}
        else:
            out.write(json.dumps({"jsonrpc": "2.0", "id": mid,
                                  "error": {"code": -32601, "message": f"no method {method}"}}) + "\n")
            out.flush()
            continue
        out.write(json.dumps({"jsonrpc": "2.0", "id": mid, "result": result}) + "\n")
        out.flush()
        if log and method == "tools/call":
            p = msg.get("params", {})
            log.write(json.dumps({"name": p.get("name"), "args": p.get("arguments"),
                                  "t_in": t_in, "t_out": time.time()}) + "\n")


if __name__ == "__main__":
    main()
