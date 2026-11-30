//! Baseline adapters: other tools invoked the way the research doc prescribes (§8.7), each
//! optional and skipped — with the reason recorded — when the tool is absent, needs a
//! permission this process lacks, needs Automation consent (which could prompt), or sends
//! input (live harness only).
//!
//! Nothing is ever installed. Command lines are built by pure functions ([`commands`]) so they
//! can be unit-tested and printed in the report verbatim. Input commands carry `{x}`, `{y}` and
//! `{text}` placeholders that only the live harness fills in ([`fill`]), after its safety
//! interlock has checked the target.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use cu_core::Permission;

use crate::env::{Permissions, ToolVersion};
use crate::runner::{Case, Outcome};
use crate::schema::{CaseMeta, Key, Legs, Mode, Skipped, Tier};

/// Something a baseline command needs before it may run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requirement {
    /// A TCC permission granted to this process (inherited by the child).
    Permission(Permission),
    /// Apple Events consent for the controlling app; asking could show a prompt, so these
    /// commands are never run unattended.
    Automation,
    /// Sends real input: only the live harness may run it, against the fixture app.
    LiveInput,
    /// A Python module importable by `python3`.
    PythonModule(&'static str),
}

/// One fully specified baseline invocation.
#[derive(Debug, Clone, PartialEq)]
pub struct BaselineCommand {
    pub tool: &'static str,
    /// Spec bench id (`C2`, `I1`, `X1`, ...).
    pub bench: &'static str,
    pub variant: String,
    pub tier: Tier,
    /// Full argv; may contain `{x}`, `{y}`, `{text}` placeholders (input commands only) and
    /// `{out}` (an output file path in a temp dir).
    pub argv: Vec<String>,
    pub requires: Vec<Requirement>,
    /// Fairness note for the report.
    pub note: &'static str,
}

impl BaselineCommand {
    /// The command line as one shell-quoted string.
    pub fn display(&self) -> String {
        self.argv.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ")
    }

    /// Whether the command writes an image file that must be read back.
    pub fn writes_file(&self) -> bool {
        self.argv.iter().any(|a| a.contains("{out}"))
    }
}

/// Quote for display in a POSIX shell.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./,:={}@%+".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Replace `{x}`, `{y}`, `{text}` and `{out}` placeholders.
pub fn fill(argv: &[String], x: f64, y: f64, text: &str, out: &Path) -> Vec<String> {
    argv.iter()
        .map(|a| {
            a.replace("{x}", &format!("{}", x.round() as i64))
                .replace("{y}", &format!("{}", y.round() as i64))
                .replace("{text}", text)
                .replace("{out}", &out.display().to_string())
        })
        .collect()
}

/// Where each tool lives, if installed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolPaths(pub BTreeMap<&'static str, PathBuf>);

/// Tools the adapters know about (PATH names).
pub const TOOLS: &[&str] =
    &["true", "screencapture", "osascript", "cliclick", "python3", "peekaboo", "cua-driver", "hs"];

/// The separator between `PATH` entries: `:` on Unix, `;` on Windows.
pub const PATH_SEPARATOR: char = if cfg!(windows) { ';' } else { ':' };

/// Find an executable named `name` in `path`, a list of directories joined with
/// [`PATH_SEPARATOR`]. On Windows `name.exe` is found too.
pub fn which_in(name: &str, path: &str) -> Option<PathBuf> {
    let names: &[String] =
        if cfg!(windows) { &[format!("{name}.exe"), name.to_string()] } else { &[name.to_string()] };
    path.split(PATH_SEPARATOR)
        .filter(|d| !d.is_empty())
        .flat_map(|d| names.iter().map(move |n| Path::new(d).join(n)))
        .find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        p.metadata().map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

fn py(code: &str) -> Vec<String> {
    vec!["python3".into(), "-c".into(), code.into()]
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

/// Every baseline command, before filtering by what is installed or permitted.
///
/// Flags follow `docs/research/benchmarks.md` §8.7 (tool docs as of 2026-11); re-check them
/// against the installed version before publishing numbers.
pub fn commands() -> Vec<BaselineCommand> {
    use Requirement::*;
    let sr = Permission(cu_core::Permission::ScreenRecording);
    let ax = Permission(cu_core::Permission::Accessibility);
    let cmd = |tool, bench, variant: &str, tier, argv, requires, note| BaselineCommand {
        tool,
        bench,
        variant: variant.into(),
        tier,
        argv,
        requires,
        note,
    };
    vec![
        cmd("true", "X1", "spawn-floor", Tier::T2, spawn_floor_argv(), vec![], SPAWN_FLOOR_NOTE),
        cmd("screencapture", "C2", "png-file", Tier::T2, s(&["screencapture", "-x", "-t", "png", "{out}"]), vec![sr.clone()], "spawn per call is its only mode; timed until the PNG is read into memory"),
        cmd("screencapture", "C2", "jpg-file", Tier::T2, s(&["screencapture", "-x", "-t", "jpg", "{out}"]), vec![sr.clone()], "JPEG output, read back into memory"),
        cmd("screencapture", "C4", "region-400x300-png", Tier::T2, s(&["screencapture", "-x", "-t", "png", "-R", "100,100,400,300", "{out}"]), vec![sr.clone()], "region capture"),
        cmd("osascript", "X1", "noop", Tier::T2, s(&["osascript", "-e", "return 0"]), vec![], "AppleScript runtime start with no Apple Events: the floor for any osascript-based tool"),
        cmd("osascript", "P1", "system-events-processes", Tier::T2, s(&["osascript", "-e", "tell application \"System Events\" to get name of every process"]), vec![Automation], "needs Automation consent for System Events"),
        cmd("osascript", "I3", "system-events-click", Tier::T2, s(&["osascript", "-e", "tell application \"System Events\" to click at {{x}, {y}}"]), vec![LiveInput, Automation, ax.clone()], "System Events click"),
        cmd("osascript", "I8", "system-events-keystroke", Tier::T2, s(&["osascript", "-e", "tell application \"System Events\" to keystroke \"{text}\""]), vec![LiveInput, Automation, ax.clone()], "System Events keystroke"),
        cmd("cliclick", "I1", "position", Tier::T2, s(&["cliclick", "p"]), vec![], "prints the cursor position; read-only"),
        cmd("cliclick", "I3", "click-w20", Tier::T2, s(&["cliclick", "-e", "0", "-w", "20", "c:{x},{y}"]), vec![LiveInput, ax.clone()], "-w 20 ms is the built-in minimum per event; reported as is"),
        cmd("cliclick", "I7", "cmd-a", Tier::T2, s(&["cliclick", "-w", "20", "kd:cmd", "t:a", "ku:cmd"]), vec![LiveInput, ax.clone()], "key chord via key down/up"),
        cmd("cliclick", "I8", "type", Tier::T2, s(&["cliclick", "-w", "20", "t:{text}"]), vec![LiveInput, ax.clone()], "typing"),
        cmd("pyautogui", "I1", "position", Tier::T2, py("import pyautogui; pyautogui.PAUSE = 0; print(pyautogui.position())"), vec![PythonModule("pyautogui")], "python -c per call (T2); PAUSE=0"),
        cmd("pyautogui", "C2", "screenshot", Tier::T2, py("import pyautogui; pyautogui.screenshot()"), vec![PythonModule("pyautogui"), sr.clone()], "pyscreeze shells out to screencapture on macOS"),
        cmd("pyautogui", "I3", "click-pause0", Tier::T2, py("import pyautogui; pyautogui.PAUSE = 0; pyautogui.MINIMUM_DURATION = 0; pyautogui.click({x}, {y})"), vec![PythonModule("pyautogui"), LiveInput, ax.clone()], "zero-delay configuration"),
        cmd("pyautogui", "I3", "click-default", Tier::T2, py("import pyautogui; pyautogui.click({x}, {y})"), vec![PythonModule("pyautogui"), LiveInput, ax.clone()], "default configuration (PAUSE=0.1 s after the call)"),
        cmd("mss", "C2", "grab", Tier::T2, py("import mss; s = mss.mss(); s.grab(s.monitors[1])"), vec![PythonModule("mss"), sr.clone()], "Python CoreGraphics capture floor (process per call; the in-process T0 number needs a resident Python host)"),
        cmd("peekaboo", "C2", "image-screen", Tier::T2, s(&["peekaboo", "image", "--mode", "screen", "--path", "{out}"]), vec![sr.clone()], "CLI per call"),
        cmd("peekaboo", "A4", "see-finder", Tier::T2, s(&["peekaboo", "see", "--app", "Finder", "--json"]), vec![sr.clone(), ax.clone()], "cached (default, ~1.5 s AX cache)"),
        cmd("peekaboo", "A4", "see-finder-fresh", Tier::T2, s(&["peekaboo", "see", "--app", "Finder", "--json", "--fresh"]), vec![sr.clone(), ax.clone()], "--fresh bypasses the AX cache"),
        cmd("peekaboo", "P1", "list-apps", Tier::T2, s(&["peekaboo", "list", "apps", "--json"]), vec![sr.clone()], "conservatively treated as needing Screen Recording"),
        cmd("peekaboo", "I3", "click", Tier::T2, s(&["peekaboo", "click", "--coords", "{x},{y}"]), vec![LiveInput, ax.clone()], "CLI per call"),
        cmd("cua-driver", "F1", "get-desktop-state", Tier::T2, s(&["cua-driver", "call", "get_desktop_state"]), vec![sr.clone(), ax.clone()], "CLI per call; tool name from the research doc, verify against the installed version"),
        cmd("hammerspoon", "I1", "mouse-position", Tier::T1, s(&["hs", "-c", "return hs.mouse.absolutePosition()"]), vec![], "hs IPC round trip to a running Hammerspoon (needs hs.ipc loaded)"),
        cmd("hammerspoon", "C2", "snapshot", Tier::T1, s(&["hs", "-c", "hs.screen.mainScreen():snapshot()"]), vec![sr], "IPC overhead is part of its real usage"),
    ]
}

/// The spawn-floor command: `/usr/bin/true`, or on Windows (which has no `true`)
/// `%SystemRoot%\System32\cmd.exe /d /c exit 0`.
fn spawn_floor_argv() -> Vec<String> {
    if cfg!(windows) {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        vec![format!(r"{root}\System32\cmd.exe"), "/d".into(), "/c".into(), "exit".into(), "0".into()]
    } else {
        s(&["/usr/bin/true"])
    }
}

const SPAWN_FLOOR_NOTE: &str = if cfg!(windows) {
    "process spawn floor: CreateProcess/exit of cmd.exe /d /c exit 0 (Windows has no `true`)"
} else {
    "process spawn floor: fork/exec/exit of a trivial binary"
};

/// The executable a command runs (the first argv entry, mapped for `python3 -c` tools).
pub fn program_of(c: &BaselineCommand) -> &str {
    c.argv.first().map(String::as_str).unwrap_or("")
}

/// What this machine offers: installed tools, Python modules, permissions, a temp dir.
#[derive(Debug, Clone)]
pub struct Context {
    pub tools: ToolPaths,
    pub python_modules: BTreeSet<&'static str>,
    pub permissions: Permissions,
    pub tmp: PathBuf,
}

impl Context {
    /// Look up every known tool on `PATH` (plus `/usr/sbin` and `/usr/bin`) and check which
    /// Python modules are importable, without importing them (`importlib.util.find_spec`).
    pub fn detect(perms: &Permissions) -> Context {
        let mut path = std::env::var("PATH").unwrap_or_default();
        if !cfg!(windows) {
            path.push_str(":/usr/sbin:/usr/bin:/bin");
        }
        let mut tools = ToolPaths::default();
        for &t in TOOLS {
            if let Some(p) = which_in(t, &path) {
                tools.0.insert(t, p);
            }
        }
        let mut python_modules = BTreeSet::new();
        if let Some(py) = tools.0.get("python3") {
            for m in ["pyautogui", "mss"] {
                let ok = Command::new(py)
                    .args(["-I", "-c", &format!("import importlib.util,sys; sys.exit(0 if importlib.util.find_spec({m:?}) else 1)")])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if ok {
                    python_modules.insert(m);
                }
            }
        }
        let tmp = std::env::temp_dir().join(format!("cu-bench-baselines-{}", std::process::id()));
        Context { tools, python_modules, permissions: perms.clone(), tmp }
    }

    /// Versions of the installed tools, for `env.json`.
    pub fn versions(&self) -> Vec<ToolVersion> {
        let flag = |t: &str| match t {
            "cliclick" => Some("-V"),
            "peekaboo" | "cua-driver" | "python3" => Some("--version"),
            _ => None,
        };
        self.tools
            .0
            .iter()
            .filter(|(t, _)| **t != "true")
            .map(|(t, p)| ToolVersion {
                tool: t.to_string(),
                path: p.display().to_string(),
                version: flag(t).and_then(|f| {
                    let o = Command::new(p).arg(f).stdin(Stdio::null()).output().ok()?;
                    let text = if o.stdout.is_empty() { o.stderr } else { o.stdout };
                    Some(String::from_utf8_lossy(&text).lines().next()?.trim().to_string())
                }),
            })
            .collect()
    }
}

/// Why `c` cannot run unattended here, or `None` if it can.
pub fn blocker(c: &BaselineCommand, ctx: &Context) -> Option<String> {
    let program = program_of(c);
    let exe = Path::new(program).file_name().and_then(|f| f.to_str()).unwrap_or(program);
    // An absolute program (the spawn floor) is installed when it exists.
    let present = Path::new(program).is_absolute() && Path::new(program).is_file();
    if !ctx.tools.0.contains_key(exe) && !present {
        return Some(format!("{} not installed (cu-bench never installs tools)", c.tool));
    }
    for r in &c.requires {
        match r {
            Requirement::PythonModule(m) if !ctx.python_modules.contains(m) => {
                return Some(format!("python module {m} not installed"));
            }
            Requirement::LiveInput => {
                return Some("sends input: only run by `cu-bench live` against the fixture app".into())
            }
            Requirement::Automation => {
                return Some(
                    "needs Automation consent; not run unattended because asking could show a prompt".into(),
                )
            }
            Requirement::Permission(cu_core::Permission::ScreenRecording)
                if !ctx.permissions.screen_recording =>
            {
                return Some(
                    "Screen Recording not granted (the child would inherit the denial or prompt)".into(),
                )
            }
            Requirement::Permission(cu_core::Permission::Accessibility) if !ctx.permissions.accessibility => {
                return Some("Accessibility not granted".into())
            }
            _ => {}
        }
    }
    None
}

fn meta_for(c: &BaselineCommand) -> CaseMeta {
    CaseMeta {
        title: format!("{} {} ({})", c.tool, c.variant, c.note),
        via: format!("{} ({})", c.tier.describe(), c.tool),
        source: if c.bench.starts_with('C') {
            "live screen (written to a temp file, then read back)".into()
        } else {
            "live OS".into()
        },
        command: Some(c.display()),
    }
}

/// Run a (filled, placeholder-free except `{out}`) baseline command once and time it from
/// spawn to exit, plus reading the output file back when it writes one.
pub fn run_command(c: &BaselineCommand, out_file: &Path) -> Outcome {
    let argv = fill(&c.argv, 0.0, 0.0, "", out_file);
    let Some((program, args)) = argv.split_first() else {
        return Outcome::err("empty command");
    };
    let start = Instant::now();
    let status = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let bytes = if c.writes_file() { std::fs::read(out_file).ok().map(|b| b.len()) } else { None };
    let e2e = start.elapsed().as_nanos() as u64;
    if c.writes_file() {
        let _ = std::fs::remove_file(out_file);
    }
    match status {
        Ok(s) if s.success() && (!c.writes_file() || bytes.is_some()) => Outcome {
            bytes: bytes.map(|b| b as u64),
            legs: Some(Legs { e2e, ..Legs::default() }),
            ..Outcome::ok()
        },
        Ok(s) => Outcome::err(format!("exit status {s}")),
        Err(e) => Outcome::err(e),
    }
}

/// Cases for every runnable read-only baseline, and skip records for the rest.
pub fn cases(ctx: &Context) -> (Vec<Case>, Vec<Skipped>) {
    let mut cases = Vec::new();
    let mut skipped = Vec::new();
    let _ = std::fs::create_dir_all(&ctx.tmp);
    for c in commands() {
        let key = Key::new(c.bench, &c.variant, c.tool, c.tier, Mode::Warm);
        let meta = meta_for(&c);
        match blocker(&c, ctx) {
            Some(reason) => skipped.push(Skipped { key, meta, reason }),
            None => {
                let ext = if c.variant.contains("jpg") { "jpg" } else { "png" };
                let out = ctx.tmp.join(format!("{}-{}.{ext}", c.tool, c.variant));
                let n = if c.bench.starts_with('C') { 100 } else { 200 };
                cases.push(Case::single(key, meta, n, move || run_command(&c, &out)));
            }
        }
    }
    (cases, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(tools: &[&'static str], sr: bool, ax: bool) -> Context {
        Context {
            tools: ToolPaths(tools.iter().map(|t| (*t, PathBuf::from(format!("/usr/bin/{t}")))).collect()),
            python_modules: BTreeSet::new(),
            permissions: Permissions { screen_recording: sr, accessibility: ax, post_events: ax },
            tmp: std::env::temp_dir(),
        }
    }

    fn find<'a>(all: &'a [BaselineCommand], tool: &str, variant: &str) -> &'a BaselineCommand {
        all.iter().find(|c| c.tool == tool && c.variant == variant).unwrap()
    }

    #[test]
    fn command_lines_match_the_research_doc() {
        let all = commands();
        assert_eq!(find(&all, "screencapture", "png-file").display(), "screencapture -x -t png {out}");
        assert_eq!(
            find(&all, "screencapture", "region-400x300-png").display(),
            "screencapture -x -t png -R 100,100,400,300 {out}"
        );
        assert_eq!(find(&all, "cliclick", "click-w20").display(), "cliclick -e 0 -w 20 c:{x},{y}");
        assert_eq!(find(&all, "osascript", "noop").display(), "osascript -e 'return 0'");
        assert_eq!(
            find(&all, "peekaboo", "see-finder-fresh").display(),
            "peekaboo see --app Finder --json --fresh"
        );
        assert!(find(&all, "pyautogui", "click-pause0").argv[2].contains("PAUSE = 0"));
        // Every input-sending command is marked live-only, and only input benches are.
        for c in &all {
            let placeholder = c.argv.iter().any(|a| a.contains("{x}") || a.contains("{text}"));
            let live = c.requires.contains(&Requirement::LiveInput);
            assert!(!placeholder || live, "{} takes input but is not live-only", c.display());
            assert_eq!(live, ["I3", "I7", "I8"].contains(&c.bench), "{}", c.display());
        }
        // Unique keys.
        let mut keys: Vec<_> = all.iter().map(|c| (c.tool, c.variant.clone())).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), all.len());
    }

    #[test]
    fn placeholders_fill() {
        let all = commands();
        let c = find(&all, "osascript", "system-events-click");
        let filled = fill(&c.argv, 100.4, 200.6, "", Path::new("/tmp/x.png"));
        assert_eq!(filled[2], "tell application \"System Events\" to click at {100, 201}");
        let c = find(&all, "cliclick", "type");
        assert_eq!(fill(&c.argv, 0.0, 0.0, "hello", Path::new("/o"))[3], "t:hello");
        let c = find(&all, "screencapture", "png-file");
        assert_eq!(fill(&c.argv, 0.0, 0.0, "", Path::new("/tmp/o.png")).last().unwrap(), "/tmp/o.png");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn blockers_cover_absence_permissions_automation_and_input() {
        let all = commands();
        let none = ctx(&["true", "osascript", "screencapture", "cliclick"], false, false);
        assert_eq!(blocker(find(&all, "true", "spawn-floor"), &none), None);
        assert_eq!(blocker(find(&all, "osascript", "noop"), &none), None);
        assert_eq!(blocker(find(&all, "cliclick", "position"), &none), None);
        assert!(blocker(find(&all, "screencapture", "png-file"), &none)
            .unwrap()
            .contains("Screen Recording"));
        assert!(blocker(find(&all, "osascript", "system-events-processes"), &none)
            .unwrap()
            .contains("Automation"));
        assert!(blocker(find(&all, "cliclick", "click-w20"), &ctx(&["cliclick"], true, true))
            .unwrap()
            .contains("cu-bench live"));
        assert!(blocker(find(&all, "peekaboo", "image-screen"), &none).unwrap().contains("not installed"));
        assert!(blocker(find(&all, "pyautogui", "position"), &ctx(&["python3"], true, true))
            .unwrap()
            .contains("pyautogui"));
        let granted = ctx(&["screencapture"], true, false);
        assert_eq!(blocker(find(&all, "screencapture", "png-file"), &granted), None);
        let (cases, skipped) = super::cases(&none);
        assert_eq!(cases.len(), 3, "true, osascript noop, cliclick p");
        assert_eq!(cases.len() + skipped.len(), all.len());
    }

    #[test]
    fn which_finds_executables() {
        let (tool, dir) = if cfg!(windows) {
            ("cmd", format!(r"{}\System32", std::env::var("SystemRoot").unwrap()))
        } else {
            ("sh", "/bin".to_string())
        };
        let sep = PATH_SEPARATOR;
        assert!(which_in(tool, &format!("/nonexistent{sep}{dir}")).is_some());
        assert!(which_in("definitely-not-a-tool-xyz", &dir).is_none());
        assert!(which_in(tool, "").is_none());
    }

    #[test]
    fn spawn_floor_runs() {
        let c = find(&commands(), "true", "spawn-floor").clone();
        let o = run_command(&c, Path::new("/nonexistent"));
        assert!(o.ok, "{o:?}");
        assert!(o.legs.unwrap().e2e > 0);
    }
}
