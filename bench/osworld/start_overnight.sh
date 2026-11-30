#!/bin/sh
# Full no-Google-Drive OSWorld run, detached from the launching terminal so it survives the app
# restarting. Tries Fable 5.2 first (extra usage allowed, list-price cap); if Claude reports a
# usage limit for Fable, runs the task set on Opus 5.5 under a separate run id.
# Re-running this script resumes both runs.
cd "$(dirname "$0")" || exit 1
RUN=${CU_RUN_ID:-full-nogdrive-fable-v3}
LOG=logs_$RUN.txt
TASKS=vendor/OSWorld/evaluation_examples/test_nogdrive.json
caffeinate -ims .venv/bin/python run.py --run-id "$RUN" --model fable --allow-overage \
    --max-utilization 50 --max-cost "${CU_MAX_COST:-300}" --stop-on-limit --timeout 1500 --tasks "$TASKS" \
    >> "$LOG" 2>&1
if grep -q "usage limit for this model" "$LOG"; then
    caffeinate -ims .venv/bin/python run.py --run-id full-nogdrive --model opus --timeout 1500 \
        --tasks "$TASKS" >> logs_full.txt 2>&1
fi
