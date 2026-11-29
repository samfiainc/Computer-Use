//! Turn a recorded run into a reusable script: JSON (data) or Rust (code).

use std::fmt::Write as _;
use std::time::Duration;

use cu_core::{Action, Backend, Key, Modifiers, MouseButton, Point};
use serde::{Deserialize, Serialize};

use crate::event::{AppOp, EventKind, InputOp, Op};
use crate::trajectory::Trajectory;

/// Current script format version.
pub const SCRIPT_VERSION: u32 = 1;

/// One script operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptOp {
    Action(Action),
    App(AppOp),
    /// A low-level input call kept exactly as recorded (click count, modifiers, held button).
    Input(InputOp),
}

impl From<Op> for ScriptOp {
    fn from(op: Op) -> Self {
        match op {
            Op::Action(a) => ScriptOp::Action(a),
            Op::App(a) => ScriptOp::App(a),
            Op::Input(i) => ScriptOp::Input(i),
        }
    }
}

/// One step of a [`Script`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptStep {
    /// Pause before this step.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub delay_ms: u64,
    #[serde(flatten)]
    pub op: ScriptOp,
    /// The agent's step label or reasoning, carried over as a comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// A replayable action list, independent of the trajectory it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Script {
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub steps: Vec<ScriptStep>,
}

/// How [`Trajectory::to_script`] converts a recording.
#[derive(Debug, Clone)]
pub struct ScriptOptions {
    /// Keep the recorded pauses between actions as `delay_ms`.
    pub keep_timing: bool,
    /// Pauses shorter than this are dropped.
    pub min_delay: Duration,
    /// Pauses are capped at this.
    pub max_delay: Duration,
    /// Include actions that failed in the recording.
    pub include_failed: bool,
}

impl Default for ScriptOptions {
    fn default() -> Self {
        ScriptOptions {
            keep_timing: true,
            min_delay: Duration::from_millis(20),
            max_delay: Duration::from_secs(5),
            include_failed: false,
        }
    }
}

impl Trajectory {
    /// Extract the actions as a [`Script`]. The conversion is lossless (see
    /// [`Call::to_op`](crate::Call::to_op)): high-level calls become [`Action`]s, app control
    /// becomes [`AppOp`]s, and low-level input calls keep their click counts and modifiers as
    /// [`InputOp`]s. Text redacted at record time stays redacted and cannot be typed back.
    /// Element ids are copied verbatim; they are usually only valid in the recorded session, so
    /// prefer [`Replayer`](crate::Replayer) (which re-resolves them) for element actions.
    pub fn to_script(&self, opts: &ScriptOptions) -> Script {
        let mut steps = Vec::new();
        let mut prev_end: Option<u64> = None;
        let mut comment: Option<String> = None;
        for e in &self.events {
            match &e.kind {
                EventKind::StepBegin { label: Some(l), .. } => comment = Some(l.clone()),
                EventKind::Reasoning { text } => comment = Some(text.clone()),
                EventKind::Call(c) if c.call.is_action() => {
                    if !c.result.is_ok() && !opts.include_failed {
                        continue;
                    }
                    let Some(op) = c.call.to_op().map(ScriptOp::from) else { continue };
                    let gap =
                        prev_end.map_or(Duration::ZERO, |p| Duration::from_micros(e.t_us.saturating_sub(p)));
                    let delay_ms = if opts.keep_timing && gap >= opts.min_delay {
                        gap.min(opts.max_delay).as_millis() as u64
                    } else {
                        0
                    };
                    steps.push(ScriptStep { delay_ms, op, comment: comment.take() });
                    prev_end = Some(e.end_us());
                }
                _ => {}
            }
        }
        Script { version: SCRIPT_VERSION, title: self.header.title.clone(), steps }
    }
}

impl Script {
    /// Pretty-printed JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("scripts always serialize")
    }

    /// Parse a script written by [`to_json`](Self::to_json) (or by hand).
    pub fn from_json(s: &str) -> serde_json::Result<Script> {
        serde_json::from_str(s)
    }

    /// Execute against `backend`. Delays are divided by `speed` (non-positive = no delays).
    /// Stops at the first error and returns it with the failing step's index.
    /// A step whose text was redacted at record time fails with `InvalidArgument` rather than
    /// typing the redaction marker.
    pub fn run(&self, backend: &Backend, speed: f64) -> Result<(), (usize, cu_core::Error)> {
        for (i, step) in self.steps.iter().enumerate() {
            if step.delay_ms > 0 && speed > 0.0 && speed.is_finite() {
                std::thread::sleep(Duration::from_millis(step.delay_ms).div_f64(speed));
            }
            let call = match &step.op {
                ScriptOp::Action(a) => crate::Call::Perform { action: a.clone() },
                ScriptOp::App(app) => app.to_call(),
                ScriptOp::Input(input) => input.to_call(),
            };
            if crate::redact::call_is_redacted(&call) {
                // Typing the marker itself would be wrong and silent; refuse instead.
                return Err((
                    i,
                    cu_core::Error::InvalidArgument(
                        "step text was redacted when recorded and cannot be replayed".into(),
                    ),
                ));
            }
            let r = match &step.op {
                ScriptOp::Action(a) => backend.perform(a),
                ScriptOp::App(app) => app.to_call().execute(backend),
                ScriptOp::Input(input) => input.to_call().execute(backend),
            };
            r.map_err(|e| (i, e))?;
        }
        Ok(())
    }

    /// Generate a Rust function `pub fn <fn_name>(backend: &Backend) -> Result<()>` that performs
    /// the script with `cu_core` types. The output is plain items (no inner attributes), so it
    /// can be pasted into a module or pulled in with `include!`.
    pub fn to_rust(&self, fn_name: &str) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "// Generated by cu-record{}.",
            self.title.as_ref().map_or(String::new(), |t| format!(" from {t:?}"))
        );
        s.push_str("#[allow(unused_imports)]\nuse cu_core::{Action, Backend, ElementId, Key, KeyChord, Modifiers, MouseButton, Point, Result};\n\n");
        let _ = writeln!(s, "/// Replays {} recorded step(s).", self.steps.len());
        let _ = writeln!(s, "pub fn {fn_name}(backend: &Backend) -> Result<()> {{");
        for step in &self.steps {
            if let Some(c) = &step.comment {
                for line in c.lines() {
                    let _ = writeln!(s, "    // {}", comment_text(line));
                }
            }
            if step.delay_ms > 0 {
                let _ = writeln!(
                    s,
                    "    std::thread::sleep(std::time::Duration::from_millis({}));",
                    step.delay_ms
                );
            }
            match &step.op {
                ScriptOp::Action(a) => {
                    let _ = writeln!(s, "    backend.perform(&{})?;", rust_action(a));
                }
                ScriptOp::App(app) => {
                    let line = match app {
                        AppOp::Launch { app } => format!("backend.apps.launch({app:?})?;"),
                        AppOp::Activate { pid } => format!("backend.apps.activate({pid})?;"),
                        AppOp::Quit { pid } => format!("backend.apps.quit({pid})?;"),
                        AppOp::FocusWindow { id } => {
                            format!("backend.apps.focus_window(cu_core::WindowId({}))?;", id.0)
                        }
                        AppOp::Open { target } => format!("backend.apps.open({target:?})?;"),
                        AppOp::Hide { pid } => format!("backend.apps.hide({pid})?;"),
                        AppOp::Unhide { pid } => format!("backend.apps.unhide({pid})?;"),
                    };
                    let _ = writeln!(s, "    {line}");
                }
                ScriptOp::Input(input) => {
                    let line = match *input {
                        InputOp::MouseDown { at, button, click_count, modifiers } => format!(
                            "backend.input.mouse_down({}, {}, {click_count}, {})?;",
                            rust_point(at),
                            rust_button(button),
                            rust_mods(modifiers)
                        ),
                        InputOp::MouseUp { at, button, click_count, modifiers } => format!(
                            "backend.input.mouse_up({}, {}, {click_count}, {})?;",
                            rust_point(at),
                            rust_button(button),
                            rust_mods(modifiers)
                        ),
                        InputOp::MouseDragTo { to, button } => {
                            format!(
                                "backend.input.mouse_drag_to({}, {})?;",
                                rust_point(to),
                                rust_button(button)
                            )
                        }
                        InputOp::KeyDown { key, modifiers } => {
                            format!("backend.input.key_down({}, {})?;", rust_key(key), rust_mods(modifiers))
                        }
                        InputOp::KeyUp { key, modifiers } => {
                            format!("backend.input.key_up({}, {})?;", rust_key(key), rust_mods(modifiers))
                        }
                        InputOp::ReleaseAll => "backend.input.release_all()?;".to_string(),
                    };
                    let _ = writeln!(s, "    {line}");
                }
            }
        }
        s.push_str("    Ok(())\n}\n");
        s
    }
}

/// A comment line as safe comment text: control characters, Unicode line and paragraph
/// separators and bidirectional-override characters are written as `\u{..}` escapes. Raw,
/// they would end the comment in some viewers but not for the compiler (code that reads
/// differently than it compiles), and rustc rejects bidi controls in comments outright.
fn comment_text(line: &str) -> std::borrow::Cow<'_, str> {
    let printable = |c: char| matches!(c, '\\' | '"' | '\'') || c.escape_debug().next() != Some('\\');
    if line.chars().all(printable) {
        return std::borrow::Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len() + 8);
    for c in line.chars() {
        if printable(c) {
            out.push(c);
        } else {
            let _ = write!(out, "{}", c.escape_unicode());
        }
    }
    std::borrow::Cow::Owned(out)
}

fn rust_f64(v: f64) -> String {
    if v.is_nan() {
        "f64::NAN".into()
    } else if v.is_infinite() {
        if v > 0.0 {
            "f64::INFINITY".into()
        } else {
            "f64::NEG_INFINITY".into()
        }
    } else {
        format!("{v:?}")
    }
}

fn rust_point(p: Point) -> String {
    format!("Point::new({}, {})", rust_f64(p.x), rust_f64(p.y))
}

fn rust_opt_point(p: Option<Point>) -> String {
    p.map_or("None".into(), |p| format!("Some({})", rust_point(p)))
}

fn rust_button(b: MouseButton) -> String {
    match b {
        MouseButton::Left => "MouseButton::Left".into(),
        MouseButton::Right => "MouseButton::Right".into(),
        MouseButton::Middle => "MouseButton::Middle".into(),
        MouseButton::Other(n) => format!("MouseButton::Other({n})"),
    }
}

fn rust_mods(m: Modifiers) -> String {
    if m.is_empty() {
        return "Modifiers::NONE".into();
    }
    format!(
        "Modifiers {{ cmd: {}, shift: {}, alt: {}, ctrl: {}, function: {} }}",
        m.cmd, m.shift, m.alt, m.ctrl, m.function
    )
}

fn rust_key(k: Key) -> String {
    format!("{:?}.parse::<Key>()?", k.name())
}

fn rust_action(a: &Action) -> String {
    match a {
        Action::MouseMove { to } => format!("Action::MouseMove {{ to: {} }}", rust_point(*to)),
        Action::Click { at, button, count, modifiers } => format!(
            "Action::Click {{ at: {}, button: {}, count: {count}, modifiers: {} }}",
            rust_opt_point(*at),
            rust_button(*button),
            rust_mods(*modifiers)
        ),
        Action::MouseDown { at, button } => {
            format!("Action::MouseDown {{ at: {}, button: {} }}", rust_opt_point(*at), rust_button(*button))
        }
        Action::MouseUp { at, button } => {
            format!("Action::MouseUp {{ at: {}, button: {} }}", rust_opt_point(*at), rust_button(*button))
        }
        Action::Drag { path, button, duration_ms } => format!(
            "Action::Drag {{ path: vec![{}], button: {}, duration_ms: {duration_ms} }}",
            path.iter().map(|p| rust_point(*p)).collect::<Vec<_>>().join(", "),
            rust_button(*button)
        ),
        Action::Scroll { at, dx, dy } => {
            format!(
                "Action::Scroll {{ at: {}, dx: {}, dy: {} }}",
                rust_opt_point(*at),
                rust_f64(*dx),
                rust_f64(*dy)
            )
        }
        Action::TypeText { text } => format!("Action::TypeText {{ text: {text:?}.into() }}"),
        Action::Key { chord } => {
            format!("Action::Key {{ chord: {:?}.parse::<KeyChord>()? }}", chord.to_string())
        }
        Action::KeyDown { key } => format!("Action::KeyDown {{ key: {} }}", rust_key(*key)),
        Action::KeyUp { key } => format!("Action::KeyUp {{ key: {} }}", rust_key(*key)),
        Action::Wait { ms } => format!("Action::Wait {{ ms: {ms} }}"),
        Action::Press { element, action } => format!(
            "Action::Press {{ element: ElementId::new({:?}), action: {} }}",
            element.as_str(),
            action.as_ref().map_or("None".into(), |a| format!("Some({a:?}.into())"))
        ),
        Action::SetValue { element, value } => {
            format!(
                "Action::SetValue {{ element: ElementId::new({:?}), value: {value:?}.into() }}",
                element.as_str()
            )
        }
        Action::Focus { element } => {
            format!("Action::Focus {{ element: ElementId::new({:?}) }}", element.as_str())
        }
        // Future variants: round-trip through JSON so the generated code stays valid.
        other => format!(
            "serde_json::from_str::<Action>({:?}).map_err(|e| cu_core::Error::other(e.to_string()))?",
            serde_json::to_string(other).unwrap_or_default()
        ),
    }
}
