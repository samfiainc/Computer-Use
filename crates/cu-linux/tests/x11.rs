//! Read-only desktop smoke test for the isolated Xvfb fixture.
//!
//! Run with `CU_LINUX_READ_TESTS=1`, an X11 `DISPLAY`, and
//! `CU_LINUX_FIXTURE_PID=<pid>` set by `scripts/linux-smoke.sh`.

use std::env;

use cu_core::{CaptureOptions, CaptureTarget, Rect, TreeOptions, TreeTarget};

#[test]
fn x11_read_only_smoke() {
    if env::var("CU_LINUX_READ_TESTS").as_deref() != Ok("1") || env::var_os("DISPLAY").is_none() {
        eprintln!("skipping X11 smoke test: set CU_LINUX_READ_TESTS=1 and DISPLAY");
        return;
    }
    let pid = env::var("CU_LINUX_FIXTURE_PID")
        .ok()
        .and_then(|value| value.parse::<i32>().ok())
        .expect("CU_LINUX_FIXTURE_PID must contain the GTK fixture pid");

    let backend = cu_linux::connect().expect("connect to local X11 backend");
    let displays = backend.screen.displays().expect("list X11 displays");
    let display = displays.first().expect("X11 display is present");
    assert!(display.bounds.width > 0.0 && display.bounds.height > 0.0);

    let full = backend.screen.capture(&CaptureOptions::default()).expect("capture X11 display");
    assert!(full.width > 0 && full.height > 0);

    let region = Rect::new(
        display.bounds.x,
        display.bounds.y,
        display.bounds.width.min(96.0),
        display.bounds.height.min(72.0),
    );
    let cropped = backend
        .screen
        .capture(&CaptureOptions::target(CaptureTarget::Region(region)))
        .expect("capture a screen region");
    assert_eq!(cropped.bounds, region);
    assert!(cropped.width > 0 && cropped.height > 0);

    let resized = backend
        .screen
        .capture(&CaptureOptions { max_dimension: Some(128), ..CaptureOptions::default() })
        .expect("capture a downscaled screen");
    assert!(resized.width.max(resized.height) <= 128);
    assert_eq!(resized.bounds, full.bounds);

    let windows = backend.apps.windows().expect("list X11 windows");
    assert!(windows.iter().any(|window| window.pid == pid), "fixture window for pid {pid} is visible");

    let tree = backend
        .accessibility
        .tree(&TreeOptions {
            target: TreeTarget::App(pid),
            max_depth: Some(8),
            max_nodes: Some(256),
            ..TreeOptions::default()
        })
        .expect("read GTK fixture accessibility tree");
    assert_eq!(tree.pid, pid);
    assert_eq!(tree.root.role, "AXApplication");
    assert!(!tree.root.children.is_empty(), "fixture exposes an application tree");
}
