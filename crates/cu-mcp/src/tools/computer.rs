//! A single Anthropic-style `computer` tool: one `action` enum, `coordinate: [x, y]` in screenshot
//! pixels, `text` for keys / typing / held modifiers. Mirrors the action vocabulary of Anthropic's
//! computer-use tool so models trained on it work unchanged.

use std::time::Duration;

use cu_core::{Action, CaptureTarget, Key, KeyChord, Modifiers, MouseButton, Point, Rect};
use serde::Deserialize;
use serde_json::json;

use super::exec::{num, screenshot_output, too_long, Direction, MAX_KEY_PRESSES, MAX_TYPE_CHARS};
use super::{Annotations, ToolDef, ToolError, ToolOutput};
use crate::config::Config;
use crate::engine::{Ctx, Engine};
use crate::gate::Intent;

pub const ACTIONS: [&str; 17] = [
    "screenshot",
    "zoom",
    "cursor_position",
    "mouse_move",
    "left_click",
    "right_click",
    "middle_click",
    "double_click",
    "triple_click",
    "left_click_drag",
    "left_mouse_down",
    "left_mouse_up",
    "scroll",
    "key",
    "hold_key",
    "type",
    "wait",
];

/// Points scrolled per `scroll_amount` click, as cu-agent scrolls for the same Anthropic action
/// (the only documented wheel unit, OpenAI's reference handler, is 100 px). The granular
/// `scroll` tool keeps its own documented ~40-point notches.
pub const SCROLL_POINTS_PER_CLICK: f64 = 100.0;

pub fn definition(config: &Config) -> ToolDef {
    let coord = json!({ "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 });
    ToolDef {
        name: "computer",
        title: "Computer",
        description: format!(
            "Control the computer's mouse and keyboard and take screenshots. Coordinates are [x, y] pixels of the \
             most recent screenshot (longest edge {}px by default); take a screenshot first. Actions: screenshot; \
             zoom (region [x0, y0, x1, y1] at full detail; coordinates stay in full-screenshot space); \
             cursor_position; mouse_move, left_click, right_click, middle_click, double_click, triple_click \
             (coordinate; text = modifiers to hold, e.g. \"shift\" or \"{held}\"); left_click_drag \
             (start_coordinate -> coordinate); left_mouse_down / left_mouse_up; scroll (coordinate, \
             scroll_direction, scroll_amount in wheel notches); key (text = chord like \"{copy}\" or \"Return\"; \
             several separated by spaces); hold_key (text, duration seconds); type (text); wait (duration seconds).",
            config.max_dimension,
            held = crate::platform::HELD,
            copy = crate::platform::COPY,
        ),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ACTIONS },
                "coordinate": coord,
                "start_coordinate": coord,
                "text": { "type": "string", "maxLength": MAX_TYPE_CHARS },
                "scroll_direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
                "scroll_amount": { "type": "integer", "minimum": 1, "maximum": 100 },
                "duration": { "type": "number", "minimum": 0, "maximum": f64::from(config.max_wait_ms) / 1000.0 },
                "region": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4 }
            },
            "required": ["action"],
            "additionalProperties": false
        }),
        output_schema: None,
        annotations: Annotations { read_only: false, destructive: true, idempotent: false, open_world: false },
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ComputerArgs {
    action: String,
    coordinate: Option<[f64; 2]>,
    start_coordinate: Option<[f64; 2]>,
    text: Option<String>,
    scroll_direction: Option<Direction>,
    scroll_amount: Option<f64>,
    duration: Option<f64>,
    region: Option<[f64; 4]>,
}

/// Parse held modifiers from `text` ("shift", "cmd+shift", "super").
fn held_modifiers(text: Option<&str>) -> Result<Modifiers, ToolError> {
    let Some(t) = text.map(str::trim).filter(|t| !t.is_empty()) else { return Ok(Modifiers::NONE) };
    crate::keys::parse_modifiers(t).map_err(|e| ToolError::Invalid(e.to_string()))
}

fn modifier_keys(m: Modifiers) -> Vec<Key> {
    [
        (m.cmd, Key::Command),
        (m.shift, Key::Shift),
        (m.alt, Key::Alt),
        (m.ctrl, Key::Control),
        (m.function, Key::Function),
    ]
    .into_iter()
    .filter_map(|(on, k)| on.then_some(k))
    .collect()
}

fn duration(engine: &Engine, seconds: Option<f64>, default: f64) -> Result<Duration, ToolError> {
    let s = seconds.unwrap_or(default);
    if !s.is_finite() || s < 0.0 {
        return Err(ToolError::Invalid("duration must be a non-negative number of seconds".into()));
    }
    Ok(Duration::from_secs_f64(s.min(f64::from(engine.config.max_wait_ms) / 1000.0)))
}

pub(super) fn run(engine: &Engine, a: ComputerArgs, ctx: &Ctx<'_>) -> Result<ToolOutput, ToolError> {
    // The same caps as the granular tools: `type` is `type_text`, `key` a run of `press_key`.
    too_long("text", a.text.as_deref().map_or(0, |t| t.chars().count()), MAX_TYPE_CHARS)?;
    let point = |c: Option<[f64; 2]>| -> Result<Option<Point>, ToolError> {
        match c {
            Some([x, y]) => {
                let m = engine.mapping(None)?;
                Ok(Some(engine.to_point(&m, x, y)?))
            }
            None => Ok(None),
        }
    };
    let need = |c: Option<[f64; 2]>, field: &str| -> Result<Point, ToolError> {
        point(c)?.ok_or_else(|| ToolError::Invalid(format!("{} requires {field}", a.action)))
    };
    let text = || a.text.as_deref().ok_or_else(|| ToolError::Invalid(format!("{} requires text", a.action)));
    let ok = |s: String| Ok(ToolOutput::text(s));
    let input = &engine.backend;

    match a.action.as_str() {
        "screenshot" => {
            let shot = engine.screenshot(CaptureTarget::MainDisplay, None, None, None, true)?;
            Ok(screenshot_output(engine, &shot))
        }
        "zoom" => {
            let [x0, y0, x1, y1] =
                a.region.ok_or_else(|| ToolError::Invalid("zoom requires region [x0, y0, x1, y1]".into()))?;
            if x1 <= x0 || y1 <= y0 {
                return Err(ToolError::Invalid("region must have x1 > x0 and y1 > y0".into()));
            }
            let m = engine.mapping(None)?;
            let p0 = engine.to_point(&m, x0, y0)?;
            let p1 = engine.to_point(&m, x1, y1)?;
            let region = Rect::new(p0.x, p0.y, p1.x - p0.x, p1.y - p0.y);
            // A zoom does not change the coordinate mapping: coordinates stay in full-screenshot space.
            let shot = engine.screenshot(CaptureTarget::Region(region), None, None, None, false)?;
            let mut out = screenshot_output(engine, &shot);
            out.content.truncate(1);
            out.content.push(super::text_block(format!(
                "zoomed region [{}, {}, {}, {}] ({}x{} px); coordinates still refer to the last full screenshot",
                num(x0),
                num(y0),
                num(x1),
                num(y1),
                shot.mapping.width,
                shot.mapping.height
            )));
            out.structured = None;
            Ok(out)
        }
        "cursor_position" => {
            let p = input.input.cursor_position()?;
            let (x, y) = engine.mapping(None)?.to_pixel(p);
            ok(format!("X={},Y={}", num(x), num(y)))
        }
        "mouse_move" => {
            let p = need(a.coordinate, "coordinate")?;
            engine.perform(ctx, &Action::MouseMove { to: p })?;
            ok("moved".into())
        }
        "left_click" | "right_click" | "middle_click" | "double_click" | "triple_click" => {
            let (button, count) = match a.action.as_str() {
                "right_click" => (MouseButton::Right, 1),
                "middle_click" => (MouseButton::Middle, 1),
                "double_click" => (MouseButton::Left, 2),
                "triple_click" => (MouseButton::Left, 3),
                _ => (MouseButton::Left, 1),
            };
            let at = point(a.coordinate)?;
            engine.perform(
                ctx,
                &Action::Click { at, button, count, modifiers: held_modifiers(a.text.as_deref())? },
            )?;
            ok(format!("{} done", a.action))
        }
        "left_click_drag" => {
            let from = need(a.start_coordinate, "start_coordinate")?;
            let to = need(a.coordinate, "coordinate")?;
            let path: Vec<Point> = (0..=8).map(|i| from.lerp(to, f64::from(i) / 8.0)).collect();
            engine.perform(ctx, &Action::Drag { path, button: MouseButton::Left, duration_ms: 0 })?;
            ok("dragged".into())
        }
        "left_mouse_down" => {
            engine
                .perform(ctx, &Action::MouseDown { at: point(a.coordinate)?, button: MouseButton::Left })?;
            ok("mouse down".into())
        }
        "left_mouse_up" => {
            engine.perform(ctx, &Action::MouseUp { at: point(a.coordinate)?, button: MouseButton::Left })?;
            ok("mouse up".into())
        }
        "scroll" => {
            let dir = a
                .scroll_direction
                .ok_or_else(|| ToolError::Invalid("scroll requires scroll_direction".into()))?;
            let amount = a.scroll_amount.unwrap_or(3.0);
            if !(amount > 0.0 && amount <= 100.0) {
                return Err(ToolError::Invalid("scroll_amount must be in 1..=100".into()));
            }
            let at = point(a.coordinate)?;
            let (dx, dy) = dir.delta(amount * SCROLL_POINTS_PER_CLICK / super::exec::NOTCH_POINTS);
            let keys = modifier_keys(held_modifiers(a.text.as_deref())?);
            let mut pressed = Vec::with_capacity(keys.len());
            let mut scrolled = Ok(());
            for k in &keys {
                match engine.act(ctx, Intent::Input(Action::KeyDown { key: *k }), || {
                    input.input.key_down(*k, Modifiers::NONE)
                }) {
                    Ok(()) => pressed.push(*k),
                    Err(e) => {
                        scrolled = Err(e);
                        break;
                    }
                }
            }
            if scrolled.is_ok() {
                scrolled = engine.perform(ctx, &Action::Scroll { at, dx, dy });
            }
            // Release held modifiers even if the scroll failed or was refused. Releases are
            // never gated: refusing one would leave a key down.
            let released = pressed.iter().rev().try_for_each(|k| input.input.key_up(*k, Modifiers::NONE));
            scrolled?;
            released?;
            ok("scrolled".into())
        }
        "key" => {
            let presses = text()?
                .split_whitespace()
                .map(|s| crate::keys::parse_press(s).map_err(|e| ToolError::Invalid(e.to_string())))
                .collect::<Result<Vec<_>, _>>()?;
            if presses.is_empty() {
                return Err(ToolError::Invalid("key requires a non-empty text".into()));
            }
            if presses.len() > MAX_KEY_PRESSES {
                return Err(ToolError::Invalid(format!(
                    "key takes at most {MAX_KEY_PRESSES} space-separated keys ({} given)",
                    presses.len()
                )));
            }
            for p in presses {
                ctx.check_cancelled()?;
                super::exec::press(engine, ctx, p)?;
            }
            ok("pressed".into())
        }
        "hold_key" => {
            let chord: KeyChord =
                crate::keys::parse_chord(text()?).map_err(|e| ToolError::Invalid(e.to_string()))?;
            let hold = duration(engine, a.duration, 0.5)?;
            engine.act(ctx, Intent::Input(Action::Key { chord }), || {
                input.input.key_down(chord.key, chord.modifiers)
            })?;
            let completed = ctx.cancel.sleep(hold);
            // Never gated: refusing a release would leave the key down.
            input.input.key_up(chord.key, chord.modifiers)?;
            if !completed {
                return Err(ToolError::Cancelled);
            }
            ok(format!("held {chord} for {:.2}s", hold.as_secs_f64()))
        }
        "type" => {
            let t = text()?;
            engine.perform(ctx, &Action::TypeText { text: t.to_string() })?;
            ok(format!("typed {} characters", t.chars().count()))
        }
        "wait" => {
            let d = duration(engine, a.duration, 1.0)?;
            if !ctx.cancel.sleep(d) {
                return Err(ToolError::Cancelled);
            }
            ok(format!("waited {:.2}s", d.as_secs_f64()))
        }
        other => Err(ToolError::Invalid(format!(
            "unknown action {other:?}; expected one of {}",
            ACTIONS.join(", ")
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_held_modifiers() {
        assert_eq!(held_modifiers(None).unwrap(), Modifiers::NONE);
        assert_eq!(held_modifiers(Some("shift")).unwrap(), Modifiers::SHIFT);
        let m = held_modifiers(Some("cmd+shift")).unwrap();
        assert!(m.cmd && m.shift);
        assert!(held_modifiers(Some("a")).is_err());
        assert_eq!(modifier_keys(m), [Key::Command, Key::Shift]);
    }
}
