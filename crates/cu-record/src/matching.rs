//! Comparing calls and actions for replay.

use cu_core::{Action, Point};

use crate::event::{Call, InputOp, Op};

fn near(a: Point, b: Point, tol: f64) -> bool {
    a.distance(b) <= tol
}

fn near_opt(a: Option<Point>, b: Option<Point>, tol: f64) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => near(a, b, tol),
        // `None` means "at the cursor"; it cannot be compared, so accept.
        _ => true,
    }
}

/// Whether two actions are equivalent within `tol` points. Text, keys, buttons, click counts,
/// and element ids must match exactly; `Wait` matches any duration.
pub fn actions_match(a: &Action, b: &Action, tol: f64) -> bool {
    use Action::*;
    match (a, b) {
        (MouseMove { to: x }, MouseMove { to: y }) => near(*x, *y, tol),
        (
            Click { at: a1, button: b1, count: c1, modifiers: m1 },
            Click { at: a2, button: b2, count: c2, modifiers: m2 },
        ) => b1 == b2 && c1 == c2 && m1 == m2 && near_opt(*a1, *a2, tol),
        (MouseDown { at: a1, button: b1 }, MouseDown { at: a2, button: b2 })
        | (MouseUp { at: a1, button: b1 }, MouseUp { at: a2, button: b2 }) => {
            b1 == b2 && near_opt(*a1, *a2, tol)
        }
        (Drag { path: p1, button: b1, .. }, Drag { path: p2, button: b2, .. }) => {
            b1 == b2 && p1.len() == p2.len() && p1.iter().zip(p2).all(|(x, y)| near(*x, *y, tol))
        }
        (Scroll { at: a1, dx: x1, dy: y1 }, Scroll { at: a2, dx: x2, dy: y2 }) => {
            near_opt(*a1, *a2, tol) && (x1 - x2).abs() <= tol && (y1 - y2).abs() <= tol
        }
        (Wait { .. }, Wait { .. }) => true,
        _ => a == b,
    }
}

/// Whether two low-level input operations are equivalent within `tol` points. Buttons, click
/// counts, modifiers, and keys must match exactly.
pub fn input_ops_match(a: &InputOp, b: &InputOp, tol: f64) -> bool {
    use InputOp::*;
    match (*a, *b) {
        (
            MouseDown { at: a1, button: b1, click_count: c1, modifiers: m1 },
            MouseDown { at: a2, button: b2, click_count: c2, modifiers: m2 },
        )
        | (
            MouseUp { at: a1, button: b1, click_count: c1, modifiers: m1 },
            MouseUp { at: a2, button: b2, click_count: c2, modifiers: m2 },
        ) => b1 == b2 && c1 == c2 && m1 == m2 && near(a1, a2, tol),
        (MouseDragTo { to: a1, button: b1 }, MouseDragTo { to: a2, button: b2 }) => {
            b1 == b2 && near(a1, a2, tol)
        }
        (a, b) => a == b,
    }
}

/// The low-level operation an [`Action`] performs when it is one of the single-event actions
/// (`mouse_down`, `mouse_up`, `key_down`, `key_up`), and whether its point was explicit.
fn action_as_input(a: &Action) -> Option<(InputOp, bool)> {
    use cu_core::Modifiers;
    let (count, mods) = (1, Modifiers::NONE);
    Some(match *a {
        Action::MouseDown { at, button } => (
            InputOp::MouseDown { at: at.unwrap_or_default(), button, click_count: count, modifiers: mods },
            at.is_some(),
        ),
        Action::MouseUp { at, button } => (
            InputOp::MouseUp { at: at.unwrap_or_default(), button, click_count: count, modifiers: mods },
            at.is_some(),
        ),
        Action::KeyDown { key } => (InputOp::KeyDown { key, modifiers: mods }, true),
        Action::KeyUp { key } => (InputOp::KeyUp { key, modifiers: mods }, true),
        _ => return None,
    })
}

/// Lenient call comparison on the lossless canonical form ([`Call::to_op`]): equivalent actions
/// (so `perform(click)` matches `click(...)`), equivalent low-level input (click count and
/// modifiers included, so `mouse_down(.., 2, cmd)` does not match a plain `mouse_down`), equal
/// app-control operations, or otherwise identical calls.
pub fn calls_match_lenient(recorded: &Call, got: &Call, tol: f64) -> bool {
    match (recorded.to_op(), got.to_op()) {
        (Some(Op::Action(a)), Some(Op::Action(b))) => actions_match(&a, &b, tol),
        (Some(Op::Input(a)), Some(Op::Input(b))) => input_ops_match(&a, &b, tol),
        // `perform(MouseDown)` against a recorded `mouse_down(..)` and vice versa.
        (Some(Op::Input(i)), Some(Op::Action(a))) | (Some(Op::Action(a)), Some(Op::Input(i))) => {
            match action_as_input(&a) {
                Some((as_input, true)) => input_ops_match(&i, &as_input, tol),
                // "At the cursor" cannot be compared; any distance is accepted.
                Some((as_input, false)) => input_ops_match(&i, &as_input, f64::INFINITY),
                None => false,
            }
        }
        (Some(Op::App(a)), Some(Op::App(b))) => a == b,
        _ => recorded == got,
    }
}

/// Whether an observation call's arguments match a recorded one.
pub fn query_args_match(recorded: &Call, got: &Call, tol: f64) -> bool {
    match (recorded, got) {
        (Call::Capture { options: a }, Call::Capture { options: b }) => {
            a.target == b.target && a.max_dimension == b.max_dimension
        }
        (Call::Tree { options: a }, Call::Tree { options: b }) => a.target == b.target,
        (Call::ElementAt { point: a }, Call::ElementAt { point: b }) => near(*a, *b, tol),
        (Call::Recognize { frame: a }, Call::Recognize { frame: b }) => a.hash == b.hash,
        (a, b) => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::{ElementId, Modifiers, MouseButton};

    #[test]
    fn lenient_equivalences() {
        let rec = Call::Click {
            at: Point::new(10.0, 10.0),
            button: MouseButton::Left,
            count: 1,
            modifiers: Modifiers::NONE,
        };
        let got = Call::Perform { action: Action::click(Point::new(12.0, 11.0)) };
        assert!(calls_match_lenient(&rec, &got, 3.0));
        assert!(!calls_match_lenient(&rec, &got, 1.0));
        assert!(!calls_match_lenient(
            &rec,
            &Call::Perform { action: Action::double_click(Point::new(10.0, 10.0)) },
            3.0
        ));
        let press = Call::PerformAction { id: ElementId::new("a"), action: "AXPress".into() };
        let got = Call::Perform { action: Action::Press { element: ElementId::new("a"), action: None } };
        assert!(calls_match_lenient(&press, &got, 0.0));
        assert!(calls_match_lenient(
            &Call::Launch { app: "X".into() },
            &Call::Launch { app: "X".into() },
            0.0
        ));
        assert!(!calls_match_lenient(
            &Call::TypeText { text: "a".into() },
            &Call::TypeText { text: "b".into() },
            9.0
        ));
        assert!(actions_match(&Action::Wait { ms: 1 }, &Action::Wait { ms: 500 }, 0.0));
    }

    #[test]
    fn low_level_calls_keep_click_count_and_modifiers() {
        let p = Point::new(10.0, 10.0);
        let down = |count, modifiers| Call::MouseDown {
            at: p,
            button: MouseButton::Left,
            click_count: count,
            modifiers,
        };
        assert!(calls_match_lenient(&down(2, Modifiers::CMD), &down(2, Modifiers::CMD), 0.0));
        assert!(!calls_match_lenient(&down(2, Modifiers::CMD), &down(1, Modifiers::CMD), 9.0));
        assert!(!calls_match_lenient(&down(2, Modifiers::CMD), &down(2, Modifiers::NONE), 9.0));
        let via_perform =
            Call::Perform { action: Action::MouseDown { at: Some(p), button: MouseButton::Left } };
        assert!(calls_match_lenient(&down(1, Modifiers::NONE), &via_perform, 1.0));
        assert!(!calls_match_lenient(&down(2, Modifiers::NONE), &via_perform, 1.0));
        let key = |m| Call::KeyDown { key: cu_core::Key::Char('a'), modifiers: m };
        assert!(!calls_match_lenient(&key(Modifiers::SHIFT), &key(Modifiers::NONE), 0.0));
        let drag = |b| Call::MouseDragTo { to: p, button: b };
        assert!(!calls_match_lenient(&drag(MouseButton::Left), &drag(MouseButton::Right), 0.0));
        assert!(!calls_match_lenient(&drag(MouseButton::Left), &Call::MouseMove { to: p }, 0.0));
        assert!(calls_match_lenient(&Call::ReleaseAll, &Call::ReleaseAll, 0.0));
    }
}
