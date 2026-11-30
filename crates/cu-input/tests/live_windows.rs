//! Live delivery tests on Windows. **These inject real input** into a window the test creates
//! itself (a top-most window with an `EDIT` control, on its own thread), so they only make
//! sense on a throwaway machine such as a CI runner with an interactive desktop.
//!
//! Every test is `#[ignore]`d and also returns early unless `CU_LIVE_TESTS=1`. Run with
//! `CU_LIVE_TESTS=1 cargo test -p cu-input --test live_windows -- --ignored --test-threads=1`.
//! Each test checks what the window really received: the edit control's text, or the
//! messages the parent window's procedure recorded.

#![cfg(windows)]

use std::sync::mpsc;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use cu_core::{InputDriver, Key, KeyChord, Modifiers, MouseButton, Point, Rect, WindowId};
use cu_input::pasteboard::Pasteboard;
use cu_input::{InputConfig, PasteOptions, SystemInput, SystemPasteboard, TextStrategy, WindowTarget};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, GetWindowTextW,
    RegisterClassW, SetForegroundWindow, TranslateMessage, CS_DBLCLKS, HMENU, MSG, WINDOW_STYLE, WNDCLASSW,
    WS_BORDER, WS_CHILD, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

fn live() -> bool {
    std::env::var("CU_LIVE_TESTS").as_deref() == Ok("1")
}

const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_MOUSEHWHEEL: u32 = 0x020E;

/// Messages the parent window received: `(msg, wParam, lParam)`.
static RECORDED: Mutex<Vec<(u32, usize, isize)>> = Mutex::new(Vec::new());

/// Keyboard messages (`WM_KEYFIRST..=WM_KEYLAST`) the fixture thread's message loop took off
/// its queue, for any of its windows: `(is_edit, msg, wParam)`. Diagnostics for `wait_text`.
static QUEUED: Mutex<Vec<(bool, u32, usize)>> = Mutex::new(Vec::new());

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if (0x0200..=0x020E).contains(&msg) || (0x0100..=0x0109).contains(&msg) {
        RECORDED.lock().unwrap().push((msg, wparam.0, lparam.0));
    }
    // SAFETY: default processing for our own window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// The test window: parent handle, edit handle (as integers so they cross threads).
struct Fixture {
    parent: usize,
    edit: usize,
}

const EDIT_HEIGHT: i32 = 120;

fn fixture() -> &'static Fixture {
    static F: OnceLock<Fixture> = OnceLock::new();
    F.get_or_init(|| {
        cu_input::ensure_dpi_awareness();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            // SAFETY: standard window creation and message loop on this thread; the class and
            // window live until the process exits.
            unsafe {
                let instance = GetModuleHandleW(None).unwrap();
                let class = WNDCLASSW {
                    style: CS_DBLCLKS,
                    lpfnWndProc: Some(wndproc),
                    hInstance: instance.into(),
                    lpszClassName: w!("CuInputLiveTest"),
                    ..Default::default()
                };
                RegisterClassW(&class);
                let parent = CreateWindowExW(
                    WS_EX_TOPMOST,
                    w!("CuInputLiveTest"),
                    w!("cu-input live test"),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    120,
                    120,
                    640,
                    480,
                    None,
                    None,
                    Some(instance.into()),
                    None,
                )
                .unwrap();
                // ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN
                let edit_style =
                    WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | 0x0004 | 0x0040 | 0x1000);
                let edit = CreateWindowExW(
                    Default::default(),
                    w!("EDIT"),
                    PCWSTR::null(),
                    edit_style,
                    0,
                    0,
                    600,
                    EDIT_HEIGHT,
                    Some(parent),
                    Some(HMENU(1 as _)),
                    Some(instance.into()),
                    None,
                )
                .unwrap();
                let _ = SetForegroundWindow(parent);
                tx.send((parent.0 as usize, edit.0 as usize)).unwrap();
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    if (0x0100..=0x0109).contains(&msg.message) {
                        QUEUED.lock().unwrap().push((msg.hwnd == edit, msg.message, msg.wParam.0));
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
        let (parent, edit) = rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        Fixture { parent, edit }
    })
}

fn hwnd(v: usize) -> HWND {
    HWND(v as *mut _)
}

/// Live input tests must not overlap.
fn serial() -> MutexGuard<'static, ()> {
    static S: Mutex<()> = Mutex::new(());
    S.lock().unwrap_or_else(|e| e.into_inner())
}

fn edit_text() -> String {
    let mut buf = [0u16; 4096];
    // SAFETY: cross-thread WM_GETTEXT into a valid buffer.
    let n = unsafe { GetWindowTextW(hwnd(fixture().edit), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Physical client-area origin of a window.
fn client_origin(h: usize) -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: valid window and point.
    unsafe {
        let _ = ClientToScreen(hwnd(h), &mut p);
    }
    (p.x, p.y)
}

/// Logical global point of a client-area point (physical client pixels) of the parent.
fn parent_point(cx: i32, cy: i32) -> Point {
    let (ox, oy) = client_origin(fixture().parent);
    cu_input::physical_to_logical(ox + cx, oy + cy)
}

fn parent_bounds() -> Rect {
    let mut r = RECT::default();
    // SAFETY: valid window and out-pointer.
    unsafe { GetClientRect(hwnd(fixture().parent), &mut r).unwrap() };
    let (ox, oy) = client_origin(fixture().parent);
    let tl = cu_input::physical_to_logical(ox, oy);
    let br = cu_input::physical_to_logical(ox + r.right, oy + r.bottom);
    Rect::new(tl.x, tl.y, br.x - tl.x, br.y - tl.y)
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

fn wait_text(expected: &str) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        if edit_text() == expected {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let keys: Vec<_> = RECORDED.lock().unwrap().iter().filter(|m| m.0 < 0x0200).copied().collect();
    let queued = QUEUED.lock().unwrap().clone();
    panic!(
        "timed out waiting for edit text {expected:?}; it is {:?}; keyboard messages the parent got: {keys:x?}; \
         the fixture's queue delivered (to edit?, msg, wParam): {queued:x?}",
        edit_text()
    );
}

fn take_recorded() -> Vec<(u32, usize, isize)> {
    std::mem::take(&mut *RECORDED.lock().unwrap())
}

fn lparam_xy(l: isize) -> (i32, i32) {
    (i32::from(l as u16 as i16), i32::from((l >> 16) as u16 as i16))
}

fn input() -> SystemInput {
    SystemInput::new().unwrap()
}

/// Click into the edit control (activating the window) and clear it.
fn focus_edit(d: &SystemInput) {
    let (ox, oy) = client_origin(fixture().edit);
    let p = cu_input::physical_to_logical(ox + 20, oy + 10);
    d.click(p, MouseButton::Left, 1, Modifiers::NONE).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    // A marker first, so that the empty text awaited below proves the whole sequence (and its
    // modifier releases) has been processed: real input is read after posted messages, and a
    // Ctrl still down in the fixture's key state turns a background Return into Ctrl+Return
    // (a line feed) and lets the later Ctrl+Shift+End select posted text.
    d.type_text("x").unwrap();
    wait_for("the marker", || edit_text().ends_with('x'));
    // Select everything with Ctrl+Home, Ctrl+Shift+End, then delete it.
    d.key_chord("cmd+home".parse().unwrap()).unwrap();
    d.key_chord("cmd+shift+end".parse().unwrap()).unwrap();
    d.key_chord(KeyChord::from(Key::Delete)).unwrap();
    wait_text("");
    QUEUED.lock().unwrap().clear();
}

#[test]
#[ignore = "injects real input; CU_LIVE_TESTS=1 on a disposable Windows desktop only"]
fn types_unicode_text_with_newlines() {
    if !live() {
        return;
    }
    let _s = serial();
    let d = input();
    focus_edit(&d);
    d.type_text("Hello, wörld 😀\nline2").unwrap();
    wait_text("Hello, wörld 😀\r\nline2");
    assert!(d.held().is_empty());
}

#[test]
#[ignore = "injects real input; CU_LIVE_TESTS=1 on a disposable Windows desktop only"]
fn navigation_keys_and_chords() {
    if !live() {
        return;
    }
    let _s = serial();
    let d = input();
    focus_edit(&d);
    d.type_text("abc").unwrap();
    wait_text("abc");
    d.key_chord(KeyChord::from(Key::Left)).unwrap();
    d.key_chord(KeyChord::from(Key::Left)).unwrap();
    d.key_chord(KeyChord::from(Key::Char('X'))).unwrap();
    wait_text("aXbc");
    d.key_chord(KeyChord::from(Key::Delete)).unwrap();
    wait_text("abc");
    d.key_chord("shift+home".parse().unwrap()).unwrap();
    d.key_chord(KeyChord::from(Key::Char('z'))).unwrap();
    wait_text("zbc");
    d.key_chord(KeyChord::from(Key::End)).unwrap();
    d.key_chord(KeyChord::from(Key::ForwardDelete)).unwrap();
    d.key_chord(KeyChord::from(Key::Home)).unwrap();
    d.key_chord(KeyChord::from(Key::ForwardDelete)).unwrap();
    wait_text("bc");
    d.type_text(" de").unwrap();
    wait_text(" debc");
    assert!(d.held().is_empty());
}

#[test]
#[ignore = "injects real input; CU_LIVE_TESTS=1 on a disposable Windows desktop only"]
fn paste_strategy_restores_the_clipboard() {
    if !live() {
        return;
    }
    let _s = serial();
    let d = input();
    focus_edit(&d);
    let clipboard = SystemPasteboard::general();
    clipboard.write_text("before").unwrap();
    let text = "pasted through the clipboard: ünïcödé ✓";
    d.type_text_with(
        text,
        cu_input::TextOptions {
            strategy: TextStrategy::Paste(PasteOptions { min_chars: 1, ..PasteOptions::default() }),
            ..cu_input::TextOptions::default()
        },
    )
    .unwrap();
    wait_text(text);
    let saved = clipboard.save().unwrap();
    let unicode = saved.items[0]
        .iter()
        .find(|(t, _)| t == "win:cf:13")
        .map(|(_, d)| {
            let units: Vec<u16> = d.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            String::from_utf16_lossy(&units).trim_end_matches('\0').to_string()
        })
        .unwrap();
    assert_eq!(unicode, "before", "the user's clipboard is put back");
}

#[test]
#[ignore = "injects real input; CU_LIVE_TESTS=1 on a disposable Windows desktop only"]
fn clicks_land_where_aimed() {
    if !live() {
        return;
    }
    let _s = serial();
    let d = input();
    let p = parent_point(200, EDIT_HEIGHT + 100);
    take_recorded();
    d.click(p, MouseButton::Left, 1, Modifiers::NONE).unwrap();
    wait_for("left click", || RECORDED.lock().unwrap().iter().any(|m| m.0 == WM_LBUTTONUP));
    let rec = take_recorded();
    let down = rec.iter().find(|m| m.0 == WM_LBUTTONDOWN).expect("WM_LBUTTONDOWN");
    let (x, y) = lparam_xy(down.2);
    assert!((x - 200).abs() <= 1 && (y - (EDIT_HEIGHT + 100)).abs() <= 1, "landed at {x},{y}");
    // The cursor is where we put it, in logical points.
    let c = d.cursor_position().unwrap();
    assert!((c.x - p.x).abs() <= 1.0 && (c.y - p.y).abs() <= 1.0, "cursor {c:?} vs {p:?}");

    // A double click is reported as one.
    d.click(parent_point(300, EDIT_HEIGHT + 100), MouseButton::Left, 2, Modifiers::NONE).unwrap();
    wait_for("double click", || RECORDED.lock().unwrap().iter().any(|m| m.0 == WM_LBUTTONDBLCLK));
    take_recorded();

    // Two separate single clicks on one spot stay single clicks.
    let q = parent_point(400, EDIT_HEIGHT + 100);
    d.click(q, MouseButton::Left, 1, Modifiers::NONE).unwrap();
    d.click(q, MouseButton::Left, 1, Modifiers::NONE).unwrap();
    wait_for("two clicks", || RECORDED.lock().unwrap().iter().filter(|m| m.0 == WM_LBUTTONUP).count() == 2);
    assert!(!take_recorded().iter().any(|m| m.0 == WM_LBUTTONDBLCLK), "single clicks were merged");

    // Right button, with Ctrl (cmd) held: MK_CONTROL in wParam.
    d.click(q, MouseButton::Right, 1, Modifiers::CMD).unwrap();
    wait_for("right click", || RECORDED.lock().unwrap().iter().any(|m| m.0 == WM_RBUTTONDOWN));
    let rec = take_recorded();
    let r = rec.iter().find(|m| m.0 == WM_RBUTTONDOWN).unwrap();
    assert_ne!(r.1 & 0x0008, 0, "MK_CONTROL");
    assert!(d.held().is_empty());
}

#[test]
#[ignore = "injects real input; CU_LIVE_TESTS=1 on a disposable Windows desktop only"]
fn drags_and_scrolls_arrive() {
    if !live() {
        return;
    }
    let _s = serial();
    let d = input();
    take_recorded();
    let path = [
        parent_point(100, EDIT_HEIGHT + 50),
        parent_point(250, EDIT_HEIGHT + 120),
        parent_point(400, EDIT_HEIGHT + 200),
    ];
    d.drag(&path, MouseButton::Left, Duration::from_millis(100)).unwrap();
    wait_for("drag end", || RECORDED.lock().unwrap().iter().any(|m| m.0 == WM_LBUTTONUP));
    let rec = take_recorded();
    let moves_held = rec.iter().filter(|m| m.0 == WM_MOUSEMOVE && m.1 & 0x0001 != 0).count();
    assert!(moves_held >= 3, "expected intermediate moves with MK_LBUTTON, got {rec:?}");
    let up = rec.iter().find(|m| m.0 == WM_LBUTTONUP).unwrap();
    let (x, y) = lparam_xy(up.2);
    assert!((x - 400).abs() <= 1 && (y - (EDIT_HEIGHT + 200)).abs() <= 1, "released at {x},{y}");

    d.scroll(Some(parent_point(300, EDIT_HEIGHT + 150)), 0.0, 100.0).unwrap();
    d.scroll(None, -50.0, 0.0).unwrap();
    wait_for("wheel", || {
        let r = RECORDED.lock().unwrap();
        r.iter().any(|m| m.0 == WM_MOUSEWHEEL) && r.iter().any(|m| m.0 == WM_MOUSEHWHEEL)
    });
    let rec = take_recorded();
    let v: i32 =
        rec.iter().filter(|m| m.0 == WM_MOUSEWHEEL).map(|m| i32::from((m.1 >> 16) as u16 as i16)).sum();
    let h: i32 =
        rec.iter().filter(|m| m.0 == WM_MOUSEHWHEEL).map(|m| i32::from((m.1 >> 16) as u16 as i16)).sum();
    assert_eq!(v, -120, "positive dy reveals content below: wheel toward the user");
    assert_eq!(h, -60, "negative dx reveals content to the left");
}

#[test]
#[ignore = "injects real input; CU_LIVE_TESTS=1 on a disposable Windows desktop only"]
fn background_delivery_leaves_the_cursor_alone() {
    if !live() {
        return;
    }
    let _s = serial();
    let fg = input();
    focus_edit(&fg);
    // Park the real cursor somewhere else.
    let parked = parent_point(600, EDIT_HEIGHT + 300);
    fg.mouse_move(parked).unwrap();
    let before = cu_input::user_input_state().unwrap().cursor;

    let target =
        WindowTarget::window(std::process::id() as i32, WindowId(fixture().parent as u32), parent_bounds());
    let bg = SystemInput::for_window(target, InputConfig::default()).unwrap();
    bg.type_text("bg text\n2").unwrap();
    wait_text("bg text\r\n2");
    take_recorded();
    let p = parent_point(220, EDIT_HEIGHT + 60);
    bg.click(p, MouseButton::Left, 1, Modifiers::NONE).unwrap();
    wait_for("background click", || RECORDED.lock().unwrap().iter().any(|m| m.0 == WM_LBUTTONUP));
    let rec = take_recorded();
    let down = rec.iter().find(|m| m.0 == WM_LBUTTONDOWN).unwrap();
    let (x, y) = lparam_xy(down.2);
    assert!((x - 220).abs() <= 1 && (y - (EDIT_HEIGHT + 60)).abs() <= 1, "landed at {x},{y}");
    assert_eq!(bg.cursor_position().unwrap(), p, "virtual cursor");
    let after = cu_input::user_input_state().unwrap().cursor;
    assert!((after.x - before.x).abs() < 0.5 && (after.y - before.y).abs() < 0.5, "real cursor moved");
    // Outside the window: refused.
    assert!(bg.click(Point::new(-30000.0, -30000.0), MouseButton::Left, 1, Modifiers::NONE).is_err());
}

#[test]
#[ignore = "injects real input; CU_LIVE_TESTS=1 on a disposable Windows desktop only"]
fn type_speed() {
    if !live() {
        return;
    }
    let _s = serial();
    let d = input();
    focus_edit(&d);
    let text = "The quick brown fox jumps over the lazy dog. ".repeat(20);
    let start = Instant::now();
    d.type_text(&text).unwrap();
    let posted = start.elapsed();
    wait_text(&text);
    let total = start.elapsed();
    eprintln!(
        "typed {} chars: posted in {posted:?} ({:.0} chars/s), arrived in {total:?}",
        text.len(),
        text.len() as f64 / posted.as_secs_f64()
    );
}
