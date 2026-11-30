#!/usr/bin/env python3
"""Draw the stratified pilot: 30 tasks from test_nogdrive.json, proportional to domain size.

    python3 tasks/make_pilot.py > tasks/pilot30.json

Seed 20261129, ids sorted before sampling, so the list is reproducible from the OSWorld
revision named in README.md. Allocation is by largest remainder with at least one per domain.
"""
import json
import random
from pathlib import Path

SEED, N = 20261129, 30
manifest = json.loads((Path(__file__).resolve().parent.parent / "vendor/OSWorld/evaluation_examples/test_nogdrive.json").read_text())
total = sum(len(v) for v in manifest.values())
quota = {d: N * len(v) / total for d, v in manifest.items()}
take = {d: max(1, int(q)) for d, q in quota.items()}
for d in sorted(quota, key=lambda d: quota[d] - int(quota[d]), reverse=True):
    if sum(take.values()) >= N:
        break
    take[d] += 1
rng = random.Random(SEED)
pilot = {d: sorted(rng.sample(sorted(manifest[d]), take[d])) for d in sorted(manifest)}
print(json.dumps(pilot, indent=1))
