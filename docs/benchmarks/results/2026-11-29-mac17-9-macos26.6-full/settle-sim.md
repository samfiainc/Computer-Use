## Settle versus fixed sleeps (scripted simulation)

> **This is a simulation, not a live measurement.** It shows how the shipped `cu-wait` settle logic behaves against fixed post-action sleeps on scripted UI timings. Whether real apps behave like these profiles is what the live `S2` scenarios (see `RUNBOOK.md`) must confirm.

Assumptions:

- SIMULATION, not a measurement of any real app: a scripted screen on a virtual clock. The settle code is the real cu-wait `act_and_settle_with` / `settle`, unmodified.
- Response times are log-normal around each profile's nominal delay (median = nominal, σ = 0.3 in log space; animation duration σ = 0.15), drawn per trial; trial i uses the same drawn world for every strategy.
- The compositor shows a commit from the next 60 Hz vsync (random phase per trial).
- Each capture costs 5 ms of virtual time and shows the screen as of its start (the sensitivity table varies this). The capture cost of the real system is not measured on this machine yet.
- Correct = the returned frame shows the UI's final content (spinner phase ignored). Stale = anything else. TTCO re-observes with the same strategy after a stale observation and counts no model turn; `cu-bench model` prices a stale observation as one wasted model turn (its best case — acting on a stale screen can also cause a wrong action, which nothing here prices).
- 1000 trials per cell; 7 strategies × 7 profiles; seed 0x5e771e; up to 20 observations per trial.
- Not modelled: event-driven waking (cu-wait can sleep until a ChangeSource reports a frame; here it polls), apps that pause mid-transition for longer than the quiet period, multi-step UI flows, capture failures.

Where the fixed waits come from:

- **sleep 150 ms**: Ghost OS sleeps 150–300 ms around most actions (landscape.md, verified in source)
- **sleep 300 ms**: Synara's fixed 300 ms settle (landscape.md, vendor doc)
- **sleep 1 s**: cua-driver's window-change poll, up to 1,000 ms (landscape.md; used here as a fixed wait)
- **sleep 2 s**: Anthropic reference demo: 2.0 s before each screenshot (landscape.md, verified in source)

Columns: *return* = action → observation in hand; *stale* = first observation did not show the final content (Wilson 95% CI); *TTCO* = action → first correct observation, re-observing with the same strategy; *overhead* = return − moment the final content became visible (correct trials); *captures* = frames grabbed per trial; *beats ref* = share of paired trials where this strategy's TTCO was shorter than cu-wait settle (quiet 100 ms, reaction 250 ms)'s. Times in ms.

### `instant` — change committed at once; visible on the next vsync

UI final content visible after: p50 8.42 ms, p90 15.0 ms, p99 16.4 ms.

| strategy | return p50 | return p99 | stale | TTCO p50 (95% CI) | TTCO p99 | overhead p50 | captures | beats ref |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| sleep 150 ms | 155 | 155 | 0.0% [0.0–0.4] | 155 (155–155) | 155 | 147 | 1.0 | 0% |
| sleep 300 ms | 305 | 305 | 0.0% [0.0–0.4] | 305 (305–305) | 305 | 297 | 1.0 | 0% |
| sleep 1 s | 1005 | 1005 | 0.0% [0.0–0.4] | 1005 (1005–1005) | 1005 | 997 | 1.0 | 0% |
| sleep 2 s | 2005 | 2005 | 0.0% [0.0–0.4] | 2005 (2005–2005) | 2005 | 1997 | 1.0 | 0% |
| **cu-wait settle (quiet 100 ms, reaction 250 ms)** | 122 | 122 | 0.0% [0.0–0.4] | 122 (122–122) | 122 | 114 | 8.0 | ref |
| cu-wait settle (quiet 50 ms, reaction 250 ms) | 72.0 | 72.0 | 0.0% [0.0–0.4] | 72.0 (72.0–72.0) | 72.0 | 63.6 | 6.0 | 100% |
| cu-wait settle (quiet 100 ms, reaction 1000 ms) | 122 | 122 | 0.0% [0.0–0.4] | 122 (122–122) | 122 | 114 | 8.0 | 0% |

### `30ms` — one change ~30 ms after the action (a button highlight, a checkbox)

UI final content visible after: p50 38.5 ms, p90 52.3 ms, p99 67.3 ms.

| strategy | return p50 | return p99 | stale | TTCO p50 (95% CI) | TTCO p99 | overhead p50 | captures | beats ref |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| sleep 150 ms | 155 | 155 | 0.0% [0.0–0.4] | 155 (155–155) | 155 | 116 | 1.0 | 43% |
| sleep 300 ms | 305 | 305 | 0.0% [0.0–0.4] | 305 (305–305) | 305 | 266 | 1.0 | 0% |
| sleep 1 s | 1005 | 1005 | 0.0% [0.0–0.4] | 1005 (1005–1005) | 1005 | 966 | 1.0 | 0% |
| sleep 2 s | 2005 | 2005 | 0.0% [0.0–0.4] | 2005 (2005–2005) | 2005 | 1966 | 1.0 | 0% |
| **cu-wait settle (quiet 100 ms, reaction 250 ms)** | 145 | 177 | 0.0% [0.0–0.4] | 145 (145–145) | 177 | 118 | 9.4 | ref |
| cu-wait settle (quiet 50 ms, reaction 250 ms) | 95.0 | 127 | 0.0% [0.0–0.4] | 95.0 (95.0–95.0) | 127 | 67.7 | 7.4 | 100% |
| cu-wait settle (quiet 100 ms, reaction 1000 ms) | 145 | 177 | 0.0% [0.0–0.4] | 145 (145–145) | 177 | 118 | 9.4 | 0% |

### `120ms` — one change ~120 ms after the action (a menu, a popover, a list refresh)

UI final content visible after: p50 129 ms, p90 184 ms, p99 234 ms.

| strategy | return p50 | return p99 | stale | TTCO p50 (95% CI) | TTCO p99 | overhead p50 | captures | beats ref |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| sleep 150 ms | 155 | 155 | 29.3% [26.6–32.2] | 155 (155–155) | 310 | 40.7 | 1.3 | 80% |
| sleep 300 ms | 305 | 305 | 0.1% [0.0–0.6] | 305 (305–305) | 305 | 176 | 1.0 | 9% |
| sleep 1 s | 1005 | 1005 | 0.0% [0.0–0.4] | 1005 (1005–1005) | 1005 | 876 | 1.0 | 0% |
| sleep 2 s | 2005 | 2005 | 0.0% [0.0–0.4] | 2005 (2005–2005) | 2005 | 1876 | 1.0 | 0% |
| **cu-wait settle (quiet 100 ms, reaction 250 ms)** | 288 | 355 | 0.7% [0.3–1.4] | 288 (288–288) | 355 | 135 | 11.7 | ref |
| cu-wait settle (quiet 50 ms, reaction 250 ms) | 238 | 305 | 0.7% [0.3–1.4] | 238 (238–238) | 305 | 84.8 | 9.7 | 100% |
| cu-wait settle (quiet 100 ms, reaction 1000 ms) | 288 | 357 | 0.0% [0.0–0.4] | 288 (288–288) | 357 | 135 | 11.7 | 0% |

### `400ms` — one change ~400 ms after the action (a sheet after work, a network-backed view)

UI final content visible after: p50 408 ms, p90 601 ms, p99 809 ms.

| strategy | return p50 | return p99 | stale | TTCO p50 (95% CI) | TTCO p99 | overhead p50 | captures | beats ref |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| sleep 150 ms | 155 | 155 | 100.0% [99.6–100.0] | 465 (465–465) | 930 | — | 3.3 | 73% |
| sleep 300 ms | 305 | 305 | 85.7% [83.4–87.7] | 610 (610–610) | 915 | 33.8 | 2.0 | 43% |
| sleep 1 s | 1005 | 1005 | 0.2% [0.1–0.7] | 1005 (1005–1005) | 1005 | 598 | 1.0 | 0% |
| sleep 2 s | 2005 | 2005 | 0.0% [0.0–0.4] | 2005 (2005–2005) | 2005 | 1597 | 1.0 | 0% |
| **cu-wait settle (quiet 100 ms, reaction 250 ms)** | 255 | 355 | 95.5% [94.0–96.6] | 556 (556–556) | 910 | 130 | 20.5 | ref |
| cu-wait settle (quiet 50 ms, reaction 250 ms) | 255 | 305 | 95.5% [94.0–96.6] | 506 (506–506) | 860 | 80.1 | 18.5 | 98% |
| cu-wait settle (quiet 100 ms, reaction 1000 ms) | 564 | 910 | 0.2% [0.1–0.7] | 564 (564–564) | 910 | 140 | 16.1 | 14% |

### `animated` — starts ~40 ms after the action, then ~250 ms of per-frame animation (a sheet sliding in)

UI final content visible after: p50 302 ms, p90 356 ms, p99 417 ms.

| strategy | return p50 | return p99 | stale | TTCO p50 (95% CI) | TTCO p99 | overhead p50 | captures | beats ref |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| sleep 150 ms | 155 | 155 | 100.0% [99.6–100.0] | 310 (310–465) | 465 | — | 2.5 | 65% |
| sleep 300 ms | 305 | 305 | 52.4% [49.3–55.5] | 610 (305–610) | 610 | 30.7 | 1.5 | 48% |
| sleep 1 s | 1005 | 1005 | 0.0% [0.0–0.4] | 1005 (1005–1005) | 1005 | 703 | 1.0 | 0% |
| sleep 2 s | 2005 | 2005 | 0.0% [0.0–0.4] | 2005 (2005–2005) | 2005 | 1703 | 1.0 | 0% |
| **cu-wait settle (quiet 100 ms, reaction 250 ms)** | 414 | 537 | 0.0% [0.0–0.4] | 414 (410–420) | 537 | 114 | 27.3 | ref |
| cu-wait settle (quiet 50 ms, reaction 250 ms) | 364 | 476 | 0.0% [0.0–0.4] | 364 (360–367) | 476 | 63.7 | 25.4 | 100% |
| cu-wait settle (quiet 100 ms, reaction 1000 ms) | 414 | 537 | 0.0% [0.0–0.4] | 414 (410–419) | 537 | 114 | 27.3 | 0% |

### `never` — the action has no visible effect

UI final content visible after: p50 0.00 ms, p90 0.00 ms, p99 0.00 ms.

| strategy | return p50 | return p99 | stale | TTCO p50 (95% CI) | TTCO p99 | overhead p50 | captures | beats ref |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| sleep 150 ms | 155 | 155 | 0.0% [0.0–0.4] | 155 (155–155) | 155 | 155 | 1.0 | 100% |
| sleep 300 ms | 305 | 305 | 0.0% [0.0–0.4] | 305 (305–305) | 305 | 305 | 1.0 | 0% |
| sleep 1 s | 1005 | 1005 | 0.0% [0.0–0.4] | 1005 (1005–1005) | 1005 | 1005 | 1.0 | 0% |
| sleep 2 s | 2005 | 2005 | 0.0% [0.0–0.4] | 2005 (2005–2005) | 2005 | 2005 | 1.0 | 0% |
| **cu-wait settle (quiet 100 ms, reaction 250 ms)** | 255 | 255 | 0.0% [0.0–0.4] | 255 (255–255) | 255 | 255 | 8.0 | ref |
| cu-wait settle (quiet 50 ms, reaction 250 ms) | 255 | 255 | 0.0% [0.0–0.4] | 255 (255–255) | 255 | 255 | 8.0 | 0% |
| cu-wait settle (quiet 100 ms, reaction 1000 ms) | 1005 | 1005 | 0.0% [0.0–0.4] | 1005 (1005–1005) | 1005 | 1005 | 19.0 | 0% |

### `120ms+spinner` — as 120ms, with a perpetual one-cell spinner elsewhere on screen (extra robustness profile)

UI final content visible after: p50 128 ms, p90 188 ms, p99 240 ms.

| strategy | return p50 | return p99 | stale | TTCO p50 (95% CI) | TTCO p99 | overhead p50 | captures | beats ref |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| sleep 150 ms | 155 | 155 | 28.3% [25.6–31.2] | 155 (155–155) | 310 | 39.4 | 1.3 | 100% |
| sleep 300 ms | 305 | 305 | 0.0% [0.0–0.4] | 305 (305–305) | 305 | 177 | 1.0 | 100% |
| sleep 1 s | 1005 | 1005 | 0.0% [0.0–0.4] | 1005 (1005–1005) | 1005 | 877 | 1.0 | 0% |
| sleep 2 s | 2005 | 2005 | 0.0% [0.0–0.4] | 2005 (2005–2005) | 2005 | 1877 | 1.0 | 0% |
| **cu-wait settle (quiet 100 ms, reaction 250 ms)** | 527 | 548 | 0.0% [0.0–0.4] | 527 (522–527) | 548 | 399 | 39.6 | ref |
| cu-wait settle (quiet 50 ms, reaction 250 ms) | 527 | 548 | 0.0% [0.0–0.4] | 527 (522–527) | 548 | 399 | 39.6 | 0% |
| cu-wait settle (quiet 100 ms, reaction 1000 ms) | 527 | 548 | 0.0% [0.0–0.4] | 527 (522–527) | 548 | 399 | 39.6 | 0% |

### Sensitivity to capture cost (cu-wait settle (quiet 100 ms, reaction 250 ms))

| profile | capture | return p50 | TTCO p50 | stale | captures |
|---|---:|---:|---:|---:|---:|
| `instant` | 5 ms | 122 | 122 | 0.0% | 8.0 |
| `instant` | 0.5 ms | 113 | 113 | 0.0% | 8.2 |
| `instant` | 20 ms | 160 | 160 | 0.0% | 6.0 |
| `30ms` | 5 ms | 145 | 145 | 0.0% | 9.4 |
| `30ms` | 0.5 ms | 159 | 159 | 0.0% | 9.8 |
| `30ms` | 20 ms | 160 | 160 | 0.0% | 6.4 |
| `120ms` | 5 ms | 288 | 288 | 0.7% | 11.7 |
| `120ms` | 0.5 ms | 261 | 261 | 0.6% | 12.1 |
| `120ms` | 20 ms | 308 | 308 | 0.8% | 8.6 |
| `400ms` | 5 ms | 255 | 556 | 95.5% | 20.5 |
| `400ms` | 0.5 ms | 250 | 520 | 96.2% | 22.3 |
| `400ms` | 20 ms | 270 | 545 | 95.8% | 15.6 |
| `animated` | 5 ms | 414 | 414 | 0.0% | 27.3 |
| `animated` | 0.5 ms | 410 | 410 | 0.0% | 33.5 |
| `animated` | 20 ms | 440 | 440 | 0.0% | 13.1 |
| `never` | 5 ms | 255 | 255 | 0.0% | 8.0 |
| `never` | 0.5 ms | 250 | 250 | 0.0% | 9.0 |
| `never` | 20 ms | 270 | 270 | 0.0% | 7.0 |
| `120ms+spinner` | 5 ms | 527 | 527 | 0.0% | 39.6 |
| `120ms+spinner` | 0.5 ms | 526 | 526 | 0.0% | 53.5 |
| `120ms+spinner` | 20 ms | 540 | 540 | 0.0% | 15.0 |
