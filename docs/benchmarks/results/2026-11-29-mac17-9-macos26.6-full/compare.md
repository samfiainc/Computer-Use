# cu-bench comparison

- base: `2026-11-29-mac17-9-macos26.6-permissions`
- new: `2026-11-29-mac17-9-macos26.6-full`
- thresholds: p50 +10%, p99 +25% (n ≥ 1000), noise floor 500 ns, rate change 1.0 pp

**18 regressed, 14 improved, 69 unchanged, 0 only in base, 11 only in new.**

| verdict | case | base p50 | new p50 | ratio | 95% CI | MW p | notes |
|---|---|---:|---:|---:|---|---:|---|
| **REGRESSED** | `A1/is-trusted cu T0 warm` | 321 ns | 300 ns | 0.935× | 0.926–0.978 | 0.000 | p99 +101.1% |
| **REGRESSED** | `A3/focused-element cu T0 warm` | 96.0 µs | 86.6 µs | 0.902× | 0.857–0.916 | 0.000 | p50 −9.8%; ok rate 90.0% → 80.0% |
| **REGRESSED** | `A4/Finder-full cu T0 warm` | 177 ms | 475 ms | 2.687× | 1.742–3.222 | 0.000 | p50 +168.7% |
| **REGRESSED** | `C4/region-400x300-png screencapture T2 warm` | 85.3 ms | 94.5 ms | 1.108× | 1.053–1.157 | 0.000 | p50 +10.8% |
| **REGRESSED** | `C5/box-2x-points cu T0 warm` | 174 µs | 173 µs | 0.994× | 0.967–1.034 | 0.503 | p99 +141.0% |
| **REGRESSED** | `C5/max-1280 cu T0 warm` | 174 µs | 181 µs | 1.042× | 1.013–1.070 | 0.000 | p99 +53.0% |
| **REGRESSED** | `C6/base64-1MiB cu T0 warm` | 62.2 µs | 68.5 µs | 1.102× | 1.054–1.212 | 0.000 | p50 +10.2%; p99 +31.2% |
| **REGRESSED** | `C6/jpeg80-max1280+b64 cu T0 warm` | 832 µs | 815 µs | 0.979× | 0.965–0.991 | 0.000 | p99 +78.4% |
| **REGRESSED** | `I0/click cu T0 warm` | 13.0 ns | 13.0 ns | 1.000× | 0.923–1.000 | 0.017 | p99 +28.7% |
| **REGRESSED** | `I0/type-100-unicode cu T0 warm` | 1.08 µs | 1.06 µs | 0.981× | 0.981–0.981 | 0.198 | p99 +30.3% |
| **REGRESSED** | `P1/daemon-running-apps cu T1 warm` | 47.2 µs | 52.6 µs | 1.114× | 1.095–1.142 | 0.000 | p50 +11.4%; p99 +384.2% |
| **REGRESSED** | `Q1/index-build cu T0 warm` | 3.83 µs | 3.83 µs | 1.000× | 0.989–1.011 | 0.076 | p99 +25.3% |
| **REGRESSED** | `X1/daemon-batch10-mock cu T1 warm` | 8.58 µs | 9.58 µs | 1.116× | 1.041–1.134 | 0.134 | p50 +11.6% |
| **REGRESSED** | `X1/daemon-cursor-mock cu T1 warm` | 6.83 µs | 6.62 µs | 0.970× | 0.961–0.988 | 0.935 | p99 +791.6% |
| **REGRESSED** | `X1/ffi-error-path cu T0 warm` | 151 ns | 141 ns | 0.934× | 0.922–0.954 | 0.000 | p99 +38.8% |
| **REGRESSED** | `X1/ffi-perform-json-mock cu T0 warm` | 141 ns | 159 ns | 1.128× | 1.104–1.128 | 0.000 | p99 +119.0% |
| **REGRESSED** | `X1/mcp-click-mock cu T1 warm` | 13.2 µs | 12.5 µs | 0.953× | 0.940–0.994 | 0.523 | p99 +332.7% |
| **REGRESSED** | `X1/mcp-ping cu T1 warm` | 7.58 µs | 7.42 µs | 0.978× | 0.957–0.989 | 0.001 | p99 +33.9% |
| improved | `A1/permissions cu T0 warm` | 7.81 ms | 83.0 ns | 0.000× | 0.000–0.000 | 0.000 | p50 −100.0% |
| improved | `A2/element-at-centre cu T0 warm` | 189 µs | 171 µs | 0.903× | 0.873–0.944 | 0.000 | p50 −9.7% |
| improved | `A4/Finder-limited-200 cu T0 warm` | 17.1 ms | 12.9 ms | 0.754× | 0.727–0.778 | 0.000 | p50 −24.6% |
| improved | `A4/Finder-visible cu T0 warm` | 29.3 ms | 22.7 ms | 0.774× | 0.743–0.793 | 0.000 | p50 −22.6% |
| improved | `A4/ax-tree-frontmost cu T0 cold` | 72.3 ms | 60.5 ms | 0.837× | 0.570–0.946 | 0.004 | p50 −16.3% |
| improved | `C1/daemon-displays cu T1 warm` | 98.8 µs | 79.4 µs | 0.804× | 0.742–0.856 | 0.000 | p50 −19.6% |
| improved | `C2/capture-fresh cu T0 warm` | 149 ms | 25.0 ms | 0.169× | 0.165–0.172 | 0.000 | p50 −83.1% |
| improved | `C2/capture-fresh cu T0 cold` | 3.21 s | 163 ms | 0.051× | 0.049–0.098 | 0.004 | p50 −94.9% |
| improved | `C4/capture-region-400x300 cu T0 warm` | 149 ms | 24.5 ms | 0.164× | 0.158–0.170 | 0.000 | p50 −83.6% |
| improved | `C6/capture+jpeg80-claude+b64 cu T0 warm` | 150 ms | 28.9 ms | 0.193× | 0.191–0.195 | 0.000 | p50 −80.7% |
| improved | `C6/encode-jpeg-claude cu T0 cold` | 2.75 ms | 2.50 ms | 0.909× | 0.829–0.971 | 0.042 | p50 −9.1% |
| improved | `F1/observe-live cu T0 warm` | 30.2 ms | 20.4 ms | 0.673× | 0.627–0.718 | 0.000 | p50 −32.7% |
| improved | `F1/observe-mock cu T0 cold` | 4.92 ms | 4.32 ms | 0.878× | 0.734–0.979 | 0.014 | p50 −12.2% |
| improved | `Q1/select-row-has-text cu T0 warm` | 12.2 µs | 11.0 µs | 0.895× | 0.885–0.917 | 0.000 | p50 −10.5% |
| only in new | `C1/cli-displays cu T2 warm` | - | 40.1 ms | - | - | - |  |
| unchanged | `C1/displays cu T0 warm` | 69.0 µs | 66.0 µs | 0.956× | 0.927–0.965 | 0.000 |  |
| unchanged | `C1/displays cu T0 cold` | 16.0 ms | 13.4 ms | 0.838× | 0.673–1.067 | 0.240 |  |
| unchanged | `C2/capture-cached cu T0 warm` | 42.0 ns | 42.0 ns | 1.000× | 1.000–1.000 | 0.072 |  |
| unchanged | `C2/daemon-capture-shm-mock cu T1 warm` | 559 µs | 600 µs | 1.073× | 1.058–1.107 | 0.000 |  |
| unchanged | `C2/jpg-file screencapture T2 warm` | 106 ms | 107 ms | 1.004× | 0.950–1.077 | 0.162 |  |
| unchanged | `C2/png-file screencapture T2 warm` | 165 ms | 179 ms | 1.085× | 1.027–1.133 | 0.000 |  |
| unchanged | `C3/capture-window-frontmost cu T0 warm` | 41.6 ms | 42.9 ms | 1.030× | 1.014–1.048 | 0.000 |  |
| unchanged | `C5/fit-claude cu T0 warm` | 1.30 ms | 1.29 ms | 0.989× | 0.970–1.003 | 0.074 |  |
| unchanged | `C6/5k-jpeg80-claude+b64 cu T0 warm` | 2.65 ms | 2.57 ms | 0.972× | 0.954–1.003 | 0.016 |  |
| unchanged | `C6/5k-png-native+b64 cu T0 warm` | 4.00 ms | 3.96 ms | 0.990× | 0.926–1.055 | 0.592 |  |
| unchanged | `C6/jpeg80-claude+b64 cu T0 warm` | 2.11 ms | 2.11 ms | 0.996× | 0.979–1.009 | 0.317 |  |
| unchanged | `C6/jpeg80-native+b64 cu T0 warm` | 1.97 ms | 1.99 ms | 1.009× | 0.980–1.042 | 0.110 |  |
| unchanged | `C6/jpeg80-openai-high+b64 cu T0 warm` | 1.59 ms | 1.60 ms | 1.006× | 0.988–1.019 | 0.682 |  |
| unchanged | `C6/mcp-screenshot-mock cu T1 warm` | 4.79 ms | 4.80 ms | 1.001× | 0.967–1.030 | 0.234 |  |
| unchanged | `C6/png-claude+b64 cu T0 warm` | 2.23 ms | 2.27 ms | 1.015× | 1.002–1.025 | 0.036 |  |
| unchanged | `C6/png-native+b64 cu T0 warm` | 1.36 ms | 1.40 ms | 1.022× | 0.971–1.061 | 0.721 |  |
| unchanged | `C6/png-points+b64 cu T0 warm` | 942 µs | 937 µs | 0.995× | 0.980–1.003 | 0.010 |  |
| only in new | `F1/cli-thin-tree-mock cu T2 warm` | - | 8.96 ms | - | - | - |  |
| only in new | `F1/cli-tree-mock cu T2 warm` | - | 11.7 ms | - | - | - |  |
| unchanged | `F1/observe+outline-electron cu T0 warm` | 109 µs | 113 µs | 1.038× | 1.016–1.050 | 0.510 |  |
| unchanged | `F1/observe+outline-finder cu T0 warm` | 103 µs | 109 µs | 1.062× | 1.039–1.078 | 0.004 |  |
| unchanged | `F1/observe+outline-safari cu T0 warm` | 48.2 µs | 49.7 µs | 1.031× | 1.014–1.046 | 0.000 |  |
| unchanged | `F1/observe+outline-settings cu T0 warm` | 43.9 µs | 45.8 µs | 1.041× | 1.021–1.065 | 0.000 |  |
| unchanged | `F1/observe+outline-synthetic-2k cu T0 warm` | 179 µs | 177 µs | 0.991× | 0.956–1.032 | 0.170 |  |
| unchanged | `F1/raw-tree-json-finder cu T0 warm` | 87.7 µs | 92.2 µs | 1.052× | 1.035–1.074 | 0.000 |  |
| unchanged | `F1/render-compact-finder cu T0 warm` | 31.3 µs | 31.4 µs | 1.003× | 0.980–1.012 | 0.636 |  |
| unchanged | `F1/render-html-finder cu T0 warm` | 31.8 µs | 32.6 µs | 1.025× | 1.017–1.032 | 0.014 |  |
| unchanged | `F1/render-json-finder cu T0 warm` | 33.5 µs | 33.8 µs | 1.009× | 0.995–1.015 | 0.150 |  |
| unchanged | `F1/render-markdown-finder cu T0 warm` | 39.6 µs | 37.9 µs | 0.958× | 0.949–0.968 | 0.000 |  |
| unchanged | `F1/render-outline-finder cu T0 warm` | 25.5 µs | 24.6 µs | 0.966× | 0.954–0.973 | 0.000 |  |
| unchanged | `F2/observer-delta-finder cu T0 warm` | 115 µs | 116 µs | 1.006× | 0.990–1.022 | 0.128 |  |
| unchanged | `I0/key-chord cu T0 warm` | 36.0 ns | 36.0 ns | 1.000× | 0.972–1.029 | 0.868 |  |
| unchanged | `I0/type-100-ascii cu T0 warm` | 149 ns | 147 ns | 0.987× | 0.987–1.014 | 0.035 |  |
| unchanged | `I1/cursor cu T0 warm` | 71.0 ns | 71.0 ns | 1.000× | 1.028–1.028 | 0.000 |  |
| unchanged | `I1/cursor cu T0 cold` | 7.73 µs | 7.02 µs | 0.908× | 0.832–1.006 | 0.006 |  |
| unchanged | `I1/daemon-cursor cu T1 warm` | 7.08 µs | 6.79 µs | 0.959× | 0.925–0.985 | 0.020 |  |
| unchanged | `I1/ffi-cursor-system cu T0 warm` | 71.0 ns | 70.0 ns | 0.986× | 0.986–1.000 | 0.784 |  |
| unchanged | `O1/ocr-accurate cu T0 warm` | 371 ms | 368 ms | 0.992× | 0.962–1.014 | 0.626 |  |
| unchanged | `O1/ocr-accurate cu T0 cold` | 526 ms | 521 ms | 0.990× | 0.942–1.049 | 0.718 |  |
| unchanged | `O1/ocr-fast cu T0 warm` | 83.7 ms | 82.7 ms | 0.989× | 0.974–1.005 | 0.574 |  |
| unchanged | `O1/ocr-fast cu T0 cold` | 117 ms | 118 ms | 1.005× | 0.946–1.101 | 0.610 |  |
| unchanged | `O2/ocr-accurate-region cu T0 warm` | 180 ms | 178 ms | 0.986× | 0.956–1.001 | 0.224 |  |
| unchanged | `O2/ocr-fast-region cu T0 warm` | 26.5 ms | 26.5 ms | 0.998× | 0.990–1.007 | 0.310 |  |
| only in new | `P1/cli-apps cu T2 warm` | - | 40.1 ms | - | - | - |  |
| only in new | `P1/cli-thin-windows-daemon cu T2 warm` | - | 3.89 ms | - | - | - |  |
| only in new | `P1/cli-windows cu T2 warm` | - | 39.5 ms | - | - | - |  |
| only in new | `P1/cli-windows-daemon cu T2 warm` | - | 7.15 ms | - | - | - |  |
| unchanged | `P1/daemon-windows cu T1 warm` | 10.9 µs | 10.1 µs | 0.931× | 0.898–0.961 | 0.005 |  |
| unchanged | `P1/ffi-windows-json-system cu T0 warm` | 11.0 µs | 12.0 µs | 1.087× | 1.059–1.091 | 0.000 |  |
| unchanged | `P1/frontmost cu T0 warm` | 1.04 µs | 1.04 µs | 1.000× | 0.961–1.042 | 0.430 |  |
| unchanged | `P1/mcp-list-apps cu T1 warm` | 72.9 µs | 80.2 µs | 1.100× | 1.073–1.134 | 0.000 |  |
| unchanged | `P1/mcp-list-windows cu T1 warm` | 161 µs | 169 µs | 1.053× | 1.038–1.070 | 0.000 |  |
| unchanged | `P1/running-apps cu T0 warm` | 37.2 µs | 38.5 µs | 1.035× | 1.020–1.041 | 0.000 |  |
| unchanged | `P1/running-apps cu T0 cold` | 14.5 ms | 14.0 ms | 0.967× | 0.856–1.058 | 0.429 |  |
| unchanged | `P1/windows cu T0 warm` | 1.79 µs | 1.79 µs | 1.000× | 0.977–1.000 | 0.016 |  |
| unchanged | `P1/windows cu T0 cold` | 12.7 ms | 12.7 ms | 0.999× | 0.888–1.071 | 0.569 |  |
| unchanged | `Q1/fuzzy-find-best cu T0 warm` | 29.3 µs | 29.7 µs | 1.011× | 0.997–1.023 | 0.970 |  |
| unchanged | `Q1/select-all-buttons cu T0 warm` | 2.83 µs | 3.00 µs | 1.059× | 1.000–1.074 | 0.272 |  |
| unchanged | `Q1/select-button-10k cu T0 warm` | 61.3 µs | 61.4 µs | 1.003× | 0.952–1.042 | 0.372 |  |
| unchanged | `Q1/select-search-field cu T0 warm` | 5.67 µs | 5.67 µs | 1.000× | 0.965–1.015 | 0.000 |  |
| unchanged | `Q2/find-by-id-10k cu T0 warm` | 18.5 µs | 19.5 µs | 1.049× | 1.025–1.062 | 0.000 |  |
| unchanged | `Q3/hit-test-10k cu T0 warm` | 18.7 µs | 18.4 µs | 0.987× | 0.976–1.002 | 0.000 |  |
| unchanged | `W1/settle-cpu-120ms-2560x1600 cu T0 warm` | 302 µs | 309 µs | 1.024× | 0.973–1.088 | 0.178 |  |
| unchanged | `W1/settle-cpu-never-2560x1600 cu T0 warm` | 3.81 µs | 3.71 µs | 0.973× | 0.935–1.022 | 0.143 |  |
| unchanged | `X1/action-json-dispatch-mock cu T0 warm` | 159 ns | 154 ns | 0.969× | 0.943–0.987 | 0.000 |  |
| unchanged | `X1/backend cu T0 cold` | 22.0 ms | 21.3 ms | 0.968× | 0.921–1.017 | 0.181 |  |
| only in new | `X1/cli-click-mock cu T2 warm` | - | 11.3 ms | - | - | - |  |
| only in new | `X1/cli-thin-click-mock cu T2 warm` | - | 8.53 ms | - | - | - |  |
| only in new | `X1/cli-thin-version cu T2 warm` | - | 3.34 ms | - | - | - |  |
| only in new | `X1/cli-version cu T2 warm` | - | 5.91 ms | - | - | - |  |
| unchanged | `X1/daemon-click-mock cu T1 warm` | 6.96 µs | 6.96 µs | 1.000× | 0.959–1.015 | 0.433 |  |
| unchanged | `X1/daemon-ping cu T1 warm` | 6.75 µs | 6.50 µs | 0.963× | 0.933–0.972 | 0.001 |  |
| unchanged | `X1/ffi-abi-version cu T0 warm` | 0.00 ns | 0.00 ns | - | - | 0.574 |  |
| unchanged | `X1/ffi-click-mock cu T0 warm` | 19.0 ns | 19.0 ns | 1.000× | 1.000–1.000 | 0.008 |  |
| unchanged | `X1/ffi-cursor-mock cu T0 warm` | 5.00 ns | 5.00 ns | 1.000× | 1.000–1.000 | 0.000 |  |
| unchanged | `X1/mcp-tools-list cu T1 warm` | 170 µs | 159 µs | 0.936× | 0.926–0.954 | 0.000 |  |
| unchanged | `X1/noop osascript T2 warm` | 44.1 ms | 43.6 ms | 0.987× | 0.962–1.016 | 0.753 |  |
| unchanged | `X1/spawn-floor true T2 warm` | 1.20 ms | 1.19 ms | 0.996× | 0.903–1.080 | 0.317 |  |
| unchanged | `X1/trait-call-mock cu T0 warm` | 41.0 ns | 41.0 ns | 1.000× | - | 0.406 |  |
