#!/usr/bin/env python3
"""Draw the fixed 20-task speed set from tasks this setup has already passed.

    python3 tasks/make_speed20.py > tasks/speed20.json

Pool: every task with score 1 in any completed run under results/ (pilot, rerun-*, full-*),
minus tasks flagged `"proxy": true` (they may fail for want of a residential proxy, which would
add noise unrelated to speed) and infeasible-by-design tasks (they end with a FAIL, not work).
Allocation is proportional to the domain's size in test_nogdrive.json, at least one per domain
present in the pool, by largest remainder, capped by what the pool holds; ids are sorted and
sampled with a fixed seed. The pool grows as runs finish, so the committed speed20.json, not this
script, is the fixed set; the script documents how it was drawn.
"""
import json
import random
import sys
from pathlib import Path

SEED, N = 20261129, 20
HERE = Path(__file__).resolve().parent.parent
EXAMPLES = HERE / "vendor" / "OSWorld" / "evaluation_examples"

manifest = json.loads((EXAMPLES / "test_nogdrive.json").read_text())
pool: dict[str, set[str]] = {}
passed_in: dict[str, list[str]] = {}
for f in sorted(HERE.glob("results/*/tasks/*/*/result.json")):
    r = json.loads(f.read_text())
    if r.get("status") != "completed" or r.get("score") != 1:
        continue
    task = json.loads((EXAMPLES / "examples" / r["domain"] / f"{r['id']}.json").read_text())
    if task.get("proxy") or task["evaluator"]["func"] == "infeasible":
        continue
    pool.setdefault(r["domain"], set()).add(r["id"])
    passed_in.setdefault(r["id"], []).append(f.parts[-5])

domains = sorted(pool)
total = sum(len(manifest[d]) for d in domains)
quota = {d: N * len(manifest[d]) / total for d in domains}
take = {d: min(len(pool[d]), max(1, int(quota[d]))) for d in domains}
while sum(take.values()) < N:
    open_ = [d for d in domains if take[d] < len(pool[d])]
    if not open_:
        break
    take[max(open_, key=lambda d: quota[d] - take[d])] += 1

rng = random.Random(SEED)
chosen = {d: sorted(rng.sample(sorted(pool[d]), take[d])) for d in domains}
print(json.dumps(chosen, indent=1))
for d in domains:
    for i in chosen[d]:
        print(f"{d}/{i}: passed in {', '.join(sorted(set(passed_in[i])))}", file=sys.stderr)
