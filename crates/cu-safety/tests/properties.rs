//! Property tests: whatever sequence of key presses, releases, chords and text a model sends,
//! a denied chord never reaches the system; whatever the spelling, a denied chord is refused;
//! whatever the point, an off-limits region is never touched.

use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{Action, Key, KeyChord, Modifiers, MouseButton, Point, Rect};
use cu_safety::{CompiledPolicy, GuardedBackend, Op, Policy};
use proptest::prelude::*;

fn modifiers() -> impl Strategy<Value = Modifiers> {
    (any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>())
        .prop_map(|(cmd, shift, alt, ctrl)| Modifiers { cmd, shift, alt, ctrl, function: false })
}

fn keys() -> impl Strategy<Value = Key> {
    prop::sample::select(vec![
        Key::Command,
        Key::Shift,
        Key::Alt,
        Key::Control,
        Key::Raw(55), // left command
        Key::Raw(59), // left control
        Key::Char('a'),
        Key::Char('q'),
        Key::Char('Q'),
        Key::Raw(12), // q
        Key::Raw(0),  // a
        Key::Return,
    ])
}

#[derive(Debug, Clone)]
enum Step {
    /// The low-level `key_down`, which may carry modifiers the driver holds with the key.
    Down(Key, Modifiers),
    Up(Key),
    Chord(Key, Modifiers),
    ActionDown(Key),
    Type,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let step = prop_oneof![
        (keys(), modifiers()).prop_map(|(k, m)| Step::Down(k, m)),
        keys().prop_map(Step::Up),
        (keys(), modifiers()).prop_map(|(k, m)| Step::Chord(k, m)),
        keys().prop_map(Step::ActionDown),
        Just(Step::Type),
    ];
    prop::collection::vec(step, 1..24)
}

/// The modifier a key is, as the driver presses it.
fn modifier_key(key: Key) -> Option<Modifiers> {
    Some(match key {
        Key::Command | Key::Raw(54 | 55) => Modifiers::CMD,
        Key::Shift | Key::Raw(56 | 60) => Modifiers::SHIFT,
        Key::Alt | Key::Raw(58 | 61) => Modifiers::ALT,
        Key::Control | Key::Raw(59 | 62) => Modifiers::CTRL,
        _ => return None,
    })
}

/// The shortcut modifier for `cmd+q`: cmd, and on Windows (where cmd is Ctrl) ctrl too.
fn shortcut(m: Modifiers) -> bool {
    m.cmd || (cfg!(windows) && m.ctrl)
}

/// Replays the events that reached the "system" the way a driver holds keys (a key down holds
/// its modifiers until the key comes up) and reports the first `cmd+q` or text typed with cmd.
fn first_violation(events: &[InputEvent]) -> Option<String> {
    let mut held: Vec<(Key, Modifiers)> = Vec::new();
    let physical = |held: &[(Key, Modifiers)]| {
        held.iter()
            .map(|(k, m)| modifier_key(*k).unwrap_or(Modifiers::NONE).union(*m))
            .fold(Modifiers::NONE, Modifiers::union)
    };
    for event in events {
        match event {
            InputEvent::KeyDown { key, modifiers } => {
                let now = physical(&held).union(*modifiers);
                if matches!(key, Key::Char('q' | 'Q') | Key::Raw(12)) && shortcut(now) {
                    return Some(format!("{key:?} with {now:?}"));
                }
                held.push((*key, *modifiers));
            }
            InputEvent::KeyUp { key, .. } => {
                if let Some(i) = held.iter().rposition(|(k, _)| k == key) {
                    held.remove(i);
                }
            }
            InputEvent::TypeText(text) => {
                let now = physical(&held);
                if now.cmd || now.ctrl || now.alt {
                    return Some(format!("typed {text:?} with {now:?}"));
                }
            }
            _ => {}
        }
    }
    None
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    /// No sequence of presses, releases, chords and text delivers `cmd+q`.
    #[test]
    fn no_sequence_assembles_a_denied_chord(steps in steps()) {
        let mock = MockComputer::new();
        let mut policy = Policy::default();
        policy.limits.actions_per_second = 0.0;
        policy.keys.allow_raw_keycodes = true;
        policy.keys.deny_chords.push("cmd+q".parse().unwrap());
        let guard = GuardedBackend::new(mock.backend(), policy).unwrap();
        let backend = guard.backend();
        for step in &steps {
            let _ = match *step {
                Step::Down(k, m) => backend.input.key_down(k, m),
                Step::Up(k) => backend.input.key_up(k, Modifiers::NONE),
                Step::Chord(k, m) => backend.perform(&Action::Key { chord: KeyChord::new(k, m) }),
                Step::ActionDown(k) => backend.perform(&Action::KeyDown { key: k }),
                Step::Type => backend.perform(&Action::type_text("q")),
            };
        }
        let events = mock.events();
        prop_assert_eq!(first_violation(&events), None, "{:?}", events);
    }

    /// A denied chord is refused in every spelling: extra modifiers, upper case, raw keycode.
    #[test]
    fn denied_chords_in_any_spelling(letter in 0usize..26, extra in modifiers()) {
        const US: [u16; 26] =
            [0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16, 6];
        let c = char::from(b'a' + letter as u8);
        let mut policy = Policy::default();
        policy.keys.allow_raw_keycodes = true;
        policy.keys.deny_chords = vec![KeyChord::new(Key::Char(c), Modifiers::CMD)];
        let compiled = CompiledPolicy::new(policy).unwrap();
        let held = extra.union(Modifiers::CMD);
        for key in [Key::Char(c), Key::Char(c.to_ascii_uppercase()), Key::Raw(US[letter])] {
            let d = compiled.check_static(&Op::Key { chord: KeyChord::new(key, held) });
            prop_assert!(!d.is_allow(), "{:?} with {:?}: {:?}", key, held, d);
        }
    }

    /// Points inside an off-limits region, and drags whose segments cross it, are refused.
    #[test]
    fn regions_hold_for_points_and_segments(
        (x, y, w, h) in (0.0f64..1000.0, 0.0f64..700.0, 1.0f64..200.0, 1.0f64..200.0),
        (fx, fy) in (0.0f64..1.0, 0.0f64..1.0),
        (ax, ay, t) in (-500.0f64..1500.0, -500.0f64..1500.0, 0.0f64..=1.0),
    ) {
        let region = Rect::new(x, y, w, h);
        let mut policy = Policy::default();
        policy.regions.deny = vec![region];
        let compiled = CompiledPolicy::new(policy).unwrap();
        let inside = Point::new(x + fx * w * 0.999, y + fy * h * 0.999);
        let click = Op::Click { at: inside, button: MouseButton::Left, count: 1 };
        prop_assert!(!compiled.check_static(&click).is_allow());
        // A segment from anywhere through `inside`, extended past it.
        let a = Point::new(ax, ay);
        let b = Point::new(inside.x + (inside.x - ax) * t, inside.y + (inside.y - ay) * t);
        let path = [a, b];
        let drag = Op::Drag { path: &path, button: MouseButton::Left };
        prop_assert!(!compiled.check_static(&drag).is_allow(), "{:?} -> {:?} vs {:?}", a, b, region);
    }
}
