# cu

`cu` is the command-line front end of the computer-use toolkit. It lets a person, a shell script or
an agent harness see and control a Mac: screenshots, mouse and keyboard, accessibility trees,
selectors, OCR, apps and windows, scripts, an MCP server and a persistent daemon. All of it runs
through one binary that starts in a few milliseconds (see [Startup time](#startup-time)).

```sh
cargo install --path crates/cu-cli     # installs `cu`
cu doctor                              # first-run check: what to grant, to which app; latency table
cu tree                                # what is on screen, with numbered elements
cu click-element 4 --observe diff      # press element [4], wait until the UI is stable, print what changed
cu screenshot --max-dim 1280 -o shot.png
cu mcp config claude-code              # the snippet that registers `cu mcp` with an MCP client
```

Coordinates are global logical points, with the origin at the top-left of the main display and y
increasing downward.

## Permissions

macOS grants Screen Recording and Accessibility to the app that launches `cu`, usually your
terminal or the agent host, not to the `cu` binary. `cu doctor` is the guided first run: it checks
the build, macOS, the daemon and each permission, names the exact app to enable (through
`cu_apps::permissions::attribution()`, which asks the same responsibility API that TCC uses) and
then times the read-only primitives. It is read-only: nothing is clicked, typed, launched or
prompted for.

```sh
cu doctor                               # --no-latency skips the timing table, --iterations N
cu permissions                          # what is granted, and to whom macOS attributes it
cu permissions explain accessibility    # where to enable it and what to do afterwards
cu permissions open accessibility       # open the right System Settings pane
cu permissions request screen-recording # ask once with the system prompt
```

When commands go through a daemon, the daemon is the process that touches the machine, so
`cu permissions` and `cu doctor` report **the daemon's** grants (`"scope": "daemon"`, with its pid
and executable), next to this process's own under `process`. A daemon can be asked about
Accessibility (`is_trusted`) and Screen Recording (a 16-pixel in-memory capture) without acting;
`post_events` and `input_monitoring` have no read-only probe over the daemon protocol and are
reported as `unknown`. A command that needs a missing permission exits with code 4 and prints a
hint. It never prompts again by itself.

## Global options

These work before or after the command name:

| Option | Meaning |
|---|---|
| `--json` | One JSON object per command on stdout (see [Output](#output)) |
| `--mock` / `CU_MOCK=1` | Run against an in-memory mock computer: for tests and demos, touches nothing |
| `--daemon` / `--no-daemon` | Require the daemon, or never use it (default: use it if its socket is live) |
| `--socket PATH` | Daemon socket (default `$CU_DAEMON_SOCKET`, else `~/.cu/run/daemon.sock`) |
| `--dry-run` | Validate and log actions through the safety guard, but perform none |
| `--policy FILE\|PRESET` / `CU_POLICY` | A cu-safety policy file (TOML or JSON), or a preset: `read-only`, `single-app:<bundle>`, `browser-only`, `supervised` (see [Safety](#safety)) |
| `-q`, `--quiet` | Print nothing on success |
| `--timing` | Print the command's wall time to stderr |

**Backend selection.** `--mock` uses the mock computer. Otherwise, if a daemon socket exists and
answers, commands go through it, so a one-shot `cu click` costs a socket round trip and skips
building capture and accessibility state. Without a daemon, `cu` drives the machine in-process
through `computer_use::system_backend()`. The backend is built lazily, so `cu --help`,
`completions`, `report` and `daemon status` never construct it.

## Commands

| Area | Commands |
|---|---|
| Seeing | `screenshot`, `tree`, `observe`, `find`, `ocr`, `find-text`, `displays`, `windows`, `apps` |
| Acting | `click`, `move`, `drag`, `scroll`, `type`, `key`, `click-element`, `press`, `set-value`, `focus-element` |
| Apps | `launch`, `activate`, `quit`, `hide`, `unhide`, `focus-window`, `open` |
| Flow | `wait`, `run` (alias `session`) |
| Setup | `permissions`, `doctor`, `mcp`, `daemon`, `policy`, `bench`, `completions`, `version`, `help` |
| Trajectories | `record`, `replay`, `report`, `trajectory` (alias `traj`) |

`cu help <command>` (or `cu <command> --help`) lists every option.

### Seeing

```sh
cu screenshot -o shot.png                       # main display, native resolution, PNG
cu screenshot --window 1234 --max-dim 1024 --format jpeg --quality 80 -o w.jpg
cu screenshot --region 0,0,800,600 --base64     # or --data-url; piped stdout gets raw bytes
cu tree                                         # indexed outline of the frontmost app
cu tree --format compact --coords point --budget 800
cu tree --format raw --app Safari               # the full cu-core Tree as JSON
cu observe --ocr auto                           # app, windows, focus + tree, OCR-fused if poor
cu find 'window[title~="settings"] button"Save":enabled'
cu find --fuzzy 'save button'
cu ocr --min-confidence 0.5
cu find-text "Sign in" --click
cu windows --app Finder; cu apps; cu displays
```

`tree` and `observe` number interactive elements (`[4] button "OK"`). Selectors follow
[`crates/cu-query/SELECTORS.md`](../cu-query/SELECTORS.md).

### Acting

```sh
cu click 640 400                  # --right, --double, --count 3, --button middle, --mods cmd,shift
cu click                          # where the cursor is
cu move 100 200
cu drag 100 100 400 300 --duration 300
cu scroll down 300                # up/down/left/right [POINTS], or DX DY, or DY; --at X,Y
cu type "hello world" --submit    # layout independent; --stdin reads the text from stdin
cu key cmd+shift+t return --repeat 2
cu click-element 4                # TARGET: mark index, id:<element id>, or a selector
cu click-element 'button"OK"' --mouse
cu press 7 --action AXShowMenu
cu set-value textfield "Sam"
cu focus-element id:ax:1234
```

`click-element` uses an accessibility press when the element supports one. That works on
occluded windows and leaves the mouse where it is. Otherwise it clicks the element's centre.

### Act, settle, observe

Every acting command (the pointer, keyboard, element and app commands, and `find-text --click`)
takes the same flags, so one invocation performs, waits until the UI is actually stable, and
prints what it looks like now:

```sh
cu click 640 400 --settle                  # "settled after 180 ms (12.5% of the screen changed)"
cu key cmd+s --settle                      # "nothing changed (waited 252 ms)": the key did nothing
cu click-element 4 --observe tree          # settle, then the numbered outline (as `cu tree`)
cu type "hello" --observe diff             # settle, then only what changed in the outline
cu launch Safari --observe screenshot --observe-output after.png
```

| Flag | Meaning |
|---|---|
| `--settle` | Wait until the screen has stopped changing, or until it is clear that nothing will happen |
| `--observe none\|tree\|diff\|screenshot` | Also print the settled UI (implies `--settle`) |
| `--settle-timeout MS` | Stop waiting after MS (default 3000); the result is then `unsettled` |
| `--settle-quiet MS` | How long the screen must stay unchanged (default 100; 200 through a daemon) |
| `--observe-output PATH` | Where `--observe screenshot` writes its PNG (with `--json` the image is base64 otherwise) |

The wait is cu-wait's settle: it compares frames against a baseline taken before the action,
ignores carets and spinners, backs off adaptively, and gives a UI 250 ms to start reacting before
it concludes that nothing happened. The three outcomes are reported distinctly:

| Text | `--json` (`result.settle.effect`) | Meaning |
|---|---|---|
| `settled after N ms` | `settled` | The screen changed and went quiet |
| `still changing after N ms` | `unsettled` | It was still changing at `--settle-timeout` |
| `nothing changed (waited N ms)` | `no_change` | The action had no visible effect: re-observe rather than retry |

In JSON the result gains `changed` (bool), `settle` (`effect`, `changed`, `nothing_changed`,
`stable`, `elapsed_ms`, `via`, `changed_bounds`, `changed_fraction`, ...) and, with `--observe`,
`observation` (`mode`, plus `text` / `delta` / `path` or `base64`). Without the flags an acting
command prints nothing and its result is unchanged.

Through a daemon the actions, the wait and the capture are **one round trip** (the daemon's
`act_and_observe` with a frame-stable condition; `"via": "daemon"`). "Did anything change" is
judged against the previous settled frame of the session, or one extra baseline capture for a
one-shot command. App commands, and any command under `--policy`, `--dry-run` or `record`, settle
from the client side instead (`"via": "local"`), so the guard and the recorder still see every call.
`--settle` needs Screen Recording; without it the command fails with exit code 4 before anything
is performed.

### Background delivery

```sh
cu click 340 415 --window 1234       # no cursor movement, the app is not activated
cu type "hello" --app TextEdit       # keys go to the app's key window
cu scroll down 300 --window 1234
```

`--window ID` / `--app APP` on `click`, `move`, `drag`, `scroll`, `type` and `key` deliver the
input to one app through cu-input's window-targeted mode (`CGEventPostToPid`, with the window
stamped on mouse events). A point outside the window's frame is refused with exit code 7 rather
than misdelivered. The result carries `delivery` (`mode`, `pid`, `app`, `window`, `bounds`). The
safety policy and the recorder still apply. It works in-process only: through a daemon the command
fails with exit code 6 (add `--no-daemon`).

**Unverified.** No automated test of this toolkit posts real events, so delivery to real apps has
not been validated by this crate either: the tests cover target resolution, the refusal rule and
the mock. cu-input's README lists what is known (Chromium and Catalyst apps reportedly ignore the
public per-process route) and how to run its live tests.

### Apps and windows

```sh
cu launch Safari                  # name, bundle id or path; prints the pid
cu activate com.apple.Safari; cu quit 1234; cu hide Mail; cu unhide Mail
cu focus-window 5678
cu open https://example.com
```

### Waiting

```sh
cu wait 500                                   # milliseconds
cu wait --text "Done" --timeout 5000          # OCR (only re-run when the pixels changed)
cu wait --element 'button"Continue":enabled'  # selector
cu wait --element 'button"Save"' --state enabled     # exists, enabled, disabled, focused, gone
cu wait --element textfield --value "Sam"     # until its value contains the text
cu wait --window "Untitled" ; cu wait --app Safari
cu wait --element sheet --gone
cu wait --stable                              # until the screen has stopped changing
cu wait --screen-change --region 0,0,800,600  # until it differs from how it looks now
cu wait --focus-change
```

Waits run on cu-wait: the condition is checked at once, then polled with adaptive back-off (8 ms
growing to 64 ms; `--interval MS` fixes it), and several conditions must all hold. A wait that runs
out of time exits with code 5.

## Output

In text mode, actions print nothing on success. Listings print one line per item.

With `--json`, each command prints exactly one line:

```json
{"ok":true,"command":"click","result":{"actions":[{"type":"click","at":{"x":640.0,"y":400.0},"button":"left","count":1,"modifiers":{}}]}}
{"ok":false,"command":"find","error":{"code":"not_found","message":"not found: no element matches `slider`"}}
```

`result` is command-specific and stable:

| Command | Result fields |
|---|---|
| action commands | `actions` (the `cu-core` actions performed), plus `target` for element commands. With `--settle` / `--observe`: `changed`, `settle`, `observation`. With `--window` / `--app`: `delivery` |
| `screenshot` | `format`, `width`, `height`, `bytes`, `bounds`, `scale`, `sequence`, and `path`, `base64` or `data_url` |
| `tree`, `observe` | `text`, `tokens`, `marks_shown`, `marks_total`, `omitted`, `observation`. `--format raw` gives the cu-core `Tree` |
| `find` | `count`, `matches[]` with `path`, `role`, `label`, `id`, `identifier`, `frame`, `center`, `enabled`, `actions` |
| `ocr` / `find-text` | `regions[]` / `matches[]` with `text`, `bounds`, `center`, `confidence` |
| `apps`, `windows`, `displays` | `apps[]`, `windows[]`, `displays[]` (cu-core types) |
| `wait` | `waited_ms`, `condition`, `gone`, `polls`; with `--stable` also `changed` and `settle` |
| `permissions` | `screen_recording`, `accessibility`, `input_monitoring`, `post_events`, `all_granted`, `missing`, `scope` (`process`, `daemon` or `mock`), `attribution`, `grant[]`; with a daemon also `daemon` and `process` |
| `doctor` | `checks[]`, `permissions`, `permission_scope`, `grant[]`, `attribution`, `build`, `backend`, `backend_init_us`, `daemon`, `latency[]` |
| `daemon status` | `running`, `socket`, `pid`, `version`, `protocol`, `ping_us`, `stats`, `connections` (`current`, `total`), `events` (`subscriptions`, `sent`, `dropped`) |
| `mcp config` | `client`, `name`, `command`, `args`, `url`, `file`, `snippet`, `cli`, `verified` |
| `policy lint` | `policy`, `lints[]` (`level`, `field`, `message`), `dangers`, `warnings`, `infos` |
| `replay` | `steps[]`, `total`, `completed`, `cancelled`, `plan` (what the file does; see [Trajectories](#trajectories)) |
| `replay --check` | `steps[]`, `total`, `completed`, `checks[]` (`assertion`, `verdict`, `detail`), `checks_passed`, `plan` |
| `trajectory diff` | `equivalent`, `actions_a`, `actions_b`, `matched`, `structural`, `results`, `observations`, `timing`, `regressions`, `improvements`, `report` |

With `--mock`, the envelope also carries `mock_events`: what would have been sent to the OS.

### Exit codes

Exit codes are derived from `cu_core::Error::code()`:

| Code | Meaning | Code | Meaning |
|---|---|---|---|
| 0 | success | 6 | unsupported |
| 1 | other | 7 | blocked by policy |
| 2 | invalid argument / usage | 8 | stale element |
| 3 | not found | 9 | cancelled |
| 4 | permission denied | 10 | platform error |
| 5 | timeout | 11 | I/O error |

## Scripts and sessions

`cu run FILE` runs steps in order and stops at the first failure unless `--keep-going` is given.
`cu run` (alias `cu session`, or `cu run -`) reads steps from stdin. It answers each step with one
JSON line as soon as the step finishes, so a harness can keep one warm process open and pay
microseconds per step instead of a process start. Any of these forms is a step:

```text
click 640 400                                          # a command line, like the shell
["type", "hello"]                                      # an argv array
{"cmd": "tree", "args": ["--format", "compact"], "id": "t1"}
{"type": "click", "at": {"x": 640, "y": 400}}          # a cu-core Action
{"type": "press", "element": 4}                        # element as a mark index
# comments and blank lines are ignored; `exit` ends a session
```

Each answer is the `--json` envelope plus `id` (the step's `id`, or its 1-based number):

```sh
$ printf 'tree\nclick-element 2\n' | cu session
{"command":"tree","id":1,"ok":true,"result":{"text":"app: MockApp\n...","marks_total":2,...}}
{"command":"click-element","id":2,"ok":true,"result":{"actions":[{"type":"press","element":"mock:ok","action":null}],"target":"[2] button \"OK\""}}
```

Acting steps take `--settle` / `--observe` like the commands do, and an action object takes the
same as keys. `cu run --settle` or `cu session --observe diff` makes it the default for every
acting step (`--observe none` on a step opts out):

```text
click 640 400 --observe diff
{"type": "key", "chord": "cmd+s", "settle": true}
{"type": "click", "at": {"x": 10, "y": 20}, "observe": "tree", "settle_timeout_ms": 1500}
```

The session keeps its state between steps: the backend connection, the settled frame the next
"did anything change" is judged against, and the last observation that
mark indices refer to (`--observe tree` and `--observe diff` renew it). In one-shot mode, `click-element 4` re-reads the tree and numbers it the way
`cu tree` does. A file script can also be a single JSON array of steps.

## MCP

```sh
cu mcp                                   # stdio
cu mcp --profile minimal --observe diff  # eight tools; acting tools answer with what changed
cu mcp --read-only                       # screenshots, UI tree, listing, OCR, wait
cu mcp --http --addr 127.0.0.1:8765 --token "$CU_MCP_TOKEN"
cu mcp --tools                           # what would be exposed
```

`cu` builds cu-mcp with its full feature set (`image`, `observe`, `query`): the SIMD image
encoder, the pruned and token-budgeted UI outline with stable element numbers, and cu-query
selectors in `find_elements` and `element` arguments.

| Flag | Variable | Meaning |
|---|---|---|
| `--profile P` | `CU_MCP_PROFILE` | `granular` (default), `minimal` (eight tools), `computer` (one Anthropic-style tool) or `both` |
| `--observe MODE` | `CU_MCP_OBSERVE` | What acting tools return when a call does not say: `none`, `tree`, `diff`, `screenshot` |
| `--settle-ms MS` | `CU_MCP_SETTLE_MS` | Longest wait for the UI to settle before an observation (default 600) |
| `--read-only` | `CU_MCP_READ_ONLY` | Expose only read-only tools |
| `--allow LIST`, `--deny LIST` | `CU_MCP_ALLOW`, `CU_MCP_DENY` | Tool allow and deny lists, comma separated |
| `--max-dim PX` | `CU_MCP_MAX_DIMENSION` | Longest screenshot edge (default 1280) |
| `--image-format FMT` | `CU_MCP_IMAGE_FORMAT` | `jpeg` (default) or `png` |
| `--coordinates SPACE` | `CU_MCP_COORDINATES` | `screenshot` (default) or `points` |
| `--token TOKEN` | `CU_MCP_TOKEN` | Bearer token for HTTP |
| `--allow-remote` | | HTTP: permit a non-loopback `--addr` |
| `--allowed-origin ORIGIN`, `--allowed-host HOST` | | HTTP: extra browser origins and `Host` values (repeatable) |

A flag wins over its variable. `CU_MCP_JPEG_QUALITY`, `CU_MCP_TREE_TOKENS`,
`CU_MCP_OPEN_URL_SCHEMES`, `CU_MCP_PAGE_SIZE` and `CU_MCP_LOG` have no flag and are read from the
environment. `--policy` and `--dry-run` also apply to MCP tool calls. Over HTTP the server binds
loopback only: any other `--addr` needs `--allow-remote` **and** a token of at least 16 characters,
because this server controls the machine.

### Client configuration

`cu mcp config CLIENT` prints the exact snippet for a client, pointing at the absolute path of the
running binary (clients start servers without your `PATH`). Serving flags given with it are
written into the snippet, as are `--mock` and `--policy`; `--name` changes the server name
(default `computer`); `--http` (with `--addr` / `--token`) prints the remote form.

```sh
cu mcp config claude-code                     # .mcp.json + `claude mcp add computer -- /path/to/cu mcp`
cu mcp config claude-desktop                  # claude_desktop_config.json
cu mcp config codex --profile minimal         # ~/.codex/config.toml + `codex mcp add`
cu mcp config cursor --read-only              # ~/.cursor/mcp.json
cu mcp config vscode --http --token "$TOKEN"  # .vscode/mcp.json + `code --add-mcp`
```

The formats were checked against each client's published documentation in November 2026, and
every snippet ends with a line saying what was verified:

| Client | Verified | Not verified |
|---|---|---|
| Claude Code | `claude mcp add <name> -- <command>`, `--transport http ... --header`, the `.mcp.json` `mcpServers` shape (`"type": "http"` is required for a URL entry) | |
| Claude Desktop | File location and the `mcpServers` shape for local servers | Remote servers are not configured in this file (Settings > Connectors), so `--http` is refused |
| Codex | `[mcp_servers.<name>]` with `command` / `args`, `codex mcp add <name> -- <command>`, and `url` / `bearer_token_env_var` for HTTP | A `codex mcp add --url` form with a bearer token (only the TOML is printed; the token stays in `CU_MCP_TOKEN`) |
| Cursor | `~/.cursor/mcp.json` and `.cursor/mcp.json`, `command` / `args`, `url` / `headers` | Whether `"type": "stdio"` is enforced (their table says required, their example omits it; it is omitted) |
| VS Code | Top-level `servers`, `"type": "stdio"` / `"http"`, `code --add-mcp '<json>'` for stdio | `--add-mcp` with an HTTP entry; the on-disk path of the user-level file |

None of the snippets was loaded into the client itself.

## Daemon

```sh
cu daemon start            # background daemon on the default socket (log next to it)
cu daemon status           # pid, version, ping, requests, connections, events, frames
cu daemon stop
cu daemon run              # foreground; --idle-timeout SECS, --tcp ADDR --token TOKEN, --no-events
cu daemon install-launchd  # LaunchAgent: start at login, restart on crash
cu daemon uninstall
```

The daemon holds the permissions, the warm capture stream and the caches. Once it runs, every `cu`
command uses it automatically. `--mock` with `daemon start` or `daemon run` serves the mock
computer, which the tests rely on.

**Change notifications.** On the real machine the daemon is hosted through the facade
(`computer_use::Computer::daemon_server`), which wires the capture stream, the accessibility
observer and the app monitor to `ServerHandle::notify`, so subscribers hear of new frames, focus
changes and app launches as they happen instead of at their next poll. The mock daemon has no such
sources: a small watcher polls the frontmost app and the running apps (cu-wait's `PollingSource`,
every 50 ms, only while somebody is subscribed) and pushes those; its frame events stay on the
daemon's own polling. `--no-events` turns both off.

`daemon status` prints the counters the daemon keeps:

```text
running: pid 4242 version 0.1.0 at /Users/me/.cu/run/daemon.sock
ping 33 µs, uptime 12.4 s, 1 client(s), 181 request(s), 0 error(s)
connections: 1 now, 37 since start; busy 310.2 ms in handlers
events: 2 subscription(s), 96 sent, dropped count not reported by this daemon
frames: 41 via shared memory (17 reused), 0 inline
```

Dropped events are shown when the daemon reports a `dropped_events` counter in its stats. The
cu-daemon this was built against counts drops per connection but does not expose a total, so
the line says so and `events.dropped` is `null` in JSON until it does.

## Safety

```sh
cu --policy read-only tree                       # observe, never act
cu --policy single-app:com.apple.TextEdit run task.cu
cu --policy browser-only mcp
cu --policy supervised click 640 400             # asks on the terminal first
cu --policy rules.toml --dry-run run task.cu     # validate against a policy, perform nothing
cu policy lint rules.toml                        # --strict fails on warnings too
cu policy show supervised > rules.json           # a preset as a file to edit
cu policy presets
```

| Preset | Effect |
|---|---|
| `read-only` | Screenshots, OCR and accessibility reads work; every input, element action, launch and open is refused |
| `single-app:<bundle id or name>` | Reading and acting are confined to one app; other windows are blacked out of screenshots |
| `browser-only` | Confined to the common web browsers and `http(s)` URLs |
| `supervised` | The default rules, plus a confirmation for every consequential action |

A file that happens to be called like a preset is reached with a path (`./supervised`).

**Confirmation.** When a policy asks for confirmation, `cu` prompts on the controlling terminal
(through `/dev/tty`, so it works while stdin carries session steps and stdout carries JSON):

```text
cu: confirm Click { at: Point { x: 640.0, y: 400.0 }, button: Left, count: 1 } in TextEdit (window "Untitled")
    reason: policy asks for confirmation of every click action
    allow? [y/N]
```

Anything but `y` or `yes` refuses. When stdin is not a terminal (a script, a pipe, an agent
harness) nobody is asked and the action is refused, so "needs confirmation" then means "blocked"
(exit code 7).

`cu policy lint` parses and compiles the policy and lists settings that defeat themselves or
leave a door open. Dangers exit with code 7 (`--strict` adds warnings), so CI can gate on it.
Dangers are also printed to stderr whenever a policy is loaded.

## Trajectories

```sh
cu record traj/ run task.cu          # record any command (here a script) into a trajectory
cu record --keep-text traj/ run -    # store typed text verbatim so a replay can retype it
cu record --packed run.cutraj click 10 20
cu record --redact strict --redact-region 0,0,400,60 traj/ run task.cu
cu record --keep-text --action-frames base/ run task.cu   # a baseline for replay --check
cu --dry-run replay traj/            # show what a replay would do; perform nothing
cu replay traj/ --speed 2            # summarise, ask "Replay these actions? [y/N]", re-execute
cu replay traj/ --yes                # no question (needed when stdin is not a terminal)
cu replay base/ --check checks.txt   # re-execute and evaluate assertions
cu report traj/                      # summary; --markdown, --html -o report.html, --thumbnails
cu trajectory diff run1/ run2/       # structure, results, timing, observations
cu trajectory scrub traj/ clean/ --literal "sam@example.com" --drop-frames
cu trajectory view traj/ -o view.html
```

**Replay asks first.** A trajectory file is untrusted input: one from somewhere else can open
URLs and files, launch and quit apps, click and type into whatever has focus. Before the backend
is touched, `replay` scans the file and summarises what it will execute: counts of pointer,
keyboard, accessibility and app/window-focus actions, and every distinct URL or file it opens,
app it launches and app it quits, listed one per line (quoted and escaped, so a hostile string
cannot rewrite the terminal; strings over 300 characters are cut):

```text
replay of "traj" will execute 4 action(s):
  input: 1 pointer, 0 keyboard; 0 accessibility; 0 app/window focus; 0 other
  opens 1 URL(s) or file(s):
    "https://example.com/x"
  launches 1 app(s):
    "MockApp"
  quits 1 app(s), by recorded pid (the pid may belong to another process now):
    pid 4242 (was "MockApp")
Replay these actions? [y/N]
```

On a terminal the summary and the question go to stderr and the answer is read from the
terminal (`/dev/tty`, so session steps on stdin are not consumed); anything but `y` or `yes`
declines (exit code 9) and nothing runs. When stdin is not a terminal (a pipe, a script, an
agent harness) nobody can be asked, so `replay` refuses with the summary in the error (exit
code 2) unless `--yes` (`-y`) is given. This holds for every replay, input-only or not, and for
`replay` steps inside `cu run` scripts and sessions. `--dry-run` never asks: it prints the
summary and validates the steps without performing them. `--json` results carry the summary as
`plan` (`actions`, `pointer`, `keyboard`, `accessibility`, `app_focus`, `other`, `opens[]`,
`launches[]`, `quits[]` with `pid` and `recorded_name`, `skipped`, `risky`). `--policy` still
applies on top. Quits are replayed by the recorded pid, which the OS may have reused.

By default cu-record stores typed text and set values as salted hashes, so a replay skips
retyping them. Pass `--keep-text` when the recording must be re-executable.

| `record` flag | Meaning |
|---|---|
| `--redact default\|strict\|keep-text\|none` | Hash typed text and set values (default), also hash element values (`strict`), keep everything (`keep-text`), or switch redaction off (`none`) |
| `--redact-region X,Y,W,H` | Paint this rectangle out of every stored frame (repeatable) |
| `--action-frames` | Store a screenshot before and after every action |
| `--no-frames`, `--no-trees` | Store no screenshot pixels / no accessibility trees |
| `--no-delta` | Store every frame whole (readable by format 1.0) instead of as tile deltas |
| `--keyframe-interval N`, `--delta-tile PX` | Delta tuning: a full frame at least every N frames (default 30), tile edge (default 64) |
| `--title TEXT` | Title stored in the header |

**`replay --check FILE`** turns a recording into a regression test. The replay is re-recorded in
memory; after each action an assertion mentions, `cu` reads the UI tree, the screen or its text
through the recorder, and the assertions are then evaluated with the replayed recording as the
baseline. The assertion language is cu-record's:

```text
after action 0: exists AXButton[title="OK"]
after action 1: count AXTextField == 1
at end: absent AXSheet
at end: screen matches baseline within 0.02
at end: no errors
```

A failed or inconclusive assertion fails the command (exit code 1) and the verdicts are printed.
`after step N` refers to recorder steps, which a replay does not have: use `after action N` or
`at end`. `screen matches baseline` needs a frame at that position in the baseline, which
`record --action-frames` provides.

`trajectory diff A B` compares two runs of the same script (`--exit-code` exits 1 when they are
not equivalent, `--no-observations` compares actions only, `--point-tolerance PT`). `trajectory
scrub IN OUT` writes a redacted copy (`--redact`, `--literal TEXT`, `--redact-region`,
`--drop-frames`, `--drop-trees`, `--drop-annotations`, `--packed`); it never overwrites and leaves
the original for you to delete. `trajectory view PATH` writes the self-contained interactive HTML
viewer (`-o`, `--title`, `--max-dim`, `--no-observations`).

## Benchmarks

`cu bench [ARGS]...` runs the `cu-bench` binary named by `CU_BENCH`, found next to `cu`, or on `PATH`, with the given
arguments and its exit code (`cu bench --help` is cu-bench's help). Install it with
`cargo install --path crates/cu-bench`. `cu doctor` has the quick built-in latency table.

## Shell completions

```sh
cu completions zsh  > "${fpath[1]}/_cu"
cu completions bash > /usr/local/etc/bash_completion.d/cu
cu completions fish > ~/.config/fish/completions/cu.fish
```

## Startup time

Argument parsing is a small table-driven parser rather than `clap`. Both were measured on the same
34-command surface (release build, LTO, 2000 runs with `hyperfine -N`): `clap` added about 0.5 ms
of median wall time, 1.8 M instructions per start and 530 KB of binary. The command table also
generates help, the completions and script parsing.

Measured on an Apple Silicon Mac on 2026-11-29 while other builds were running (load average 14
to 17), using release builds (LTO, one codegen unit), `hyperfine -N` and 400 runs. Absolute
numbers on an idle machine are lower, but the differences hold:

| Invocation | median | min |
|---|---|---|
| empty Rust binary that checks `--version` (baseline) | 2.4 ms | 1.6 ms |
| `cu --version` (default build) | 6.0 ms | 4.2 ms |
| `cu --version` (`--no-default-features`, thin) | 2.9 ms | 1.9 ms |
| `cu click 1 2` through a live daemon (default build) | 6.2 ms | 4.9 ms |
| `cu click 1 2` through a live daemon (thin) | 2.7 ms | 2.0 ms |
| `cu --mock click 1 2` (default / thin; builds the mock computer) | 10.1 ms / 6.8 ms | 7.6 ms / 4.9 ms |
| `cu --no-daemon displays` (in-process system backend, first WindowServer contact; 40 runs) | 40 ms | 35 ms |
| `cu click 1 2 --settle` through a mock daemon, nothing changes (30 runs) | 225 ms | 217 ms |
| one step in a warm `cu session` (`move 1 2`, pipe round trip from Python, 2800 steps) | 8 µs | 7 µs (p10) |

The settle row is almost entirely the wait itself: 200 ms of required quiet on a screen that
never changes. `cu --version` executes 39.6 M instructions in the default build and 17.8 M in the
thin one (13.2 M for the empty binary).

Almost all of a default-build start is dyld loading AppKit, Vision, ScreenCaptureKit and the
other frameworks (17 dylibs), about 3.5 ms. In-process system commands also pay 35 ms or more for
the first WindowServer contact. That leads to three recommendations:

1. Keep a daemon running (`cu daemon start` or `install-launchd`). One-shot commands then cost a
   process start plus a socket round trip.
2. For tight shell loops, install the thin client with
   `cargo install --path crates/cu-cli --no-default-features`. It links no Apple frameworks:
   `otool -L` shows only `libSystem` and `libiconv` (which the `libc` crate links on macOS), so it
   starts within half a millisecond of an empty binary. It drives the machine only through the
   daemon or `--mock`. Everything added since (cu-wait, cu-mcp's full feature set, the policy and
   trajectory tools) is pure Rust and is in the thin build too; the release binaries are 6.8 MB
   (default) and 5.8 MB (thin).
3. For agent harnesses, keep one `cu session` open. Each step then costs microseconds plus
   the action itself.

`benches/startup.rs` (criterion) measures one-shot starts and session steps on the mock computer.

## Testing

`cargo test -p cu-cli` runs the built binary with `--mock` for every subcommand. It also covers
stdin sessions, MCP stdio exchanges (including the `minimal` profile and `observe` on an acting
tool), a mock daemon on a private socket (start, status, commands and `--settle` through it,
its permissions, stop), record → replay → report, `replay --check`, the trajectory tools, the
policy presets and linter, every `mcp config` client, the replay gate (refused without `--yes`
when stdin is not a terminal, in one-shot commands, scripts and sessions; `--dry-run` never asks),
and the terminal confirmer and the replay question under a pseudo-terminal (`script(1)`, macOS
only). No test touches the real machine.

What the mock cannot show: its screen never changes, so the integration tests only ever see the
`no_change` outcome of `--settle` (the mapping to `settled` and `unsettled` is unit-tested, and
cu-wait tests the settle itself); background delivery reaches the mock as ordinary input; and the
facade-hosted daemon with real change sources is exercised only by hand, read-only.
