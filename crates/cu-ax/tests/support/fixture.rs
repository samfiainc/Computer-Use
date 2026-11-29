//! An in-process AppKit window used as a real accessibility target by the `inprocess` test and
//! the `snapshot` bench.
//!
//! The window is fully transparent, ignores the mouse, is ordered to the back and never becomes
//! key; the process uses the accessory activation policy and is never activated. Nothing here
//! touches another application.

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSButton, NSTextField, NSView,
    NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::{kCFRunLoopDefaultMode, CFRunLoop};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

pub const TITLE: &str = "cu-ax fixture";

/// The fixture window; closed when dropped.
pub struct Fixture {
    window: Retained<NSWindow>,
    /// The window's `CGWindowID`.
    pub window_number: u32,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

/// Let the main run loop turn for a moment (layout, notification delivery).
pub fn pump(seconds: f64) {
    // SAFETY: the mode constant is an immutable framework global.
    CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, seconds, false);
}

impl Fixture {
    /// Build an 800x600 window at (200, 200) holding an "OK" button, an "Enable" checkbox, a
    /// text field containing "hello", a label placed far outside the window ("far away"), and
    /// `labels` small static texts ("label 0", "label 1", …).
    pub fn build(mtm: MainThreadMarker, labels: usize) -> Self {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        // AppKit only starts answering accessibility requests once launching has finished.
        app.finishLaunching();

        // SAFETY: standard NSWindow designated initialiser on the main thread.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(200.0, 200.0, 800.0, 600.0),
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: we keep our own strong reference, so AppKit must not release on close.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(TITLE));
        window.setAlphaValue(0.0);
        window.setIgnoresMouseEvents(true);
        let content = window.contentView().expect("content view");

        // SAFETY (both factory calls): no target and no action, on the main thread.
        let ok =
            unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str("OK"), None, None, mtm) };
        ok.setFrame(rect(20.0, 20.0, 100.0, 30.0));
        let checkbox = unsafe {
            NSButton::checkboxWithTitle_target_action(&NSString::from_str("Enable"), None, None, mtm)
        };
        checkbox.setFrame(rect(140.0, 20.0, 120.0, 30.0));
        let field = NSTextField::textFieldWithString(&NSString::from_str("hello"), mtm);
        field.setFrame(rect(280.0, 20.0, 200.0, 24.0));
        let far_away = NSTextField::labelWithString(&NSString::from_str("far away"), mtm);
        far_away.setFrame(rect(5000.0, 5000.0, 80.0, 16.0));
        for view in [&**ok as &NSView, &**checkbox, &**field, &**far_away] {
            content.addSubview(view);
        }
        for i in 0..labels {
            let label = NSTextField::labelWithString(&NSString::from_str(&format!("label {i}")), mtm);
            label.setFrame(rect(10.0 + (i % 30) as f64 * 26.0, 70.0 + (i / 30) as f64 * 10.0, 25.0, 9.0));
            content.addSubview(&label);
        }
        window.orderBack(None);
        pump(0.05);
        let window_number = window.windowNumber() as u32;
        Self { window, window_number }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.window.orderOut(None);
        self.window.close();
    }
}
