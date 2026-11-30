#!/bin/sh
# Before/after speed comparison on a dev VM: the baseline profile and the fast profile on the same
# fixed task set, each task recorded over VNC, then timing.py --compare.
#
#   ./speed_run.sh NAME PORTBASE FAST_MCP_BIN [TASKS]
#
#   NAME PORTBASE   the dev VM (see dev_vm.sh), e.g. `d 27000`; started if it is not running and
#                   stopped at the end unless KEEP_VM=1
#   FAST_MCP_BIN    the cu-osworld-mcp binary for the fast profile (with VNC, auto-settle, wait_for)
#   TASKS           task file (default tasks/speed20.json)
#
# Environment (all optional):
#   RUN_PREFIX     run ids are $RUN_PREFIX-base and $RUN_PREFIX-fast (default speed-YYYYMMDD-HHMM);
#                  re-running with the same prefix resumes both runs
#   MODEL          claude model for both runs (default fable)
#   BASE_MCP_BIN   baseline binary (default: run.py's, target/cu-osworld/release/cu-osworld-mcp)
#   CLAUDE_CONFIG  extra claude args/env for the fast run (default: run.py's fast-profile default,
#                  ../latency/recommended.json when it exists; `none` for nothing)
#   ORDER          `interleaved` (default: per task, baseline then fast, so API latency drift
#                  over the evening hits both alike) or `sequential` (whole baseline run, then the
#                  whole fast run)
#   MAX_COST       list-price USD cap per run (default 30)
#   ALLOW_OVERAGE  1 passes --allow-overage: keep going when the subscription bills usage as
#                  overage (run.py refuses to start or stops otherwise)
#   MAX_UTILIZATION  run.py --max-utilization (default run.py's 0.90; the overnight launcher uses 50)
#   RECORD         1 (default) records each task with record.py; 0 does not
#   KEEP_VM        1 leaves the dev VM running at the end
#   ONLY           `base` or `fast` runs just that profile (a smoke test, or to resume one side)
#
# Output: results/$RUN_PREFIX-{base,fast}/ (with videos/ and .agent.mp4 clips when recording),
# reports/$RUN_PREFIX.md and .json from timing.py --compare.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
cd "$HERE"
PY="$HERE/.venv/bin/python"
[ $# -ge 3 ] || { sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
NAME=$1 PORTBASE=$2 FAST_BIN=$3 TASKS=${4:-tasks/speed20.json}
case $FAST_BIN in /*) ;; *) FAST_BIN="$PWD/$FAST_BIN";; esac
[ -x "$FAST_BIN" ] || { echo "$FAST_BIN is not an executable" >&2; exit 1; }
[ -f "$TASKS" ] || { echo "$TASKS: no such task file" >&2; exit 1; }
PREFIX=${RUN_PREFIX:-speed-$(date +%Y%m%d-%H%M)}
MODEL=${MODEL:-fable}
ORDER=${ORDER:-interleaved}
MAX_COST=${MAX_COST:-30}
BASE_RUN=$PREFIX-base FAST_RUN=$PREFIX-fast

eval "$("$HERE/dev_vm.sh" "$NAME" "$PORTBASE" env)"
"$HERE/dev_vm.sh" "$NAME" "$PORTBASE" up
VNC=127.0.0.1:$CU_OSWORLD_VNC_PORT

COMMON="--model $MODEL --keep-vm --stop-on-limit --max-cost $MAX_COST"
[ "${ALLOW_OVERAGE:-0}" = 1 ] && COMMON="$COMMON --allow-overage"
[ -n "${MAX_UTILIZATION:-}" ] && COMMON="$COMMON --max-utilization $MAX_UTILIZATION"
BASE_ARGS=$COMMON
[ -n "${BASE_MCP_BIN:-}" ] && BASE_ARGS="$BASE_ARGS --mcp-bin $BASE_MCP_BIN"
FAST_ARGS="$COMMON --profile fast --mcp-bin $FAST_BIN --vnc $VNC"
[ -n "${CLAUDE_CONFIG:-}" ] && FAST_ARGS="$FAST_ARGS --claude-config $CLAUDE_CONFIG"

# One run.py invocation, recorded: the recorder follows that run's log and is stopped afterwards.
run_one() {  # run_one RUN_ID TASK_ARGS... -- RUN_ARGS...
    run=$1; shift
    log="$HERE/logs_$run.txt"
    touch "$log"
    rec=
    if [ "${RECORD:-1}" = 1 ]; then
        "$PY" record.py --run-id "$run" --log "$log" --vnc-port "$CU_OSWORLD_VNC_PORT" >> "$HERE/logs_record_$run.txt" 2>&1 &
        rec=$!
        sleep 2
    fi
    # shellcheck disable=SC2086
    status=0
    "$PY" run.py --run-id "$run" "$@" >> "$log" 2>&1 || status=$?
    if [ -n "$rec" ]; then kill "$rec" 2>/dev/null || true; wait "$rec" 2>/dev/null || true; fi
    return $status
}

want() { [ -z "${ONLY:-}" ] || [ "$ONLY" = "$1" ]; }

stopped=0
if [ "$ORDER" = sequential ]; then
    # shellcheck disable=SC2086
    want base && { run_one "$BASE_RUN" --tasks "$TASKS" $BASE_ARGS || stopped=$?; }
    # shellcheck disable=SC2086
    [ $stopped -eq 0 ] && want fast && { run_one "$FAST_RUN" --tasks "$TASKS" $FAST_ARGS || stopped=$?; }
else
    for task in $("$PY" -c 'import json,sys; [print(f"{d}/{i}") for d, ids in json.load(open(sys.argv[1])).items() for i in ids]' "$TASKS"); do
        echo "== $task"
        # shellcheck disable=SC2086
        if want base; then run_one "$BASE_RUN" --task "$task" $BASE_ARGS || { stopped=$?; break; }; fi
        # shellcheck disable=SC2086
        if want fast; then run_one "$FAST_RUN" --task "$task" $FAST_ARGS || { stopped=$?; break; }; fi
    done
fi
[ $stopped -eq 0 ] || echo "a run stopped early (exit $stopped); see logs_$BASE_RUN.txt / logs_$FAST_RUN.txt" >&2

if [ "${RECORD:-1}" = 1 ]; then
    want base && { "$PY" clip.py --run-id "$BASE_RUN" || true; }
    want fast && { "$PY" clip.py --run-id "$FAST_RUN" || true; }
fi
if [ -d "results/$BASE_RUN" ] && [ -d "results/$FAST_RUN" ]; then
    "$PY" timing.py --compare "$BASE_RUN" "$FAST_RUN" --md "reports/$PREFIX.md" --json "reports/$PREFIX.json"
    cat "reports/$PREFIX.md"
else
    for r in "$BASE_RUN" "$FAST_RUN"; do [ -d "results/$r" ] && "$PY" timing.py "$r"; done
fi
[ "${KEEP_VM:-0}" = 1 ] || "$HERE/dev_vm.sh" "$NAME" "$PORTBASE" down
exit $stopped
