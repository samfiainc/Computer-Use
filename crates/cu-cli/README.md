# cu

`cu` is the command-line front end of the computer-use toolkit. It lets a person, a shell script or
an agent harness see and control a Mac: screenshots, mouse and keyboard, accessibility trees,
selectors, OCR, apps and windows, scripts, an MCP server and a persistent daemon. All of it runs
through one binary that starts in about a millisecond.

```sh
cargo install --path crates/cu-cli     # installs `cu`
cu doctor                              # permissions, versions, latency of read-only primitives
cu tree                                # what is on screen, with numbered elements
cu click-element 4                     # press element [4] (no mouse movement when possible)
cu screenshot --max-dim 1280 -o shot.png
```

Coordinates are global logical points, with the origin at the top-left of the main display and y
increasing downward.

## Permissions

macOS grants Screen Recording and Accessibility to the app that launches `cu`, usually your
terminal or the agent host. `cu permissions` shows what is granted. `cu permissions open
accessibility` opens the right System Settings pane. `cu permissions request screen-recording`
asks once with the system prompt. A command that needs a missing permission exits with code 4 and
prints a hint. It never prompts again by itself.

## Global options

These work before or after the command name:

| Option | Meaning |
|---|---|
| `--json` | One JSON object per command on stdout (see [Output](#output)) |
| `--mock` / `CU_MOCK=1` | Run against an in-memory mock computer: for tests and demos, touches nothing |
| `--daemon` / `--no-daemon` | Require the daemon, or never use it (default: use it if its socket is live) |
| `--socket PATH` | Daemon socket (default `$CU_DAEMON_SOCKET`, else `~/.cu/run/daemon.sock`) |
| `--dry-run` | Validate and log actions through the safety guard, but perform none |
| `--policy FILE` / `CU_POLICY` | A cu-safety policy (TOML or JSON): app/key/region/URL rules, rate limits, audit log |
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
| Setup | `permissions`, `doctor`, `mcp`, `daemon`, `record`, `replay`, `report`, `completions`, `version`, `help` |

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
cu wait --text "Done" --timeout 5000          # OCR
cu wait --element 'button"Continue":enabled'  # selector
cu wait --window "Untitled" ; cu wait --app Safari
cu wait --element sheet --gone
```

A wait that runs out of time exits with code 5.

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
| action commands | `actions` (the `cu-core` actions performed), plus `target` for element commands |
| `screenshot` | `format`, `width`, `height`, `bytes`, `bounds`, `scale`, `sequence`, and `path`, `base64` or `data_url` |
| `tree`, `observe` | `text`, `tokens`, `marks_shown`, `marks_total`, `omitted`, `observation`. `--format raw` gives the cu-core `Tree` |
| `find` | `count`, `matches[]` with `path`, `role`, `label`, `id`, `identifier`, `frame`, `center`, `enabled`, `actions` |
| `ocr` / `find-text` | `regions[]` / `matches[]` with `text`, `bounds`, `center`, `confidence` |
| `apps`, `windows`, `displays` | `apps[]`, `windows[]`, `displays[]` (cu-core types) |
| `wait` | `waited_ms`, `condition`, `gone` |
| `doctor` | `checks[]`, `permissions`, `backend`, `backend_init_us`, `daemon`, `latency[]` |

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

The session keeps its state between steps: the backend connection, and the last observation that
mark indices refer to. In one-shot mode, `click-element 4` re-reads the tree and numbers it the way
`cu tree` does. A file script can also be a single JSON array of steps.

## MCP

```sh
cu mcp                                   # stdio; configure with CU_MCP_* (see crates/cu-mcp)
cu mcp --http --addr 127.0.0.1:8765 --token "$CU_MCP_TOKEN"
cu mcp --tools                           # what would be exposed
claude mcp add computer -- cu mcp
```

`CU_MCP_PROFILE`, `CU_MCP_READ_ONLY`, `CU_MCP_ALLOW`, `CU_MCP_DENY`, `CU_MCP_MAX_DIMENSION`,
`CU_MCP_IMAGE_FORMAT`, `CU_MCP_JPEG_QUALITY`, `CU_MCP_COORDINATES` and `CU_MCP_LOG` are read
through `cu_mcp::Config::from_env()`. `--policy` and `--dry-run` also apply to MCP tool calls.

## Daemon

```sh
cu daemon start            # background daemon on the default socket (log next to it)
cu daemon status           # pid, version, ping, request counters
cu daemon stop
cu daemon run              # foreground; --idle-timeout SECS, --tcp ADDR --token TOKEN
cu daemon install-launchd  # LaunchAgent: start at login, restart on crash
cu daemon uninstall
```

The daemon holds the permissions, the warm capture stream and the caches. Once it runs, every `cu`
command uses it automatically. `--mock` with `daemon start` or `daemon run` serves the mock
computer, which the tests rely on.

## Trajectories

```sh
cu record traj/ run task.cu          # record any command (here a script) into a trajectory
cu record --keep-text traj/ run -    # store typed text verbatim so a replay can retype it
cu record --packed run.cutraj click 10 20
cu replay traj/ --speed 2            # re-execute against the current backend (--dry-run works)
cu report traj/                      # summary; --markdown, --html -o report.html, --thumbnails
```

By default cu-record stores typed text and set values as salted hashes, so a replay skips
retyping them. Pass `--keep-text` when the recording must be re-executable.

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

Measured on an Apple Silicon Mac under heavy load (load average 40 to 70 from other builds),
using release builds, `hyperfine -N` and 400 runs. Absolute numbers on an idle machine are lower,
but the differences hold:

| Invocation | median | min |
|---|---|---|
| empty Rust binary with a hand-rolled parser (baseline) | 5.9 ms | 2.4 ms |
| `cu --version` (default build) | 10.0 ms | 7.2 ms |
| `cu --version` (`--no-default-features`, thin) | 5.3 ms | 3.1 ms |
| `cu click 1 2` through a live daemon (default build) | 11.0 ms | 6.7 ms |
| `cu click 1 2` through a live daemon (thin) | 4.8 ms | 3.1 ms |
| `cu --no-daemon displays` (in-process system backend, first WindowServer contact) | 67 ms | 52 ms |
| one step in a warm `cu session` (`move 1 2`, pipe round trip from Python) | 73 µs | 60 µs (p10) |

Inside the process, `cu --version` takes 0.02 ms. Almost all of a default-build start is dyld
loading AppKit, Vision and ScreenCaptureKit, about 4 ms. In-process system commands also pay
50 ms or more for the first WindowServer contact. That leads to three recommendations:

1. Keep a daemon running (`cu daemon start` or `install-launchd`). One-shot commands then cost a
   process start plus a socket round trip of about 0.5 ms.
2. For tight shell loops, install the thin client with
   `cargo install --path crates/cu-cli --no-default-features`. It links no Apple frameworks
   (only libSystem), so it starts as fast as an empty binary. It drives the machine only through
   the daemon or `--mock`.
3. For agent harnesses, keep one `cu session` open. Each step then costs tens of microseconds plus
   the action itself.

`benches/startup.rs` (criterion) measures one-shot starts and session steps on the mock computer.

## Testing

`cargo test -p cu-cli` runs the built binary with `--mock` for every subcommand. It also covers
stdin sessions, an MCP stdio exchange, a mock daemon on a private socket (start, status, commands
through it, stop) and record → replay → report. No test touches the real machine.
