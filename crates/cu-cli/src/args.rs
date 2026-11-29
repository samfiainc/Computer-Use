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
}

/// Options every command accepts, before or after the command name.
pub static GLOBAL_OPTS: &[Opt] = &[
    sw("json", "Machine-readable output: one JSON object per command"),
    sw("mock", "Run against an in-memory mock computer (also CU_MOCK=1)"),
    sw("daemon", "Require the daemon; fail if it is not running"),
    sw("no-daemon", "Never use the daemon; drive the machine in-process"),
    val("socket", "PATH", "Daemon socket (default: $CU_DAEMON_SOCKET or ~/.cu/run/daemon.sock)"),
    sw("dry-run", "Validate and log actions without performing them"),
    val("policy", "FILE", "Safety policy file, TOML or JSON (also CU_POLICY)"),
    Opt { long: "quiet", short: Some('q'), value: None, help: "Print nothing on success" },
    sw("timing", "Print how long the command took to stderr"),
    Opt { long: "help", short: Some('h'), value: None, help: "Show help" },
];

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
    ($name:literal, $args:literal, $min:expr, $max:expr, $summary:literal, [$($opt:expr),* $(,)?] $(, aliases = [$($alias:literal),*])? $(, raw_after = $raw:expr)? $(, details = $details:expr)?) => {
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
    ]),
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
    ]),
    cmd!("move", "X Y", 2, Some(2), "Move the mouse", [], aliases = ["mouse-move"]),
    cmd!("drag", "X1 Y1 X2 Y2 [X Y]...", 4, None, "Drag through points", [
        val("duration", "MS", "Time to spend moving"),
        val("button", "B", "left (default), right or middle"),
    ]),
    cmd!("scroll", "DIRECTION [POINTS] | DX DY | DY", 1, Some(2), "Scroll at the cursor or a point", [
        val("at", "X,Y", "Scroll here instead of under the cursor"),
    ], details = "DIRECTION is up, down, left or right (default 100 points). Positive DY reveals content \
further down."),
    cmd!("type", "TEXT...", 0, None, "Type text (layout independent)", [
        sw("stdin", "Read the text from stdin"),
        sw("submit", "Press Return afterwards"),
    ]),
    cmd!("key", "CHORD...", 1, None, "Press key chords, e.g. cmd+shift+t, return", [
        val("repeat", "N", "Press each chord N times"),
    ]),
    cmd!("click-element", "TARGET", 1, Some(1), "Click an element (accessibility press when possible)", [
        sw("mouse", "Always click with the mouse at the element's centre"),
        val("button", "B", "Mouse button for --mouse clicks"),
        val("count", "N", "Clicks for --mouse clicks"),
        val("app", "APP", "App to search (default: frontmost)"),
    ], details = TARGET_OPTS_HELP),
    cmd!("press", "TARGET", 1, Some(1), "Perform an accessibility action on an element", [
        val("action", "NAME", "Action name (default AXPress)"),
        val("app", "APP", "App to search (default: frontmost)"),
    ], details = TARGET_OPTS_HELP),
    cmd!("set-value", "TARGET VALUE", 2, Some(2), "Set an element's value through accessibility", [
        val("app", "APP", "App to search (default: frontmost)"),
    ], details = TARGET_OPTS_HELP),
    cmd!("focus-element", "TARGET", 1, Some(1), "Give an element keyboard focus", [
        val("app", "APP", "App to search (default: frontmost)"),
    ], details = TARGET_OPTS_HELP),
    // --- apps
    cmd!("launch", "APP", 1, Some(1), "Launch (or activate) an app by name, bundle id or path", []),
    cmd!("activate", "APP", 1, Some(1), "Bring a running app to the front", []),
    cmd!("quit", "APP", 1, Some(1), "Quit a running app", []),
    cmd!("hide", "APP", 1, Some(1), "Hide a running app", []),
    cmd!("unhide", "APP", 1, Some(1), "Unhide a running app", []),
    cmd!("focus-window", "ID", 1, Some(1), "Raise a window and make it key", []),
    cmd!("open", "URL|PATH", 1, Some(1), "Open a URL or file with its default app", []),
    // --- flow
    cmd!("wait", "[MS]", 0, Some(1), "Sleep, or wait for text, an element, a window or an app", [
        val("text", "TEXT", "Until OCR sees this text"),
        val("element", "SELECTOR", "Until an element matches"),
        val("window", "TITLE", "Until a window title contains TITLE"),
        val("app", "NAME", "Until this app is frontmost"),
        sw("gone", "Wait for the condition to stop holding instead"),
        val("timeout", "MS", "Give up after MS (default 10000)"),
        val("interval", "MS", "Poll every MS (default 100)"),
    ]),
    cmd!("run", "SCRIPT|-", 0, Some(1), "Run a JSON / JSONL / text script, or a stdin session", [
        sw("keep-going", "Continue after a failing step"),
    ], aliases = ["session"], details = "Each step is a cu-core action ({\"type\":\"click\",\"at\":{\"x\":1,\"y\":2}}), a \
command object ({\"cmd\":\"tree\",\"args\":[\"--format\",\"compact\"],\"id\":7}), an argv array, or a \
command line (`click 10 20`). With `-` (or no script) steps are read from stdin and answered one JSON \
line each, so a harness can keep one warm process open."),
    // --- setup
    cmd!("permissions", "[status|request|open] [PERMISSION]", 0, Some(2), "Check, request or open settings for permissions", [],
        details = "PERMISSION is screen-recording, accessibility, input-monitoring or post-events. `request` may show \
a one-time system prompt; `open` opens System Settings at the right pane."),
    cmd!("doctor", "", 0, Some(0), "Diagnose permissions, versions and latency of read-only primitives", [
        val("iterations", "N", "Samples per primitive (default 20)"),
    ]),
    cmd!("mcp", "", 0, Some(0), "Serve the Model Context Protocol on stdio or HTTP", [
        sw("http", "Serve Streamable HTTP instead of stdio"),
        val("addr", "HOST:PORT", "HTTP address (default 127.0.0.1:8765)"),
        val("token", "TOKEN", "Require this bearer token over HTTP (also CU_MCP_TOKEN)"),
        sw("tools", "List the exposed tools and exit"),
    ], details = "Configuration comes from CU_MCP_* environment variables (CU_MCP_PROFILE, CU_MCP_READ_ONLY, \
CU_MCP_ALLOW, CU_MCP_DENY, CU_MCP_MAX_DIMENSION, CU_MCP_IMAGE_FORMAT, CU_MCP_JPEG_QUALITY, \
CU_MCP_COORDINATES, CU_MCP_LOG)."),
    cmd!("daemon", "run|start|status|stop|install-launchd|uninstall", 1, Some(1), "Manage the persistent daemon", [
        val("idle-timeout", "SECS", "run/start: exit after this long without clients"),
        val("tcp", "ADDR", "run/start: also listen on this loopback TCP address"),
        val("token", "TOKEN", "run/start: token for TCP clients (16+ bytes)"),
        val("label", "LABEL", "install-launchd/uninstall: launchd label"),
        sw("no-load", "install-launchd: write the plist but do not load it"),
        val("dir", "DIR", "install-launchd/uninstall: plist directory instead of ~/Library/LaunchAgents (implies --no-load)"),
    ], details = "Commands use a live daemon automatically; `--no-daemon` and `--daemon` force the choice."),
    cmd!("record", "PATH COMMAND...", 2, None, "Record a trajectory of another command", [
        sw("packed", "Write a single packed file instead of a directory"),
        sw("no-frames", "Do not store screenshot pixels"),
        sw("keep-text", "Store typed text and set values verbatim (default: salted hashes) so replays retype them"),
    ], raw_after = 1, details = "Example: cu record traj/ run script.jsonl"),
    cmd!("replay", "PATH", 1, Some(1), "Re-execute a recorded trajectory", [
        val("speed", "X", "Playback speed (1 = real time, 0 = back to back; default 1)"),
        sw("keep-going", "Continue after a failing step"),
    ]),
    cmd!("report", "PATH", 1, Some(1), "Summarise a trajectory as text, Markdown or HTML", [
        sw("markdown", "Full Markdown report"),
        sw("html", "Self-contained HTML report"),
        Opt { long: "output", short: Some('o'), value: Some("PATH"), help: "Write the report to PATH" },
        sw("thumbnails", "Embed screen thumbnails"),
    ]),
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
    pub dry_run: bool,
    pub policy: Option<PathBuf>,
    pub quiet: bool,
    pub timing: bool,
    pub help: bool,
}

impl Globals {
    /// Defaults from the environment (`CU_MOCK`, `CU_POLICY`).
    pub fn from_env() -> Self {
        let truthy =
            |k: &str| std::env::var(k).is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"));
        Globals {
            mock: truthy("CU_MOCK"),
            policy: std::env::var_os("CU_POLICY").filter(|p| !p.is_empty()).map(PathBuf::from),
            ..Globals::default()
        }
    }

    fn apply(&mut self, long: &str, value: Option<String>) -> Result<()> {
        match long {
            "json" => self.json = true,
            "mock" => self.mock = true,
            "daemon" => self.daemon = DaemonMode::Force,
            "no-daemon" => self.daemon = DaemonMode::Never,
            "socket" => self.socket = value.map(PathBuf::from),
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
    let Some(cmd) = cmd else { return Ok(Invocation::Help(globals, None)) };
    let parsed = parse_command(cmd, &argv[i..], &mut globals)?;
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
        if let Some(opt) = lookup(cmd.opts, name) {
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

fn push_opts(out: &mut String, opts: &[Opt]) {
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
    push_opts(&mut out, GLOBAL_OPTS);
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
    if !cmd.opts.is_empty() {
        out.push_str("\nOptions:\n");
        push_opts(&mut out, cmd.opts);
    }
    out.push_str(
        "\nGlobal options: --json --mock --daemon --no-daemon --socket --dry-run --policy -q --timing\n",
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
            for o in c.opts {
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
