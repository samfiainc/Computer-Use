//! Pointer and keyboard commands.

use std::io::Read;

use cu_core::{Action, Error, Key, KeyChord, Modifiers, MouseButton, Result};
use serde_json::json;

use crate::args::Parsed;
use crate::ctx::Ctx;
use crate::output::Out;
use crate::parse;

/// Perform actions in order and report them (no settling, no background target): what a
/// bare cu-core action step in a script does.
pub fn perform_all(ctx: &mut Ctx, actions: Vec<Action>) -> Result<Out> {
    let backend = ctx.backend()?;
    for a in &actions {
        backend.perform(a)?;
    }
    Ok(Out::new(json!({ "actions": actions }), ""))
}

/// Perform a command's actions, honouring its `--settle`, `--observe`, `--window` and `--app`.
fn perform(ctx: &mut Ctx, p: &Parsed, actions: Vec<Action>) -> Result<Out> {
    crate::cmd::act::perform_input(ctx, p, actions)
}

pub fn click(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let at = match p.pos.len() {
        0 => None,
        2 => Some(parse::point(p.arg(0), p.arg(1))?),
        _ => return Err(Error::InvalidArgument("click takes X Y or nothing".into())),
    };
    let mut button = parse::button(p.get("button"))?;
    if p.has("right") {
        button = MouseButton::Right;
    }
    let mut count = p.num::<u8>("count")?.unwrap_or(1);
    if p.has("double") {
        count = 2;
    }
    if count == 0 {
        return Err(Error::InvalidArgument("--count must be at least 1".into()));
    }
    let modifiers = parse::modifiers(p.get("mods"))?;
    perform(ctx, p, vec![Action::Click { at, button, count, modifiers }])
}

pub fn mouse_move(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    perform(ctx, p, vec![Action::MouseMove { to: parse::point(p.arg(0), p.arg(1))? }])
}

pub fn drag(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    if !p.pos.len().is_multiple_of(2) {
        return Err(Error::InvalidArgument("drag takes pairs of coordinates".into()));
    }
    let path = p.pos.chunks(2).map(|c| parse::point(&c[0], &c[1])).collect::<Result<Vec<_>>>()?;
    let button = parse::button(p.get("button"))?;
    let duration_ms = p.num::<u32>("duration")?.unwrap_or(0);
    perform(ctx, p, vec![Action::Drag { path, button, duration_ms }])
}

/// Default scroll distance for a bare direction, in points.
const SCROLL_STEP: f64 = 100.0;

pub fn scroll_delta(pos: &[String]) -> Result<(f64, f64)> {
    let first = pos.first().map(String::as_str).unwrap_or_default();
    let dir = match first.to_ascii_lowercase().as_str() {
        "up" => Some((0.0, -1.0)),
        "down" => Some((0.0, 1.0)),
        "left" => Some((-1.0, 0.0)),
        "right" => Some((1.0, 0.0)),
        _ => None,
    };
    match (dir, pos.len()) {
        (Some((ux, uy)), n) => {
            let amount = if n > 1 { parse::f64_arg("amount", &pos[1])? } else { SCROLL_STEP };
            Ok((ux * amount, uy * amount))
        }
        (None, 1) => Ok((0.0, parse::f64_arg("dy", first)?)),
        (None, _) => Ok((parse::f64_arg("dx", first)?, parse::f64_arg("dy", &pos[1])?)),
    }
}

pub fn scroll(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let (dx, dy) = scroll_delta(&p.pos)?;
    let at = p.get("at").map(parse::point_pair).transpose()?;
    perform(ctx, p, vec![Action::Scroll { at, dx, dy }])
}

pub fn type_text(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let text = if p.has("stdin") {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s
    } else {
        p.pos.join(" ")
    };
    if text.is_empty() && !p.has("submit") {
        return Err(Error::InvalidArgument("nothing to type".into()));
    }
    let mut actions = Vec::with_capacity(2);
    if !text.is_empty() {
        actions.push(Action::TypeText { text });
    }
    if p.has("submit") {
        actions.push(Action::Key { chord: KeyChord::new(Key::Return, Modifiers::NONE) });
    }
    perform(ctx, p, actions)
}

pub fn key(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let repeat = p.num::<u32>("repeat")?.unwrap_or(1).max(1);
    let chords = p.pos.iter().map(|c| c.parse::<KeyChord>()).collect::<Result<Vec<_>>>()?;
    let mut actions = Vec::with_capacity(chords.len() * repeat as usize);
    for chord in chords {
        for _ in 0..repeat {
            actions.push(Action::Key { chord });
        }
    }
    perform(ctx, p, actions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn scroll_forms() {
        assert_eq!(scroll_delta(&s(&["down"])).unwrap(), (0.0, 100.0));
        assert_eq!(scroll_delta(&s(&["up", "30"])).unwrap(), (0.0, -30.0));
        assert_eq!(scroll_delta(&s(&["left"])).unwrap(), (-100.0, 0.0));
        assert_eq!(scroll_delta(&s(&["-40"])).unwrap(), (0.0, -40.0));
        assert_eq!(scroll_delta(&s(&["5", "6"])).unwrap(), (5.0, 6.0));
        assert!(scroll_delta(&s(&["sideways"])).is_err());
    }
}
