//! Read-only desktop smoke test for the isolated Xvfb fixture.
//!
//! Run with `CU_LINUX_READ_TESTS=1`, an X11 `DISPLAY`, and
//! `CU_LINUX_FIXTURE_PID=<pid>` set by `scripts/linux-smoke.sh`.

use std::env;
use std::thread;
use std::time::{Duration, Instant};

use cu_core::{CaptureOptions, CaptureTarget, Element, Rect, Tree, TreeOptions, TreeTarget};

const A11Y_READY_TIMEOUT: Duration = Duration::from_secs(10);
const A11Y_RETRY_INTERVAL: Duration = Duration::from_millis(100);

fn has_fixture_controls(root: &Element) -> bool {
    let ready = root
        .iter()
        .any(|(element, _)| element.role == "AXButton" && element.title.as_deref() == Some("Ready"));
    let input = root.iter().any(|(element, _)| {
        element.role == "AXTextField" && element.title.as_deref() == Some("Harness input")
    });
    ready && input
}

fn await_fixture_tree(accessibility: &dyn cu_core::Accessibility, pid: i32) -> Tree {
    let deadline = Instant::now() + A11Y_READY_TIMEOUT;
    let mut attempt = 0u32;
    let mut last_state = String::from("accessibility tree did not contain the fixture controls");
    loop {
        // Vary the depth limit to bypass GuestAccessibility's identical-request tree cache.
        let options = TreeOptions {
            target: TreeTarget::App(pid),
            max_depth: Some(8 + attempt),
            max_nodes: Some(256),
            ..TreeOptions::default()
        };
        match accessibility.tree(&options) {
            Ok(tree) if has_fixture_controls(&tree.root) => return tree,
            Ok(tree) => {
                last_state = format!(
                    "tree for pid {} has {} elements but is missing Ready / Harness input",
                    tree.pid,
                    tree.root.count()
                );
            }
            Err(error) => last_state = error.to_string(),
        }
        assert!(Instant::now() < deadline, "GTK fixture AT-SPI did not become ready: {last_state}");
        attempt += 1;
        thread::sleep(A11Y_RETRY_INTERVAL);
    }
}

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
    assert_eq!((cropped.width, cropped.height), (region.width as u32, region.height as u32));
    assert!(cropped.sequence > full.sequence);

    let resized = backend
        .screen
        .capture(&CaptureOptions { max_dimension: Some(128), ..CaptureOptions::default() })
        .expect("capture a downscaled screen");
    assert!(resized.width.max(resized.height) <= 128);
    assert_eq!(resized.bounds, full.bounds);
    assert!(resized.sequence > cropped.sequence);

    let windows = backend.apps.windows().expect("list X11 windows");
    assert!(windows.iter().any(|window| window.pid == pid), "fixture window for pid {pid} is visible");

    let tree = await_fixture_tree(backend.accessibility.as_ref(), pid);
    assert_eq!(tree.pid, pid);
    assert_eq!(tree.root.role, "AXApplication");
    assert!(has_fixture_controls(&tree.root), "fixture tree contains the Ready button and Harness input");
}
