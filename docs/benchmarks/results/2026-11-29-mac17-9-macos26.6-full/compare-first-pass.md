# cu-bench comparison

- base: `2026-11-29-mac17-9-macos26.6`
- new: `2026-11-29-mac17-9-macos26.6-full`
- thresholds: p50 +10%, p99 +25% (n ≥ 1000), noise floor 500 ns, rate change 1.0 pp

**9 regressed, 60 improved, 6 unchanged, 8 only in base, 37 only in new.**

| verdict | case | base p50 | new p50 | ratio | 95% CI | MW p | notes |
|---|---|---:|---:|---:|---|---:|---|
| **REGRESSED** | `A1/is-trusted cu T0 warm` | 458 ns | 300 ns | 0.655× | 0.655–0.672 | 0.000 | p99 +51.2% |
| **REGRESSED** | `I0/key-chord cu T0 warm` | 50.0 ns | 36.0 ns | 0.720× | 0.700–0.720 | 0.000 | p99 +52.5% |
| **REGRESSED** | `I0/type-100-ascii cu T0 warm` | 224 ns | 147 ns | 0.656× | 0.656–0.659 | 0.000 | p99 +68.8% |
| **REGRESSED** | `I0/type-100-unicode cu T0 warm` | 1.58 µs | 1.06 µs | 0.670× | 0.670–0.670 | 0.000 | p50 −33.0%; p99 +42.2% |
| **REGRESSED** | `I1/cursor cu T0 warm` | 104 ns | 71.0 ns | 0.683× | 0.702–0.721 | 0.000 | p99 +117.7% |
| **REGRESSED** | `P1/daemon-running-apps cu T1 warm` | 60.5 µs | 52.6 µs | 0.869× | 0.856–0.898 | 0.000 | p50 −13.1%; p99 +315.4% |
| **REGRESSED** | `X1/daemon-cursor-mock cu T1 warm` | 7.67 µs | 6.62 µs | 0.864× | 0.855–0.881 | 0.000 | p50 −13.6%; p99 +221.1% |
| **REGRESSED** | `X1/mcp-click-mock cu T1 warm` | 17.1 µs | 12.5 µs | 0.732× | 0.710–0.759 | 0.000 | p50 −26.8%; p99 +50.0% |
| **REGRESSED** | `X1/trait-call-mock cu T0 warm` | 6.00 ns | 41.0 ns | 6.833× | 5.857–6.833 | 0.001 | p99 +663.6% |
| improved | `A1/permissions cu T0 warm` | 12.0 ms | 83.0 ns | 0.000× | 0.000–0.000 | 0.000 | p50 −100.0% |
| improved | `C2/daemon-capture-shm-mock cu T1 warm` | 730 µs | 600 µs | 0.822× | 0.807–0.842 | 0.000 | p50 −17.8% |
| improved | `C5/box-2x-points cu T0 warm` | 234 µs | 173 µs | 0.739× | 0.714–0.771 | 0.000 | p50 −26.1% |
| improved | `C5/fit-claude cu T0 warm` | 2.22 ms | 1.29 ms | 0.582× | 0.562–0.599 | 0.000 | p50 −41.8% |
| improved | `C5/max-1280 cu T0 warm` | 231 µs | 181 µs | 0.784× | 0.753–0.811 | 0.000 | p50 −21.6% |
| improved | `C6/5k-jpeg80-claude+b64 cu T0 warm` | 4.67 ms | 2.57 ms | 0.550× | 0.512–0.588 | 0.000 | p50 −45.0% |
| improved | `C6/5k-png-native+b64 cu T0 warm` | 7.53 ms | 3.96 ms | 0.526× | 0.467–0.604 | 0.000 | p50 −47.4% |
| improved | `C6/base64-1MiB cu T0 warm` | 122 µs | 68.5 µs | 0.561× | 0.536–0.592 | 0.000 | p50 −43.9% |
| improved | `C6/encode-jpeg-claude cu T0 cold` | 4.79 ms | 2.50 ms | 0.523× | 0.406–0.606 | 0.000 | p50 −47.7% |
| improved | `C6/jpeg80-claude+b64 cu T0 warm` | 5.03 ms | 2.11 ms | 0.419× | 0.399–0.437 | 0.000 | p50 −58.1% |
| improved | `C6/jpeg80-max1280+b64 cu T0 warm` | 1.62 ms | 815 µs | 0.503× | 0.487–0.517 | 0.000 | p50 −49.7% |
| improved | `C6/jpeg80-native+b64 cu T0 warm` | 3.55 ms | 1.99 ms | 0.560× | 0.522–0.602 | 0.000 | p50 −44.0% |
| improved | `C6/jpeg80-openai-high+b64 cu T0 warm` | 2.93 ms | 1.60 ms | 0.547× | 0.524–0.571 | 0.000 | p50 −45.3% |
| improved | `C6/mcp-screenshot-mock cu T1 warm` | 7.01 ms | 4.80 ms | 0.684× | 0.664–0.701 | 0.000 | p50 −31.6% |
| improved | `C6/png-claude+b64 cu T0 warm` | 3.63 ms | 2.27 ms | 0.625× | 0.604–0.645 | 0.000 | p50 −37.5% |
| improved | `C6/png-native+b64 cu T0 warm` | 2.28 ms | 1.40 ms | 0.611× | 0.561–0.649 | 0.000 | p50 −38.9% |
| improved | `C6/png-points+b64 cu T0 warm` | 1.66 ms | 937 µs | 0.563× | 0.530–0.578 | 0.000 | p50 −43.7% |
| improved | `F1/observe+outline-electron cu T0 warm` | 208 µs | 113 µs | 0.542× | 0.529–0.554 | 0.000 | p50 −45.8% |
| improved | `F1/observe+outline-finder cu T0 warm` | 206 µs | 109 µs | 0.529× | 0.522–0.536 | 0.000 | p50 −47.1% |
| improved | `F1/observe+outline-safari cu T0 warm` | 85.5 µs | 49.7 µs | 0.581× | 0.574–0.588 | 0.000 | p50 −41.9% |
| improved | `F1/observe+outline-settings cu T0 warm` | 90.1 µs | 45.8 µs | 0.508× | 0.499–0.519 | 0.000 | p50 −49.2% |
| improved | `F1/observe+outline-synthetic-2k cu T0 warm` | 260 µs | 177 µs | 0.682× | 0.659–0.707 | 0.000 | p50 −31.8% |
| improved | `F1/observe-mock cu T0 cold` | 5.44 ms | 4.32 ms | 0.793× | 0.697–0.889 | 0.000 | p50 −20.7% |
| improved | `F1/raw-tree-json-finder cu T0 warm` | 122 µs | 92.2 µs | 0.755× | 0.739–0.770 | 0.000 | p50 −24.5% |
| improved | `F1/render-compact-finder cu T0 warm` | 44.5 µs | 31.4 µs | 0.705× | 0.694–0.711 | 0.000 | p50 −29.5% |
| improved | `F1/render-html-finder cu T0 warm` | 45.1 µs | 32.6 µs | 0.722× | 0.702–0.730 | 0.000 | p50 −27.8% |
| improved | `F1/render-json-finder cu T0 warm` | 48.8 µs | 33.8 µs | 0.691× | 0.684–0.696 | 0.000 | p50 −30.9% |
| improved | `F1/render-markdown-finder cu T0 warm` | 52.8 µs | 37.9 µs | 0.719× | 0.711–0.731 | 0.000 | p50 −28.1% |
| improved | `F1/render-outline-finder cu T0 warm` | 36.6 µs | 24.6 µs | 0.673× | 0.662–0.677 | 0.000 | p50 −32.7% |
| improved | `I1/cursor cu T0 cold` | 10.2 µs | 7.02 µs | 0.688× | 0.605–0.776 | 0.000 | p50 −31.2% |
| improved | `I1/daemon-cursor cu T1 warm` | 9.10 µs | 6.79 µs | 0.746× | 0.728–0.781 | 0.000 | p50 −25.4% |
| improved | `O1/ocr-accurate cu T0 warm` | 632 ms | 368 ms | 0.582× | 0.494–0.655 | 0.000 | p50 −41.8% |
| improved | `O1/ocr-accurate cu T0 cold` | 679 ms | 521 ms | 0.767× | 0.599–0.826 | 0.000 | p50 −23.3% |
| improved | `O1/ocr-fast cu T0 warm` | 116 ms | 82.7 ms | 0.715× | 0.660–0.746 | 0.000 | p50 −28.5% |
| improved | `O1/ocr-fast cu T0 cold` | 157 ms | 118 ms | 0.751× | 0.693–0.849 | 0.000 | p50 −24.9% |
| improved | `O2/ocr-accurate-region cu T0 warm` | 308 ms | 178 ms | 0.576× | 0.514–0.628 | 0.000 | p50 −42.4% |
| improved | `O2/ocr-fast-region cu T0 warm` | 40.1 ms | 26.5 ms | 0.660× | 0.643–0.675 | 0.000 | p50 −34.0% |
| improved | `P1/daemon-windows cu T1 warm` | 617 µs | 10.1 µs | 0.016× | 0.016–0.017 | 0.000 | p50 −98.4% |
| improved | `P1/mcp-list-apps cu T1 warm` | 116 µs | 80.2 µs | 0.690× | 0.645–0.728 | 0.000 | p50 −31.0% |
| improved | `P1/mcp-list-windows cu T1 warm` | 921 µs | 169 µs | 0.184× | 0.181–0.187 | 0.000 | p50 −81.6% |
| improved | `P1/running-apps cu T0 warm` | 195 µs | 38.5 µs | 0.198× | 0.193–0.201 | 0.000 | p50 −80.2% |
| improved | `P1/running-apps cu T0 cold` | 24.3 ms | 14.0 ms | 0.577× | 0.509–0.636 | 0.000 | p50 −42.3% |
| improved | `P1/windows cu T0 warm` | 622 µs | 1.79 µs | 0.003× | 0.003–0.003 | 0.000 | p50 −99.7% |
| improved | `P1/windows cu T0 cold` | 18.0 ms | 12.7 ms | 0.708× | 0.676–0.762 | 0.000 | p50 −29.2% |
| improved | `Q1/fuzzy-find-best cu T0 warm` | 52.2 µs | 29.7 µs | 0.568× | 0.562–0.578 | 0.000 | p50 −43.2% |
| improved | `Q1/index-build cu T0 warm` | 52.2 µs | 3.83 µs | 0.073× | 0.072–0.074 | 0.000 | p50 −92.7% |
| improved | `Q1/select-all-buttons cu T0 warm` | 7.62 µs | 3.00 µs | 0.393× | 0.372–0.399 | 0.000 | p50 −60.7% |
| improved | `Q1/select-button-10k cu T0 warm` | 210 µs | 61.4 µs | 0.292× | 0.254–0.325 | 0.000 | p50 −70.8% |
| improved | `Q1/select-row-has-text cu T0 warm` | 19.3 µs | 11.0 µs | 0.567× | 0.562–0.576 | 0.000 | p50 −43.3% |
| improved | `Q1/select-search-field cu T0 warm` | 12.8 µs | 5.67 µs | 0.442× | 0.438–0.446 | 0.000 | p50 −55.8% |
| improved | `Q2/find-by-id-10k cu T0 warm` | 29.6 µs | 19.5 µs | 0.657× | 0.641–0.665 | 0.000 | p50 −34.3% |
| improved | `Q3/hit-test-10k cu T0 warm` | 28.2 µs | 18.4 µs | 0.653× | 0.647–0.662 | 0.000 | p50 −34.7% |
| improved | `X1/backend cu T0 cold` | 29.1 ms | 21.3 ms | 0.731× | 0.710–0.795 | 0.000 | p50 −26.9% |
| improved | `X1/daemon-batch10-mock cu T1 warm` | 12.9 µs | 9.58 µs | 0.744× | 0.712–0.757 | 0.000 | p50 −25.6% |
| improved | `X1/daemon-click-mock cu T1 warm` | 8.38 µs | 6.96 µs | 0.831× | 0.813–0.845 | 0.000 | p50 −16.9% |
| improved | `X1/daemon-ping cu T1 warm` | 8.29 µs | 6.50 µs | 0.784× | 0.766–0.799 | 0.000 | p50 −21.6% |
| improved | `X1/mcp-ping cu T1 warm` | 9.12 µs | 7.42 µs | 0.813× | 0.802–0.829 | 0.000 | p50 −18.7% |
| improved | `X1/mcp-tools-list cu T1 warm` | 273 µs | 159 µs | 0.584× | 0.575–0.595 | 0.000 | p50 −41.6% |
| improved | `X1/noop osascript T2 warm` | 63.3 ms | 43.6 ms | 0.688× | 0.669–0.704 | 0.000 | p50 −31.2% |
| improved | `X1/spawn-floor true T2 warm` | 1.93 ms | 1.19 ms | 0.618× | 0.573–0.663 | 0.000 | p50 −38.2% |
| only in new | `A2/element-at-centre cu T0 warm` | - | 171 µs | - | - | - |  |
| only in new | `A3/focused-element cu T0 warm` | - | 86.6 µs | - | - | - |  |
| only in new | `A4/Finder-full cu T0 warm` | - | 475 ms | - | - | - |  |
| only in new | `A4/Finder-limited-200 cu T0 warm` | - | 12.9 ms | - | - | - |  |
| only in new | `A4/Finder-visible cu T0 warm` | - | 22.7 ms | - | - | - |  |
| only in new | `A4/ax-tree-frontmost cu T0 cold` | - | 60.5 ms | - | - | - |  |
| only in new | `C1/cli-displays cu T2 warm` | - | 40.1 ms | - | - | - |  |
| unchanged | `C1/daemon-displays cu T1 warm` | - | 79.4 µs | - | - | - | no raw samples: no CI |
| unchanged | `C1/displays cu T0 warm` | - | 66.0 µs | - | - | - | no raw samples: no CI |
| unchanged | `C1/displays cu T0 cold` | - | 13.4 ms | - | - | - | no raw samples: no CI |
| only in base | `C1/spawn-displays cu T2 warm` | - | - | - | - | - |  |
| only in new | `C2/capture-cached cu T0 warm` | - | 42.0 ns | - | - | - |  |
| only in new | `C2/capture-fresh cu T0 warm` | - | 25.0 ms | - | - | - |  |
| only in new | `C2/capture-fresh cu T0 cold` | - | 163 ms | - | - | - |  |
| only in new | `C2/jpg-file screencapture T2 warm` | - | 107 ms | - | - | - |  |
| only in new | `C2/png-file screencapture T2 warm` | - | 179 ms | - | - | - |  |
| only in new | `C3/capture-window-frontmost cu T0 warm` | - | 42.9 ms | - | - | - |  |
| only in new | `C4/capture-region-400x300 cu T0 warm` | - | 24.5 ms | - | - | - |  |
| only in new | `C4/region-400x300-png screencapture T2 warm` | - | 94.5 ms | - | - | - |  |
| only in new | `C6/capture+jpeg80-claude+b64 cu T0 warm` | - | 28.9 ms | - | - | - |  |
| only in base | `C6/spawn-encode-jpeg-claude cu T2 warm` | 92.6 ms | - | - | - | - |  |
| only in new | `F1/cli-thin-tree-mock cu T2 warm` | - | 8.96 ms | - | - | - |  |
| only in new | `F1/cli-tree-mock cu T2 warm` | - | 11.7 ms | - | - | - |  |
| only in new | `F1/observe-live cu T0 warm` | - | 20.4 ms | - | - | - |  |
| only in base | `F1/spawn-observe-mock cu T2 warm` | 13.2 ms | - | - | - | - |  |
| only in new | `F2/observer-delta-finder cu T0 warm` | - | 116 µs | - | - | - |  |
| unchanged | `I0/click cu T0 warm` | 18.0 ns | 13.0 ns | 0.722× | 0.667–0.722 | 0.000 |  |
| only in new | `I1/ffi-cursor-system cu T0 warm` | - | 70.0 ns | - | - | - |  |
| only in base | `I1/spawn-cursor cu T2 warm` | 35.2 ms | - | - | - | - |  |
| only in base | `O1/spawn-ocr-fast cu T2 warm` | 263 ms | - | - | - | - |  |
| only in new | `P1/cli-apps cu T2 warm` | - | 40.1 ms | - | - | - |  |
| only in new | `P1/cli-thin-windows-daemon cu T2 warm` | - | 3.89 ms | - | - | - |  |
| only in new | `P1/cli-windows cu T2 warm` | - | 39.5 ms | - | - | - |  |
| only in new | `P1/cli-windows-daemon cu T2 warm` | - | 7.15 ms | - | - | - |  |
| only in new | `P1/ffi-windows-json-system cu T0 warm` | - | 12.0 µs | - | - | - |  |
| unchanged | `P1/frontmost cu T0 warm` | 1.46 µs | 1.04 µs | 0.714× | 0.685–0.714 | 0.000 |  |
| only in base | `P1/spawn-running-apps cu T2 warm` | 60.5 ms | - | - | - | - |  |
| only in base | `P1/spawn-windows cu T2 warm` | 53.1 ms | - | - | - | - |  |
| only in new | `W1/settle-cpu-120ms-2560x1600 cu T0 warm` | - | 309 µs | - | - | - |  |
| only in new | `W1/settle-cpu-never-2560x1600 cu T0 warm` | - | 3.71 µs | - | - | - |  |
| unchanged | `X1/action-json-dispatch-mock cu T0 warm` | 220 ns | 154 ns | 0.700× | 0.682–0.700 | 0.000 |  |
| only in new | `X1/cli-click-mock cu T2 warm` | - | 11.3 ms | - | - | - |  |
| only in new | `X1/cli-thin-click-mock cu T2 warm` | - | 8.53 ms | - | - | - |  |
| only in new | `X1/cli-thin-version cu T2 warm` | - | 3.34 ms | - | - | - |  |
| only in new | `X1/cli-version cu T2 warm` | - | 5.91 ms | - | - | - |  |
| only in new | `X1/ffi-abi-version cu T0 warm` | - | 0.00 ns | - | - | - |  |
| only in new | `X1/ffi-click-mock cu T0 warm` | - | 19.0 ns | - | - | - |  |
| only in new | `X1/ffi-cursor-mock cu T0 warm` | - | 5.00 ns | - | - | - |  |
| only in new | `X1/ffi-error-path cu T0 warm` | - | 141 ns | - | - | - |  |
| only in new | `X1/ffi-perform-json-mock cu T0 warm` | - | 159 ns | - | - | - |  |
| only in base | `X1/spawn-noop cu T2 warm` | 6.78 ms | - | - | - | - |  |
