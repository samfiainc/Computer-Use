//! Construction-only tests: build real `CGEvent`s and read their fields back. Nothing here
//! posts an event. The single live test is `#[ignore]`d and additionally gated on
//! `CU_LIVE_TESTS=1`.

use cu_core::Point;
use objc2_core_graphics::{CGEvent, CGEventField};

use super::*;
use crate::event::{EventType, KeyEvent, MouseEvent, ScrollEvent, UnicodeChunk};
use crate::keycode::{implicit_flags, kvk, us_ansi_lookup, Modifier, US_ANSI};

fn sink() -> CgSink {
    CgSink::new(PostOptions::default()).expect("event source")
}

/// A sink whose source has a private state table, so CoreGraphics' own flags are not mixed
/// with whatever modifiers the person at this Mac is physically holding.
fn private_sink() -> CgSink {
    CgSink::new(PostOptions { source: SourceState::Private, ..PostOptions::default() }).expect("event source")
}

fn int(e: &CGEvent, f: CGEventField) -> i64 {
    CGEvent::integer_value_field(Some(e), f)
}

fn unicode_of(e: &CGEvent) -> String {
    let mut buf = [0u16; 64];
    let mut len = 0;
    // SAFETY: buffer and length pointers are valid for the sizes given.
    unsafe { CGEvent::keyboard_get_unicode_string(Some(e), buf.len() as _, &mut len, buf.as_mut_ptr()) };
    String::from_utf16_lossy(&buf[..len as usize])
}

const SHIFT_L: Flags = Flags(Flags::SHIFT.0 | Flags::DEVICE_LSHIFT.0);

#[test]
fn mouse_events_round_trip() {
    let s = sink();
    for (kind, button, click) in [
        (EventType::LeftMouseDown, 0, 2),
        (EventType::RightMouseUp, 1, 1),
        (EventType::OtherMouseDown, 2, 1),
        (EventType::OtherMouseDragged, 4, 1),
        (EventType::MouseMoved, 0, 0),
    ] {
        let ev = SynthEvent::Mouse(MouseEvent {
            kind,
            at: Point::new(123.5, -40.25),
            button,
            click_state: click,
            flags: SHIFT_L,
            delta: (12.0, -3.0),
        });
        let e = s.construct(&ev).unwrap();
        assert_eq!(CGEvent::r#type(Some(&e)).0, kind.raw());
        let loc = CGEvent::location(Some(&e));
        assert_eq!((loc.x, loc.y), (123.5, -40.25), "global top-left points pass through unchanged");
        assert_eq!(int(&e, CGEventField::MouseEventClickState), click);
        assert_eq!(int(&e, CGEventField::MouseEventButtonNumber), i64::from(button));
        assert_eq!(CGEvent::flags(Some(&e)).0 & Flags::MANAGED.0, SHIFT_L.0);
        assert_eq!(int(&e, CGEventField::EventSourceUserData), SYNTHETIC_USER_DATA);
        assert_eq!(int(&e, CGEventField::MouseEventDeltaX), 12);
        assert_eq!(int(&e, CGEventField::MouseEventDeltaY), -3);
    }
}

#[test]
fn keyboard_events_round_trip() {
    // The HID-state source would mix in modifiers physically held right now; ours replace them.
    let s = sink();
    let down = s
        .construct(&SynthEvent::Key(KeyEvent {
            kind: EventType::KeyDown,
            keycode: kvk::ANSI_C,
            down: true,
            flags: Flags(Flags::COMMAND.0 | Flags::DEVICE_LCMD.0),
            unicode: None,
        }))
        .unwrap();
    assert_eq!(CGEvent::r#type(Some(&down)).0, EventType::KeyDown.raw());
    assert_eq!(int(&down, CGEventField::KeyboardEventKeycode), i64::from(kvk::ANSI_C));
    assert_eq!(CGEvent::flags(Some(&down)).0 & Flags::MANAGED.0, Flags::COMMAND.0 | Flags::DEVICE_LCMD.0);
    assert_eq!(int(&down, CGEventField::EventSourceUserData), SYNTHETIC_USER_DATA);

    let up = s
        .construct(&SynthEvent::Key(KeyEvent {
            kind: EventType::KeyUp,
            keycode: kvk::RETURN,
            down: false,
            flags: Flags::NONE,
            unicode: None,
        }))
        .unwrap();
    assert_eq!(CGEvent::r#type(Some(&up)).0, EventType::KeyUp.raw());
    assert_eq!(CGEvent::flags(Some(&up)).0 & Flags::MANAGED.0, 0, "no stale modifier bits");
}

#[test]
fn unicode_payload_round_trips() {
    let s = sink();
    for text in ["a", "é", "👋🏽", "hello wörld 你好!!", "👨‍👩‍👧‍👦"] {
        let chunk = UnicodeChunk::new(text).unwrap();
        let e = s
            .construct(&SynthEvent::Key(KeyEvent {
                kind: EventType::KeyDown,
                keycode: crate::keycode::UNICODE_KEYCODE,
                down: true,
                flags: Flags::NONE,
                unicode: Some(chunk),
            }))
            .unwrap();
        assert_eq!(unicode_of(&e), text);
    }
}

#[test]
fn modifier_keys_become_flags_changed_with_matching_device_bits() {
    let s = private_sink();
    for code in [
        kvk::COMMAND,
        kvk::RIGHT_COMMAND,
        kvk::SHIFT,
        kvk::RIGHT_SHIFT,
        kvk::OPTION,
        kvk::RIGHT_OPTION,
        kvk::CONTROL,
        kvk::RIGHT_CONTROL,
        kvk::FUNCTION,
    ] {
        // What CoreGraphics itself produces for this key...
        let raw = CGEvent::new_keyboard_event(Some(&s.source.0), code, true).unwrap();
        assert_eq!(CGEvent::r#type(Some(&raw)).0, EventType::FlagsChanged.raw(), "{code:#x}");
        let cg_bits = CGEvent::flags(Some(&raw)).0 & Flags::MANAGED.0;
        // ...matches our model of it.
        assert_eq!(cg_bits, Modifier::flags_for_keycode(code).0, "keycode {code:#x}");
        let ours = s
            .construct(&SynthEvent::Key(KeyEvent {
                kind: EventType::FlagsChanged,
                keycode: code,
                down: true,
                flags: Modifier::flags_for_keycode(code),
                unicode: None,
            }))
            .unwrap();
        assert_eq!(CGEvent::r#type(Some(&ours)).0, EventType::FlagsChanged.raw());
        assert_eq!(CGEvent::flags(Some(&ours)).0 & Flags::MANAGED.0, cg_bits);
    }
}

#[test]
fn implicit_flags_match_what_coregraphics_sets() {
    let s = private_sink();
    let class = Flags::NUMERIC_PAD.0 | Flags::SECONDARY_FN.0 | Flags::HELP.0;
    for code in 0u16..0x80 {
        if Modifier::from_keycode(code).is_some() || code == kvk::CAPS_LOCK {
            continue;
        }
        let raw = CGEvent::new_keyboard_event(Some(&s.source.0), code, true).unwrap();
        let cg = CGEvent::flags(Some(&raw)).0 & class;
        assert_eq!(implicit_flags(code).0, cg, "keycode {code:#x}");
    }
}

#[test]
fn caps_lock_is_flags_changed_in_coregraphics_too() {
    let s = sink();
    let raw = CGEvent::new_keyboard_event(Some(&s.source.0), kvk::CAPS_LOCK, true).unwrap();
    assert_eq!(CGEvent::r#type(Some(&raw)).0, EventType::FlagsChanged.raw());
}

#[test]
fn scroll_events_are_pixel_precise_and_momentum_free() {
    let s = sink();
    let e = s
        .construct(&SynthEvent::Scroll(ScrollEvent {
            at: Some(Point::new(50.0, 60.0)),
            wheel_y: -37,
            wheel_x: 5,
            flags: Flags::NONE,
        }))
        .unwrap();
    assert_eq!(CGEvent::r#type(Some(&e)).0, EventType::ScrollWheel.raw());
    assert_eq!(int(&e, CGEventField::ScrollWheelEventPointDeltaAxis1), -37);
    assert_eq!(int(&e, CGEventField::ScrollWheelEventPointDeltaAxis2), 5);
    assert_eq!(int(&e, CGEventField::ScrollWheelEventIsContinuous), 1);
    assert_eq!(int(&e, CGEventField::ScrollWheelEventMomentumPhase), 0);
    assert_eq!(int(&e, CGEventField::ScrollWheelEventScrollPhase), 0);
    let loc = CGEvent::location(Some(&e));
    assert_eq!((loc.x, loc.y), (50.0, 60.0));
}

#[test]
fn media_events_are_system_defined_aux_buttons() {
    let s = sink();
    for down in [true, false] {
        let m = MediaEvent { key: crate::keycode::nx::PLAY, down };
        let e = s.construct(&SynthEvent::Media(m)).unwrap();
        assert_eq!(CGEvent::r#type(Some(&e)).0, EventType::SystemDefined.raw());
        let ns = NSEvent::eventWithCGEvent(&e).expect("NSEvent from CGEvent");
        assert_eq!(ns.r#type(), NSEventType::SystemDefined);
        assert_eq!(ns.subtype().0, 8);
        assert_eq!(ns.data1() as i64, m.data1());
        assert_eq!(int(&e, CGEventField::EventSourceUserData), SYNTHETIC_USER_DATA);
    }
}

#[test]
fn media_events_construct_off_the_main_thread() {
    std::thread::spawn(|| {
        let s = sink();
        s.construct(&SynthEvent::Media(MediaEvent { key: 0, down: true })).unwrap();
    })
    .join()
    .unwrap();
}

#[test]
fn cursor_position_is_readable() {
    let p = sink().cursor_position().unwrap();
    assert!(p.x.is_finite() && p.y.is_finite());
}

#[test]
fn access_check_is_clean_either_way() {
    // Read-only; never prompts. This terminal may or may not have the permission.
    match check_access() {
        Ok(()) => assert!(has_post_access()),
        Err(e) => {
            assert!(matches!(e, Error::PermissionDenied(Permission::Accessibility)));
            assert!(sink().check_access().is_err());
        }
    }
}

#[test]
fn post_target_round_trips() {
    let s = sink();
    for t in [
        PostTarget::Hid,
        PostTarget::Session,
        PostTarget::AnnotatedSession,
        PostTarget::Pid(0),
        PostTarget::Pid(4242),
    ] {
        s.set_target(t);
        assert_eq!(s.target(), t);
    }
}

#[test]
fn system_layout_reverse_map() {
    let s = sink();
    // Holds on every layout: lowercase letters that exist are reachable without Option.
    let a = s.layout_lookup('a');
    if let Some(ks) = a {
        assert!(!ks.mods.has(Modifier::Alt));
    }
    // Control characters and function-key private-use chars are never mapped.
    assert_eq!(s.layout_lookup('\u{1b}'), None);
    assert_eq!(s.layout_lookup('\u{F700}'), None);
    // Lookups are cached: a second lookup returns the same answer.
    assert_eq!(s.layout_lookup('a'), a);
    s.invalidate_layout_cache();
    assert_eq!(s.layout_lookup('a'), a);

    // On a US layout (this development machine), the TIS map equals the static ANSI table.
    let looks_us = [
        ('a', kvk::ANSI_A),
        ('q', kvk::ANSI_Q),
        ('z', kvk::ANSI_Z),
        ('y', kvk::ANSI_Y),
        (';', kvk::ANSI_SEMICOLON),
    ]
    .iter()
    .all(|&(c, code)| s.layout_lookup(c).map(|k| k.code) == Some(code));
    if looks_us {
        for &(c, ..) in US_ANSI {
            assert_eq!(s.layout_lookup(c), us_ansi_lookup(c), "{c:?}");
        }
        // Option-layer characters resolve too, preferring the main block over the keypad.
        assert!(s.layout_lookup('å').is_some_and(|k| k.mods.has(Modifier::Alt)));
        assert!(s.layout_lookup('*').is_some_and(|k| k.code == kvk::ANSI_8));
    }
}

#[test]
fn layout_lookup_works_off_the_main_thread() {
    let s = std::sync::Arc::new(sink());
    let main = s.layout_lookup('a');
    let s2 = s.clone();
    let bg = std::thread::spawn(move || {
        s2.invalidate_layout_cache();
        s2.layout_lookup('a')
    })
    .join()
    .unwrap();
    assert_eq!(main, bg);
}

/// HIToolbox aborts the process on concurrent TIS calls; many sinks on many threads must be
/// safe, including while keyboard events (which consult the layout) are being built.
#[test]
fn concurrent_layout_lookups_and_key_construction_do_not_abort() {
    let threads: Vec<_> = (0..8)
        .map(|i| {
            std::thread::spawn(move || {
                let s = sink();
                for n in 0..200 {
                    if n % 50 == 0 {
                        s.invalidate_layout_cache();
                    }
                    let _ = s.layout_lookup(if i % 2 == 0 { 'a' } else { '?' });
                    let ev = SynthEvent::Key(KeyEvent {
                        kind: EventType::KeyDown,
                        keycode: (n % 50) as u16,
                        down: true,
                        flags: Flags::NONE,
                        unicode: None,
                    });
                    s.construct(&ev).unwrap();
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
}

/// Posts one real mouse-move event to where the cursor already is. Never run by default.
#[test]
#[ignore = "posts a real input event; run only with CU_LIVE_TESTS=1 on a machine you own"]
fn live_noop_mouse_move() {
    if std::env::var("CU_LIVE_TESTS").as_deref() != Ok("1") {
        return;
    }
    use cu_core::InputDriver;
    let input = crate::SystemInput::new().unwrap();
    let here = input.cursor_position().unwrap();
    input.mouse_move(here).unwrap();
    let after = input.cursor_position().unwrap();
    assert!((after.x - here.x).abs() < 1.0 && (after.y - here.y).abs() < 1.0);
}

#[test]
fn autorepeat_marker_sets_the_field_and_never_reaches_the_flags() {
    let s = private_sink();
    for repeat in [false, true] {
        let flags = if repeat { Flags::SHIFT | Flags::AUTOREPEAT } else { Flags::SHIFT };
        let e = s
            .construct(&SynthEvent::Key(KeyEvent {
                kind: EventType::KeyDown,
                keycode: kvk::ANSI_A,
                down: true,
                flags,
                unicode: None,
            }))
            .unwrap();
        assert_eq!(int(&e, CGEventField::KeyboardEventAutorepeat), i64::from(repeat));
        let cg = CGEvent::flags(Some(&e)).0;
        assert_eq!(cg & Flags::AUTOREPEAT.0, 0, "pseudo flag stripped");
        assert_eq!(cg & Flags::MANAGED.0, Flags::SHIFT.0);
    }
}

/// Uses a private, uniquely named pasteboard: the user's clipboard is never read or written.
#[test]
fn unique_pasteboard_save_write_restore() {
    use crate::pasteboard::{Pasteboard, PasteboardContents, TYPE_CONCEALED, TYPE_STRING, TYPE_TRANSIENT};
    let pb = SystemPasteboard::unique();
    assert!(!pb.name().to_ascii_lowercase().contains("general"), "{}", pb.name());
    assert!(!pb.read_may_prompt());
    let before = pb.change_count();
    let custom = "com.example.cu-input.test".to_string();
    let original = PasteboardContents {
        items: vec![
            vec![(TYPE_STRING.to_string(), b"first item".to_vec()), (custom.clone(), vec![0, 1, 2, 255])],
            vec![(TYPE_STRING.to_string(), "second ✓".as_bytes().to_vec())],
        ],
    };
    let c1 = pb.restore(&original).unwrap();
    assert!(c1 > before);
    let saved = pb.save().unwrap();
    assert_eq!(saved.items.len(), 2);
    assert_eq!(saved.text(), Some("first item"));
    assert!(saved.items[0].contains(&(custom.clone(), vec![0, 1, 2, 255])));

    let c2 = pb.write_text("pasted ✨ text").unwrap();
    assert!(c2 > c1);
    assert_eq!(pb.change_count(), c2);
    let now = pb.save().unwrap();
    assert_eq!(now.text(), Some("pasted ✨ text"));
    assert!(now.items[0].iter().any(|(t, _)| t == TYPE_TRANSIENT));
    assert!(now.items[0].iter().any(|(t, _)| t == TYPE_CONCEALED));

    pb.restore(&saved).unwrap();
    let back = pb.save().unwrap();
    assert_eq!(back.text(), Some("first item"));
    assert!(back.items[0].contains(&(custom, vec![0, 1, 2, 255])));
    assert_eq!(back.items[1].iter().find(|(t, _)| t == TYPE_STRING).unwrap().1, "second ✓".as_bytes());

    pb.restore(&PasteboardContents::default()).unwrap();
    assert!(pb.save().unwrap().is_empty());
}

/// Paste typing end to end against a private pasteboard and the recording sink: nothing is
/// posted and the user's clipboard is not involved.
#[test]
fn paste_typing_round_trips_through_a_private_pasteboard() {
    use crate::pasteboard::Pasteboard;
    use crate::{Driver, InputConfig, PasteOptions, RecordingSink, TextStrategy};
    let pb = std::sync::Arc::new(SystemPasteboard::unique());
    pb.write_text("previous clipboard").unwrap();
    let d = Driver::with_sink(RecordingSink::new(), InputConfig::default());
    d.update_config(|c| {
        c.text.strategy = TextStrategy::Paste(PasteOptions { min_chars: 1, ..Default::default() })
    });
    d.set_pasteboard(Some(pb.clone()));
    cu_core::InputDriver::type_text(&d, "a long paragraph\nwith a newline").unwrap();
    assert_eq!(d.sink().events().len(), 4, "cmd down, v down, v up, cmd up");
    assert_eq!(pb.save().unwrap().text(), Some("previous clipboard"));
}

// ---- background (per-process) delivery: construction only, nothing is posted -------------

mod background_construction {
    use super::*;
    use crate::background::{PidRoute, WindowTarget};
    use cu_core::{Rect, WindowId};

    const TARGET: WindowTarget =
        WindowTarget::window(4242, WindowId(321), Rect::new(100.0, 100.0, 400.0, 300.0));

    fn click_at(x: f64, y: f64) -> SynthEvent {
        SynthEvent::Mouse(MouseEvent {
            kind: EventType::LeftMouseDown,
            at: Point::new(x, y),
            button: 0,
            click_state: 1,
            flags: Flags::NONE,
            delta: (0.0, 0.0),
        })
    }

    #[test]
    fn mouse_events_carry_pid_and_window_routing_fields() {
        let s = private_sink();
        let e = s.construct_for_window(&click_at(150.0, 120.0), &TARGET).unwrap();
        assert_eq!(int(&e, CGEventField::EventTargetUnixProcessID), 4242);
        assert_eq!(int(&e, CGEventField::MouseEventWindowUnderMousePointer), 321);
        assert_eq!(int(&e, CGEventField::MouseEventWindowUnderMousePointerThatCanHandleThisEvent), 321);
        assert_eq!(int(&e, CGEventField(FIELD_WINDOW_NUMBER)), 321, "undocumented field round-trips");
        let loc = CGEvent::location(Some(&e));
        assert_eq!((loc.x, loc.y), (150.0, 120.0), "location stays global; AppKit localises it");
        assert_eq!(int(&e, CGEventField::EventSourceUserData), SYNTHETIC_USER_DATA);
    }

    #[test]
    fn outside_points_are_refused_before_construction() {
        let s = private_sink();
        let r = s.construct_for_window(&click_at(50.0, 50.0), &TARGET);
        assert!(matches!(r, Err(Error::Blocked(_))), "{:?}", r.err());
    }

    #[test]
    fn scroll_without_location_targets_the_window_centre() {
        let s = private_sink();
        let ev = SynthEvent::Scroll(ScrollEvent { at: None, wheel_y: -30, wheel_x: 0, flags: Flags::NONE });
        let e = s.construct_for_window(&ev, &TARGET).unwrap();
        let loc = CGEvent::location(Some(&e));
        assert_eq!((loc.x, loc.y), (300.0, 250.0));
        // Fields 91/92 only exist on mouse events; the window number does stick on scrolls.
        assert_eq!(int(&e, CGEventField(FIELD_WINDOW_NUMBER)), 321);
    }

    #[test]
    fn key_events_carry_pid_only() {
        let s = private_sink();
        let ev = SynthEvent::Key(KeyEvent {
            kind: EventType::KeyDown,
            keycode: kvk::ANSI_A,
            down: true,
            flags: Flags::NONE,
            unicode: None,
        });
        let e = s.construct_for_window(&ev, &TARGET).unwrap();
        assert_eq!(int(&e, CGEventField::EventTargetUnixProcessID), 4242);
        assert_eq!(int(&e, CGEventField::MouseEventWindowUnderMousePointer), 0);
    }

    #[test]
    fn window_target_state_and_virtual_cursor() {
        let s = sink();
        assert_eq!(s.last_route(), None);
        s.set_window_target(Some(TARGET));
        assert_eq!(s.target(), PostTarget::Pid(4242));
        assert_eq!(s.window_target(), Some(TARGET));
        assert_eq!(s.virtual_cursor(), None);
        // With no background event sent yet, the "cursor" is the window centre, not the real one.
        assert_eq!(s.cursor_position().unwrap(), Point::new(300.0, 250.0));
        // Switching to HID forgets the window.
        s.set_target(PostTarget::Hid);
        assert_eq!(s.window_target(), None);
        s.set_window_target(Some(TARGET));
        s.set_window_target(None);
        assert_eq!(s.target(), PostTarget::Pid(4242), "None forgets the window, keeps the pid");
    }

    #[test]
    fn skylight_route_needs_the_feature() {
        let s = sink();
        assert_eq!(s.pid_route(), PidRoute::Public);
        let r = s.set_pid_route(PidRoute::SkyLight);
        if cfg!(feature = "skylight") {
            assert!(r.is_ok());
            assert_eq!(s.pid_route(), PidRoute::SkyLight);
        } else {
            assert!(matches!(r, Err(Error::Unsupported(_))));
            assert_eq!(s.pid_route(), PidRoute::Public);
        }
    }

    #[test]
    fn macos_version_is_known() {
        let v = macos_major_version();
        assert!(v >= 11, "kern.osproductversion parsed as {v}");
    }

    #[test]
    fn for_window_driver_targets_the_pid_with_a_private_source() {
        let d = crate::SystemInput::for_window(TARGET, crate::InputConfig::default()).unwrap();
        assert_eq!(d.sink().target(), PostTarget::Pid(4242));
        assert_eq!(d.sink().window_target(), Some(TARGET));
        // Nothing held, so retargeting posts nothing.
        d.retarget(None).unwrap();
        assert_eq!(d.sink().target(), PostTarget::Hid);
        assert_eq!(d.sink().last_route(), None, "nothing was posted");
    }
}

/// The confirmation contract relies on every built event having a monotonic timestamp.
#[test]
fn constructed_events_have_increasing_timestamps_and_no_ticket_until_posted() {
    let s = private_sink();
    let ev = SynthEvent::Key(KeyEvent {
        kind: EventType::KeyDown,
        keycode: kvk::ANSI_A,
        down: true,
        flags: Flags::NONE,
        unicode: None,
    });
    let a = CGEvent::timestamp(Some(&s.construct(&ev).unwrap()));
    std::thread::sleep(std::time::Duration::from_millis(1));
    let b = CGEvent::timestamp(Some(&s.construct(&ev).unwrap()));
    assert!(a > 0 && b > a, "{a} then {b}");
    s.set_observer(Some(std::sync::Arc::new(crate::ConfirmationTracker::new())));
    assert_eq!(s.last_ticket(), None, "construction alone issues no ticket");
    s.set_observer(None);
}

/// How many objects `f` leaves in the calling thread's autorelease pool. Pool tokens are
/// consecutive slots on one pool page, so two pushes around `f` are `n + 1` slots apart.
fn autoreleased_by(f: impl FnOnce()) -> isize {
    use objc2::ffi::{objc_autoreleasePoolPop, objc_autoreleasePoolPush};
    // SAFETY: balanced pushes and pops in LIFO order on this thread. The outer push makes sure
    // a real pool page exists before the measured pair.
    unsafe {
        let outer = objc_autoreleasePoolPush();
        let a = objc_autoreleasePoolPush();
        f();
        let b = objc_autoreleasePoolPush();
        let n = (b as isize - a as isize) / std::mem::size_of::<usize>() as isize - 1;
        objc_autoreleasePoolPop(b);
        objc_autoreleasePoolPop(a);
        objc_autoreleasePoolPop(outer);
        n
    }
}

/// Worker threads have no autorelease pool of their own: whatever AppKit or TIS autoreleases
/// there stays alive until the thread exits. Every system call path must drain its own.
#[test]
fn system_calls_leave_nothing_in_the_callers_autorelease_pool() {
    use crate::pasteboard::{Pasteboard, PasteboardContents, TYPE_STRING};
    std::thread::spawn(|| {
        assert_eq!(autoreleased_by(|| {}), 0, "measurement baseline");
        let s = sink();
        let media = SynthEvent::Media(MediaEvent { key: 0, down: true });
        assert_eq!(autoreleased_by(|| drop(s.construct(&media).unwrap())), 0, "media key");
        assert_eq!(
            autoreleased_by(|| {
                s.invalidate_layout_cache();
                let _ = s.layout_lookup('a');
            }),
            0,
            "layout refresh"
        );
        let mut pb = None;
        assert_eq!(autoreleased_by(|| pb = Some(SystemPasteboard::unique())), 0, "unique()");
        let pb = pb.unwrap();
        let contents = PasteboardContents { items: vec![vec![(TYPE_STRING.to_string(), b"x".to_vec())]] };
        assert_eq!(autoreleased_by(|| assert!(pb.write_text("text").unwrap() > 0)), 0, "write_text");
        assert_eq!(autoreleased_by(|| drop(pb.save().unwrap())), 0, "save");
        assert_eq!(autoreleased_by(|| assert!(pb.restore(&contents).unwrap() > 0)), 0, "restore");
        assert_eq!(autoreleased_by(|| drop(pb.name())), 0, "name");
        assert_eq!(autoreleased_by(|| assert!(pb.change_count() > 0)), 0, "change_count");
        assert_eq!(autoreleased_by(|| assert!(!pb.read_may_prompt())), 0, "read_may_prompt");
        assert_eq!(autoreleased_by(|| drop(pb)), 0, "releaseGlobally and dealloc on drop");
    })
    .join()
    .unwrap();
}

#[test]
fn hand_written_ffi_reads_are_well_formed() {
    // `Boolean` is read as a byte; whatever this terminal's permission, it is a clean 0 or 1.
    // SAFETY: plain C call; never prompts.
    let trusted = unsafe { ffi::AXIsProcessTrusted() };
    assert!(trusted <= 1, "{trusted}");
    assert_eq!(has_post_access(), objc2_core_graphics::CGPreflightPostEventAccess() || trusted != 0);
    // The test harness never creates an NSApplication.
    // SAFETY: atomic load of AppKit's `NSApp` global.
    assert!(unsafe { ffi::NSApp.load(std::sync::atomic::Ordering::Acquire) }.is_null());
}

/// Dropping a layout releases its cached input source under the process-wide TIS lock; that
/// must not self-deadlock, and other layouts keep working afterwards.
#[test]
fn dropping_a_layout_with_a_cached_source_releases_it_cleanly() {
    let other = layout::SystemLayout::default();
    let first = other.lookup('a');
    for _ in 0..3 {
        let l = layout::SystemLayout::default();
        assert_eq!(l.lookup('a'), first);
        drop(l);
    }
    assert_eq!(other.lookup('a'), first);
}
