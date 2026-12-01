//! Conversion to and from OSWorld result directories (`traj.jsonl` + `step_N_<ts>.png`).
//!
//! Verified against OSWorld's `lib_run_single.py` (the `traj.jsonl` writer) and
//! `desktop_env/actions.py` / `desktop_env/controllers/python.py` (the `computer_13` action
//! space). Each `traj.jsonl` line is
//!
//! ```json
//! {"step_num": 1, "action_timestamp": "20240101@120000123456", "action": {...},
//!  "response": "...", "reward": 0, "done": false, "info": {}, "screenshot_file": "step_1_....png"}
//! ```
//!
//! where `action` is a `computer_13` dict (`{"action_type": "CLICK", "parameters": {...}}`), a
//! pyautogui code string, or one of `"WAIT"`, `"DONE"`, `"FAIL"`. The screenshot is the
//! observation *after* the step.
//!
//! **Export** writes `computer_13` actions (the only executable, structured form). Actions with
//! no `computer_13` equivalent (accessibility set-value, app control, raw keycodes) are skipped
//! and listed in [`OsWorldExport::skipped`]; element presses become clicks at the element's
//! recorded centre when a recorded tree locates it. Screenshots are written as PNGs (lightly
//! compressed, see [`crate::codec::encode_png_rgba`]).
//!
//! **Import** turns `computer_13` steps into `perform` calls, `response` into reasoning, and
//! `WAIT`/`DONE`/`FAIL` into waits and notes. pyautogui code strings are kept as notes tagged
//! `pyautogui` (they are Python, not structured actions) and screenshots are referenced by file
//! name in notes, not decoded.
//!
//! OSWorld coordinates are screen pixels and its timestamps are local wall-clock time; both
//! conversions are explicit in [`OsWorldOptions`] (timestamps are written as UTC).

use std::path::Path;

use cu_core::{Action, Key, KeyChord, Modifiers, MouseButton, Point};
use serde_json::{json, Map, Value};

use crate::codec::encode_png_rgba;
use crate::error::{RecordError, Result};
use crate::event::{Call, CallRecord, EventKind, FrameReason, FrameRef, Header, Outcome, Ret};
use crate::store::Sink;
use crate::trajectory::Trajectory;
use crate::writer::TrajectoryWriter;

/// Unit conversions between this crate (global points, typed scroll deltas) and OSWorld
/// (screen pixels, wheel clicks).
#[derive(Debug, Clone)]
pub struct OsWorldOptions {
    /// OSWorld pixels per point (2.0 for a Retina capture exported at native resolution).
    pub pixels_per_point: f64,
    /// Points of scroll per OSWorld wheel click.
    pub points_per_scroll_click: f64,
    /// Write `step_N_<ts>.png` screenshots on export.
    pub screenshots: bool,
}

impl Default for OsWorldOptions {
    fn default() -> Self {
        OsWorldOptions { pixels_per_point: 1.0, points_per_scroll_click: 20.0, screenshots: true }
    }
}

/// What [`export_osworld`] wrote.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OsWorldExport {
    pub steps: usize,
    pub screenshots: usize,
    /// Descriptions of recorded actions that have no `computer_13` equivalent.
    pub skipped: Vec<String>,
}

fn osworld_key(k: Key) -> Option<String> {
    Some(match k {
        Key::Char(c) => c.to_lowercase().to_string(),
        Key::Return => "enter".into(),
        Key::Tab => "tab".into(),
        Key::Space => " ".into(),
        Key::Delete => "backspace".into(),
        Key::ForwardDelete => "delete".into(),
        Key::Escape => "esc".into(),
        Key::Left => "left".into(),
        Key::Right => "right".into(),
        Key::Up => "up".into(),
        Key::Down => "down".into(),
        Key::Home => "home".into(),
        Key::End => "end".into(),
        Key::PageUp => "pageup".into(),
        Key::PageDown => "pagedown".into(),
        Key::CapsLock => "capslock".into(),
        Key::Help => "help".into(),
        Key::Command => "command".into(),
        Key::Shift => "shift".into(),
        Key::Alt => "alt".into(),
        Key::Control => "ctrl".into(),
        Key::Function => "fn".into(),
        Key::VolumeUp => "volumeup".into(),
        Key::VolumeDown => "volumedown".into(),
        Key::Mute => "volumemute".into(),
        Key::PlayPause => "playpause".into(),
        Key::NextTrack => "nexttrack".into(),
        Key::PreviousTrack => "prevtrack".into(),
        Key::F(n) => format!("f{n}"),
        _ => return None,
    })
}

fn key_from_osworld(name: &str) -> Option<Key> {
    let lower = name.to_ascii_lowercase();
    Some(match lower.as_str() {
        "delete" | "del" => Key::ForwardDelete,
        "backspace" => Key::Delete,
        "pgup" => Key::PageUp,
        "pgdn" => Key::PageDown,
        "volumemute" => Key::Mute,
        "prevtrack" => Key::PreviousTrack,
        "nexttrack" => Key::NextTrack,
        "optionleft" | "optionright" => Key::Alt,
        "winleft" | "winright" => Key::Command,
        "ctrlleft" | "ctrlright" => Key::Control,
        "altleft" | "altright" => Key::Alt,
        "shiftleft" | "shiftright" => Key::Shift,
        "\n" | "\r" => Key::Return,
        "\t" => Key::Tab,
        s if s.len() == 4 && s.starts_with("num") && s.as_bytes()[3].is_ascii_digit() => {
            Key::Char(s.as_bytes()[3] as char)
        }
        // Single characters keep their case ("A" is a valid OSWorld key).
        _ => name.parse::<Key>().ok()?,
    })
}

fn modifier_names(m: Modifiers) -> Vec<String> {
    [(m.ctrl, "ctrl"), (m.alt, "alt"), (m.shift, "shift"), (m.cmd, "command"), (m.function, "fn")]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, n)| n.to_string())
        .collect()
}

fn button_name(b: MouseButton) -> Option<&'static str> {
    match b {
        MouseButton::Left => Some("left"),
        MouseButton::Right => Some("right"),
        MouseButton::Middle => Some("middle"),
        MouseButton::Other(_) => None,
    }
}

struct Conv<'a> {
    o: &'a OsWorldOptions,
}

impl Conv<'_> {
    fn px(&self, v: f64) -> Value {
        let p = v * self.o.pixels_per_point;
        if p.fract() == 0.0 {
            json!(p as i64)
        } else {
            json!(p)
        }
    }

    fn step(t: &str, params: Value) -> Value {
        if params.as_object().is_some_and(Map::is_empty) {
            json!({ "action_type": t })
        } else {
            json!({ "action_type": t, "parameters": params })
        }
    }

    fn move_to(&self, p: Point) -> Value {
        Self::step("MOVE_TO", json!({ "x": self.px(p.x), "y": self.px(p.y) }))
    }

    /// `computer_13` actions for one canonical action, or `None` if inexpressible.
    fn actions(&self, a: &Action, element_center: Option<Point>) -> Option<Vec<Value>> {
        let mut v = Vec::new();
        match a {
            Action::MouseMove { to } => v.push(self.move_to(*to)),
            Action::Click { at, button, count, modifiers } => {
                let b = button_name(*button)?;
                let mods = modifier_names(*modifiers);
                for m in &mods {
                    v.push(Self::step("KEY_DOWN", json!({ "key": m })));
                }
                let mut p = Map::new();
                if let Some(at) = at {
                    p.insert("x".into(), self.px(at.x));
                    p.insert("y".into(), self.px(at.y));
                }
                v.push(match (b, count, at.is_some()) {
                    ("left", 2, true) => Self::step("DOUBLE_CLICK", Value::Object(p)),
                    ("right", 1, true) => Self::step("RIGHT_CLICK", Value::Object(p)),
                    _ => {
                        p.insert("button".into(), json!(b));
                        if *count != 1 {
                            p.insert("num_clicks".into(), json!(count));
                        }
                        Self::step("CLICK", Value::Object(p))
                    }
                });
                for m in mods.iter().rev() {
                    v.push(Self::step("KEY_UP", json!({ "key": m })));
                }
            }
            Action::MouseDown { at, button } | Action::MouseUp { at, button } => {
                if let Some(p) = at {
                    v.push(self.move_to(*p));
                }
                let t = if matches!(a, Action::MouseDown { .. }) { "MOUSE_DOWN" } else { "MOUSE_UP" };
                v.push(Self::step(t, json!({ "button": button_name(*button)? })));
            }
            Action::Drag { path, button, .. } => {
                let b = button_name(*button)?;
                let (first, rest) = path.split_first()?;
                v.push(self.move_to(*first));
                v.push(Self::step("MOUSE_DOWN", json!({ "button": b })));
                v.extend(rest.iter().map(|p| self.move_to(*p)));
                v.push(Self::step("MOUSE_UP", json!({ "button": b })));
            }
            Action::Scroll { at, dx, dy } => {
                if let Some(p) = at {
                    v.push(self.move_to(*p));
                }
                let k = self.o.points_per_scroll_click.max(f64::MIN_POSITIVE);
                // OSWorld: positive dy scrolls up (vscroll); here positive dy reveals content below.
                v.push(Self::step(
                    "SCROLL",
                    json!({ "dx": (dx / k).round() as i64, "dy": (-dy / k).round() as i64 }),
                ));
            }
            Action::TypeText { text } => v.push(Self::step("TYPING", json!({ "text": text }))),
            Action::Key { chord } => {
                let key = osworld_key(chord.key)?;
                if chord.modifiers.is_empty() {
                    v.push(Self::step("PRESS", json!({ "key": key })));
                } else {
                    let mut keys = modifier_names(chord.modifiers);
                    keys.push(key);
                    v.push(Self::step("HOTKEY", json!({ "keys": keys })));
                }
            }
            Action::KeyDown { key } => v.push(Self::step("KEY_DOWN", json!({ "key": osworld_key(*key)? }))),
            Action::KeyUp { key } => v.push(Self::step("KEY_UP", json!({ "key": osworld_key(*key)? }))),
            Action::Wait { .. } => v.push(Self::step("WAIT", json!({}))),
            Action::Press { .. } | Action::Focus { .. } => {
                let c = element_center?;
                v.push(Self::step(
                    "CLICK",
                    json!({ "button": "left", "x": self.px(c.x), "y": self.px(c.y) }),
                ));
            }
            _ => return None,
        }
        Some(v)
    }

    fn pt(&self, p: &Map<String, Value>) -> Option<Point> {
        let x = p.get("x")?.as_f64()?;
        let y = p.get("y")?.as_f64()?;
        Some(Point::new(x / self.o.pixels_per_point, y / self.o.pixels_per_point))
    }

    /// The inverse of [`actions`](Self::actions) for one `computer_13` dict.
    fn parse_action(&self, a: &Map<String, Value>) -> std::result::Result<Vec<Action>, String> {
        let t = a.get("action_type").and_then(Value::as_str).ok_or("missing action_type")?;
        let empty = Map::new();
        // OSWorld also accepts parameters inline next to action_type.
        let p = match a.get("parameters") {
            Some(Value::Object(m)) => m,
            _ => a,
        };
        let p = if p.is_empty() { &empty } else { p };
        let button = |p: &Map<String, Value>| match p.get("button").and_then(Value::as_str) {
            None | Some("left") => Ok(MouseButton::Left),
            Some("right") => Ok(MouseButton::Right),
            Some("middle") => Ok(MouseButton::Middle),
            Some(other) => Err(format!("unknown button {other:?}")),
        };
        let key = |name: Option<&Value>| -> std::result::Result<Key, String> {
            let n = name.and_then(Value::as_str).ok_or("missing key")?;
            key_from_osworld(n).ok_or_else(|| format!("unknown key {n:?}"))
        };
        let click = |b: MouseButton, count: u8| Action::Click {
            at: self.pt(p),
            button: b,
            count,
            modifiers: Modifiers::NONE,
        };
        Ok(match t {
            "MOVE_TO" => vec![Action::MouseMove { to: self.pt(p).ok_or("MOVE_TO needs x and y")? }],
            "CLICK" => {
                let n = p.get("num_clicks").and_then(Value::as_u64).unwrap_or(1).clamp(1, 3) as u8;
                vec![click(button(p)?, n)]
            }
            "RIGHT_CLICK" => vec![click(MouseButton::Right, 1)],
            "DOUBLE_CLICK" => vec![click(MouseButton::Left, 2)],
            "MOUSE_DOWN" => vec![Action::MouseDown { at: None, button: button(p)? }],
            "MOUSE_UP" => vec![Action::MouseUp { at: None, button: button(p)? }],
            // pyautogui.dragTo: press at the cursor, move, release.
            "DRAG_TO" => vec![
                Action::MouseDown { at: None, button: MouseButton::Left },
                Action::MouseUp {
                    at: Some(self.pt(p).ok_or("DRAG_TO needs x and y")?),
                    button: MouseButton::Left,
                },
            ],
            "SCROLL" => {
                let k = self.o.points_per_scroll_click;
                let dx = p.get("dx").and_then(Value::as_f64).unwrap_or(0.0);
                let dy = p.get("dy").and_then(Value::as_f64).unwrap_or(0.0);
                vec![Action::Scroll { at: None, dx: dx * k, dy: -dy * k }]
            }
            "TYPING" => vec![Action::TypeText {
                text: p.get("text").and_then(Value::as_str).ok_or("TYPING needs text")?.into(),
            }],
            "PRESS" => vec![Action::Key { chord: key(p.get("key"))?.into() }],
            "KEY_DOWN" => vec![Action::KeyDown { key: key(p.get("key"))? }],
            "KEY_UP" => vec![Action::KeyUp { key: key(p.get("key"))? }],
            "HOTKEY" => {
                let keys = p.get("keys").and_then(Value::as_array).ok_or("HOTKEY needs keys")?;
                let mut keys: Vec<Key> =
                    keys.iter().map(|k| key(Some(k))).collect::<std::result::Result<_, _>>()?;
                let last = keys.pop().ok_or("HOTKEY with no keys")?;
                let mut m = Modifiers::NONE;
                for k in keys {
                    match k {
                        Key::Command => m.cmd = true,
                        Key::Shift => m.shift = true,
                        Key::Alt => m.alt = true,
                        Key::Control => m.ctrl = true,
                        Key::Function => m.function = true,
                        other => return Err(format!("HOTKEY with non-modifier {other} before the last key")),
                    }
                }
                vec![Action::Key { chord: KeyChord::new(last, m) }]
            }
            // DesktopEnv.step sleeps `pause` (2s by default) for WAIT.
            "WAIT" => vec![Action::Wait { ms: 2000 }],
            "DONE" | "FAIL" => vec![],
            other => return Err(format!("unknown action_type {other:?}")),
        })
    }
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Format Unix microseconds as OSWorld's `%Y%m%d@%H%M%S%f` (UTC).
pub(crate) fn osworld_timestamp(unix_us: u64) -> String {
    let secs = (unix_us / 1_000_000) as i64;
    let (y, mo, d) = civil_from_days(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400);
    format!("{y:04}{mo:02}{d:02}@{:02}{:02}{:02}{:06}", s / 3600, s / 60 % 60, s % 60, unix_us % 1_000_000)
}

/// Parse `%Y%m%d@%H%M%S%f` back to Unix microseconds (treating it as UTC).
pub(crate) fn parse_osworld_timestamp(s: &str) -> Option<u64> {
    let (date, time) = s.split_once('@')?;
    if date.len() != 8 || time.len() < 6 || !date.bytes().chain(time.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = |r: std::ops::Range<usize>, src: &str| src[r].parse::<u32>().ok();
    let (y, mo, d) = (n(0..4, date)?, n(4..6, date)?, n(6..8, date)?);
    let (h, mi, sec) = (n(0..2, time)?, n(2..4, time)?, n(4..6, time)?);
    let frac = &time[6..];
    let us = if frac.is_empty() { 0 } else { format!("{frac:0<6}")[..6].parse::<u64>().ok()? };
    let days = days_from_civil(i64::from(y), mo, d);
    let secs = days * 86_400 + i64::from(h) * 3600 + i64::from(mi) * 60 + i64::from(sec);
    u64::try_from(secs).ok().and_then(|s| s.checked_mul(1_000_000)?.checked_add(us))
}

/// Write `dir/traj.jsonl` (and screenshots) in OSWorld's result layout. On Unix, `dir` is
/// created `0700` if missing and the files `0600`; symlinks at those names are refused.
pub fn export_osworld(
    traj: &Trajectory,
    dir: impl AsRef<Path>,
    opts: &OsWorldOptions,
) -> Result<OsWorldExport> {
    let dir = dir.as_ref();
    crate::fsio::create_dir_all_private(dir)?;
    let conv = Conv { o: opts };
    let mut out = OsWorldExport::default();
    let mut lines = String::new();
    let mut reasoning: Option<String> = None;
    let mut latest_tree: Option<crate::event::TreeRef> = None;
    let events = &traj.events;
    // The observation after an action: its After frame, else the next stored frame before the
    // following action.
    let after_frame = |i: usize, id: u64| -> Option<&FrameRef> {
        let mut first = None;
        for e in &events[i + 1..] {
            let candidate = match &e.kind {
                EventKind::Frame(f) if f.frame.stored => {
                    if f.reason == FrameReason::After && f.call == Some(id) {
                        return Some(&f.frame);
                    }
                    Some(&f.frame)
                }
                EventKind::Call(c) => match &c.result {
                    Outcome::Ok(Ret::Frame(f)) if f.stored => Some(f),
                    _ => None,
                },
                _ => None,
            };
            first = first.or(candidate);
            if e.as_call().is_some_and(|c| c.call.is_action()) {
                break;
            }
        }
        first
    };
    let n_actions = traj.calls().filter(|(_, c)| c.call.is_action() && c.result.is_ok()).count();
    let mut seen_actions = 0;
    for (i, e) in events.iter().enumerate() {
        match &e.kind {
            EventKind::Reasoning { text } => reasoning = Some(text.clone()),
            EventKind::Call(c) => {
                if let Outcome::Ok(Ret::Tree(t)) = &c.result {
                    if t.stored {
                        latest_tree = Some(t.clone());
                    }
                }
                if !c.call.is_action() || !c.result.is_ok() {
                    continue;
                }
                seen_actions += 1;
                let center = c.call.element_id().and_then(|id| {
                    let tree = traj.tree(latest_tree.as_ref()?).ok()?;
                    tree.root.find_by_id(id)?.frame.map(|f| f.center())
                });
                let Some(actions) = c.call.to_action().and_then(|a| conv.actions(&a, center)) else {
                    out.skipped.push(crate::report::describe_call(&c.call));
                    continue;
                };
                let shot = if opts.screenshots { after_frame(i, c.id) } else { None };
                let k = actions.len();
                for (j, action) in actions.into_iter().enumerate() {
                    out.steps += 1;
                    let ts = osworld_timestamp(
                        traj.header
                            .created_unix_ms
                            .saturating_mul(1000)
                            .saturating_add(e.t_us)
                            .saturating_add(j as u64),
                    );
                    let mut line = json!({
                        "step_num": out.steps,
                        "action_timestamp": ts,
                        "action": action,
                        "response": if j == 0 { reasoning.take().unwrap_or_default() } else { String::new() },
                        "reward": 0,
                        "done": seen_actions == n_actions && j + 1 == k,
                        "info": {},
                    });
                    // The screenshot follows the last sub-step of the action.
                    if let (true, Some(f)) = (j + 1 == k, shot) {
                        if let Ok(frame) = traj.frame(f) {
                            let name = format!("step_{}_{ts}.png", out.steps);
                            crate::fsio::write_owned(
                                &dir.join(&name),
                                &encode_png_rgba(frame.width, frame.height, &frame.to_rgba()),
                            )?;
                            line["screenshot_file"] = json!(name);
                            out.screenshots += 1;
                        }
                    }
                    lines.push_str(&serde_json::to_string(&line)?);
                    lines.push('\n');
                }
            }
            _ => {}
        }
    }
    crate::fsio::write_owned(&dir.join("traj.jsonl"), lines.as_bytes())?;
    Ok(out)
}

/// Read an OSWorld `traj.jsonl` (or the directory containing it) into an in-memory trajectory.
pub fn import_osworld(path: impl AsRef<Path>, opts: &OsWorldOptions) -> Result<Trajectory> {
    let path = path.as_ref();
    let file = if path.is_dir() { path.join("traj.jsonl") } else { path.to_path_buf() };
    let text = std::fs::read_to_string(&file)?;
    let conv = Conv { o: opts };
    let mut rows: Vec<Map<String, Value>> = Vec::new();
    let mut instruction = None;
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(line)
            .map_err(|e| RecordError::Corrupt(format!("{}:{}: {e}", file.display(), n + 1)))?;
        let Value::Object(m) = v else { continue };
        if m.contains_key("action") {
            rows.push(m);
        } else if let Some(i) = m.get("instruction").and_then(Value::as_str) {
            instruction = Some(i.to_string());
        }
    }
    let stamps: Vec<Option<u64>> = rows
        .iter()
        .map(|r| r.get("action_timestamp").and_then(Value::as_str).and_then(parse_osworld_timestamp))
        .collect();
    let t0 = stamps.iter().flatten().min().copied().unwrap_or(0);
    let mut header = Header::new("qoi");
    header.created_unix_ms = t0 / 1000;
    header.title = instruction;
    header.meta.insert("imported_from".into(), json!("osworld"));
    let mut w = TrajectoryWriter::create(&Sink::Memory, header)?;
    let mut id = 0u64;
    let mut last_t = 0u64;
    for (k, (row, stamp)) in rows.iter().zip(&stamps).enumerate() {
        // Keep times monotonic even when timestamps are missing or out of order.
        let t = stamp.map_or(last_t, |s| s.saturating_sub(t0)).max(last_t);
        last_t = t;
        let step = row.get("step_num").and_then(Value::as_u64).unwrap_or(k as u64 + 1).saturating_sub(1);
        w.push(t, EventKind::StepBegin { step, label: None })?;
        if let Some(r) = row.get("response").and_then(Value::as_str).filter(|r| !r.is_empty()) {
            w.push(t, EventKind::Reasoning { text: r.to_string() })?;
        }
        let action = row.get("action").cloned().unwrap_or(Value::Null);
        let actions = match &action {
            Value::String(s) if s == "WAIT" => Ok(vec![Action::Wait { ms: 2000 }]),
            Value::String(s) if s == "DONE" || s == "FAIL" => Ok(vec![]),
            Value::String(code) => {
                w.push(t, EventKind::Note { text: code.clone(), tag: Some("pyautogui".into()) })?;
                Ok(vec![])
            }
            Value::Object(m) => conv.parse_action(m),
            other => Err(format!("unsupported action {other}")),
        };
        match actions {
            Ok(actions) => {
                for a in actions {
                    w.push(
                        t,
                        EventKind::Call(CallRecord {
                            id,
                            call: Call::Perform { action: a },
                            dur_us: 0,
                            result: Outcome::Ok(Ret::Unit),
                        }),
                    )?;
                    id += 1;
                }
            }
            Err(e) => {
                w.push(
                    t,
                    EventKind::Note {
                        text: format!("unconverted action {action}: {e}"),
                        tag: Some("osworld".into()),
                    },
                )?;
            }
        }
        let terminal = match &action {
            Value::String(s) => Some(s.as_str()),
            Value::Object(m) => m.get("action_type").and_then(Value::as_str),
            _ => None,
        }
        .filter(|s| *s == "DONE" || *s == "FAIL");
        if let Some(s) = terminal {
            w.push(t, EventKind::Note { text: s.to_string(), tag: Some("osworld".into()) })?;
        }
        if let Some(f) = row.get("screenshot_file").and_then(Value::as_str) {
            w.push(t, EventKind::Note { text: f.to_string(), tag: Some("screenshot_file".into()) })?;
        }
        let reward = row.get("reward").and_then(Value::as_f64).unwrap_or(0.0);
        if reward != 0.0 {
            w.push(t, EventKind::Note { text: reward.to_string(), tag: Some("reward".into()) })?;
        }
        let done = row.get("done").and_then(Value::as_bool).unwrap_or(false);
        w.push(
            t,
            EventKind::StepEnd {
                step,
                success: terminal.map(|s| s == "DONE"),
                note: done.then(|| "done".into()),
            },
        )?;
    }
    w.finish(last_t)?.ok_or_else(|| RecordError::Corrupt("memory sink returned no trajectory".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_round_trip() {
        // 2024-01-02 03:04:05.678901 UTC
        let us = 1_704_164_645_678_901;
        assert_eq!(osworld_timestamp(us), "20240102@030405678901");
        assert_eq!(parse_osworld_timestamp("20240102@030405678901"), Some(us));
        assert_eq!(parse_osworld_timestamp("20240102@030405"), Some(us - 678_901));
        assert_eq!(osworld_timestamp(0), "19700101@000000000000");
        assert_eq!(parse_osworld_timestamp("2024-01-02"), None);
        // Leap day.
        let leap = parse_osworld_timestamp("20240229@235959000000").unwrap();
        assert_eq!(osworld_timestamp(leap), "20240229@235959000000");
    }

    #[test]
    fn key_names() {
        for k in [
            Key::Return,
            Key::Delete,
            Key::ForwardDelete,
            Key::PageDown,
            Key::Command,
            Key::F(5),
            Key::Char('a'),
            Key::Space,
        ] {
            let name = osworld_key(k).unwrap();
            assert_eq!(key_from_osworld(&name), Some(k), "{name:?}");
        }
        assert_eq!(key_from_osworld("ctrlleft"), Some(Key::Control));
        assert_eq!(key_from_osworld("optionleft"), Some(Key::Alt));
        assert_eq!(key_from_osworld("winleft"), Some(Key::Command));
        assert_eq!(key_from_osworld("num7"), Some(Key::Char('7')));
        assert_eq!(key_from_osworld("A"), Some(Key::Char('A')));
        assert_eq!(osworld_key(Key::Raw(3)), None);
    }
}
