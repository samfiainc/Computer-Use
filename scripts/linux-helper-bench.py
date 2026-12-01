#!/usr/bin/env python3
"""Compare per-call helper startup with warm IPC using read-only X11 size queries."""
import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--samples", type=int, default=100)
    args = parser.parse_args()
    if args.samples < 2:
        parser.error("--samples must be at least 2")
    helper = Path(__file__).resolve().parents[1] / "crates/cu-osworld/guest/cu_guest.py"
    python = os.environ.get("CU_LINUX_PYTHON", "python3")
    request = json.dumps({"ops": [{"op": "screen"}]})
    child = subprocess.Popen(
        [python, "-u", str(helper), "--serve"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    )

    def warm():
        child.stdin.write(request + "\n")
        child.stdin.flush()
        return json.loads(child.stdout.readline())

    def cold():
        return json.loads(subprocess.check_output([python, str(helper), request], text=True))

    def checked(call):
        reply = call()
        if not reply or not reply[0].get("ok"):
            raise RuntimeError(reply)
        return reply[0]["result"]

    try:
        size = checked(warm)
        for _ in range(10):
            assert checked(warm) == size
        result = {"scope": "helper screen-size request, not capture/input/end-to-end latency", "size": size}
        for name, call in [("spawn_per_call", cold), ("persistent_helper", warm)]:
            samples = []
            for _ in range(args.samples):
                start = time.perf_counter_ns()
                assert checked(call) == size
                samples.append((time.perf_counter_ns() - start) / 1e6)
            result[name] = {
                "samples": len(samples), "median_ms": statistics.median(samples),
                "p95_ms": sorted(samples)[int((len(samples) - 1) * 0.95)],
            }
        print(json.dumps(result, indent=2))
    finally:
        child.terminate()
        child.wait()


if __name__ == "__main__":
    main()
