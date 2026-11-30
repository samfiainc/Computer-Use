#!/usr/bin/env python3
"""Trim a task recording made by record.py to the agent's own working time.

    .venv/bin/python clip.py --run-id RUN [--task ID ...] [--speed 1]

Writes `<id>.agent.mp4` next to each recording: from a few seconds before the agent's first
action to a few seconds after its last, at real-time speed unless --speed says otherwise.
"""
import argparse
import json
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--run-id", required=True)
    ap.add_argument("--task", action="append", help="task id (default: every recorded task with a result)")
    ap.add_argument("--speed", type=float, default=1.0)
    ap.add_argument("--lead", type=float, default=8.0, help="seconds kept before the first action")
    args = ap.parse_args()
    run = HERE / "results" / args.run_id
    for meta_path in sorted((run / "videos").glob("*/*.json")):
        meta = json.loads(meta_path.read_text())
        if args.task and meta["id"] not in args.task:
            continue
        steps = run / "tasks" / meta["domain"] / meta["id"] / "steps.jsonl"
        video = meta_path.with_suffix(".mp4")
        if not steps.exists() or not (run / "tasks" / meta["domain"] / meta["id"] / "result.json").exists():
            continue
        times = [json.loads(line)["t"] for line in steps.read_text().splitlines() if line.strip()]
        if not times:
            continue
        start = max(0.0, times[0] - args.lead - meta["first_frame_at"])
        length = times[-1] + 4.0 - meta["first_frame_at"] - start
        out = meta_path.with_suffix(".agent.mp4")
        subprocess.run(
            ["ffmpeg", "-loglevel", "error", "-y", "-ss", f"{start:.2f}", "-t", f"{length:.2f}", "-i", str(video),
             "-vf", f"setpts=PTS/{args.speed},scale=1280:-2", "-r", "15", "-c:v", "libx264", "-crf", "24",
             "-pix_fmt", "yuv420p", "-movflags", "+faststart", str(out)], check=True)
        print(f"{out}  {length / args.speed:.0f} s")


if __name__ == "__main__":
    main()
