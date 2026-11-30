//! Read-only checks against the real system. Nothing here sends input or touches the user's
//! clipboard.

use cu_core::Point;

use super::*;
use crate::event::{EventType, Flags, KeyEvent, MouseEvent};
use crate::keycode::kvk;
use crate::pasteboard::Pasteboard;
use crate::win::translate::{KEYEVENTF_KEYUP, MOUSEEVENTF_ABSOLUTE};

#[test]
fn reads_geometry_without_panicking() {
    let map = screen_map();
    for m in map.monitors() {
        assert!(m.scale >= 1.0 && m.scale <= 5.0, "{m:?}");
        assert!(m.physical.width > 0 && m.physical.height > 0);
    }
    if !map.monitors().is_empty() {
        let p = physical_to_logical(0, 0);
        assert_eq!(logical_to_physical(p), (0, 0), "the primary monitor's origin is the origin");
    }
}

#[test]
fn own_integrity_is_readable() {
    let level = process_integrity(std::process::id()).expect("own token");
    assert!(level >= 0x1000, "{level:#x}");
}

#[test]
fn access_checks_return_cleanly() {
    let _ = has_post_access();
    match check_access() {
        Ok(()) | Err(Error::Blocked(_)) | Err(Error::PermissionDenied(_)) => {}
        Err(e) => panic!("unexpected {e}"),
    }
    let _ = user_input_state();
}

#[test]
fn translates_without_sending() {
    let sink = CgSink::new(PostOptions::default()).unwrap();
    let down = SynthEvent::Key(KeyEvent {
        kind: EventType::KeyDown,
        keycode: kvk::LEFT_ARROW,
        down: true,
        flags: Flags::NONE,
        unicode: None,
    });
    let out = sink.translate(&down).unwrap();
    assert_eq!(out.len(), 1);
    let WinInput::Key { vk, flags, .. } = out[0] else { panic!("{out:?}") };
    assert_eq!(vk, crate::win::keys::vk::LEFT);
    assert_eq!(flags & KEYEVENTF_KEYUP, 0);
    let click = SynthEvent::Mouse(MouseEvent {
        kind: EventType::LeftMouseDown,
        at: Point::new(10.0, 10.0),
        button: 0,
        click_state: 1,
        flags: Flags::NONE,
        delta: (0.0, 0.0),
    });
    let out = sink.translate(&click).unwrap();
    let WinInput::Mouse { flags, .. } = out[0] else { panic!("{out:?}") };
    assert_ne!(flags & MOUSEEVENTF_ABSOLUTE, 0);
    assert_eq!(sink.target(), PostTarget::Hid);
    assert!(sink.last_ticket().is_none(), "nothing was sent");
}

#[test]
fn private_pasteboard_round_trips() {
    let pb = SystemPasteboard::unique();
    assert!(!pb.is_general());
    let saved = pb.save().unwrap();
    let n = pb.write_text("hello").unwrap();
    assert_eq!(pb.change_count(), n);
    assert_eq!(pb.save().unwrap().items[0][0].1, clipboard::unicode_text_bytes("hello"));
    pb.restore(&saved).unwrap();
    assert!(pb.save().unwrap().is_empty());
}

#[test]
fn layout_lookup_finds_ascii_letters() {
    let sink = CgSink::new(PostOptions::default()).unwrap();
    // Every Latin layout has a key for 'a' (positions differ); the stroke is a native VK.
    if let Some(ks) = sink.layout_lookup('a') {
        assert!(crate::win::keys::native_vk(ks.code).is_some());
    }
}
