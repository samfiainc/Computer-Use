# Speed baseline: where the agent's time goes

Measured with [`timing.py`](../timing.py) on the transcripts and step logs of the runs made before
any speed work (prompt v2/v3, `cu-osworld-mcp` with a 1.5 s settle, no VNC path, default
`claude -p` flags). Generated reports with every number and per-task rows:

| run | model | prompt | tasks scored | domains | report |
|---|---|---|---|---|---|
| `pilot` | Opus 5.5 | v1/v2 | 29 of 30 | all 10 | [timing-pilot.md](timing-pilot.md) ([json](timing-pilot.json)) |
| `full-nogdrive-fable` | Fable 5.2 | v2 | 33 | chrome | [timing-full-nogdrive-fable.md](timing-full-nogdrive-fable.md) ([json](timing-full-nogdrive-fable.json)) |
| `full-nogdrive-fable-v3` | Fable 5.2 | v3 | 18 (run in progress; snapshot at 22:45) | chrome | [timing-full-nogdrive-fable-v3.md](timing-full-nogdrive-fable-v3.md) ([json](timing-full-nogdrive-fable-v3.json)) |

"Agent time" is the whole `claude -p` process; it splits exactly into model latency, tool
execution and CLI start-up/shut-down (definitions in `timing.py`).

## Summary

| per task, mean | pilot (Opus) | fable v2 | fable v3 |
|---|---|---|---|
| agent time | 70.9 s | 32.3 s | 25.9 s |
| model latency | 42.2 s (59%) | 14.5 s (45%) | 12.3 s (48%) |
| model turns / s per turn | 11.0 / 3.8 s | 7.2 / 2.0 s | 5.9 / 2.1 s |
| fixed `wait` steps requested | 10.2 s (14%) | 10.6 s (33%) | 6.6 s (25%) |
| other tool execution | 17.9 s (25%) | 6.3 s (19%) | 5.9 s (23%) |
| CLI start-up + shut-down | 0.8 s | 0.9 s | 1.1 s |
| after the last action (overlaps the above) | 8.0 s | 5.5 s | 3.4 s |
| harness outside the agent (reset, 30 s ready-wait, 20 s settle, evaluation) | 59 s | 59 s | 59 s |

## Where the time goes — top causes

1. **Model round trips (45–59% of agent time).** Each turn costs ~2 s on Fable and ~3.8 s on
   Opus, and a typical task takes 6–11 turns because the agent looks, does one or two things,
   and looks again. Fewer, larger turns (plan up front, script the task as batches that run past
   dialogs not yet seen) attack this directly; faster CLI/model flags shave the per-turn cost.
2. **Fixed waits the model asks for (14–33%).** 2–5 `wait` steps per task, ~2–2.5 s each, 86% of
   them inside `batch` after a click or key press ("click, wait
   3000 ms"). The server already settles after every action, so these are mostly pure idle time;
   on the 47 s "save page as PDF" task (`e1e75309`, v3) they add up to 18.5 s. Auto-settle plus
   `wait_for` and a prompt that forbids fixed waits remove almost all of it.
3. **Tool execution other than waits (19–25%).** ~1–1.4 s per tool call on average: one HTTP round trip
   per pyautogui action, the 1.5 s settle, screenshots fetched as 1920x1080 PNG over the control
   server (0.15–0.5 s) and AT-SPI tree reads (0.2–1 s; 6 s for the full tree in Calc). In the
   pilot, LibreOffice tasks with 25–35 actions spend 35–58 s in tools (waits included). The VNC capture/input path
   targets this.
4. **Verifying through the GUI.** 3–8 s per task after the last action, and more that this
   metric does not see: verification done *with* actions (opening a file manager to check that a
   file exists cost ~8 s on `e1e75309`) is counted as actions, not as wrap-up.
5. **CLI start-up (~1 s per task)** and the first response (~1.3 s on Fable, 2.6 s on Opus,
   which includes the MCP server's start-up) are small but fixed.

Outside the agent the harness spends ~59 s per task (30 s `--ready-wait`, 20 s `--settle` — the
reference protocol's values — plus reset and evaluation), more than the agent itself on Fable.
That bounds benchmark throughput, not the agent's speed, and is left as is.

## Noise

The same 10 chrome tasks run twice on Fable (prompt v2, then v3) gave per-task ratios from 0.76x
to 1.73x and 0.94x overall (`timing.py --compare full-nogdrive-fable full-nogdrive-fable-v3`).
Per-task timings vary by ±25% from run to run, so a speed comparison needs the full 20-task speed
set and should be read as the total-time ratio and the per-task geometric mean, not single tasks.

## Per domain (pilot, Opus 5.5 — the only run covering every domain so far)

| domain | tasks | agent s | turns | model s | tool s | of which fixed waits | actions |
|---|---|---|---|---|---|---|---|
| chrome | 4 | 39.4 | 6.0 | 21.0 | 17.5 | 10.3 | 8.5 |
| gimp | 2 | 44.0 | 11.5 | 31.2 | 12.0 | 2.2 | 8.5 |
| libreoffice_calc | 4 | 110.7 | 16.8 | 63.7 | 46.2 | 10.4 | 24.5 |
| libreoffice_impress | 3 | 145.4 | 20.7 | 86.9 | 57.8 | 20.7 | 35.7 |
| libreoffice_writer | 2 | 101.7 | 16.0 | 65.3 | 35.6 | 6.5 | 27.5 |
| multi_apps | 8 | 65.9 | 9.1 | 36.5 | 28.6 | 14.7 | 9.9 |
| os | 2 | 19.8 | 3.5 | 12.0 | 7.0 | 0.8 | 2.0 |
| thunderbird | 1 | 33.6 | 8.0 | 26.3 | 6.3 | 0.0 | 8.0 |
| vlc | 1 | 33.2 | 7.0 | 28.3 | 4.1 | 1.5 | 6.0 |
| vs_code | 2 | 48.1 | 8.0 | 29.7 | 17.8 | 5.8 | 11.5 |

The LibreOffice domains are the slow ones: 16–21 turns and 25–36 actions per task, so they
gain most from scripting whole dialogs as one batch and from cheaper per-action execution.
