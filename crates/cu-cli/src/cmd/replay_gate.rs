//! What a `replay` is about to do, and whether it may go ahead.
//!
//! A trajectory file is untrusted input: one from somewhere else can open URLs and files,
//! launch and quit apps and type into whatever has focus. Before anything reaches the backend,
//! `replay` scans the steps into a [`ReplayPlan`] and passes the [`gate`]: a dry run always
//! proceeds, `--yes` proceeds, a terminal is asked, anything else is refused.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};

use cu_core::{Action, Error, Pid, Result};
use cu_record::{Call, Outcome, ReplayStep, Ret, Trajectory};
use serde_json::{json, Value};

/// Longest untrusted string shown in the summary, in characters.
const SHOW_MAX: usize = 300;

/// An app the trajectory quits. Quits are recorded by pid and replayed with the same pid,
/// which by now may belong to a different process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuitTarget {
    pub pid: Pid,
    /// The app's name when the recording saw it (from an app listing or a launch).
    pub recorded_name: Option<String>,
}

/// A summary of the steps a replay will execute.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayPlan {
    /// Steps that will be executed (everything not in `skipped`).
    pub actions: usize,
    /// Pointer input: moves, clicks, drags, scrolls.
    pub pointer: usize,
    /// Keyboard input: keys, chords, typed text.
    pub keyboard: usize,
    /// Accessibility actions: press, set value, focus an element.
    pub accessibility: usize,
    /// Activate, hide or unhide an app, focus a window.
    pub app_focus: usize,
    /// Everything else (waits, releasing held keys and buttons).
    pub other: usize,
    /// Every distinct URL or file opened, in order of first appearance.
    pub opens: Vec<String>,
    /// Every distinct app launched, in order of first appearance.
    pub launches: Vec<String>,
    /// Every distinct pid quit, in order of first appearance.
    pub quits: Vec<QuitTarget>,
    /// Steps the replay will not execute: they failed in the recording (with `skip_failed`) or
    /// their text was redacted.
    pub skipped: usize,
}

impl ReplayPlan {
    /// Scan `steps` (from [`cu_record::Replayer::steps`]) of `traj`. `skip_failed` is the
    /// replayer's option of the same name.
    pub fn scan(traj: &Trajectory, steps: &[ReplayStep], skip_failed: bool) -> Self {
        let names = recorded_app_names(traj);
        let mut plan = ReplayPlan::default();
        for step in steps {
            if (skip_failed && !step.recorded_ok) || cu_record::redact::call_is_redacted(&step.call) {
                plan.skipped += 1;
                continue;
            }
            plan.actions += 1;
            match &step.call {
                Call::MouseMove { .. }
                | Call::MouseDown { .. }
                | Call::MouseUp { .. }
                | Call::MouseDragTo { .. }
                | Call::Scroll { .. }
                | Call::Click { .. }
                | Call::Drag { .. } => plan.pointer += 1,
                Call::KeyDown { .. } | Call::KeyUp { .. } | Call::TypeText { .. } | Call::KeyChord { .. } => {
                    plan.keyboard += 1
                }
                Call::PerformAction { .. } | Call::SetValue { .. } | Call::Focus { .. } => {
                    plan.accessibility += 1
                }
                Call::Perform { action } => match action {
                    Action::MouseMove { .. }
                    | Action::Click { .. }
                    | Action::MouseDown { .. }
                    | Action::MouseUp { .. }
                    | Action::Drag { .. }
                    | Action::Scroll { .. } => plan.pointer += 1,
                    Action::TypeText { .. }
                    | Action::Key { .. }
                    | Action::KeyDown { .. }
                    | Action::KeyUp { .. } => plan.keyboard += 1,
                    a if a.is_element_action() => plan.accessibility += 1,
                    _ => plan.other += 1,
                },
                Call::Activate { .. }
                | Call::FocusWindow { .. }
                | Call::Hide { .. }
                | Call::Unhide { .. } => plan.app_focus += 1,
                Call::Open { target } => push_distinct(&mut plan.opens, target),
                Call::Launch { app } => push_distinct(&mut plan.launches, app),
                Call::Quit { pid } => {
                    if !plan.quits.iter().any(|q| q.pid == *pid) {
                        plan.quits.push(QuitTarget { pid: *pid, recorded_name: names.get(pid).cloned() });
                    }
                }
                _ => plan.other += 1,
            }
        }
        plan
    }

    /// Whether the replay opens URLs or files, or launches or quits apps.
    pub fn is_risky(&self) -> bool {
        !(self.opens.is_empty() && self.launches.is_empty() && self.quits.is_empty())
    }

    /// The plan as JSON (the `plan` field of `replay --json`).
    pub fn to_value(&self) -> Value {
        let quits: Vec<Value> =
            self.quits.iter().map(|q| json!({ "pid": q.pid, "recorded_name": q.recorded_name })).collect();
        json!({
            "actions": self.actions,
            "pointer": self.pointer,
            "keyboard": self.keyboard,
            "accessibility": self.accessibility,
            "app_focus": self.app_focus,
            "other": self.other,
            "opens": self.opens,
            "launches": self.launches,
            "quits": quits,
            "skipped": self.skipped,
            "risky": self.is_risky(),
        })
    }

    /// A human-readable summary. Strings from the file are quoted and escaped, so control
    /// characters cannot rewrite the terminal, and cut at [`SHOW_MAX`] characters.
    pub fn describe(&self, path: &str) -> String {
        let mut s = format!("replay of {} will execute {} action(s):\n", show(path), self.actions);
        s.push_str(&format!(
            "  input: {} pointer, {} keyboard; {} accessibility; {} app/window focus; {} other\n",
            self.pointer, self.keyboard, self.accessibility, self.app_focus, self.other
        ));
        if !self.opens.is_empty() {
            s.push_str(&format!("  opens {} URL(s) or file(s):\n", self.opens.len()));
            for target in &self.opens {
                s.push_str(&format!("    {}\n", show(target)));
            }
        }
        if !self.launches.is_empty() {
            s.push_str(&format!("  launches {} app(s):\n", self.launches.len()));
            for app in &self.launches {
                s.push_str(&format!("    {}\n", show(app)));
            }
        }
        if !self.quits.is_empty() {
            s.push_str(&format!(
                "  quits {} app(s), by recorded pid (the pid may belong to another process now):\n",
                self.quits.len()
            ));
            for q in &self.quits {
                match &q.recorded_name {
                    Some(name) => s.push_str(&format!("    pid {} (was {})\n", q.pid, show(name))),
                    None => s.push_str(&format!("    pid {} (app not named in the recording)\n", q.pid)),
                }
            }
        }
        if self.skipped > 0 {
            s.push_str(&format!(
                "  skips {} step(s) that failed or had their text redacted when recorded\n",
                self.skipped
            ));
        }
        s
    }
}

fn push_distinct(list: &mut Vec<String>, item: &str) {
    if !list.iter().any(|x| x == item) {
        list.push(item.to_string());
    }
}

/// `s` quoted and escaped (`{:?}`), cut to [`SHOW_MAX`] characters.
fn show(s: &str) -> String {
    match s.char_indices().nth(SHOW_MAX) {
        None => format!("{s:?}"),
        Some((cut, _)) => {
            let more = s[cut..].chars().count();
            format!("{:?}... ({more} more character(s))", &s[..cut])
        }
    }
}

/// Pid -> app name, from every app listing and launch the recording saw.
fn recorded_app_names(traj: &Trajectory) -> HashMap<Pid, String> {
    let mut names = HashMap::new();
    for c in traj.events.iter().filter_map(|e| e.as_call()) {
        match (&c.call, &c.result) {
            (_, Outcome::Ok(Ret::Apps(apps))) => {
                for a in apps {
                    names.insert(a.pid, a.name.clone());
                }
            }
            (_, Outcome::Ok(Ret::App(a))) => {
                names.insert(a.pid, a.name.clone());
            }
            (Call::Launch { app }, Outcome::Ok(Ret::Pid(pid))) => {
                names.entry(*pid).or_insert_with(|| app.clone());
            }
            _ => {}
        }
    }
    names
}

/// What to do before replaying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Go ahead without asking.
    Proceed,
    /// Show the summary on the terminal and ask.
    Ask,
    /// Nobody can be asked and `--yes` was not given.
    Refuse,
}

/// `--dry-run` never asks (nothing reaches the machine); `--yes` is consent given up front;
/// otherwise a terminal on stdin is asked and anything else is refused.
pub fn gate(dry_run: bool, yes: bool, stdin_is_terminal: bool) -> Gate {
    if dry_run || yes {
        Gate::Proceed
    } else if stdin_is_terminal {
        Gate::Ask
    } else {
        Gate::Refuse
    }
}

/// Apply the gate: `Ok` to go ahead, an error otherwise.
pub fn confirm(plan: &ReplayPlan, path: &str, dry_run: bool, yes: bool) -> Result<()> {
    use std::io::IsTerminal;
    match gate(dry_run, yes, std::io::stdin().is_terminal()) {
        Gate::Proceed => Ok(()),
        Gate::Refuse => Err(refusal(plan, path)),
        Gate::Ask => {
            if ask(&plan.describe(path)).unwrap_or(false) {
                Ok(())
            } else {
                Err(Error::Cancelled("replay declined; nothing was executed".into()))
            }
        }
    }
}

/// The error for a replay nobody confirmed. It carries the summary so the caller sees what was
/// refused.
pub fn refusal(plan: &ReplayPlan, path: &str) -> Error {
    let risky = if plan.is_risky() { " It opens URLs or files, or launches or quits apps." } else { "" };
    Error::InvalidArgument(format!(
        "replay needs confirmation and stdin is not a terminal.{risky} Review what it will do, then \
         pass --yes to replay or --dry-run to only validate:\n{}",
        plan.describe(path).trim_end()
    ))
}

/// Print the summary and the question to stderr; read the answer from the terminal
/// (`/dev/tty`, so a session's steps on stdin are not consumed).
fn ask(summary: &str) -> std::io::Result<bool> {
    let mut err = std::io::stderr().lock();
    write!(err, "{summary}Replay these actions? [y/N] ")?;
    err.flush()?;
    drop(err);
    let mut answer = String::new();
    #[cfg(unix)]
    BufReader::new(std::fs::File::open("/dev/tty")?).read_line(&mut answer)?;
    #[cfg(not(unix))]
    BufReader::new(std::io::stdin()).read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::mock::MockComputer;
    use cu_core::Point;
    use cu_record::{RecordOptions, RecordingBackend, Redaction, Replayer, ReplayerOptions, Sink};
    use std::sync::Arc;

    /// Record `f` against a mock computer, in memory, with text kept.
    fn recorded(f: impl FnOnce(&cu_core::Backend)) -> Trajectory {
        let mock = MockComputer::new();
        let options = RecordOptions { redaction: Redaction::keep_text(), ..RecordOptions::default() };
        let (backend, recorder) = RecordingBackend::wrap(mock.backend(), Sink::Memory, options).unwrap();
        f(&backend);
        drop(backend);
        recorder.finish().unwrap().trajectory.unwrap()
    }

    fn plan_of(traj: Trajectory) -> ReplayPlan {
        let traj = Arc::new(traj);
        let replayer = Replayer::new(traj.clone(), ReplayerOptions::default());
        ReplayPlan::scan(&traj, replayer.steps(), true)
    }

    #[test]
    fn input_only_is_counted_and_not_risky() {
        let plan = plan_of(recorded(|b| {
            b.input
                .click(Point::new(1.0, 2.0), cu_core::MouseButton::Left, 1, cu_core::Modifiers::NONE)
                .unwrap();
            b.input.type_text("hi").unwrap();
            b.perform(&Action::key("cmd+c".parse::<cu_core::KeyChord>().unwrap())).unwrap();
            b.perform(&Action::Scroll { at: None, dx: 0.0, dy: 3.0 }).unwrap();
            let _ = b.screenshot();
        }));
        assert_eq!(plan.actions, 4, "{plan:?}");
        assert_eq!((plan.pointer, plan.keyboard, plan.accessibility, plan.app_focus), (2, 2, 0, 0));
        assert!(!plan.is_risky());
        assert_eq!(plan.to_value()["risky"], false);
        let text = plan.describe("t");
        assert!(text.contains("execute 4 action(s)") && text.contains("2 pointer, 2 keyboard"), "{text}");
        assert!(!text.contains("opens") && !text.contains("launches") && !text.contains("quits"), "{text}");
    }

    #[test]
    fn opens_launches_and_quits_are_listed_once_each() {
        let plan = plan_of(recorded(|b| {
            b.apps.open("https://example.com/a").unwrap();
            b.apps.open("https://example.com/a").unwrap();
            b.apps.open("/tmp/x.txt").unwrap();
            let pid = b.apps.launch("MockApp").unwrap();
            b.apps.launch("MockApp").unwrap();
            b.apps.activate(pid).unwrap();
            b.apps.quit(pid).unwrap();
        }));
        assert!(plan.is_risky());
        assert_eq!(plan.opens, ["https://example.com/a", "/tmp/x.txt"]);
        assert_eq!(plan.launches, ["MockApp"]);
        assert_eq!(plan.quits.len(), 1);
        assert_eq!(plan.quits[0].pid, MockComputer::PID);
        assert_eq!(plan.quits[0].recorded_name.as_deref(), Some("MockApp"));
        assert_eq!(plan.app_focus, 1);
        assert_eq!(plan.actions, 7);
        let v = plan.to_value();
        assert_eq!(v["risky"], true);
        assert_eq!(v["quits"][0]["recorded_name"], "MockApp");
        let text = plan.describe("t");
        assert!(text.contains("opens 2 URL(s) or file(s)"), "{text}");
        assert!(text.contains("\"https://example.com/a\"") && text.contains("\"/tmp/x.txt\""), "{text}");
        assert!(text.contains("launches 1 app(s):\n    \"MockApp\""), "{text}");
        assert!(text.contains(&format!("pid {} (was \"MockApp\")", MockComputer::PID)), "{text}");
    }

    #[test]
    fn quit_of_an_unlisted_pid_says_so() {
        let plan = plan_of(recorded(|b| {
            let _ = b.apps.quit(99_999);
        }));
        // The quit failed in the recording, so the replay skips it.
        assert_eq!((plan.actions, plan.skipped), (0, 1));
        assert!(!plan.is_risky());

        let traj = Arc::new(recorded(|b| {
            let _ = b.apps.quit(99_999);
        }));
        let replayer = Replayer::new(traj.clone(), ReplayerOptions::default());
        let plan = ReplayPlan::scan(&traj, replayer.steps(), false);
        assert!(plan.is_risky());
        assert!(plan.describe("t").contains("pid 99999 (app not named in the recording)"));
    }

    #[test]
    fn redacted_text_is_skipped() {
        let mock = MockComputer::new();
        let (backend, recorder) =
            RecordingBackend::wrap(mock.backend(), Sink::Memory, RecordOptions::default()).unwrap();
        backend.input.type_text("secret").unwrap();
        drop(backend);
        let plan = plan_of(recorder.finish().unwrap().trajectory.unwrap());
        assert_eq!((plan.actions, plan.skipped, plan.keyboard), (0, 1, 0));
        assert!(plan.describe("t").contains("skips 1 step(s)"));
    }

    #[test]
    fn untrusted_strings_are_escaped_and_cut() {
        assert_eq!(show("a\u{1b}[2Jb\n"), "\"a\\u{1b}[2Jb\\n\"");
        let long = "x".repeat(SHOW_MAX + 5);
        let shown = show(&long);
        assert!(shown.ends_with("... (5 more character(s))"), "{shown}");
        assert_eq!(shown.matches('x').count(), SHOW_MAX);
        let wide = "é".repeat(SHOW_MAX + 1);
        assert!(show(&wide).ends_with("(1 more character(s))"));
    }

    #[test]
    fn gate_decisions() {
        assert_eq!(gate(true, false, false), Gate::Proceed);
        assert_eq!(gate(true, false, true), Gate::Proceed);
        assert_eq!(gate(false, true, false), Gate::Proceed);
        assert_eq!(gate(false, true, true), Gate::Proceed);
        assert_eq!(gate(false, false, true), Gate::Ask);
        assert_eq!(gate(false, false, false), Gate::Refuse);
    }

    #[test]
    fn refusal_names_the_way_out_and_the_risk() {
        let mut plan = ReplayPlan { actions: 1, ..ReplayPlan::default() };
        let e = refusal(&plan, "t").to_string();
        assert!(e.contains("--yes") && e.contains("--dry-run") && !e.contains("launches or quits"), "{e}");
        plan.launches.push("Terminal".into());
        let e = refusal(&plan, "t").to_string();
        assert!(e.contains("launches or quits apps") && e.contains("\"Terminal\""), "{e}");
    }
}
