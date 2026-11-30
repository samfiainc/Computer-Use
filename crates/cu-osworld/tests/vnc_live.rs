//! Checks against a live OSWorld guest. They send input INTO THE GUEST, never to the host.
//!
//! ```text
//! CU_OSWORLD_LIVE_URL=http://127.0.0.1:25000 CU_OSWORLD_LIVE_VNC=127.0.0.1:25900 \
//!     cargo test -p cu-osworld --test vnc_live -- --ignored --test-threads 1
//! ```
//!
//! Without both variables every test returns immediately.

use std::time::{Duration, Instant};

use cu_core::{Backend, CaptureOptions, Key, Modifiers, MouseButton, Point};
use cu_osworld::VncClient;

fn live() -> Option<(Backend, std::sync::Arc<VncClient>, Backend)> {
    let url = std::env::var("CU_OSWORLD_LIVE_URL").ok()?;
    let addr = std::env::var("CU_OSWORLD_LIVE_VNC").ok()?;
    let (backend, vnc) = cu_osworld::connect_vnc(&url, &addr).expect("live guest");
    Some((backend, vnc, cu_osworld::backend(&url)))
}

#[test]
#[ignore = "needs a live guest: set CU_OSWORLD_LIVE_URL and CU_OSWORLD_LIVE_VNC"]
fn capture_matches_the_http_screenshot_and_is_cheap_to_poll() {
    let Some((backend, vnc, http)) = live() else { return };
    vnc.wait_stable(Duration::from_millis(300), Duration::from_secs(5));
    let frame = backend.screenshot().unwrap();
    let reference = http.screenshot().unwrap();
    assert_eq!((frame.width, frame.height), (reference.width, reference.height));
    // Same picture, apart from the pointer (HTTP draws it in) and whatever moved meanwhile.
    let mut differing = 0usize;
    for y in (0..frame.height).step_by(4) {
        for x in (0..frame.width).step_by(4) {
            let (a, b) = (frame.rgba(x, y), reference.rgba(x, y));
            if a[..3].iter().zip(&b[..3]).any(|(p, q)| p.abs_diff(*q) > 8) {
                differing += 1;
            }
        }
    }
    let sampled = (frame.width as usize / 4) * (frame.height as usize / 4);
    assert!(differing * 100 < sampled, "{differing} of {sampled} sampled pixels differ");

    let started = Instant::now();
    let mut sequences = std::collections::BTreeSet::new();
    for _ in 0..200 {
        sequences.insert(backend.screen.capture(&CaptureOptions::default()).unwrap().sequence);
        std::thread::sleep(Duration::from_millis(1));
    }
    let per_call = (started.elapsed() - Duration::from_millis(200)) / 200;
    assert!(per_call < Duration::from_millis(5), "polling capture costs {per_call:?} a call");
    assert!(sequences.len() <= 3, "an idle screen kept changing: {sequences:?}");
}

#[test]
#[ignore = "needs a live guest: set CU_OSWORLD_LIVE_URL and CU_OSWORLD_LIVE_VNC"]
fn input_reaches_the_guest_and_shows_up_as_damage() {
    let Some((backend, vnc, _http)) = live() else { return };
    vnc.wait_stable(Duration::from_millis(300), Duration::from_secs(5));
    // The pointer lands where it was sent.
    backend.input.mouse_move(Point::new(640.0, 400.0)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let guest = cu_osworld::backend(&std::env::var("CU_OSWORLD_LIVE_URL").unwrap());
    let position = guest.input.cursor_position().unwrap();
    assert!((position.x - 640.0).abs() <= 1.0 && (position.y - 400.0).abs() <= 1.0, "{position:?}");

    // Opening and closing the system menu changes the screen, promptly, and it settles.
    let before = vnc.sequence();
    let started = Instant::now();
    backend.input.click(Point::new(1865.0, 12.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    let change = vnc.wait_change(before, Duration::from_secs(3)).expect("the menu opens");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(change.rect.is_some());
    let settled = vnc.wait_stable(Duration::from_millis(200), Duration::from_secs(5));
    assert!(settled.stable, "{settled:?}");
    let open = vnc.sequence();
    backend.input.key_chord(Key::Escape.into()).unwrap();
    assert!(vnc.wait_change(open, Duration::from_secs(3)).is_some(), "Escape closes the menu");
    backend.input.release_all().unwrap();
}
