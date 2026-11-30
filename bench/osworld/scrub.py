#!/usr/bin/env python3
"""Remove account-level details (subscription rate-limit state) from result files before commit."""
import json
import sys
from pathlib import Path

for root in sys.argv[1:]:
    for f in list(Path(root).rglob("result.json")) + list(Path(root).rglob("summary.json")):
        data = json.loads(f.read_text())
        changed = [k for k in ("rate_limit", "rate_limit_at_start", "_guard") if data.pop(k, None) is not None]
        if changed:
            f.write_text(json.dumps(data, indent=1) + "\n")
