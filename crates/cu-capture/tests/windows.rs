//! Windows tests through the public API.
//!
//! The live tests are `#[ignore]`d and also need `CU_LIVE_TESTS=1`: they read the real screen
//! and show a small window of their own (created and destroyed by the test process itself),
//! so they only ever run on the throwaway CI runner. Nothing is injected.

#![cfg(windows)]

use std::sync::Once;
use std::time::{Duration, Instant};

use cu_capture::{has_permission, request_permission, CopyMode, ScreenCapturer, Wake};
use cu_core::{
    CaptureOptions, CaptureTarget, DisplayInfo, Error, Frame, PixelFormat, Rect, ScreenCapture, WindowId,
};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect, GetDC, ReleaseDC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW, RegisterClassW,
    TranslateMessage, MSG, PM_REMOVE, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

#[test]
fn windows_needs_no_permission_and_rejects_bad_arguments() {
    assert!(has_permission());
    assert!(request_permission());
    let screen = ScreenCapturer::new();
    assert_eq!(ScreenCapture::has_permission(&screen), Some(true));
    let zero = CaptureOptions { max_dimension: Some(0), ..CaptureOptions::default() };
    assert!(matches!(screen.capture(&zero), Err(Error::InvalidArgument(_))));
    let empty = CaptureOptions::target(CaptureTarget::Region(Rect::new(0.0, 0.0, 0.0, 10.0)));
    assert!(matches!(screen.capture(&empty), Err(Error::InvalidArgument(_))));
}

// ---------------------------------------------------------------------------------------------
// Live
// ---------------------------------------------------------------------------------------------

fn live(test: &str) -> bool {
    let on = std::env::var("CU_LIVE_TESTS").is_ok_and(|v| v == "1");
    if !on {
        eprintln!("{test}: skipped (set CU_LIVE_TESTS=1; only on a throwaway machine)");
    }
    on
}

const RED: u32 = 0x0000_00FF; // COLORREF is 0x00BBGGRR
const GREEN: u32 = 0x0000_FF00;

/// A borderless, topmost window of a solid colour, owned by the test thread.
struct TestWindow {
    hwnd: HWND,
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    // SAFETY: forwarding the arguments the system gave us.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

impl TestWindow {
    /// Show a window at physical pixels (`x`, `y`) of `width` × `height`, painted `color`.
    fn new(x: i32, y: i32, width: i32, height: i32, color: u32) -> Self {
        static CLASS: Once = Once::new();
        // SAFETY: plain window creation with a static class name and a default window
        // procedure; the window is destroyed in `drop` on this same thread.
        unsafe {
            let instance = GetModuleHandleW(PCWSTR::null()).expect("module handle");
            CLASS.call_once(|| {
                let class = WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: instance.into(),
                    lpszClassName: w!("cu-capture-live-test"),
                    hbrBackground: CreateSolidBrush(COLORREF(RED)),
                    ..Default::default()
                };
                assert_ne!(RegisterClassW(&class), 0, "register window class");
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                w!("cu-capture-live-test"),
                w!("cu-capture live test"),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                width,
                height,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .expect("create test window");
            let window = Self { hwnd };
            window.fill(color);
            window.pump(Duration::from_millis(300));
            window
        }
    }

    fn id(&self) -> WindowId {
        WindowId(self.hwnd.0 as isize as u32)
    }

    /// Paint the whole window `color`.
    fn fill(&self, color: u32) {
        // SAFETY: a DC of our own window, released right after; the brush is deleted.
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            let brush = CreateSolidBrush(COLORREF(color));
            FillRect(dc, &RECT { left: 0, top: 0, right: 10_000, bottom: 10_000 }, brush);
            let _ = DeleteObject(brush.into());
            ReleaseDC(Some(self.hwnd), dc);
        }
    }

    /// Process this thread's window messages for `time`.
    fn pump(&self, time: Duration) {
        let until = Instant::now() + time;
        while Instant::now() < until {
            let mut msg = MSG::default();
            // SAFETY: standard message loop on the thread that owns the window.
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        // SAFETY: our own window, on the thread that created it.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn main_display(screen: &ScreenCapturer) -> DisplayInfo {
    let displays = screen.displays().expect("displays");
    assert!(!displays.is_empty());
    assert_eq!(displays.iter().filter(|d| d.is_main).count(), 1, "exactly one main display: {displays:?}");
    let main = displays.into_iter().find(|d| d.is_main).unwrap();
    assert_eq!((main.bounds.x, main.bounds.y), (0.0, 0.0), "the primary monitor is the origin");
    assert!(main.scale >= 1.0);
    main
}

/// The colour at global point (`x`, `y`) in `frame`, as `[r, g, b]`.
fn color_at(frame: &Frame, x: f64, y: f64) -> [u8; 3] {
    let (px, py) = frame.point_to_pixel(cu_core::Point::new(x, y));
    let [r, g, b, _] = frame.rgba(px as u32, py as u32);
    [r, g, b]
}

fn is_red(c: [u8; 3]) -> bool {
    c[0] > 200 && c[1] < 60 && c[2] < 60
}

fn is_green(c: [u8; 3]) -> bool {
    c[1] > 200 && c[0] < 60 && c[2] < 60
}

/// The test window's area in global points (it sits on the primary monitor).
fn logical(main: &DisplayInfo, x: i32, y: i32, width: i32, height: i32) -> Rect {
    let s = main.scale;
    Rect::new(f64::from(x) / s, f64::from(y) / s, f64::from(width) / s, f64::from(height) / s)
}

#[test]
#[ignore = "live: reads the screen; CI runner only (CU_LIVE_TESTS=1)"]
fn live_display_capture_streams_and_scales() {
    if !live("live_display_capture") {
        return;
    }
    let screen = ScreenCapturer::new();
    let main = main_display(&screen);
    let window = TestWindow::new(100, 100, 240, 160, RED);
    let area = logical(&main, 100, 100, 240, 160);

    let fresh = CaptureOptions { max_age_ms: 0, ..CaptureOptions::default() };
    let frame = screen.capture(&fresh).expect("fresh display capture");
    let native =
        ((main.bounds.width * main.scale).round() as u32, (main.bounds.height * main.scale).round() as u32);
    assert_eq!((frame.width, frame.height), native);
    assert_eq!(frame.bounds, main.bounds);
    assert!(is_red(color_at(&frame, area.center().x, area.center().y)), "the test window is in the frame");

    let started = Instant::now();
    let cached = screen.capture(&CaptureOptions { max_age_ms: 100, ..fresh }).expect("cached capture");
    eprintln!("cached capture: {:?}, stats {:?}", started.elapsed(), screen.stats());
    assert_eq!((cached.width, cached.height), native);

    let scaled = screen.capture(&CaptureOptions { max_dimension: Some(800), ..fresh }).expect("scaled");
    assert!(scaled.width.max(scaled.height) <= 800);
    assert!(is_red(color_at(&scaled, area.center().x, area.center().y)));

    let with_cursor = screen.capture(&CaptureOptions { show_cursor: true, ..fresh }).expect("with cursor");
    assert_eq!((with_cursor.width, with_cursor.height), native);
    eprintln!("stats: {:?}", screen.stats());
    drop(window);
}

#[test]
#[ignore = "live: reads the screen; CI runner only (CU_LIVE_TESTS=1)"]
fn live_region_capture_crops_the_display() {
    if !live("live_region_capture") {
        return;
    }
    let screen = ScreenCapturer::new();
    let main = main_display(&screen);
    let window = TestWindow::new(300, 200, 200, 120, RED);
    let area = logical(&main, 300, 200, 200, 120);
    let inner = area.inset(4.0);
    for (name, capturer) in [
        ("streamed", ScreenCapturer::new()),
        ("one-shot", ScreenCapturer::builder().streaming(false).build()),
        ("on-demand", ScreenCapturer::builder().copy_mode(CopyMode::OnDemand).build()),
        ("rgba", ScreenCapturer::builder().pixel_format(PixelFormat::Rgba8).build()),
    ] {
        let frame = capturer.capture(&CaptureOptions::target(CaptureTarget::Region(inner))).expect(name);
        assert!(frame.bounds.contains_rect(&inner) || frame.bounds == inner, "{name}: {:?}", frame.bounds);
        assert!(is_red(color_at(&frame, inner.center().x, inner.center().y)), "{name}");
        assert!(is_red(color_at(&frame, inner.x + 1.0, inner.y + 1.0)), "{name}: top-left corner");
        eprintln!("{name}: {}x{} stats {:?}", frame.width, frame.height, capturer.stats());
    }
    drop(window);
}

#[test]
#[ignore = "live: reads the screen; CI runner only (CU_LIVE_TESTS=1)"]
fn live_window_capture_one_shot_and_streamed() {
    if !live("live_window_capture") {
        return;
    }
    let screen = ScreenCapturer::new();
    let main = main_display(&screen);
    let window = TestWindow::new(150, 400, 320, 200, RED);
    let target = CaptureTarget::Window(window.id());
    for (name, capturer) in [
        ("one-shot", ScreenCapturer::new()),
        ("streamed", ScreenCapturer::builder().window_streams(true).build()),
    ] {
        for _ in 0..2 {
            let frame = capturer.capture(&CaptureOptions::target(target)).expect(name);
            let expected = logical(&main, 150, 400, 320, 200);
            assert!(
                (frame.bounds.x - expected.x).abs() < 1.0
                    && (frame.bounds.width - expected.width).abs() < 1.0,
                "{name}: bounds {:?} vs {:?}",
                frame.bounds,
                expected
            );
            assert!(
                frame.width.abs_diff(320) <= 2 && frame.height.abs_diff(200) <= 2,
                "{name}: {}x{}",
                frame.width,
                frame.height
            );
            let [r, g, b, _] = frame.rgba(frame.width / 2, frame.height / 2);
            assert!(is_red([r, g, b]), "{name}: centre is {:?}", [r, g, b]);
            window.pump(Duration::from_millis(50));
        }
        eprintln!("{name}: stats {:?}", capturer.stats());
    }
    let gone = WindowId(window.id().0);
    drop(window);
    let result = screen.capture(&CaptureOptions::target(CaptureTarget::Window(gone)));
    assert!(matches!(result, Err(Error::NotFound(_))), "closed window: {result:?}");
}

#[test]
#[ignore = "live: reads the screen; CI runner only (CU_LIVE_TESTS=1)"]
fn live_change_signal_reports_the_redrawn_area() {
    if !live("live_change_signal") {
        return;
    }
    let screen = ScreenCapturer::new();
    let main = main_display(&screen);
    let window = TestWindow::new(600, 150, 200, 200, RED);
    let area = logical(&main, 600, 150, 200, 200);
    let region = CaptureOptions::target(CaptureTarget::Region(area));
    let signal = screen.watch(&region).expect("watch");
    // Let the window's first paint settle, then repaint it and wait for the change.
    window.pump(Duration::from_millis(200));
    let seen = signal.count();
    window.fill(GREEN);
    let deadline = Instant::now() + Duration::from_secs(5);
    let change = loop {
        window.pump(Duration::from_millis(20));
        match signal.wait(seen, Duration::from_millis(50)) {
            Wake::Changed { change, .. } => break change,
            Wake::TimedOut if Instant::now() < deadline => continue,
            other => panic!("no change reported after repainting: {other:?}, stats {:?}", screen.stats()),
        }
    };
    assert!(change.touches(&area), "change {:?} misses {area:?}", change.dirty);
    eprintln!("change: dirty {:?}", change.dirty);
    let frame = screen.capture(&CaptureOptions { max_age_ms: 0, ..region }).expect("capture after change");
    assert!(is_green(color_at(&frame, area.center().x, area.center().y)), "the repaint is in the next frame");
    assert!(signal.wait_quiet(Duration::from_millis(100), Duration::from_secs(3)), "screen settles");
    drop(window);
}
