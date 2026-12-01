//! A small, allocation-light argument parser driven by a static command table.
//!
//! `clap` was measured against this parser on a 34-subcommand surface (release build, 2000
//! runs, hyperfine): clap added ~0.5 ms median wall time, ~1.8 M instructions per start and
//! ~530 KB of binary. A table also gives us help, completions and script parsing from one
//! source of truth.

use std::path::PathBuf;

use cu_core::{Error, Result};

/// One option a command accepts.
#[derive(Debug)]
pub struct Opt {
    pub long: &'static str,
    pub short: Option<char>,
    /// Name of the value (`None` for a switch).
    pub value: Option<&'static str>,
    pub help: &'static str,
}

const fn sw(long: &'static str, help: &'static str) -> Opt {
    Opt { long, short: None, value: None, help }
}

const fn val(long: &'static str, value: &'static str, help: &'static str) -> Opt {
    Opt { long, short: None, value: Some(value), help }
}

/// A subcommand.
#[derive(Debug)]
pub struct Command {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    /// Positional synopsis, e.g. `X Y`.
    pub args: &'static str,
    pub summary: &'static str,
    pub opts: &'static [Opt],
    pub min: usize,
    pub max: Option<usize>,
    /// After this many positionals, everything that follows is taken verbatim (for commands
    /// that wrap another command, like `record PATH COMMAND...`).
    pub raw_after: Option<usize>,
    /// Extra help text.
    pub details: &'static str,
    /// A shared option group ([`ACT_OPTS`], [`INPUT_OPTS`]) accepted on top of `opts`.
    pub group: &'static [Opt],
}

impl Command {
    /// Every option the command accepts: its own, then its shared group.
    pub fn all_opts(&self) -> impl Iterator<Item = &'static Opt> + Clone {
        self.opts.iter().chain(self.group.iter())
    }
}

/// Options every command accepts, before or after the command name.
pub static GLOBAL_OPTS: &[Opt] = &[
    sw("json", "Machine-readable output: one JSON object per command"),
    sw("mock", "Run against an in-memory mock computer (also CU_MOCK=1)"),
    sw("daemon", "Require the daemon; fail if it is not running"),
    sw("no-daemon", "Never use the daemon; drive the machine in-process"),
    val("socket", "PATH", "Daemon socket (default: $CU_DAEMON_SOCKET or ~/.cu/run/daemon.sock)"),
    val("osworld", "URL", "Connect to an OSWorld Linux guest (also CU_OSWORLD_URL)"),
    val("vnc", "ADDR", "Use the guest VNC screen/input at HOST:PORT (also CU_OSWORLD_VNC)"),
    sw("dry-run", "Validate and log actions without performing them"),
    val(
        "policy",
        "FILE|PRESET",
        "Safety policy: a TOML/JSON file, or read-only, single-app:<bundle>, browser-only, supervised (also CU_POLICY)",
    ),
    Opt { long: "quiet", short: Some('q'), value: None, help: "Print nothing on success" },
    sw("timing", "Print how long the command took to stderr"),
    Opt { long: "help", short: Some('h'), value: None, help: "Show help" },
];

/// Options of every acting command: wait for the UI to settle, then look.
pub static ACT_OPTS: &[Opt] = &[
    sw("settle", "After acting, wait until the screen is stable; say whether anything changed"),
    val(
        "observe",
        "MODE",
        "After acting and settling, print none, tree, diff or screenshot (implies --settle)",
    ),
    val("settle-timeout", "MS", "Stop waiting for stability after MS (default 3000)"),
    val("settle-quiet", "MS", "How long the screen must stay unchanged (default 100; 200 via the daemon)"),
    val("observe-output", "PATH", "Where --observe screenshot writes its PNG"),
];

/// Options of the pointer and keyboard commands: [`ACT_OPTS`] plus background delivery.
pub static INPUT_OPTS: &[Opt] = &[
    val("window", "ID", "Deliver in the background to this window: no cursor movement, no activation"),
    val("app", "APP", "Deliver in the background to this app (pid, name or bundle id)"),
    sw("settle", "After acting, wait until the screen is stable; say whether anything changed"),
    val(
        "observe",
        "MODE",
        "After acting and settling, print none, tree, diff or screenshot (implies --settle)",
    ),
    val("settle-timeout", "MS", "Stop waiting for stability after MS (default 3000)"),
    val("settle-quiet", "MS", "How long the screen must stay unchanged (default 100; 200 via the daemon)"),
    val("observe-output", "PATH", "Where --observe screenshot writes its PNG"),
];

const SETTLE_HELP: &str = "--settle waits (through cu-wait) until the screen has stopped changing, or until \
it is clear that nothing is going to happen, and reports `settled`, `still changing` or `nothing changed` \
(in --json: `changed`, `settle.effect`, `settle.nothing_changed`). --observe tree|diff|screenshot also \
prints the settled UI. Through a daemon the action, the wait and the capture are one round trip.";

const INPUT_HELP: &str = "--window ID / --app APP deliver the input to one app in the background through \
cu-input's window-targeted mode (CGEventPostToPid): the user's cursor does not move and the app is not \
activated. Points outside the window are refused (exit 7) rather than misdelivered; keys go to the app's \
key window. In-process only (not through a daemon). UNVERIFIED: no automated test of this toolkit posts \
real events, so delivery to real apps is untested; Chromium and Catalyst apps reportedly ignore this route.";

const TARGET_OPTS_HELP: &str = "TARGET is a mark index from `cu tree` (e.g. 3 or [3]), `id:<element id>`, \
or a selector (see `cu find --help`).";

/// The second expression when given, else the first.
macro_rules! either {
    ($default:expr) => {
        $default
    };
    ($default:expr, $value:expr) => {
        $value
    };
}

macro_rules! cmd {
    ($name:literal, $args:literal, $min:expr, $max:expr, $summary:literal, [$($opt:expr),* $(,)?] $(, aliases = [$($alias:literal),*])? $(, raw_after = $raw:expr)? $(, details = $details:expr)? $(, group = $group:expr)?) => {
        Command {
            name: $name,
            aliases: &[$($($alias),*)?],
            args: $args,
            summary: $summary,
            opts: &[$($opt),*],
            min: $min,
            max: $max,
            raw_after: either!(None $(, Some($raw))?),
            details: either!("" $(, $details)?),
            group: either!(&[] $(, $group)?),
        }
    };
}

/// Every subcommand, in help order.
pub static COMMANDS: &[Command] = &[
    // --- seeing
    cmd!("screenshot", "", 0, Some(0), "Capture the screen, a window, a display or a region", [
        val("window", "ID", "Capture one window"),
        val("display", "ID", "Capture one display"),
        val("region", "X,Y,W,H", "Capture a region in global points"),
        val("max-dim", "PX", "Downscale so neither side exceeds PX pixels"),
        val("format", "FMT", "png (default), jpeg, qoi or webp"),
        val("quality", "Q", "JPEG quality 1-100 (default 80)"),
        Opt { long: "output", short: Some('o'), value: Some("PATH"), help: "Write the image to PATH (- for stdout)" },
        sw("base64", "Print the image as base64"),
        sw("data-url", "Print the image as a data: URL"),
        sw("cursor", "Include the mouse cursor"),
    ], aliases = ["shot"], details = "Without -o the image goes to stdout when it is not a terminal. With --json the \
result carries the size, bounds and, unless -o is given, the base64 image."),
    cmd!("tree", "", 0, Some(0), "Accessibility tree as compact indexed text, JSON or raw", [
        val("format", "FMT", "outline (default), compact, markdown, json, html or raw"),
        val("app", "APP", "App to read (pid, name or bundle id; default: frontmost)"),
        val("window", "ID", "Read one window"),
        val("depth", "N", "Maximum depth"),
        val("max-nodes", "N", "Maximum elements to read (default 2000)"),
        sw("all", "Include off-screen elements"),
        val("coords", "MODE", "none (default), point or frame"),
        val("budget", "TOKENS", "Keep the output under roughly this many tokens"),
        val("profile", "P", "minimal, balanced (default) or full"),
    ], details = "Interactive elements are numbered; pass the number to click-element, press or set-value."),
    cmd!("observe", "", 0, Some(0), "App, windows, focus and indexed elements, fused with OCR when the tree is poor", [
        val("format", "FMT", "outline (default), compact, markdown, json or html"),
        val("ocr", "MODE", "off, auto (default) or always"),
        sw("screenshot", "Also capture a screenshot (reported in the metadata)"),
        val("budget", "TOKENS", "Keep the output under roughly this many tokens"),
        val("coords", "MODE", "none (default), point or frame"),
        val("profile", "P", "minimal, balanced (default) or full"),
        val("app", "APP", "App to read (default: frontmost)"),
    ]),
    cmd!("find", "SELECTOR", 1, Some(1), "Find elements with a selector", [
        sw("first", "Only the first match"),
        sw("one", "Exactly one match (error if none or several)"),
        val("limit", "N", "At most N matches"),
        sw("fuzzy", "Rank elements against a loose description instead of a selector"),
        val("app", "APP", "App to search (default: frontmost)"),
        val("window", "ID", "Search one window"),
    ], details = "Selectors: `button`, `#identifier`, `\"Label\"`, `button\"OK\"`, `[title~=\"save\"]`, \
`:enabled`, `window > button`, `textfield:above(button)` ... (see crates/cu-query/SELECTORS.md)."),
    cmd!("ocr", "", 0, Some(0), "Recognise text on screen", [
        val("window", "ID", "Only this window"),
        val("display", "ID", "Only this display"),
        val("region", "X,Y,W,H", "Only this region"),
        val("min-confidence", "F", "Drop results below this confidence (0-1)"),
    ]),
    cmd!("find-text", "TEXT", 1, Some(1), "Find text on screen with OCR", [
        sw("exact", "Whole-text match instead of substring"),
        sw("case-sensitive", "Match case"),
        sw("all", "Report every match, not just the best"),
        sw("click", "Click the best match"),
        val("window", "ID", "Only this window"),
        val("region", "X,Y,W,H", "Only this region"),
    ], group = ACT_OPTS),
    cmd!("displays", "", 0, Some(0), "List displays", []),
    cmd!("windows", "", 0, Some(0), "List windows, front to back", [
        val("app", "APP", "Only this app (pid, name or bundle id)"),
        sw("all", "Include off-screen windows and other layers"),
    ]),
    cmd!("apps", "", 0, Some(0), "List running apps", []),
    // --- acting
    cmd!("click", "[X Y]", 0, Some(2), "Click at a point (or where the cursor is)", [
        val("button", "B", "left (default), right or middle"),
        val("count", "N", "Clicks: 2 = double, 3 = triple"),
        sw("double", "Double-click"),
        sw("right", "Right-click"),
        val("mods", "LIST", "Held modifiers, e.g. cmd,shift"),
    ], group = INPUT_OPTS),
    cmd!("move", "X Y", 2, Some(2), "Move the mouse", [], aliases = ["mouse-move"], group = INPUT_OPTS),
    cmd!("drag", "X1 Y1 X2 Y2 [X Y]...", 4, None, "Drag through points", [
        val("duration", "MS", "Time to spend moving"),
        val("button", "B", "left (default), right or middle"),
    ], group = INPUT_OPTS),
    cmd!("scroll", "DIRECTION [POINTS] | DX DY | DY", 1, Some(2), "Scroll at the cursor or a point", [
        val("at", "X,Y", "Scroll here instead of under the cursor"),
    ], details = "DIRECTION is up, down, left or right (default 100 points). Positive DY reveals content \
further down.", group = INPUT_OPTS),
    cmd!("type", "TEXT...", 0, None, "Type text (layout independent)", [
        sw("stdin", "Read the text from stdin"),
        sw("submit", "Press Return afterwards"),
    ], group = INPUT_OPTS),
    cmd!("key", "CHORD...", 1, None, "Press key chords, e.g. cmd+shift+t, return", [
        val("repeat", "N", "Press each chord N times"),
    ], group = INPUT_OPTS),
    cmd!("click-element", "TARGET", 1, Some(1), "Click an element (accessibility press when possible)", [
        sw("mouse", "Always click with the mouse at the element's centre"),
        val("button", "B", "Mouse button for --mouse clicks"),
        val("count", "N", "Clicks for --mouse clicks"),
        val("app", "APP", "App to search (default: frontmost)"),
    ], details = TARGET_OPTS_HELP, group = ACT_OPTS),
    cmd!("press", "TARGET", 1, Some(1), "Perform an accessibility action on an element", [
        val("action", "NAME", "Action name (default AXPress)"),
        val("app", "APP", "App to search (default: frontmost)"),
    ], details = TARGET_OPTS_HELP, group = ACT_OPTS),
    cmd!("set-value", "TARGET VALUE", 2, Some(2), "Set an element's value through accessibility", [
        val("app", "APP", "App to search (default: frontmost)"),
    ], details = TARGET_OPTS_HELP, group = ACT_OPTS),
    cmd!("focus-element", "TARGET", 1, Some(1), "Give an element keyboard focus", [
        val("app", "APP", "App to search (default: frontmost)"),
    ], details = TARGET_OPTS_HELP, group = ACT_OPTS),
    // --- apps
    cmd!("launch", "APP", 1, Some(1), "Launch (or activate) an app by name, bundle id or path", [], group = ACT_OPTS),
    cmd!("activate", "APP", 1, Some(1), "Bring a running app to the front", [], group = ACT_OPTS),
    cmd!("quit", "APP", 1, Some(1), "Quit a running app", [], group = ACT_OPTS),
    cmd!("hide", "APP", 1, Some(1), "Hide a running app", [], group = ACT_OPTS),
    cmd!("unhide", "APP", 1, Some(1), "Unhide a running app", [], group = ACT_OPTS),
    cmd!("focus-window", "ID", 1, Some(1), "Raise a window and make it key", [], group = ACT_OPTS),
    cmd!("open", "URL|PATH", 1, Some(1), "Open a URL or file with its default app", [], group = ACT_OPTS),
    // --- flow
    cmd!("wait", "[MS]", 0, Some(1), "Sleep, or wait for text, an element, a window or an app", [
        val("text", "TEXT", "Until OCR sees this text"),
        val("element", "SELECTOR", "Until an element matches"),
        val("window", "TITLE", "Until a window title contains TITLE"),
        val("app", "NAME", "Until this app is frontmost"),
        sw("gone", "Wait for the condition to stop holding instead"),
        val("state", "STATE", "With --element: exists (default), enabled, disabled, focused or gone"),
        val("value", "TEXT", "With --element: until its value contains TEXT"),
        sw("stable", "Until the screen has stopped changing (settle)"),
        sw("screen-change", "Until the screen differs from how it looks now"),
        sw("focus-change", "Until keyboard focus moves to another element"),
        val("region", "X,Y,W,H", "Limit --text, --stable and --screen-change to this region"),
        val("quiet-ms", "MS", "With --stable: how long the screen must stay unchanged (default 100)"),
        val("timeout", "MS", "Give up after MS (default 10000)"),
        val("interval", "MS", "Poll every MS (default: adaptive, 8 ms backing off to 64 ms)"),
    ], details = "Waits run on cu-wait: the condition is checked at once, then polled with adaptive back-off \
(or at a fixed --interval), and several conditions must all hold. A wait that runs out of time exits 5."),
    cmd!("run", "SCRIPT|-", 0, Some(1), "Run a JSON / JSONL / text script, or a stdin session", [
        sw("keep-going", "Continue after a failing step"),
        sw("settle", "Settle after every acting step that does not say otherwise"),
        val("observe", "MODE", "Observe after every acting step: none, tree, diff or screenshot"),
        val("settle-timeout", "MS", "Default --settle-timeout for the steps"),
        val("settle-quiet", "MS", "Default --settle-quiet for the steps"),
    ], aliases = ["session"], details = "Each step is a cu-core action ({\"type\":\"click\",\"at\":{\"x\":1,\"y\":2}}), a \
command object ({\"cmd\":\"tree\",\"args\":[\"--format\",\"compact\"],\"id\":7}), an argv array, or a \
command line (`click 10 20`). With `-` (or no script) steps are read from stdin and answered one JSON \
line each, so a harness can keep one warm process open. Acting steps take --settle / --observe like the \
commands do (`click 10 20 --observe diff`); an action object takes \"settle\": true and \"observe\": \"tree\"."),
    // --- setup
    cmd!("permissions", "[status|request|open|explain] [PERMISSION]", 0, Some(2), "Check, request or open settings for permissions", [],
        details = "PERMISSION is screen-recording, accessibility, input-monitoring or post-events. `request` may show \
a one-time system prompt; `open` opens System Settings at the right pane; `explain` says which app macOS \
attributes the permission to and where to enable it. When commands go through a daemon, `status` reports the \
daemon's grants (it is the process that touches the machine), next to this process's own."),
    cmd!("doctor", "", 0, Some(0), "First-run check: what to grant, to which app, and a latency self-test", [
        val("iterations", "N", "Samples per primitive (default 20)"),
        sw("no-latency", "Skip the latency self-test"),
    ], details = "Read-only: checks the build, macOS, the daemon and each permission, says exactly which app to \
enable in System Settings (macOS attributes permissions to the app that launched cu, not to cu), then times \
the read-only primitives. Nothing is clicked, typed, launched or prompted for."),
    cmd!("mcp", "[config CLIENT]", 0, Some(2), "Serve the Model Context Protocol, or print a client's configuration", [
        sw("http", "Serve Streamable HTTP instead of stdio"),
        val("addr", "HOST:PORT", "HTTP address (default 127.0.0.1:8765)"),
        val("token", "TOKEN", "Require this bearer token over HTTP (also CU_MCP_TOKEN)"),
        sw("allow-remote", "HTTP: permit a non-loopback --addr (requires a token of 16+ characters)"),
        val("allowed-origin", "ORIGIN", "HTTP: extra allowed browser Origin (repeatable)"),
        val("allowed-host", "HOST", "HTTP: extra accepted Host header (repeatable)"),
        sw("tools", "List the exposed tools and exit"),
        val("profile", "P", "Tool surface: granular (default), minimal, computer or both"),
        val("observe", "MODE", "What acting tools return by default: none, tree, diff or screenshot"),
        val("settle-ms", "MS", "Longest wait for the UI to settle before an observation (default 600)"),
        sw("read-only", "Expose only read-only tools"),
        val("allow", "LIST", "Expose only these tools (comma separated)"),
        val("deny", "LIST", "Never expose these tools (comma separated)"),
        val("max-dim", "PX", "Longest screenshot edge in pixels (default 1280)"),
        val("image-format", "FMT", "Screenshot format: jpeg (default) or png"),
        val("coordinates", "SPACE", "Coordinate space the model uses: screenshot (default) or points"),
        val("name", "NAME", "config: the server name to register (default computer)"),
    ], details = "Flags override the matching CU_MCP_* environment variables (CU_MCP_PROFILE, CU_MCP_OBSERVE, \
CU_MCP_SETTLE_MS, CU_MCP_READ_ONLY, CU_MCP_ALLOW, CU_MCP_DENY, CU_MCP_MAX_DIMENSION, CU_MCP_IMAGE_FORMAT, \
CU_MCP_JPEG_QUALITY, CU_MCP_COORDINATES, CU_MCP_TREE_TOKENS, CU_MCP_OPEN_URL_SCHEMES, CU_MCP_PAGE_SIZE, \
CU_MCP_LOG). The server is built with cu-mcp's full feature set: SIMD image encoding, the pruned and \
budgeted UI outline, and cu-query selectors. Over HTTP it binds loopback only unless --allow-remote is \
given, which also requires a token.\n\n`cu mcp config CLIENT` prints the configuration for claude-code, \
claude-desktop, codex, cursor or vscode, pointing at this binary; the serving flags given with it (profile, \
observe, read-only, ..., or --http with --addr/--token) are written into the snippet."),
    cmd!("daemon", "run|start|status|stop|install-launchd|uninstall", 1, Some(1), "Manage the persistent daemon", [
        val("idle-timeout", "SECS", "run/start: exit after this long without clients"),
        val("tcp", "ADDR", "run/start: also listen on this loopback TCP address"),
        val("token", "TOKEN", "run/start: token for TCP clients (16+ bytes)"),
        val("label", "LABEL", "install-launchd/uninstall: launchd label (Windows: login item name)"),
        sw("no-events", "run/start: do not watch for app and focus changes to push to subscribers"),
        sw("no-load", "install-launchd: write the plist but do not load it (Windows: register, do not start now)"),
        val("dir", "DIR", "install-launchd/uninstall: plist directory instead of ~/Library/LaunchAgents (implies --no-load; Windows: write a .cmd script there instead of the registry entry)"),
    ], details = "Commands use a live daemon automatically; `--no-daemon` and `--daemon` force the choice. On Windows \
(10 1803+) the daemon listens on an AF_UNIX socket under %LOCALAPPDATA%\\cu\\run, and install-launchd registers a \
per-user login item (HKCU Run key) that runs `cu daemon start`."),
    cmd!("record", "PATH COMMAND...", 2, None, "Record a trajectory of another command", [
        sw("packed", "Write a single packed file instead of a directory"),
        sw("no-frames", "Do not store screenshot pixels"),
        sw("keep-text", "Store typed text and set values verbatim (default: salted hashes) so replays retype them"),
        val("redact", "MODE", "default (hash typed text), strict (also element values), keep-text or none"),
        val("redact-region", "X,Y,W,H", "Paint this rectangle (global points) out of every stored frame (repeatable)"),
        sw("action-frames", "Also store a screenshot before and after every action (a baseline for replay --check)"),
        sw("no-trees", "Do not store accessibility trees"),
        sw("no-delta", "Store every frame whole instead of as deltas (readable by format 1.0)"),
        val("keyframe-interval", "N", "Store a full frame at least every N frames (default 30)"),
        val("delta-tile", "PX", "Delta tile edge in pixels (default 64)"),
        val("title", "TEXT", "Title stored in the trajectory header"),
    ], raw_after = 1, details = "Example: cu record traj/ run script.jsonl"),
    cmd!("replay", "PATH", 1, Some(1), "Re-execute a recorded trajectory", [
        val("speed", "X", "Playback speed (1 = real time, 0 = back to back; default 1)"),
        sw("keep-going", "Continue after a failing step"),
        val("check", "FILE", "Evaluate these assertions against what the replay observes (- for stdin)"),
    ], details = "--check re-records the replay in memory, looking at the UI tree, the screen or its text \
after each action an assertion mentions, then evaluates the assertions (`after action 2: exists \
AXButton[title=\"OK\"]`, `at end: screen matches baseline within 0.02`, `at end: no errors`; see \
cu-record's check module). The replayed recording is the baseline. `after step N` positions refer to \
recorder steps, which a replay does not have: use `after action N` or `at end`. A failed or inconclusive \
assertion fails the command."),
    cmd!("trajectory", "diff A B | scrub IN OUT | view PATH", 2, Some(3), "Compare, scrub or browse recorded trajectories", [
        val("point-tolerance", "PT", "diff: pointer positions this close count as equal"),
        sw("no-observations", "diff: compare actions only; view: leave observations out"),
        sw("exit-code", "diff: exit 1 when the trajectories are not equivalent"),
        sw("packed", "scrub: write a single packed file instead of a directory"),
        val("redact", "MODE", "scrub: default (hash typed text), strict (also element values) or none"),
        val("literal", "TEXT", "scrub: replace this exact string everywhere with [redacted] (repeatable)"),
        val("redact-region", "X,Y,W,H", "scrub: paint this rectangle out of every frame (repeatable)"),
        sw("drop-frames", "scrub: remove all frame pixels"),
        sw("drop-trees", "scrub: remove all accessibility trees"),
        sw("drop-annotations", "scrub: replace notes and reasoning with [redacted]"),
        Opt { long: "output", short: Some('o'), value: Some("PATH"), help: "view: write the HTML viewer to PATH" },
        val("title", "TEXT", "view: page title"),
        val("max-dim", "PX", "view: longest edge of embedded frames"),
    ], aliases = ["traj"], details = "diff compares two runs of the same script: structure, results, timing \
and observations. scrub writes a redacted copy (the original is untouched; delete it yourself once the copy \
is verified). view writes a self-contained interactive HTML viewer."),
    cmd!("report", "PATH", 1, Some(1), "Summarise a trajectory as text, Markdown or HTML", [
        sw("markdown", "Full Markdown report"),
        sw("html", "Self-contained HTML report"),
        Opt { long: "output", short: Some('o'), value: Some("PATH"), help: "Write the report to PATH" },
        sw("thumbnails", "Embed screen thumbnails"),
    ]),
    cmd!("policy", "lint|show|presets [FILE|PRESET]", 1, Some(2), "Check or print a safety policy", [
        sw("strict", "lint: fail on warnings too, not only on dangers"),
    ], details = "lint parses and compiles the policy and lists settings that defeat themselves or leave a door \
open; dangers exit 7. show prints the effective policy as JSON (useful to turn a preset into a file to \
edit). Presets: read-only, single-app:<bundle id or name>, browser-only, supervised. `supervised` asks on \
the terminal before every consequential action and refuses when stdin is not a terminal."),
    cmd!("bench", "[ARGS]...", 0, None, "Run the cu-bench latency suite (passes ARGS through)", [],
        raw_after = 0, details = "Runs the `cu-bench` binary found next to `cu` or on PATH with the given \
arguments (`cu bench --help` shows its own help). Build it with `cargo install --path crates/cu-bench`."),
    cmd!("completions", "bash|zsh|fish", 1, Some(1), "Print a shell completion script", []),
    cmd!("version", "", 0, Some(0), "Print version information", []),
    cmd!("help", "[COMMAND]", 0, Some(1), "Show help for a command", []),
];

/// Whether to go through the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DaemonMode {
    /// Use a live daemon if there is one.
    #[default]
    Auto,
    Force,
    Never,
}

/// Settings shared by every command.
#[derive(Debug, Clone, Default)]
pub struct Globals {
    pub json: bool,
    pub mock: bool,
    pub daemon: DaemonMode,
    pub socket: Option<PathBuf>,
    pub osworld_url: Option<String>,
    pub osworld_vnc: Option<String>,
    pub dry_run: bool,
    pub policy: Option<PathBuf>,
    pub quiet: bool,
    pub timing: bool,
    pub help: bool,
}

impl Globals {
    /// Defaults from the environment (`CU_MOCK`, `CU_POLICY`, `CU_OSWORLD_URL`, `CU_OSWORLD_VNC`).
    pub fn from_env() -> Self {
        let truthy =
            |k: &str| std::env::var(k).is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"));
        Globals {
            mock: truthy("CU_MOCK"),
            policy: std::env::var_os("CU_POLICY").filter(|p| !p.is_empty()).map(PathBuf::from),
            osworld_url: std::env::var("CU_OSWORLD_URL").ok().filter(|v| !v.is_empty()),
            osworld_vnc: std::env::var("CU_OSWORLD_VNC").ok().filter(|v| !v.is_empty()),
            ..Globals::default()
        }
    }

    fn validate_target(&self) -> Result<()> {
        if let Some(url) = &self.osworld_url {
            validate_osworld_url(url)?;
        }
        if let Some(addr) = &self.osworld_vnc {
            validate_vnc_addr(addr)?;
            if self.osworld_url.is_none() {
                return Err(Error::InvalidArgument(
                    "--vnc / CU_OSWORLD_VNC requires --osworld / CU_OSWORLD_URL".into(),
                ));
            }
        }
        if self.osworld_url.is_some() && self.mock {
            return Err(Error::InvalidArgument("OSWorld and --mock select different backends".into()));
        }
        if self.osworld_url.is_some() && self.daemon == DaemonMode::Force {
            return Err(Error::InvalidArgument("OSWorld and --daemon select different backends".into()));
        }
        Ok(())
    }

    fn apply(&mut self, long: &str, value: Option<String>) -> Result<()> {
        match long {
            "json" => self.json = true,
            "mock" => self.mock = true,
            "daemon" => self.daemon = DaemonMode::Force,
            "no-daemon" => self.daemon = DaemonMode::Never,
            "socket" => self.socket = value.map(PathBuf::from),
            "osworld" => {
                let url = value.ok_or_else(|| Error::InvalidArgument("--osworld needs a URL".into()))?;
                validate_osworld_url(&url)?;
                self.osworld_url = Some(url);
            }
            "vnc" => {
                let addr = value.ok_or_else(|| Error::InvalidArgument("--vnc needs an address".into()))?;
                validate_vnc_addr(&addr)?;
                self.osworld_vnc = Some(addr);
            }
            "dry-run" => self.dry_run = true,
            "policy" => self.policy = value.map(PathBuf::from),
            "quiet" => self.quiet = true,
            "timing" => self.timing = true,
            "help" => self.help = true,
            _ => return Err(Error::InvalidArgument(format!("unknown option --{long}"))),
        }
        Ok(())
    }
}

fn validate_osworld_url(url: &str) -> Result<()> {
    if url.starts_with("https://") {
        return Err(Error::InvalidArgument(
            "--osworld / CU_OSWORLD_URL: HTTPS is unsupported; the guest control client has TLS disabled, use http://".into(),
        ));
    }
    if url.contains('?') || url.contains('#') {
        return Err(Error::InvalidArgument(
            "--osworld / CU_OSWORLD_URL must not contain query parameters or fragments".into(),
        ));
    }
    let authority = url
        .strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
        .filter(|authority| !authority.is_empty() && !authority.contains('@'));
    let valid = authority.is_some_and(|authority| {
        let (valid_host, port) = if let Some(rest) = authority.strip_prefix('[') {
            let Some((host, suffix)) = rest.split_once(']') else { return false };
            if host.parse::<std::net::Ipv6Addr>().is_err() {
                return false;
            }
            match suffix.strip_prefix(':') {
                Some(port) => (true, Some(port)),
                None if suffix.is_empty() => (true, None),
                None => return false,
            }
        } else {
            let mut parts = authority.split(':');
            let host = parts.next().unwrap_or_default();
            let port = parts.next();
            if parts.next().is_some() {
                return false;
            }
            (
                !host.is_empty()
                    && host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')),
                port,
            )
        };
        valid_host && port.is_none_or(valid_port)
    });
    if !valid {
        return Err(Error::InvalidArgument(
            "--osworld / CU_OSWORLD_URL must be an http:// URL with a host and no credentials".into(),
        ));
    }
    Ok(())
}

fn validate_vnc_addr(addr: &str) -> Result<()> {
    let valid = if let Some(rest) = addr.strip_prefix('[') {
        rest.split_once("]:")
            .is_some_and(|(host, port)| host.parse::<std::net::Ipv6Addr>().is_ok() && valid_port(port))
    } else {
        addr.rsplit_once(':').is_some_and(|(host, port)| {
            !host.is_empty()
                && host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
                && valid_port(port)
        })
    };
    if !valid {
        return Err(Error::InvalidArgument(
            "--vnc / CU_OSWORLD_VNC must be HOST:PORT (or [IPv6]:PORT)".into(),
        ));
    }
    Ok(())
}

fn valid_port(port: &str) -> bool {
    port.parse::<u16>().is_ok_and(|port| port != 0)
}

/// A parsed command line for one command.
#[derive(Debug)]
pub struct Parsed {
    pub cmd: &'static Command,
    pub pos: Vec<String>,
    opts: Vec<(&'static str, Option<String>)>,
}

impl Parsed {
    /// Whether a switch (or valued option) was given.
    pub fn has(&self, long: &str) -> bool {
        self.opts.iter().any(|(l, _)| *l == long)
    }

    /// The last value given for an option.
    pub fn get(&self, long: &str) -> Option<&str> {
        self.opts.iter().rev().find(|(l, _)| *l == long).and_then(|(_, v)| v.as_deref())
    }

    /// Parse an option's value.
    pub fn num<T: std::str::FromStr>(&self, long: &str) -> Result<Option<T>> {
        match self.get(long) {
            None => Ok(None),
            Some(v) => v
                .trim()
                .parse()
                .map(Some)
                .map_err(|_| Error::InvalidArgument(format!("--{long}: {v:?} is not a valid number"))),
        }
    }

    /// Every value given for a repeatable option, in order.
    pub fn all(&self, long: &str) -> Vec<&str> {
        self.opts.iter().filter(|(l, _)| *l == long).filter_map(|(_, v)| v.as_deref()).collect()
    }

    /// Positional `i`, which the command table guarantees exists when `i < cmd.min`.
    pub fn arg(&self, i: usize) -> &str {
        self.pos.get(i).map_or("", String::as_str)
    }
}

/// What the command line asked for.
#[derive(Debug)]
pub enum Invocation {
    Run(Globals, Parsed),
    /// `cu`, `cu --help`, or `cu <command> --help`.
    Help(Globals, Option<&'static Command>),
    Version(Globals),
}

pub fn find_command(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.name == name || c.aliases.contains(&name))
}

fn looks_negative_number(s: &str) -> bool {
    let rest = &s[1..];
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit() || b == b'.' || b == b',')
}

fn lookup<'a>(opts: &'a [Opt], token: &str) -> Option<&'a Opt> {
    if let Some(long) = token.strip_prefix("--") {
        opts.iter().find(|o| o.long == long)
    } else {
        let mut chars = token[1..].chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => opts.iter().find(|o| o.short == Some(c)),
            _ => None,
        }
    }
}

/// Suggest the closest command name for a typo.
fn suggest(name: &str) -> Option<&'static str> {
    fn distance(a: &str, b: &str) -> usize {
        let b: Vec<char> = b.chars().collect();
        let mut prev: Vec<usize> = (0..=b.len()).collect();
        for (i, ca) in a.chars().enumerate() {
            let mut cur = vec![i + 1];
            for (j, cb) in b.iter().enumerate() {
                cur.push((prev[j] + usize::from(ca != *cb)).min(prev[j + 1] + 1).min(cur[j] + 1));
            }
            prev = cur;
        }
        prev[b.len()]
    }
    COMMANDS.iter().map(|c| (distance(name, c.name), c.name)).filter(|(d, _)| *d <= 2).min().map(|(_, n)| n)
}

/// Parse a full command line (without the program name).
pub fn parse(argv: &[String], mut globals: Globals) -> Result<Invocation> {
    let mut i = 0;
    let mut cmd = None;
    // Global options before the command.
    while i < argv.len() {
        let token = argv[i].as_str();
        i += 1;
        if token == "--version" || token == "-V" {
            return Ok(Invocation::Version(globals));
        }
        if token.starts_with('-') && token.len() > 1 && token != "--" {
            let (name, inline) = split_inline(token);
            let opt = lookup(GLOBAL_OPTS, name)
                .ok_or_else(|| Error::InvalidArgument(format!("unknown option {name} (try `cu --help`)")))?;
            let value = take_value(opt, inline, argv, &mut i)?;
            globals.apply(opt.long, value)?;
            continue;
        }
        let found = find_command(token).ok_or_else(|| {
            let hint = suggest(token).map(|s| format!("; did you mean `{s}`?")).unwrap_or_default();
            Error::InvalidArgument(format!("unknown command {token:?}{hint} (try `cu --help`)"))
        })?;
        cmd = Some(found);
        break;
    }
    let Some(cmd) = cmd else {
        globals.validate_target()?;
        return Ok(Invocation::Help(globals, None));
    };
    let parsed = parse_command(cmd, &argv[i..], &mut globals)?;
    globals.validate_target()?;
    if globals.help {
        return Ok(Invocation::Help(globals, Some(cmd)));
    }
    if cmd.name == "help" {
        let topic = match parsed.pos.first() {
            Some(name) => Some(
                find_command(name)
                    .ok_or_else(|| Error::InvalidArgument(format!("unknown command {name:?}")))?,
            ),
            None => None,
        };
        return Ok(Invocation::Help(globals, topic));
    }
    if cmd.name == "version" {
        return Ok(Invocation::Version(globals));
    }
    Ok(Invocation::Run(globals, parsed))
}

fn split_inline(token: &str) -> (&str, Option<&str>) {
    match token.strip_prefix("--").and_then(|t| t.split_once('=')) {
        Some((name, value)) => (&token[..name.len() + 2], Some(value)),
        None => (token, None),
    }
}

fn take_value(opt: &Opt, inline: Option<&str>, argv: &[String], i: &mut usize) -> Result<Option<String>> {
    match (opt.value, inline) {
        (None, None) => Ok(None),
        (None, Some(_)) => Err(Error::InvalidArgument(format!("--{} takes no value", opt.long))),
        (Some(_), Some(v)) => Ok(Some(v.to_string())),
        (Some(name), None) => {
            let v = argv
                .get(*i)
                .ok_or_else(|| Error::InvalidArgument(format!("--{} needs a value ({name})", opt.long)))?;
            *i += 1;
            Ok(Some(v.clone()))
        }
    }
}

/// Parse the arguments after a command name. Global options are accepted anywhere.
pub fn parse_command(cmd: &'static Command, argv: &[String], globals: &mut Globals) -> Result<Parsed> {
    let mut parsed = Parsed { cmd, pos: Vec::new(), opts: Vec::new() };
    let mut i = 0;
    let mut only_pos = false;
    while i < argv.len() {
        if cmd.raw_after.is_some_and(|n| parsed.pos.len() >= n) {
            parsed.pos.extend(argv[i..].iter().cloned());
            break;
        }
        let token = argv[i].as_str();
        i += 1;
        if only_pos || !token.starts_with('-') || token == "-" || looks_negative_number(token) {
            parsed.pos.push(token.to_string());
            continue;
        }
        if token == "--" {
            only_pos = true;
            continue;
        }
        let (name, inline) = split_inline(token);
        if let Some(opt) = lookup(cmd.opts, name).or_else(|| lookup(cmd.group, name)) {
            let value = take_value(opt, inline, argv, &mut i)?;
            parsed.opts.push((opt.long, value));
        } else if let Some(opt) = lookup(GLOBAL_OPTS, name) {
            let value = take_value(opt, inline, argv, &mut i)?;
            globals.apply(opt.long, value)?;
        } else {
            return Err(Error::InvalidArgument(format!(
                "`cu {}` has no option {name} (try `cu {} --help`)",
                cmd.name, cmd.name
            )));
        }
    }
    if globals.help {
        return Ok(parsed);
    }
    if parsed.pos.len() < cmd.min {
        return Err(Error::InvalidArgument(format!("usage: cu {} {}", cmd.name, cmd.args)));
    }
    if cmd.max.is_some_and(|m| parsed.pos.len() > m) {
        return Err(Error::InvalidArgument(format!(
            "too many arguments; usage: cu {} {}",
            cmd.name, cmd.args
        )));
    }
    Ok(parsed)
}

/// Split a command line the way a POSIX shell would for words: whitespace separates, single
/// quotes are literal, double quotes allow `\"` and `\\`, a backslash outside quotes escapes the
/// next character.
pub fn split_line(line: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => cur.push(c),
                        None => return Err(Error::InvalidArgument("unterminated ' quote".into())),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\')) => cur.push(c),
                            Some(c) => {
                                cur.push('\\');
                                cur.push(c);
                            }
                            None => return Err(Error::InvalidArgument("unterminated \" quote".into())),
                        },
                        Some(c) => cur.push(c),
                        None => return Err(Error::InvalidArgument("unterminated \" quote".into())),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(c) = chars.next() {
                    cur.push(c);
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        out.push(cur);
    }
    Ok(out)
}

fn opt_synopsis(o: &Opt) -> String {
    let mut s = match o.short {
        Some(c) => format!("-{c}, --{}", o.long),
        None => format!("    --{}", o.long),
    };
    if let Some(v) = o.value {
        s.push(' ');
        s.push_str(v);
    }
    s
}

fn push_opts(out: &mut String, opts: &[&Opt]) {
    let width = opts.iter().map(|o| opt_synopsis(o).len()).max().unwrap_or(0);
    for o in opts {
        let syn = opt_synopsis(o);
        out.push_str(&format!("  {syn:width$}  {}\n", o.help));
    }
}

/// Top-level help.
pub fn main_help() -> String {
    let mut out = format!(
        "cu {} — see and control this Mac from the shell, scripts and agents\n\nUsage: cu [OPTIONS] <COMMAND> [ARGS]\n\nCommands:\n",
        env!("CARGO_PKG_VERSION")
    );
    let width = COMMANDS.iter().map(|c| c.name.len()).max().unwrap_or(0);
    for c in COMMANDS {
        out.push_str(&format!("  {:width$}  {}\n", c.name, c.summary));
    }
    out.push_str("\nOptions (accepted by every command):\n");
    push_opts(&mut out, &GLOBAL_OPTS.iter().collect::<Vec<_>>());
    out.push_str("  -V, --version      Print the version\n");
    out.push_str(
        "\nCoordinates are global logical points, origin top-left of the main display.\n\
         Exit codes: 0 ok, 2 invalid argument, 3 not found, 4 permission denied, 5 timeout,\n\
         6 unsupported, 7 blocked by policy, 8 stale element, 9 cancelled, 10 platform error,\n\
         11 I/O error, 1 other.\n",
    );
    out
}

/// Help for one command.
pub fn command_help(cmd: &Command) -> String {
    let mut out = format!("cu {} — {}\n\nUsage: cu {} [OPTIONS]", cmd.name, cmd.summary, cmd.name);
    if !cmd.args.is_empty() {
        out.push(' ');
        out.push_str(cmd.args);
    }
    out.push('\n');
    if !cmd.aliases.is_empty() {
        out.push_str(&format!("Aliases: {}\n", cmd.aliases.join(", ")));
    }
    if !cmd.details.is_empty() {
        out.push('\n');
        out.push_str(cmd.details);
        out.push('\n');
    }
    if std::ptr::eq(cmd.group, INPUT_OPTS) {
        out.push('\n');
        out.push_str(INPUT_HELP);
        out.push('\n');
    }
    if !cmd.group.is_empty() {
        out.push('\n');
        out.push_str(SETTLE_HELP);
        out.push('\n');
    }
    if !cmd.opts.is_empty() || !cmd.group.is_empty() {
        out.push_str("\nOptions:\n");
        let all: Vec<&Opt> = cmd.all_opts().collect();
        push_opts(&mut out, &all);
    }
    out.push_str(
        "\nGlobal options: --json --mock --daemon --no-daemon --socket --osworld --vnc --dry-run --policy -q --timing\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<String> {
        split_line(s).unwrap()
    }

    fn run(s: &str) -> (Globals, Parsed) {
        match parse(&argv(s), Globals::default()).unwrap() {
            Invocation::Run(g, p) => (g, p),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn globals_anywhere_and_values() {
        let (g, p) = run("--json click 10 20 --mock --button=right --count 2");
        assert!(g.json && g.mock);
        assert_eq!(p.cmd.name, "click");
        assert_eq!(p.pos, ["10", "20"]);
        assert_eq!(p.get("button"), Some("right"));
        assert_eq!(p.num::<u8>("count").unwrap(), Some(2));
        let (g, _) = run("displays --no-daemon --socket /tmp/x.sock");
        assert_eq!(g.daemon, DaemonMode::Never);
        assert_eq!(g.socket.as_deref(), Some(std::path::Path::new("/tmp/x.sock")));
    }

    #[test]
    fn osworld_globals_validate_url_and_vnc_and_resolve_target_conflicts() {
        let args = argv("--osworld http://[::1]:15000/ --vnc [::1]:5900 doctor");
        let Invocation::Run(g, _) = parse(&args, Globals::default()).unwrap() else { panic!() };
        assert_eq!(g.osworld_url.as_deref(), Some("http://[::1]:15000/"));
        assert_eq!(g.osworld_vnc.as_deref(), Some("[::1]:5900"));

        for args in [
            "--osworld file:///guest doctor",
            "--osworld https://guest:15000 doctor",
            "--osworld http://guest:not-a-port doctor",
            "--osworld http://guest/path?token=redacted doctor",
            "--vnc guest:5900 doctor",
            "--osworld http://guest --mock doctor",
            "--osworld http://guest --daemon doctor",
            "--osworld http://guest --vnc guest:0 doctor",
        ] {
            assert!(parse(&argv(args), Globals::default()).is_err(), "accepted {args}");
        }
        let https = parse(&argv("--osworld https://guest:15000 doctor"), Globals::default()).unwrap_err();
        assert!(https.to_string().contains("HTTPS is unsupported"), "{https}");

        let mut globals = Globals::default();
        globals.apply("osworld", Some("http://guest:15000".into())).unwrap();
        globals.apply("vnc", Some("guest:5900".into())).unwrap();
        globals.validate_target().unwrap();
    }

    #[test]
    fn negative_numbers_are_positional() {
        let (_, p) = run("scroll 0 -120");
        assert_eq!(p.pos, ["0", "-120"]);
        let (_, p) = run("move -5.5 10");
        assert_eq!(p.pos, ["-5.5", "10"]);
    }

    #[test]
    fn errors_and_suggestions() {
        let err = parse(&argv("clik 1 2"), Globals::default()).unwrap_err().to_string();
        assert!(err.contains("did you mean `click`"), "{err}");
        assert!(parse(&argv("click --bogus"), Globals::default()).is_err());
        assert!(parse(&argv("move 1"), Globals::default()).is_err());
        assert!(parse(&argv("move 1 2 3"), Globals::default()).is_err());
        assert!(parse(&argv("click --count"), Globals::default()).is_err());
        assert!(parse(&argv("click --double=yes"), Globals::default()).is_err());
    }

    #[test]
    fn help_version_and_raw_tail() {
        assert!(matches!(parse(&argv(""), Globals::default()).unwrap(), Invocation::Help(_, None)));
        assert!(matches!(
            parse(&argv("click --help"), Globals::default()).unwrap(),
            Invocation::Help(_, Some(c)) if c.name == "click"
        ));
        assert!(matches!(
            parse(&argv("help tree"), Globals::default()).unwrap(),
            Invocation::Help(_, Some(c)) if c.name == "tree"
        ));
        assert!(matches!(parse(&argv("-V"), Globals::default()).unwrap(), Invocation::Version(_)));
        let (_, p) = run("record --packed out.traj click 1 2 --json");
        assert!(p.has("packed"));
        assert_eq!(p.pos, ["out.traj", "click", "1", "2", "--json"]);
        let (_, p) = run("type -- --not-an-option");
        assert_eq!(p.pos, ["--not-an-option"]);
        let (_, p) = run("session");
        assert_eq!(p.cmd.name, "run");
    }

    #[test]
    fn shell_splitting() {
        assert_eq!(split_line(r#"find 'button"OK"'"#).unwrap(), ["find", r#"button"OK""#]);
        assert_eq!(split_line(r#"type "a \"b\" c" d\ e"#).unwrap(), ["type", r#"a "b" c"#, "d e"]);
        assert_eq!(split_line("  ").unwrap(), Vec::<String>::new());
        assert_eq!(split_line("type ''").unwrap(), ["type", ""]);
        assert!(split_line("type 'oops").is_err());
    }

    #[test]
    fn table_is_consistent() {
        let mut names = std::collections::HashSet::new();
        for c in COMMANDS {
            assert!(names.insert(c.name), "duplicate {}", c.name);
            for a in c.aliases {
                assert!(names.insert(a), "duplicate alias {a}");
            }
            let mut longs = std::collections::HashSet::new();
            for o in c.all_opts() {
                assert!(longs.insert(o.long), "{} has --{} twice", c.name, o.long);
                assert!(
                    lookup(GLOBAL_OPTS, &format!("--{}", o.long)).is_none(),
                    "{} shadows a global",
                    o.long
                );
            }
            assert!(c.max.is_none_or(|m| m >= c.min));
            assert!(!command_help(c).is_empty());
        }
        assert!(main_help().contains("click-element"));
    }
}
