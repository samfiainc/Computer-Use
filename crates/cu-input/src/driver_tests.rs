//! Event-sequence tests over [`RecordingSink`]. Nothing here touches the OS.

use std::time::Duration;

use cu_core::{Action, Error, InputDriver, Key, KeyChord, Modifiers, MouseButton, Point};

use super::*;
use crate::config::Timing;
use crate::event::{EventType as T, Flags as F, MAX_UNICODE_UNITS};
use crate::keycode::kvk;
use crate::motion::EasedMotion;
use crate::sink::{RecordingSink, Step};
use crate::text::{NewlineMode, TabMode};

fn driver() -> Driver<RecordingSink> {
    Driver::with_sink(RecordingSink::new(), InputConfig { timing: Timing::ZERO, ..InputConfig::default() })
}

fn p(x: f64, y: f64) -> Point {
    Point::new(x, y)
}

fn chord(s: &str) -> KeyChord {
    s.parse().unwrap()
}

/// Compact rendering of an event for sequence assertions.
fn show(e: &SynthEvent) -> String {
    match e {
        SynthEvent::Mouse(m) => {
            format!("{:?}@{},{} b{} c{}", m.kind, m.at.x, m.at.y, m.button, m.click_state)
        }
        SynthEvent::Key(k) => {
            let dir = if k.down { " v" } else { "^" };
            match &k.unicode {
                Some(u) => format!("{:?}{dir}{:#x}{:?}", k.kind, k.keycode, u.to_string_lossy()),
                None => format!("{:?}{dir}{:#x}", k.kind, k.keycode),
            }
        }
        SynthEvent::Scroll(s) => format!("Scroll y{} x{}", s.wheel_y, s.wheel_x),
        SynthEvent::Media(m) => format!("Media{}{}", if m.down { "v" } else { "^" }, m.key),
    }
}

fn shown(d: &Driver<RecordingSink>) -> Vec<String> {
    d.sink().take_events().iter().map(show).collect()
}

fn flags_of(e: &SynthEvent) -> F {
    match e {
        SynthEvent::Mouse(m) => m.flags,
        SynthEvent::Key(k) => k.flags,
        SynthEvent::Scroll(s) => s.flags,
        SynthEvent::Media(_) => F::NONE,
    }
}

const CMD: F = F(F::COMMAND.0 | F::DEVICE_LCMD.0);
const SHIFT: F = F(F::SHIFT.0 | F::DEVICE_LSHIFT.0);
const ALT: F = F(F::ALTERNATE.0 | F::DEVICE_LALT.0);
const CTRL: F = F(F::CONTROL.0 | F::DEVICE_LCTL.0);

// ---- mouse ---------------------------------------------------------------------------------

#[test]
fn single_click_sequence() {
    let d = driver();
    d.click(p(10.0, 20.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    assert_eq!(shown(&d), ["MouseMoved@10,20 b0 c0", "LeftMouseDown@10,20 b0 c1", "LeftMouseUp@10,20 b0 c1"]);
    assert!(d.held().is_empty());
}

#[test]
fn double_and_triple_click_click_state() {
    let d = driver();
    d.click(p(5.0, 5.0), MouseButton::Left, 3, Modifiers::NONE).unwrap();
    let ev = d.sink().take_events();
    assert_eq!(ev.len(), 7);
    let states: Vec<i64> = ev[1..]
        .iter()
        .map(|e| match e {
            SynthEvent::Mouse(m) => m.click_state,
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(states, [1, 1, 2, 2, 3, 3]);
}

#[test]
fn right_middle_and_other_buttons() {
    let d = driver();
    d.click(p(1.0, 1.0), MouseButton::Right, 1, Modifiers::NONE).unwrap();
    d.click(p(1.0, 1.0), MouseButton::Middle, 1, Modifiers::NONE).unwrap();
    d.click(p(1.0, 1.0), MouseButton::Other(4), 1, Modifiers::NONE).unwrap();
    assert_eq!(
        shown(&d),
        [
            "MouseMoved@1,1 b0 c0",
            "RightMouseDown@1,1 b1 c1",
            "RightMouseUp@1,1 b1 c1",
            "MouseMoved@1,1 b0 c0",
            "OtherMouseDown@1,1 b2 c1",
            "OtherMouseUp@1,1 b2 c1",
            "MouseMoved@1,1 b0 c0",
            "OtherMouseDown@1,1 b4 c1",
            "OtherMouseUp@1,1 b4 c1",
        ]
    );
    assert!(matches!(
        d.click(p(0.0, 0.0), MouseButton::Other(32), 1, Modifiers::NONE),
        Err(Error::InvalidArgument(_))
    ));
    assert!(d.sink().events().is_empty(), "invalid input posts nothing");
}

#[test]
fn click_modifiers_ride_on_flags() {
    let d = driver();
    d.click(p(3.0, 4.0), MouseButton::Left, 1, Modifiers { cmd: true, shift: true, ..Modifiers::NONE })
        .unwrap();
    let ev = d.sink().take_events();
    assert_eq!(ev.len(), 3, "no key events by default");
    assert_eq!(flags_of(&ev[0]), F::NONE, "the move carries no modifiers");
    assert_eq!(flags_of(&ev[1]), CMD | SHIFT);
    assert_eq!(flags_of(&ev[2]), CMD | SHIFT);
}

#[test]
fn click_modifier_keys_option_presses_real_keys() {
    let d = driver();
    d.update_config(|c| c.click_modifier_keys = true);
    d.click(p(3.0, 4.0), MouseButton::Left, 1, Modifiers::ALT).unwrap();
    assert_eq!(
        shown(&d),
        [
            "MouseMoved@3,4 b0 c0",
            "FlagsChanged v0x3a",
            "LeftMouseDown@3,4 b0 c1",
            "LeftMouseUp@3,4 b0 c1",
            "FlagsChanged^0x3a",
        ]
    );
    assert!(d.held().is_empty());
}

#[test]
fn click_timing_is_applied() {
    let d = driver();
    d.update_config(|c| {
        c.timing.settle = Duration::from_millis(5);
        c.timing.click_hold = Duration::from_millis(7);
        c.timing.inter_click = Duration::from_millis(11);
    });
    d.click(p(0.0, 0.0), MouseButton::Left, 2, Modifiers::NONE).unwrap();
    let sleeps: Vec<u64> = d
        .sink()
        .take()
        .iter()
        .filter_map(|s| match s {
            Step::Sleep(d) => Some(d.as_millis() as u64),
            Step::Event(_) => None,
        })
        .collect();
    assert_eq!(sleeps, [5, 7, 11, 7]);
}

#[test]
fn moves_while_held_are_drags() {
    let d = driver();
    d.mouse_down(p(0.0, 0.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    d.mouse_move(p(10.0, 0.0)).unwrap();
    d.mouse_up(p(10.0, 0.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    d.mouse_move(p(20.0, 0.0)).unwrap();
    d.mouse_down(p(20.0, 0.0), MouseButton::Right, 1, Modifiers::NONE).unwrap();
    d.mouse_move(p(30.0, 0.0)).unwrap();
    d.mouse_up(p(30.0, 0.0), MouseButton::Right, 1, Modifiers::NONE).unwrap();
    assert_eq!(
        shown(&d),
        [
            "LeftMouseDown@0,0 b0 c1",
            "LeftMouseDragged@10,0 b0 c1",
            "LeftMouseUp@10,0 b0 c1",
            "MouseMoved@20,0 b0 c0",
            "RightMouseDown@20,0 b1 c1",
            "RightMouseDragged@30,0 b1 c1",
            "RightMouseUp@30,0 b1 c1",
        ]
    );
}

#[test]
fn moves_and_drags_carry_relative_deltas() {
    let d = driver();
    d.sink().set_cursor(p(10.0, 10.0));
    d.mouse_move(p(15.0, 7.0)).unwrap();
    d.drag(&[p(15.0, 7.0), p(20.0, 7.0), p(20.0, 17.0)], MouseButton::Left, Duration::ZERO).unwrap();
    let deltas: Vec<(f64, f64)> = d
        .sink()
        .take_events()
        .iter()
        .map(|e| match e {
            SynthEvent::Mouse(m) => m.delta,
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(deltas, [(5.0, -3.0), (0.0, 0.0), (0.0, 0.0), (5.0, 0.0), (0.0, 10.0), (0.0, 0.0)]);
}

#[test]
fn drag_sequence_and_explicit_drag_to() {
    let d = driver();
    d.drag(&[p(0.0, 0.0), p(5.0, 5.0), p(10.0, 10.0)], MouseButton::Left, Duration::ZERO).unwrap();
    assert_eq!(
        shown(&d),
        [
            "MouseMoved@0,0 b0 c0",
            "LeftMouseDown@0,0 b0 c1",
            "LeftMouseDragged@5,5 b0 c1",
            "LeftMouseDragged@10,10 b0 c1",
            "LeftMouseUp@10,10 b0 c1",
        ]
    );
    d.mouse_drag_to(p(1.0, 2.0), MouseButton::Middle).unwrap();
    assert_eq!(shown(&d), ["OtherMouseDragged@1,2 b2 c1"]);
    assert!(matches!(d.drag(&[], MouseButton::Left, Duration::ZERO), Err(Error::InvalidArgument(_))));
}

#[test]
fn timed_drag_is_resampled_evenly() {
    let d = driver();
    d.drag(&[p(0.0, 0.0), p(120.0, 0.0)], MouseButton::Left, Duration::from_millis(100)).unwrap();
    let steps = d.sink().take();
    let drags: Vec<f64> = steps
        .iter()
        .filter_map(|s| match s {
            Step::Event(SynthEvent::Mouse(m)) if m.kind == T::LeftMouseDragged => Some(m.at.x),
            _ => None,
        })
        .collect();
    assert_eq!(drags.len(), 12, "100 ms at 120 Hz");
    assert_eq!(*drags.last().unwrap(), 120.0);
    assert!(drags.windows(2).all(|w| (w[1] - w[0] - 10.0).abs() < 1e-9));
    let slept: Duration = steps
        .iter()
        .filter_map(|s| match s {
            Step::Sleep(d) => Some(*d),
            _ => None,
        })
        .sum();
    assert!(slept <= Duration::from_millis(100) && slept >= Duration::from_millis(99));
}

#[test]
fn drag_releases_button_when_a_move_fails() {
    let d = driver();
    // Posts: move(0), down(1), drag(2) fails.
    d.sink().fail_post_after(2);
    let err = d.drag(&[p(0.0, 0.0), p(5.0, 5.0), p(10.0, 10.0)], MouseButton::Left, Duration::ZERO);
    assert!(err.is_err());
    let ev = shown(&d);
    assert_eq!(ev.last().unwrap(), "LeftMouseUp@0,0 b0 c1", "{ev:?}");
    assert!(d.held().is_empty());
}

#[test]
fn eased_motion_interpolates_and_lands_exactly() {
    let d = driver();
    d.sink().set_cursor(p(0.0, 0.0));
    d.update_config(|c| c.motion = Motion::Eased(EasedMotion { curvature: 0.0, ..EasedMotion::default() }));
    d.mouse_move(p(1000.0, 0.0)).unwrap();
    let steps = d.sink().take();
    let moves: Vec<Point> = steps
        .iter()
        .filter_map(|s| match s {
            Step::Event(SynthEvent::Mouse(m)) => {
                assert_eq!(m.kind, T::MouseMoved);
                Some(m.at)
            }
            _ => None,
        })
        .collect();
    // 1000 pt at 2500 pt/s = 0.4 s (the max) at 120 Hz = 48 steps.
    assert_eq!(moves.len(), 48);
    assert_eq!(*moves.last().unwrap(), p(1000.0, 0.0));
    assert!(moves.windows(2).all(|w| w[1].x >= w[0].x));
    // Slow-fast-slow: the middle step is longer than the first.
    assert!(moves[24].x - moves[23].x > moves[1].x - moves[0].x);
    let sleeps = steps.iter().filter(|s| matches!(s, Step::Sleep(_))).count();
    assert_eq!(sleeps, 47);
}

#[test]
fn instant_motion_is_default_single_event() {
    let d = Driver::with_sink(RecordingSink::new(), InputConfig::default());
    d.mouse_move(p(500.0, 500.0)).unwrap();
    assert_eq!(d.sink().steps().len(), 1);
}

#[test]
fn rejects_non_finite_points() {
    let d = driver();
    assert!(matches!(d.mouse_move(p(f64::NAN, 0.0)), Err(Error::InvalidArgument(_))));
    assert!(matches!(d.scroll(None, f64::INFINITY, 0.0), Err(Error::InvalidArgument(_))));
    assert!(matches!(
        d.click(p(0.0, f64::NEG_INFINITY), MouseButton::Left, 1, Modifiers::NONE),
        Err(Error::InvalidArgument(_))
    ));
    assert!(d.sink().steps().is_empty());
}

// ---- scroll --------------------------------------------------------------------------------

#[test]
fn scroll_sign_convention_and_location() {
    let d = driver();
    d.scroll(Some(p(50.0, 60.0)), 30.0, 120.0).unwrap();
    let ev = d.sink().take_events();
    assert_eq!(show(&ev[0]), "MouseMoved@50,60 b0 c0");
    match ev[1] {
        SynthEvent::Scroll(s) => {
            assert_eq!((s.wheel_y, s.wheel_x), (-120, -30), "positive dy/dx reveal content below/right");
            assert_eq!(s.at, Some(p(50.0, 60.0)));
        }
        _ => panic!("expected scroll"),
    }
    d.scroll(None, 0.0, -10.0).unwrap();
    assert_eq!(shown(&d), ["Scroll y10 x0"]);
}

#[test]
fn scroll_accumulates_fractions_and_chunks() {
    let d = driver();
    for _ in 0..4 {
        d.scroll(None, 0.0, 0.25).unwrap();
    }
    assert_eq!(shown(&d), ["Scroll y-1 x0"]);
    d.update_config(|c| {
        c.scroll_chunk_px = Some(100);
        c.timing.scroll_delay = Duration::from_millis(3);
    });
    d.scroll(None, 0.0, 350.0).unwrap();
    let steps = d.sink().take();
    assert_eq!(steps.iter().filter(|s| matches!(s, Step::Sleep(_))).count(), 3);
    let total: i32 = steps
        .iter()
        .filter_map(|s| match s {
            Step::Event(SynthEvent::Scroll(s)) => {
                assert!(s.wheel_y.abs() <= 100);
                Some(s.wheel_y)
            }
            _ => None,
        })
        .sum();
    assert_eq!(total, -350);
    d.release_all().unwrap();
    d.scroll(None, 0.0, 0.0).unwrap();
    assert!(d.sink().take().is_empty(), "zero scroll posts nothing");
}

#[test]
fn scroll_carries_held_modifier_flags() {
    let d = driver();
    d.key_down(Key::Shift, Modifiers::NONE).unwrap();
    d.scroll(None, 0.0, 40.0).unwrap();
    let ev = d.sink().take_events();
    assert_eq!(flags_of(&ev[1]), SHIFT, "shift+scroll = horizontal scroll in many apps");
    d.release_all().unwrap();
}

// ---- keyboard ------------------------------------------------------------------------------

#[test]
fn chord_sequences_modifiers_around_key() {
    let d = driver();
    d.key_chord(chord("cmd+shift+a")).unwrap();
    let ev = d.sink().take_events();
    assert_eq!(
        ev.iter().map(show).collect::<Vec<_>>(),
        [
            "FlagsChanged v0x38",
            "FlagsChanged v0x37",
            "KeyDown v0x0",
            "KeyUp^0x0",
            "FlagsChanged^0x37",
            "FlagsChanged^0x38"
        ]
    );
    let flags: Vec<F> = ev.iter().map(flags_of).collect();
    assert_eq!(flags, [SHIFT, SHIFT | CMD, SHIFT | CMD, SHIFT | CMD, SHIFT, F::NONE]);
    assert!(d.held().is_empty());
}

#[test]
fn chord_press_order_is_ctrl_alt_shift_cmd_fn() {
    let d = driver();
    d.key_chord(chord("fn+cmd+shift+alt+ctrl+f5")).unwrap();
    assert_eq!(
        shown(&d),
        [
            "FlagsChanged v0x3b",
            "FlagsChanged v0x3a",
            "FlagsChanged v0x38",
            "FlagsChanged v0x37",
            "FlagsChanged v0x3f",
            "KeyDown v0x60",
            "KeyUp^0x60",
            "FlagsChanged^0x3f",
            "FlagsChanged^0x37",
            "FlagsChanged^0x38",
            "FlagsChanged^0x3a",
            "FlagsChanged^0x3b",
        ]
    );
}

#[test]
fn named_keys_carry_system_flags() {
    let d = driver();
    d.key_chord(KeyChord::from(Key::Left)).unwrap();
    d.key_chord(KeyChord::from(Key::F(1))).unwrap();
    d.key_chord(KeyChord::from(Key::Return)).unwrap();
    let ev = d.sink().take_events();
    assert_eq!(flags_of(&ev[0]), F::NUMERIC_PAD | F::SECONDARY_FN);
    assert_eq!(flags_of(&ev[1]), F::NUMERIC_PAD | F::SECONDARY_FN);
    assert_eq!(flags_of(&ev[2]), F::SECONDARY_FN);
    assert_eq!(flags_of(&ev[4]), F::NONE);
}

#[test]
fn layout_char_needing_shift_presses_shift() {
    let d = driver();
    d.key_chord(KeyChord::from(Key::Char('?'))).unwrap();
    assert_eq!(shown(&d), ["FlagsChanged v0x38", "KeyDown v0x2c", "KeyUp^0x2c", "FlagsChanged^0x38"]);
    // cmd+A = cmd+shift+a.
    d.key_chord(chord("cmd+A")).unwrap();
    assert_eq!(
        shown(&d),
        [
            "FlagsChanged v0x38",
            "FlagsChanged v0x37",
            "KeyDown v0x0",
            "KeyUp^0x0",
            "FlagsChanged^0x37",
            "FlagsChanged^0x38"
        ]
    );
}

#[test]
fn already_held_modifiers_are_not_pressed_again() {
    let d = driver();
    d.key_down(Key::Shift, Modifiers::NONE).unwrap();
    d.key_chord(chord("shift+cmd+z")).unwrap();
    d.key_up(Key::Shift, Modifiers::NONE).unwrap();
    assert_eq!(
        shown(&d),
        [
            "FlagsChanged v0x38",
            "FlagsChanged v0x37",
            "KeyDown v0x6",
            "KeyUp^0x6",
            "FlagsChanged^0x37",
            "FlagsChanged^0x38",
        ]
    );
}

#[test]
fn unmapped_char_falls_back_to_unicode_event() {
    let d = driver();
    d.key_chord(chord("é")).unwrap();
    d.key_chord(chord("cmd+é")).unwrap();
    assert_eq!(
        shown(&d),
        [
            "KeyDown v0x0\"é\"",
            "KeyUp^0x0\"é\"",
            "FlagsChanged v0x37",
            "KeyDown v0x0\"é\"",
            "KeyUp^0x0\"é\"",
            "FlagsChanged^0x37",
        ]
    );
}

#[test]
fn custom_layout_is_respected() {
    let mut map = crate::layout::CharMap::default();
    // An AZERTY-ish layout: 'a' lives on the Q key, '1' needs shift.
    map.insert_if_absent('a', crate::keycode::KeyStroke::new(kvk::ANSI_Q, ModMask::NONE));
    map.insert_if_absent('1', crate::keycode::KeyStroke::new(kvk::ANSI_1, ModMask::SHIFT));
    let d = Driver::with_sink(
        RecordingSink::with_layout(map),
        InputConfig { timing: Timing::ZERO, ..Default::default() },
    );
    d.key_chord(chord("cmd+a")).unwrap();
    d.key_chord(chord("1")).unwrap();
    assert_eq!(
        shown(&d),
        [
            "FlagsChanged v0x37",
            "KeyDown v0xc",
            "KeyUp^0xc",
            "FlagsChanged^0x37",
            "FlagsChanged v0x38",
            "KeyDown v0x12",
            "KeyUp^0x12",
            "FlagsChanged^0x38",
        ]
    );
}

#[test]
fn media_keys_are_system_defined_events() {
    let d = driver();
    d.key_chord(KeyChord::from(Key::PlayPause)).unwrap();
    d.key_chord(KeyChord::from(Key::VolumeUp)).unwrap();
    let ev = d.sink().take_events();
    assert_eq!(ev.iter().map(show).collect::<Vec<_>>(), ["Mediav16", "Media^16", "Mediav0", "Media^0"]);
    assert!(ev.iter().all(|e| e.event_type() == T::SystemDefined));
}

#[test]
fn key_down_up_track_held_state() {
    let d = driver();
    d.key_down(Key::Command, Modifiers::NONE).unwrap();
    d.key_down(Key::Char('a'), Modifiers::SHIFT).unwrap();
    let held = d.held();
    assert_eq!(held.keys, [kvk::COMMAND, kvk::SHIFT, kvk::ANSI_A]);
    assert_eq!(held.modifiers, Modifiers { cmd: true, shift: true, ..Modifiers::NONE });
    d.key_up(Key::Char('a'), Modifiers::SHIFT).unwrap();
    assert_eq!(d.held().keys, [kvk::COMMAND], "implicit shift released with its key");
    d.key_up(Key::Command, Modifiers::NONE).unwrap();
    assert!(d.held().is_empty());
    let ev = d.sink().take_events();
    assert_eq!(flags_of(&ev[2]), CMD | SHIFT);
}

#[test]
fn key_up_matches_its_press_even_if_layout_char_changes_case() {
    let d = driver();
    d.key_down(Key::Char('A'), Modifiers::NONE).unwrap();
    assert_eq!(d.held().modifiers, Modifiers::SHIFT);
    d.key_up(Key::Char('A'), Modifiers::NONE).unwrap();
    assert!(d.held().is_empty());
    assert_eq!(shown(&d), ["FlagsChanged v0x38", "KeyDown v0x0", "KeyUp^0x0", "FlagsChanged^0x38"]);
}

#[test]
fn releasing_an_implicit_modifier_explicitly_updates_state() {
    let d = driver();
    d.key_down(Key::Char('A'), Modifiers::NONE).unwrap();
    d.key_up(Key::Shift, Modifiers::NONE).unwrap();
    assert_eq!(d.held().keys, [kvk::ANSI_A]);
    d.key_up(Key::Char('A'), Modifiers::NONE).unwrap();
    assert!(d.held().is_empty());
}

#[test]
fn untracked_key_up_still_posts_release() {
    let d = driver();
    d.key_up(Key::Return, Modifiers::NONE).unwrap();
    d.key_up(Key::Command, Modifiers::NONE).unwrap();
    assert_eq!(shown(&d), ["KeyUp^0x24", "FlagsChanged^0x37"]);
}

#[test]
fn right_hand_modifier_via_raw_keycode() {
    let d = driver();
    d.key_down(Key::Raw(kvk::RIGHT_COMMAND), Modifiers::NONE).unwrap();
    d.key_chord(chord("c")).unwrap();
    d.key_up(Key::Raw(kvk::RIGHT_COMMAND), Modifiers::NONE).unwrap();
    let ev = d.sink().take_events();
    assert_eq!(flags_of(&ev[0]), F::COMMAND | F::DEVICE_RCMD);
    assert_eq!(flags_of(&ev[1]), F::COMMAND | F::DEVICE_RCMD);
    assert_eq!(flags_of(&ev[3]), F::NONE);
    assert_eq!(show(&ev[3]), "FlagsChanged^0x36");
}

#[test]
fn caps_lock_is_a_flags_changed_toggle() {
    let d = driver();
    d.key_chord(KeyChord::from(Key::CapsLock)).unwrap();
    assert_eq!(shown(&d), ["FlagsChanged v0x39", "FlagsChanged^0x39"]);
}

#[test]
#[cfg(not(windows))]
fn f21_to_f24_are_unsupported_and_post_nothing() {
    let d = driver();
    assert!(matches!(d.key_chord(KeyChord::from(Key::F(21))), Err(Error::Unsupported(_))));
    assert!(matches!(d.key_chord(chord("cmd+f24")), Err(Error::Unsupported(_))));
    assert!(d.sink().events().is_empty());
}

#[test]
fn chord_releases_modifiers_when_key_fails() {
    let d = driver();
    // Posts: ctrl(0), alt(1), key-down(2) fails.
    d.sink().fail_post_after(2);
    assert!(d.key_chord(chord("ctrl+alt+delete")).is_err());
    assert_eq!(
        shown(&d),
        ["FlagsChanged v0x3b", "FlagsChanged v0x3a", "FlagsChanged^0x3a", "FlagsChanged^0x3b"]
    );
    assert!(d.held().is_empty());
}

#[test]
fn chord_releases_key_and_modifiers_when_key_up_fails() {
    let d = driver();
    // Posts: cmd(0), down(1), up(2) fails → rollback retries the key-up, then cmd.
    d.sink().fail_post_after(2);
    assert!(d.key_chord(chord("cmd+v")).is_err());
    assert_eq!(shown(&d), ["FlagsChanged v0x37", "KeyDown v0x9", "KeyUp^0x9", "FlagsChanged^0x37"]);
    assert!(d.held().is_empty());
}

#[test]
fn modifier_delay_and_key_hold() {
    let d = driver();
    d.update_config(|c| {
        c.timing.modifier_delay = Duration::from_millis(2);
        c.timing.key_hold = Duration::from_millis(9);
    });
    d.key_chord(chord("cmd+c")).unwrap();
    let rendered: Vec<String> = d
        .sink()
        .take()
        .iter()
        .map(|s| match s {
            Step::Event(e) => show(e),
            Step::Sleep(d) => format!("sleep{}", d.as_millis()),
        })
        .collect();
    assert_eq!(
        rendered,
        [
            "FlagsChanged v0x37",
            "sleep2",
            "KeyDown v0x8",
            "sleep9",
            "KeyUp^0x8",
            "FlagsChanged^0x37",
            "sleep2"
        ]
    );
}

// ---- release / held ------------------------------------------------------------------------

#[test]
fn release_all_releases_everything_in_reverse() {
    let d = driver();
    d.mouse_down(p(1.0, 1.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    d.mouse_down(p(1.0, 1.0), MouseButton::Other(3), 1, Modifiers::NONE).unwrap();
    d.key_down(Key::Control, Modifiers::NONE).unwrap();
    d.key_down(Key::Char('x'), Modifiers::ALT).unwrap();
    d.key_down(Key::Mute, Modifiers::NONE).unwrap();
    let held = d.held();
    assert_eq!(held.buttons, [MouseButton::Left, MouseButton::Other(3)]);
    assert_eq!(held.keys, [kvk::CONTROL, kvk::OPTION, kvk::ANSI_X]);
    assert_eq!(held.media, [crate::keycode::nx::MUTE]);
    d.sink().take();
    d.release_all().unwrap();
    assert_eq!(
        shown(&d),
        [
            "Media^7",
            "KeyUp^0x7",
            "FlagsChanged^0x3a",
            "FlagsChanged^0x3b",
            "LeftMouseUp@1,1 b0 c1",
            "OtherMouseUp@1,1 b3 c1",
        ]
    );
    assert!(d.held().is_empty());
    d.release_all().unwrap();
    assert!(d.sink().events().is_empty(), "nothing left to release");
}

#[test]
fn release_all_keeps_failed_releases_tracked() {
    let d = driver();
    d.key_down(Key::Shift, Modifiers::NONE).unwrap();
    d.key_down(Key::Command, Modifiers::NONE).unwrap();
    d.sink().fail_post_after(0);
    assert!(d.release_all().is_err());
    assert_eq!(d.held().keys, [kvk::COMMAND], "cmd (released first) failed and stays tracked");
    d.release_all().unwrap();
    assert!(d.held().is_empty());
}

#[test]
fn drop_releases_held_input() {
    let sink = std::sync::Arc::new(RecordingSink::new());
    {
        let d = Driver::with_sink(sink.clone(), InputConfig::default());
        d.key_down(Key::Command, Modifiers::NONE).unwrap();
        d.mouse_down(p(2.0, 2.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    }
    let ev: Vec<String> = sink.take_events().iter().map(show).collect();
    assert_eq!(&ev[2..], ["FlagsChanged^0x37", "LeftMouseUp@2,2 b0 c1"]);
}

#[test]
fn mouse_events_carry_held_modifiers() {
    let d = driver();
    d.key_down(Key::Alt, Modifiers::NONE).unwrap();
    d.click(p(0.0, 0.0), MouseButton::Left, 1, Modifiers::CTRL).unwrap();
    let ev = d.sink().take_events();
    assert_eq!(flags_of(&ev[1]), ALT, "moves carry held modifiers");
    assert_eq!(flags_of(&ev[2]), ALT | CTRL);
    d.release_all().unwrap();
}

// ---- text ----------------------------------------------------------------------------------

#[test]
fn type_text_chunks_and_delays() {
    let d = Driver::with_sink(RecordingSink::new(), InputConfig::default());
    let text = "a".repeat(45);
    d.type_text(&text).unwrap();
    let steps = d.sink().take();
    let rendered: Vec<String> = steps
        .iter()
        .map(|s| match s {
            Step::Event(e) => show(e).replace(&"a".repeat(20), "a*20").replace(&"a".repeat(5), "a*5"),
            Step::Sleep(d) => format!("sleep{}", d.as_millis()),
        })
        .collect();
    assert_eq!(
        rendered,
        [
            "KeyDown v0x0\"a*20\"",
            "KeyUp^0x0\"a*20\"",
            "sleep2",
            "KeyDown v0x0\"a*20\"",
            "KeyUp^0x0\"a*20\"",
            "sleep2",
            "KeyDown v0x0\"a*5\"",
            "KeyUp^0x0\"a*5\"",
        ]
    );
}

#[test]
fn type_text_newlines_tabs_and_emoji() {
    let d = driver();
    d.type_text("hi 👋🏽\nok\tgo").unwrap();
    assert_eq!(
        shown(&d),
        [
            "KeyDown v0x0\"hi 👋🏽\"",
            "KeyUp^0x0\"hi 👋🏽\"",
            "KeyDown v0x24",
            "KeyUp^0x24",
            "KeyDown v0x0\"ok\"",
            "KeyUp^0x0\"ok\"",
            "KeyDown v0x30",
            "KeyUp^0x30",
            "KeyDown v0x0\"go\"",
            "KeyUp^0x0\"go\"",
        ]
    );
}

#[test]
fn type_text_shift_return_mode() {
    let d = driver();
    d.update_config(|c| c.text.newline = NewlineMode::ShiftReturn);
    d.type_text("a\nb").unwrap();
    assert_eq!(
        shown(&d),
        [
            "KeyDown v0x0\"a\"",
            "KeyUp^0x0\"a\"",
            "FlagsChanged v0x38",
            "KeyDown v0x24",
            "KeyUp^0x24",
            "FlagsChanged^0x38",
            "KeyDown v0x0\"b\"",
            "KeyUp^0x0\"b\"",
        ]
    );
    d.update_config(|c| {
        c.text.newline = NewlineMode::Text;
        c.text.tab = TabMode::Text;
    });
    d.type_text("a\n\tb").unwrap();
    assert_eq!(shown(&d), ["KeyDown v0x0\"a\\n\\tb\"", "KeyUp^0x0\"a\\n\\tb\""]);
}

#[test]
fn type_text_layout_keycode_mode() {
    let d = driver();
    d.update_config(|c| c.text.layout_keycodes = true);
    d.type_text("aB€").unwrap();
    let ev = d.sink().take_events();
    assert_eq!(
        ev.iter().map(show).collect::<Vec<_>>(),
        [
            "KeyDown v0x0\"a\"",
            "KeyUp^0x0\"a\"",
            "KeyDown v0xb\"B\"",
            "KeyUp^0xb\"B\"",
            "KeyDown v0x0\"€\"",
            "KeyUp^0x0\"€\"",
        ]
    );
    assert_eq!(flags_of(&ev[2]), SHIFT, "layout modifiers ride on flags, no key events");
    assert_eq!(flags_of(&ev[3]), SHIFT);
    assert_eq!(flags_of(&ev[4]), F::NONE);
}

#[test]
fn type_text_respects_chunk_size_and_never_exceeds_limit() {
    let d = driver();
    d.update_config(|c| c.text.chunk_units = 3);
    d.type_text("abcdefg").unwrap();
    assert_eq!(d.sink().take_events().len(), 6);
    d.update_config(|c| c.text.chunk_units = 500);
    d.type_text(&"x".repeat(100)).unwrap();
    for e in d.sink().take_events() {
        if let SynthEvent::Key(k) = e {
            assert!(k.unicode.unwrap().len() <= MAX_UNICODE_UNITS);
        }
    }
}

#[test]
fn type_text_failure_leaves_nothing_held() {
    let d = driver();
    d.update_config(|c| c.text.newline = NewlineMode::ShiftReturn);
    // Posts: "a" down(0) up(1), shift(2), return down(3) fails.
    d.sink().fail_post_after(3);
    assert!(d.type_text("a\nb").is_err());
    assert_eq!(shown(&d).last().unwrap(), "FlagsChanged^0x38");
    assert!(d.held().is_empty());
    d.type_text("").unwrap();
    assert!(d.sink().events().is_empty());
}

// ---- permissions and actions ---------------------------------------------------------------

#[test]
fn permission_denied_is_clean() {
    let d = driver();
    d.sink().set_access(false);
    for result in [
        d.mouse_move(p(1.0, 1.0)),
        d.click(p(1.0, 1.0), MouseButton::Left, 1, Modifiers::NONE),
        d.key_chord(chord("cmd+q")),
        d.type_text("x"),
        d.scroll(None, 0.0, 1.0),
    ] {
        assert!(matches!(result, Err(Error::PermissionDenied(cu_core::Permission::Accessibility))));
    }
    assert!(d.sink().steps().is_empty());
    assert_eq!(d.cursor_position().unwrap(), Point::ZERO, "reading the cursor needs no permission");
}

#[test]
fn every_action_produces_expected_events() {
    let d = driver();
    d.sink().set_cursor(p(7.0, 8.0));
    let cases: Vec<(Action, Vec<&str>)> = vec![
        (Action::MouseMove { to: p(1.0, 2.0) }, vec!["MouseMoved@1,2 b0 c0"]),
        (
            Action::Click { at: None, button: MouseButton::Left, count: 2, modifiers: Modifiers::NONE },
            vec![
                "MouseMoved@1,2 b0 c0",
                "LeftMouseDown@1,2 b0 c1",
                "LeftMouseUp@1,2 b0 c1",
                "LeftMouseDown@1,2 b0 c2",
                "LeftMouseUp@1,2 b0 c2",
            ],
        ),
        (
            Action::right_click(p(3.0, 3.0)),
            vec!["MouseMoved@3,3 b0 c0", "RightMouseDown@3,3 b1 c1", "RightMouseUp@3,3 b1 c1"],
        ),
        (
            Action::MouseDown { at: Some(p(4.0, 4.0)), button: MouseButton::Left },
            vec!["MouseMoved@4,4 b0 c0", "LeftMouseDown@4,4 b0 c1"],
        ),
        (
            Action::MouseUp { at: Some(p(9.0, 9.0)), button: MouseButton::Left },
            vec!["LeftMouseDragged@9,9 b0 c1", "LeftMouseUp@9,9 b0 c1"],
        ),
        (
            Action::Drag { path: vec![p(0.0, 0.0), p(2.0, 2.0)], button: MouseButton::Right, duration_ms: 0 },
            vec![
                "MouseMoved@0,0 b0 c0",
                "RightMouseDown@0,0 b1 c1",
                "RightMouseDragged@2,2 b1 c1",
                "RightMouseUp@2,2 b1 c1",
            ],
        ),
        (Action::Scroll { at: None, dx: 0.0, dy: 30.0 }, vec!["Scroll y-30 x0"]),
        (Action::type_text("ok"), vec!["KeyDown v0x0\"ok\"", "KeyUp^0x0\"ok\""]),
        (
            Action::key(chord("ctrl+c")),
            vec!["FlagsChanged v0x3b", "KeyDown v0x8", "KeyUp^0x8", "FlagsChanged^0x3b"],
        ),
        (Action::KeyDown { key: Key::Shift }, vec!["FlagsChanged v0x38"]),
        (Action::KeyUp { key: Key::Shift }, vec!["FlagsChanged^0x38"]),
        (Action::Wait { ms: 0 }, vec![]),
    ];
    for (action, expected) in cases {
        d.perform(&action).unwrap_or_else(|e| panic!("{action:?}: {e}"));
        assert_eq!(shown(&d), expected, "{action:?}");
    }
    assert!(d.held().is_empty());
    assert!(matches!(
        d.perform(&Action::Focus { element: cu_core::ElementId::new("x") }),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn driver_is_send_sync_and_usable_as_trait_object() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Driver<RecordingSink>>();
    let d: std::sync::Arc<dyn InputDriver> = std::sync::Arc::new(driver());
    d.mouse_move(p(1.0, 1.0)).unwrap();
}

// ---- stuck-input safety: trait release_all, cancellation, panics ---------------------------

/// Wraps a [`RecordingSink`]: really sleeps (so another thread can interleave) and can be told
/// to panic on the `n`th post.
struct HarshSink {
    inner: RecordingSink,
    panic_at: std::sync::atomic::AtomicUsize,
    posts: std::sync::atomic::AtomicUsize,
    real_sleep: bool,
}

impl HarshSink {
    fn new(real_sleep: bool) -> Self {
        Self {
            inner: RecordingSink::new(),
            panic_at: std::sync::atomic::AtomicUsize::new(usize::MAX),
            posts: std::sync::atomic::AtomicUsize::new(0),
            real_sleep,
        }
    }
}

impl EventSink for HarshSink {
    fn post(&self, event: &SynthEvent) -> cu_core::Result<()> {
        use std::sync::atomic::Ordering::SeqCst;
        let n = self.posts.fetch_add(1, SeqCst);
        if n == self.panic_at.load(SeqCst) {
            panic!("sink exploded on post {n}");
        }
        self.inner.post(event)
    }
    fn sleep(&self, duration: Duration) {
        if self.real_sleep {
            std::thread::sleep(duration);
        }
        self.inner.sleep(duration);
    }
    fn cursor_position(&self) -> cu_core::Result<Point> {
        self.inner.cursor_position()
    }
    fn layout_lookup(&self, c: char) -> Option<crate::keycode::KeyStroke> {
        self.inner.layout_lookup(c)
    }
}

#[test]
fn trait_object_release_all_releases_held_input() {
    let d = driver();
    d.key_down(Key::Shift, Modifiers::NONE).unwrap();
    d.mouse_down(p(3.0, 4.0), MouseButton::Right, 1, Modifiers::NONE).unwrap();
    d.sink().take();
    let as_trait: &dyn InputDriver = &d;
    as_trait.release_all().unwrap();
    assert_eq!(shown(&d), ["FlagsChanged^0x38", "RightMouseUp@3,4 b1 c1"]);
    assert!(d.held().is_empty());
}

#[test]
fn button_release_goes_where_the_press_went_not_to_the_live_cursor() {
    let d = driver();
    d.mouse_down(p(5.0, 6.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    // Something else moved the real cursor (or this is a background target that never moved it).
    d.sink().set_cursor(p(500.0, 500.0));
    d.sink().take();
    d.release_all().unwrap();
    assert_eq!(shown(&d), ["LeftMouseUp@5,6 b0 c1"]);
}

#[test]
fn panic_in_sink_mid_chord_rolls_back_then_resumes_the_panic() {
    let sink = std::sync::Arc::new(HarshSink::new(false));
    let d = Driver::with_sink(sink.clone(), InputConfig { timing: Timing::ZERO, ..InputConfig::default() });
    // cmd+shift+a: posts 0 = cmd down, 1 = shift down, 2 = 'a' down (explodes).
    sink.panic_at.store(2, std::sync::atomic::Ordering::SeqCst);
    let r = std::panic::catch_unwind(AssertUnwindSafe(|| d.key_chord(chord("cmd+shift+a"))));
    assert!(r.is_err(), "the panic propagates");
    let ev: Vec<String> = sink.inner.take_events().iter().map(show).collect();
    assert_eq!(ev, ["FlagsChanged v0x38", "FlagsChanged v0x37", "FlagsChanged^0x37", "FlagsChanged^0x38"]);
    assert!(d.held().is_empty(), "nothing is left held after a panic");
    // The driver is still usable afterwards (the poisoned lock is recovered).
    d.key_chord(chord("b")).unwrap();
}

#[test]
fn release_all_from_another_thread_cancels_a_long_operation() {
    let sink = std::sync::Arc::new(HarshSink::new(true));
    let mut cfg = InputConfig { timing: Timing::ZERO, ..InputConfig::default() };
    cfg.timing.type_delay = Duration::from_millis(5);
    cfg.text.chunk_units = 1;
    let d = std::sync::Arc::new(Driver::with_sink(sink.clone(), cfg));
    let text = "x".repeat(400); // ~2 s at 5 ms per event
    let typer = {
        let d = d.clone();
        std::thread::spawn(move || d.type_text(&text))
    };
    std::thread::sleep(Duration::from_millis(40));
    let started = std::time::Instant::now();
    d.release_all().unwrap();
    assert!(started.elapsed() < Duration::from_millis(500), "release_all does not wait for the whole text");
    let result = typer.join().unwrap();
    assert!(matches!(result, Err(Error::Cancelled(_))), "{result:?}");
    let events = sink.inner.events();
    assert!(events.len() < 800, "typing stopped early ({} events)", events.len());
    assert!(d.held().is_empty());
    // Every key-down has its key-up.
    let downs = events.iter().filter(|e| matches!(e, SynthEvent::Key(k) if k.down)).count();
    let ups = events.iter().filter(|e| matches!(e, SynthEvent::Key(k) if !k.down)).count();
    assert_eq!(downs, ups);
    // Later operations are not affected by the cancellation.
    d.type_text("ok").unwrap();
}

#[test]
fn an_interrupt_stops_a_timed_drag_mid_path_and_releases_only_its_button() {
    let sink = std::sync::Arc::new(HarshSink::new(true));
    let d = std::sync::Arc::new(Driver::with_sink(
        sink.clone(),
        InputConfig { timing: Timing::ZERO, ..InputConfig::default() },
    ));
    // Held by an earlier operation: an interrupt is not release_all and leaves it alone.
    d.key_down(Key::Shift, Modifiers::NONE).unwrap();
    sink.inner.take();
    let interrupt = Interrupt::new();
    let dragger = {
        let (d, interrupt) = (d.clone(), interrupt.clone());
        // ~3600 drag events over 30 s if nothing stopped it.
        let path = [p(0.0, 0.0), p(300.0, 300.0)];
        std::thread::spawn(move || {
            interrupt.run(|| d.drag(&path, MouseButton::Left, Duration::from_secs(30)))
        })
    };
    std::thread::sleep(Duration::from_millis(40));
    let tripped = std::time::Instant::now();
    interrupt.trip();
    let result = dragger.join().unwrap();
    assert!(tripped.elapsed() < Duration::from_millis(500), "stopped late: {:?}", tripped.elapsed());
    assert!(matches!(result, Err(Error::Cancelled(_))), "{result:?}");

    let steps = sink.inner.take();
    let events: Vec<SynthEvent> =
        steps.iter().filter_map(|s| if let Step::Event(e) = s { Some(*e) } else { None }).collect();
    assert!(events.len() < 100, "the drag stopped early ({} events)", events.len());
    assert!(matches!(events[1], SynthEvent::Mouse(m) if m.kind == T::LeftMouseDown));
    let last = events.last().unwrap();
    assert!(matches!(last, SynthEvent::Mouse(m) if m.kind == T::LeftMouseUp), "{last:?}");
    // Released where the pointer got to, not at the end of the path.
    let SynthEvent::Mouse(up) = last else { unreachable!() };
    assert!(up.at.x < 300.0, "released at {:?}", up.at);
    // Pauses were sliced so the trip was seen part way through one.
    assert!(steps.iter().all(|s| !matches!(s, Step::Sleep(t) if *t > Interrupt::SLICE)));
    let held = d.held();
    assert!(held.buttons.is_empty(), "{held:?}");
    assert_eq!(held.keys, [kvk::SHIFT]);

    // Outside the interrupt, the driver carries on normally.
    d.drag(&[p(1.0, 1.0), p(2.0, 2.0)], MouseButton::Left, Duration::ZERO).unwrap();
    d.release_all().unwrap();
}

#[test]
fn an_already_tripped_interrupt_sends_nothing() {
    let d = driver();
    let interrupt = Interrupt::new();
    interrupt.trip();
    let result = interrupt.run(|| d.drag(&[p(0.0, 0.0), p(9.0, 9.0)], MouseButton::Left, Duration::ZERO));
    assert!(matches!(result, Err(Error::Cancelled(_))), "{result:?}");
    assert!(shown(&d).is_empty());
    assert!(d.held().is_empty());
}

#[test]
fn operations_after_release_all_run_normally() {
    let d = driver();
    d.release_all().unwrap();
    d.click(p(1.0, 1.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    assert_eq!(shown(&d).len(), 3);
}

#[test]
fn keypad_keys_carry_the_numeric_pad_flag() {
    let d = driver();
    d.key_chord(crate::keycode::parse_chord("shift+kp_5").unwrap()).unwrap();
    let ev = d.sink().take_events();
    assert_eq!(
        ev.iter().map(show).collect::<Vec<_>>(),
        ["FlagsChanged v0x38", "KeyDown v0x57", "KeyUp^0x57", "FlagsChanged^0x38"]
    );
    assert_eq!(flags_of(&ev[1]), SHIFT | F::NUMERIC_PAD);
    d.key_chord(KeyChord::new(crate::keycode::keypad_key('*').unwrap(), Modifiers::NONE)).unwrap();
    assert_eq!(flags_of(&d.sink().take_events()[0]), F::NUMERIC_PAD);
}

// ---- held keys / auto-repeat ---------------------------------------------------------------

#[test]
fn hold_key_repeats_on_schedule_then_releases() {
    let d = driver();
    let r = KeyRepeat { initial_delay: Duration::from_millis(300), interval: Duration::from_millis(50) };
    d.hold_key(chord("shift+right"), Duration::from_millis(420), Some(r)).unwrap();
    let steps = d.sink().take();
    let rendered: Vec<String> = steps
        .iter()
        .map(|s| match s {
            Step::Event(e) => {
                let rep = if flags_of(e).contains(F::AUTOREPEAT) { "*" } else { "" };
                format!("{}{rep}", show(e))
            }
            Step::Sleep(d) => format!("sleep{}", d.as_millis()),
        })
        .collect();
    assert_eq!(
        rendered,
        [
            "FlagsChanged v0x38",
            "KeyDown v0x7c",
            "sleep300",
            "KeyDown v0x7c*",
            "sleep50",
            "KeyDown v0x7c*",
            "sleep50",
            "KeyDown v0x7c*",
            "sleep20",
            "KeyUp^0x7c",
            "FlagsChanged^0x38",
        ]
    );
    // Repeats carry the held modifiers and the key's implicit flags like the first press.
    let SynthEvent::Key(first) = steps
        .iter()
        .find_map(|s| match s {
            Step::Event(e) if flags_of(e).contains(F::AUTOREPEAT) => Some(*e),
            _ => None,
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(first.flags, SHIFT | F::NUMERIC_PAD | F::SECONDARY_FN | F::AUTOREPEAT);
    assert!(d.held().is_empty());
}

#[test]
fn hold_key_without_repeat_or_shorter_than_delay_sends_one_press() {
    let d = driver();
    d.hold_key(chord("a"), Duration::from_millis(100), None).unwrap();
    assert_eq!(d.sink().take().len(), 3, "down, sleep, up");
    d.hold_key(chord("a"), Duration::from_millis(100), Some(KeyRepeat::default())).unwrap();
    let ev = d.sink().take_events();
    assert_eq!(ev.len(), 2);
    assert!(!flags_of(&ev[0]).contains(F::AUTOREPEAT));
}

#[test]
fn modifier_and_unicode_holds() {
    let d = driver();
    // Modifiers never auto-repeat.
    d.hold_key(chord("shift"), Duration::from_secs(2), Some(KeyRepeat::default())).unwrap();
    assert_eq!(shown(&d), ["FlagsChanged v0x38", "FlagsChanged^0x38"]);
    // A character with no key on the layout repeats its Unicode payload.
    let r = KeyRepeat { initial_delay: Duration::from_millis(10), interval: Duration::from_millis(10) };
    d.hold_key(KeyChord::new(Key::Char('é'), Modifiers::NONE), Duration::from_millis(25), Some(r)).unwrap();
    assert_eq!(shown(&d), ["KeyDown v0x0\"é\"", "KeyDown v0x0\"é\"", "KeyDown v0x0\"é\"", "KeyUp^0x0\"é\""]);
}

#[test]
fn hold_key_failure_mid_repeat_releases() {
    let d = driver();
    let r = KeyRepeat { initial_delay: Duration::from_millis(10), interval: Duration::from_millis(10) };
    d.sink().fail_post_after(3); // cmd down, 'a' down, repeat, [repeat fails]
    assert!(d.hold_key(chord("cmd+a"), Duration::from_millis(100), Some(r)).is_err());
    assert!(d.held().is_empty());
    let ev = shown(&d);
    assert_eq!(&ev[ev.len() - 2..], ["KeyUp^0x0", "FlagsChanged^0x37"]);
}

// ---- paste strategy and per-app quirks -----------------------------------------------------

fn paste_driver(
    pb: std::sync::Arc<crate::pasteboard::MemoryPasteboard>,
    opts: PasteOptions,
) -> Driver<RecordingSink> {
    let d = driver();
    d.update_config(|c| c.text.strategy = TextStrategy::Paste(opts));
    d.set_pasteboard(Some(pb));
    d
}

#[test]
fn paste_strategy_saves_pastes_and_restores() {
    use crate::pasteboard::MemoryPasteboard;
    let pb = std::sync::Arc::new(MemoryPasteboard::with_text("user clipboard"));
    let opts = PasteOptions { min_chars: 5, ..PasteOptions::default() };
    let d = paste_driver(pb.clone(), opts);
    d.type_text("hello\nworld").unwrap();
    let steps = d.sink().take();
    let rendered: Vec<String> = steps
        .iter()
        .map(|s| match s {
            Step::Event(e) => show(e),
            Step::Sleep(d) => format!("sleep{}", d.as_millis()),
        })
        .collect();
    assert_eq!(
        rendered,
        ["FlagsChanged v0x37", "KeyDown v0x9", "KeyUp^0x9", "FlagsChanged^0x37", "sleep250"]
    );
    assert_eq!(pb.contents().text(), Some("user clipboard"), "restored");
}

#[test]
fn paste_strategy_falls_back_to_keys() {
    use crate::pasteboard::MemoryPasteboard;
    let opts = PasteOptions { min_chars: 10, ..PasteOptions::default() };
    // Short text is typed.
    let pb = std::sync::Arc::new(MemoryPasteboard::with_text("clip"));
    let d = paste_driver(pb.clone(), opts);
    d.type_text("short").unwrap();
    assert_eq!(shown(&d), ["KeyDown v0x0\"short\"", "KeyUp^0x0\"short\""]);
    // A read that could prompt is never attempted with IfSilent.
    let mut prompting = MemoryPasteboard::with_text("clip");
    prompting.set_read_may_prompt(true);
    let prompting = std::sync::Arc::new(prompting);
    let d = paste_driver(prompting.clone(), opts);
    d.type_text("long enough to paste").unwrap();
    assert_eq!(shown(&d).len(), 2, "typed as one Unicode event");
    assert_eq!(prompting.change_count(), 0, "pasteboard untouched");
    // ...but Always does read it.
    let d = paste_driver(prompting.clone(), PasteOptions { restore: PasteRestore::Always, ..opts });
    d.type_text("long enough to paste").unwrap();
    assert_eq!(prompting.contents().text(), Some("clip"));
    // No pasteboard configured: keys.
    let d = driver();
    d.update_config(|c| c.text.strategy = TextStrategy::Paste(opts));
    d.type_text("long enough to paste").unwrap();
    assert_eq!(shown(&d).len(), 2);
}

#[test]
fn paste_never_restore_leaves_text_and_external_copy_wins() {
    use crate::pasteboard::{MemoryPasteboard, Pasteboard};
    let opts = PasteOptions { min_chars: 1, restore: PasteRestore::Never, ..PasteOptions::default() };
    let pb = std::sync::Arc::new(MemoryPasteboard::with_text("clip"));
    let d = paste_driver(pb.clone(), opts);
    d.type_text("pasted").unwrap();
    assert_eq!(pb.contents().text(), Some("pasted"));
    assert!(!d.sink().take().iter().any(|s| matches!(s, Step::Sleep(_))), "no restore wait");

    /// Copies something "externally" while the driver waits to restore.
    struct CopyDuringWait(std::sync::Arc<MemoryPasteboard>, RecordingSink);
    impl EventSink for CopyDuringWait {
        fn post(&self, e: &SynthEvent) -> cu_core::Result<()> {
            self.1.post(e)
        }
        fn sleep(&self, _d: Duration) {
            self.0.external_write("user copied this meanwhile");
        }
        fn cursor_position(&self) -> cu_core::Result<Point> {
            self.1.cursor_position()
        }
        fn layout_lookup(&self, c: char) -> Option<crate::keycode::KeyStroke> {
            self.1.layout_lookup(c)
        }
    }
    let pb = std::sync::Arc::new(MemoryPasteboard::with_text("old"));
    let d = Driver::with_sink(CopyDuringWait(pb.clone(), RecordingSink::new()), InputConfig::default());
    d.update_config(|c| {
        c.text.strategy = TextStrategy::Paste(PasteOptions { min_chars: 1, ..PasteOptions::default() })
    });
    d.set_pasteboard(Some(pb.clone()));
    d.type_text("x").unwrap();
    assert_eq!(pb.contents().text(), Some("user copied this meanwhile"), "never clobber a newer copy");
    assert!(pb.change_count() > 0);
}

#[test]
fn paste_failure_restores_immediately_and_releases_cmd() {
    use crate::pasteboard::MemoryPasteboard;
    let pb = std::sync::Arc::new(MemoryPasteboard::with_text("clip"));
    let d = paste_driver(pb.clone(), PasteOptions { min_chars: 1, ..PasteOptions::default() });
    d.sink().fail_post_after(1); // cmd down ok, 'v' down fails
    assert!(d.type_text("abc").is_err());
    assert!(d.held().is_empty());
    assert_eq!(pb.contents().text(), Some("clip"));
    assert!(!d.sink().take().iter().any(|s| matches!(s, Step::Sleep(_))));
}

#[test]
fn type_text_with_and_for_app_use_per_call_options() {
    let d = driver();
    let opts = TextOptions { layout_keycodes: true, ..TextOptions::default() };
    d.type_text_with("aB", opts).unwrap();
    assert_eq!(shown(&d), ["KeyDown v0x0\"a\"", "KeyUp^0x0\"a\"", "KeyDown v0xb\"B\"", "KeyUp^0xb\"B\""]);
    assert!(!d.config().text.layout_keycodes, "config unchanged");
    let quirks = crate::quirks::QuirkTable::new().get("com.microsoft.rdc.macos");
    d.type_text_for_app("ab", &quirks).unwrap();
    let steps = d.sink().take();
    assert!(steps.contains(&Step::Sleep(Duration::from_millis(8))), "quirk delay applies: {steps:?}");
    assert_eq!(steps.iter().filter(|s| matches!(s, Step::Event(_))).count(), 4, "one key per char");
    assert_eq!(d.config().timing.type_delay, Duration::ZERO, "config unchanged");
}

// ---- background target refusal (simulated by the recording sink) ---------------------------

#[test]
fn background_click_outside_the_window_is_refused_and_posts_nothing() {
    use cu_core::{Rect, WindowId};
    let d = driver();
    d.sink().set_window_target(Some(crate::WindowTarget::window(
        42,
        WindowId(1),
        Rect::new(0.0, 0.0, 100.0, 100.0),
    )));
    let r = d.click(p(150.0, 50.0), MouseButton::Left, 1, Modifiers::NONE);
    assert!(matches!(r, Err(Error::Blocked(_))), "{r:?}");
    assert!(d.sink().events().is_empty());
    d.click(p(50.0, 50.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    assert_eq!(shown(&d).len(), 3);
}

#[test]
fn background_drag_leaving_the_window_still_releases_the_button() {
    use cu_core::{Rect, WindowId};
    let d = driver();
    d.sink().set_window_target(Some(crate::WindowTarget::window(
        42,
        WindowId(1),
        Rect::new(0.0, 0.0, 100.0, 100.0),
    )));
    let r = d.drag(&[p(10.0, 10.0), p(50.0, 50.0), p(500.0, 50.0)], MouseButton::Left, Duration::ZERO);
    assert!(matches!(r, Err(Error::Blocked(_))));
    assert_eq!(
        shown(&d),
        [
            "MouseMoved@10,10 b0 c0",
            "LeftMouseDown@10,10 b0 c1",
            "LeftMouseDragged@50,50 b0 c1",
            "LeftMouseUp@50,50 b0 c1"
        ],
        "the release goes where the last accepted event went, and is never refused"
    );
    assert!(d.held().is_empty());
}
