//! Live UI Automation tests against a Win32 window this test process creates itself (a push
//! button, an edit and a checkbox, pumped on a thread of its own).
//!
//! They inject UIA actions (press, set value, focus), so they are `#[ignore]`d, also require
//! `CU_LIVE_TESTS=1`, and only ever run on the throwaway Windows CI runner. Timings are
//! written straight to stderr so they show in the CI log even for passing tests.
#![cfg(windows)]

use std::io::Write as _;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use cu_ax::{AxBackend, AxConfig, ChangeMask};
use cu_core::{Accessibility, Element, Error, TreeOptions, TreeTarget, WindowId};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

static PRESSES: AtomicU32 = AtomicU32::new(0);
const SAVE: usize = 1;
const EDIT: usize = 2;
const AGREE: usize = 3;

fn live() -> bool {
    std::env::var("CU_LIVE_TESTS").as_deref() == Ok("1")
}

fn report(line: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND if wparam.0 & 0xffff == SAVE && (wparam.0 >> 16) as u32 == BN_CLICKED => {
            PRESSES.fetch_add(1, Ordering::SeqCst);
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: called on the window's own thread.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// A top-level window with "Save", an edit, "Agree" and `extra` more buttons, on its own thread.
struct Fixture {
    hwnd: usize,
    edit: usize,
    agree: usize,
}

impl Fixture {
    fn new(extra: usize) -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            // SAFETY: plain Win32 window creation and a message loop on this thread; every
            // pointer argument is a static wide string or a local.
            unsafe {
                let instance = GetModuleHandleW(None).unwrap();
                let class = WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: instance.into(),
                    lpszClassName: w!("CuAxLiveTest"),
                    ..Default::default()
                };
                RegisterClassW(&class); // a second registration fails harmlessly
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST,
                    w!("CuAxLiveTest"),
                    w!("cu-ax live"),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    40,
                    40,
                    1300,
                    950,
                    None,
                    None,
                    Some(instance.into()),
                    None,
                )
                .unwrap();
                let child = |class: PCWSTR, text: PCWSTR, style: i32, id: usize, x, y, w, h| {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        class,
                        text,
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style as u32),
                        x,
                        y,
                        w,
                        h,
                        Some(hwnd),
                        Some(HMENU(id as *mut _)),
                        Some(instance.into()),
                        None,
                    )
                    .unwrap()
                };
                child(w!("BUTTON"), w!("Save"), BS_PUSHBUTTON, SAVE, 10, 10, 100, 30);
                let edit =
                    child(w!("EDIT"), w!(""), ES_AUTOHSCROLL | WS_BORDER.0 as i32, EDIT, 120, 10, 200, 30);
                let agree = child(w!("BUTTON"), w!("Agree"), BS_AUTOCHECKBOX, AGREE, 330, 10, 120, 30);
                for i in 0..extra {
                    let (x, y) = (10 + (i % 30) as i32 * 42, 50 + (i / 30) as i32 * 42);
                    child(w!("BUTTON"), w!("B"), BS_PUSHBUTTON, 100 + i, x, y, 40, 40);
                }
                let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
                tx.send((hwnd.0 as usize, edit.0 as usize, agree.0 as usize)).unwrap();
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
        let (hwnd, edit, agree) = rx.recv_timeout(Duration::from_secs(10)).expect("fixture window");
        std::thread::sleep(Duration::from_millis(300));
        Fixture { hwnd, edit, agree }
    }

    fn target(&self) -> TreeOptions {
        TreeOptions { target: TreeTarget::Window(WindowId(self.hwnd as u32)), ..TreeOptions::default() }
    }

    fn text(&self) -> String {
        let mut buffer = [0u16; 256];
        // SAFETY: the edit lives until the fixture is dropped; the buffer is a local.
        let n = unsafe { GetWindowTextW(HWND(self.edit as *mut _), &mut buffer) };
        String::from_utf16_lossy(&buffer[..n.max(0) as usize])
    }

    fn checked(&self) -> bool {
        // SAFETY: plain message to a live control.
        unsafe { SendMessageW(HWND(self.agree as *mut _), BM_GETCHECK, None, None) }.0 == 1
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: posting to a window owned by the fixture thread, which then exits its loop.
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

fn find<'a>(root: &'a Element, role: &str, title: Option<&str>) -> &'a Element {
    root.find(|e| e.role == role && title.is_none_or(|t| e.title.as_deref() == Some(t)))
        .unwrap_or_else(|| panic!("no {role} {title:?} in {root:#?}"))
}

/// The first snapshot of a process can meet UI Automation still starting up (loading its
/// proxies): retry a few times and report what happened.
fn first_tree(backend: &AxBackend, options: &TreeOptions) -> cu_core::Tree {
    for attempt in 1..=3 {
        let started = Instant::now();
        match backend.tree(options) {
            Ok(tree) => {
                report(&format!("first snapshot (attempt {attempt}): {:?}", started.elapsed()));
                return tree;
            }
            Err(e) => {
                report(&format!("first snapshot attempt {attempt} failed after {:?}: {e}", started.elapsed()))
            }
        }
    }
    panic!("no snapshot in three attempts");
}

fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    done()
}

#[test]
#[ignore = "drives UI Automation on a real desktop; Windows CI only (CU_LIVE_TESTS=1)"]
fn uia_tree_has_the_fixture_controls_with_their_roles() {
    if !live() {
        return;
    }
    let fixture = Fixture::new(0);
    let backend = AxBackend::new();
    assert!(backend.is_trusted());
    let tree = first_tree(&backend, &fixture.target());
    assert_eq!(tree.pid as u32, std::process::id());
    assert_eq!(tree.root.role, "AXWindow");
    assert_eq!(tree.root.title.as_deref(), Some("cu-ax live"));
    let save = find(&tree.root, "AXButton", Some("Save"));
    let edit = find(&tree.root, "AXTextField", None);
    let agree = find(&tree.root, "AXCheckBox", Some("Agree"));
    assert_eq!(agree.value.as_deref(), Some("0"));
    assert!(save.actions.iter().any(|a| a == "AXPress"), "{:?}", save.actions);
    let window = tree.root.frame.unwrap();
    for e in [save, edit, agree] {
        let frame = e.frame.unwrap();
        assert!(window.contains_rect(&frame), "{frame:?} outside {window:?}");
        assert!(e.enabled);
    }

    // Ids are stable across snapshots, in both read modes.
    let again = backend.tree(&fixture.target()).unwrap();
    assert_eq!(find(&again.root, "AXButton", Some("Save")).id, save.id);
    let level = AxBackend::with_config(AxConfig { whole_subtree: Some(false), ..Default::default() });
    let by_level = level.tree(&fixture.target()).unwrap();
    let roles =
        |root: &Element| root.iter().map(|(e, _)| (e.role.clone(), e.title.clone())).collect::<Vec<_>>();
    assert_eq!(roles(&by_level.root), roles(&tree.root));

    // The application snapshot holds the window; diffs of an unchanged UI are empty.
    let app =
        backend.tree(&TreeOptions { target: TreeTarget::App(tree.pid), ..TreeOptions::default() }).unwrap();
    assert_eq!(app.root.role, "AXApplication");
    assert!(app.root.find(|e| e.title.as_deref() == Some("cu-ax live")).is_some());
    backend.tree_delta(&fixture.target()).unwrap();
    let delta = backend.tree_delta(&fixture.target()).unwrap();
    assert!(delta.diff.unwrap().is_empty());

    // Ids survive the registry forgetting them, through their path.
    let id = save.id.clone().unwrap();
    assert_eq!(backend.child_count(tree.root.id.as_ref().unwrap()).unwrap(), tree.root.children.len());
    backend.forget_elements();
    assert_eq!(backend.element(&id).unwrap().title.as_deref(), Some("Save"));
    let sub = backend.subtree(tree.root.id.as_ref().unwrap(), &TreeOptions::default()).unwrap();
    assert_eq!(sub.root.count(), tree.root.count());

    // Hit-testing finds the button.
    let at = backend.element_at(save.frame.unwrap().center()).unwrap();
    assert_eq!((at.role.as_str(), at.title.as_deref()), ("AXButton", Some("Save")));
}

#[test]
#[ignore = "drives UI Automation on a real desktop; Windows CI only (CU_LIVE_TESTS=1)"]
fn uia_press_set_value_and_focus_work() {
    if !live() {
        return;
    }
    let fixture = Fixture::new(0);
    let backend = AxBackend::new();
    let tree = first_tree(&backend, &fixture.target());
    let save = find(&tree.root, "AXButton", Some("Save")).id.clone().unwrap();
    let edit = find(&tree.root, "AXTextField", None).id.clone().unwrap();
    let agree = find(&tree.root, "AXCheckBox", Some("Agree")).id.clone().unwrap();

    let before = PRESSES.load(Ordering::SeqCst);
    backend.perform_action(&save, "AXPress").unwrap();
    assert!(wait_until(|| PRESSES.load(Ordering::SeqCst) > before), "the button was not pressed");

    backend.set_value(&edit, "hello").unwrap();
    assert!(wait_until(|| fixture.text() == "hello"), "edit holds {:?}", fixture.text());
    assert_eq!(backend.element(&edit).unwrap().value.as_deref(), Some("hello"));

    backend.set_value(&agree, "1").unwrap();
    assert!(wait_until(|| fixture.checked()));
    backend.perform_action(&agree, "AXPress").unwrap();
    assert!(wait_until(|| !fixture.checked()));
    backend.set_value(&agree, "true").unwrap();
    assert!(wait_until(|| fixture.checked()));
    assert_eq!(backend.element(&agree).unwrap().value.as_deref(), Some("1"));

    assert!(matches!(backend.perform_action(&save, "AXFrobnicate"), Err(Error::Unsupported(_))));
    assert!(matches!(backend.perform_action(&save, "AXIncrement"), Err(Error::Unsupported(_))));

    backend.focus(&edit).unwrap();
    match backend.focused_element() {
        Ok(focused) => report(&format!("focused after focus(): {} {:?}", focused.role, focused.title)),
        Err(e) => report(&format!("focused_element failed: {e}")),
    }
}

#[test]
#[ignore = "drives UI Automation on a real desktop; Windows CI only (CU_LIVE_TESTS=1)"]
fn uia_change_events_arrive() {
    if !live() {
        return;
    }
    let fixture = Fixture::new(0);
    let backend = AxBackend::new();
    let pid = std::process::id() as i32;
    let tree = first_tree(&backend, &fixture.target());
    let edit = find(&tree.root, "AXTextField", None).id.clone().unwrap();
    let agree = find(&tree.root, "AXCheckBox", Some("Agree")).id.clone().unwrap();
    let events = backend.watch(pid, ChangeMask::ALL).unwrap();
    assert!(backend.change_count(pid).is_some());

    backend.set_value(&edit, "changed").unwrap();
    backend.perform_action(&agree, "AXPress").unwrap();
    let mut seen = Vec::new();
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until && seen.len() < 8 {
        if let Some(event) = events.wait(Duration::from_millis(200)) {
            seen.push((event.notification, event.element.is_some()));
        } else if !seen.is_empty() {
            break;
        }
    }
    report(&format!("UIA events after set_value + press: {seen:?}"));
    assert!(!seen.is_empty(), "no change event arrived");
    assert!(backend.change_count(pid).unwrap() > 0);
}

#[test]
#[ignore = "drives UI Automation on a real desktop; Windows CI only (CU_LIVE_TESTS=1)"]
fn uia_tree_fetch_speed() {
    if !live() {
        return;
    }
    let fixture = Fixture::new(600);
    measure("in-process window", fixture.hwnd);

    // The same window in another process (this test binary, re-run as a fixture host): the
    // case that matters, where every request crosses a process boundary.
    let mut host = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["fixture_host", "--exact", "--ignored", "--nocapture", "--test-threads=1"])
        .env("CU_AX_FIXTURE_HOST", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = host.stdout.take().unwrap();
    let (found, handshake) = mpsc::channel();
    std::thread::spawn(move || {
        let hwnd = std::io::BufRead::lines(std::io::BufReader::new(stdout))
            // libtest prints `test fixture_host ... ` on the same line first.
            .find_map(|l| {
                let l = l.ok()?;
                let at = l.find("CU_AX_HWND=")? + "CU_AX_HWND=".len();
                Some(l[at..].split_whitespace().next()?.parse::<usize>().ok())
            })
            .flatten();
        let _ = found.send(hwnd);
    });
    let Ok(Some(hwnd)) = handshake.recv_timeout(Duration::from_secs(60)) else {
        let _ = host.kill();
        panic!("the fixture host process did not report its window");
    };
    std::thread::sleep(Duration::from_millis(300));
    measure("other process", hwnd);
    drop(host.stdin.take());
    let _ = host.kill();
    let _ = host.wait();
}

/// Host the 600-button window for `uia_tree_fetch_speed` when re-run as its child.
#[test]
#[ignore = "drives UI Automation on a real desktop; Windows CI only (CU_LIVE_TESTS=1)"]
fn fixture_host() {
    if std::env::var("CU_AX_FIXTURE_HOST").as_deref() != Ok("1") {
        return;
    }
    let fixture = Fixture::new(600);
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "CU_AX_HWND={}", fixture.hwnd);
    let _ = out.flush();
    drop(out);
    let mut sink = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut sink);
}

fn measure(what: &str, hwnd: usize) {
    let target = TreeOptions { target: TreeTarget::Window(WindowId(hwnd as u32)), ..TreeOptions::default() };
    first_tree(&AxBackend::new(), &target);
    for (label, whole) in [("whole subtree", Some(true)), ("level by level", Some(false))] {
        let backend = AxBackend::with_config(AxConfig { whole_subtree: whole, ..Default::default() });
        let options = TreeOptions { visible_only: false, ..target };
        let mut best = Duration::MAX;
        let mut count = 0;
        for _ in 0..5 {
            let started = Instant::now();
            let tree = backend.tree(&options).unwrap();
            best = best.min(started.elapsed());
            count = tree.root.count();
        }
        assert!(count > 600, "{count}");
        let per_thousand = best.as_secs_f64() * 1000.0 * 1000.0 / count as f64;
        report(&format!(
            "cu-ax UIA tree fetch, {what} ({label}): {count} elements in {:.2} ms = {per_thousand:.2} ms per 1000 elements",
            best.as_secs_f64() * 1000.0
        ));
        if whole == Some(true) {
            // What each property costs on one button, read on its own.
            let tree = backend.tree(&options).unwrap();
            let button = tree.root.find(|e| e.role == "AXButton").unwrap().id.clone().unwrap();
            let names: Vec<&str> = cu_ax::uia::PROPERTY_NAMES.iter().map(|(_, n)| *n).collect();
            let costs = backend.profile_attributes(&button, &names, 20).unwrap();
            let line: Vec<String> = costs
                .iter()
                .map(|c| {
                    format!(
                        "{}={}us{}",
                        c.attribute,
                        c.mean.as_micros(),
                        if c.supported { "" } else { "(-)" }
                    )
                })
                .collect();
            report(&format!("cu-ax UIA property costs, {what}: {}", line.join(" ")));
            let batch = backend.profile_batch(&button, &names, 20).unwrap();
            report(&format!("cu-ax UIA all properties in one request, {what}: {batch:?}"));
        }
    }
}

/// Run one group of the `uia_speed` example (the tree-read speed matrix: this backend against
/// raw UI Automation strategies and plain Win32 on the fixture, Notepad, Explorer, the taskbar
/// and Edge). It appends its table to `$GITHUB_STEP_SUMMARY`. Each group is a test of its own
/// so that each gets the full per-test deadline (tests run in name order, one at a time).
fn speed_matrix(cargo_command: &str, release: bool, group: Option<&str>) {
    let mut command = std::process::Command::new(env!("CARGO"));
    command.args([cargo_command, "-q", "-p", "cu-ax", "--example", "uia_speed"]);
    if release {
        command.arg("--release");
    }
    if let Some(group) = group {
        command.args(["--", "--only", group]);
    }
    let started = Instant::now();
    let status = command.current_dir(env!("CARGO_MANIFEST_DIR")).status().unwrap();
    report(&format!(
        "cargo {cargo_command} uia_speed {group:?} (release: {release}): {status} in {:?}",
        started.elapsed()
    ));
    assert!(status.success());
}

fn examples_dirs() -> Vec<std::path::PathBuf> {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"), Into::into);
    ["debug", "release"].iter().map(|p| target.join(p).join("examples")).collect()
}

fn speed_tables() -> Vec<std::path::PathBuf> {
    let mut out: Vec<_> = examples_dirs()
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("uia_speed-") && n.ends_with(".md"))
        })
        .collect();
    out.sort();
    out
}

#[test]
#[ignore = "builds the release speed matrix; Windows CI only (CU_LIVE_TESTS=1)"]
fn uia_speed_matrix_a_build_release() {
    if live() {
        for stale in speed_tables() {
            let _ = std::fs::remove_file(stale);
        }
        speed_matrix("build", true, None);
    }
}

#[test]
#[ignore = "drives UI Automation; Windows CI only (CU_LIVE_TESTS=1)"]
fn uia_speed_matrix_b_release_zoo() {
    if live() {
        speed_matrix("run", true, Some("zoo"));
    }
}

#[test]
#[ignore = "launches applications on a real desktop; Windows CI only (CU_LIVE_TESTS=1)"]
fn uia_speed_matrix_c_release_phases() {
    if live() {
        speed_matrix("run", true, Some("phases"));
    }
}

#[test]
#[ignore = "drives UI Automation; Windows CI only (CU_LIVE_TESTS=1)"]
fn uia_speed_matrix_d_release_fixtures() {
    if live() {
        speed_matrix("run", true, Some("fixtures"));
    }
}

#[test]
#[ignore = "launches applications on a real desktop; Windows CI only (CU_LIVE_TESTS=1)"]
fn uia_speed_matrix_e_release_apps() {
    if live() {
        speed_matrix("run", true, Some("apps"));
    }
}

#[test]
#[ignore = "launches applications on a real desktop; Windows CI only (CU_LIVE_TESTS=1)"]
fn uia_speed_matrix_f_release_native_properties() {
    if live() {
        speed_matrix("run", true, Some("native-properties"));
    }
}

#[test]
#[ignore = "launches applications on a real desktop; Windows CI only (CU_LIVE_TESTS=1)"]
fn uia_speed_matrix_g_release_nonclient() {
    if live() {
        speed_matrix("run", true, Some("nonclient"));
    }
}

/// Shows the speed matrices in the CI log. Passing tests' output is not shown there and the job
/// summary is not readable through the API, so this one reports by failing, with the tables
/// as its message, whenever any were produced.
#[test]
#[ignore = "reports the speed matrix; Windows CI only (CU_LIVE_TESTS=1)"]
fn uia_speed_matrix_z_report() {
    if !live() {
        return;
    }
    let tables: Vec<String> = speed_tables().iter().filter_map(|p| std::fs::read_to_string(p).ok()).collect();
    assert!(tables.is_empty(), "REPORT ONLY, not a defect: the UIA speed matrices\n\n{}", tables.join("\n"));
}

/// A window with one of each classic control kind (and a few the Win32 fast path must leave
/// to UI Automation), on a thread of its own. Returns the window and its edit after a label.
fn zoo() -> usize {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // SAFETY: plain Win32 window creation and a message loop on this thread; every pointer
        // argument is a static wide string or a local.
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance.into(),
                lpszClassName: w!("CuAxLiveZoo"),
                ..Default::default()
            };
            RegisterClassW(&class);
            // Topmost, so windows other tests left behind do not cover its title bar.
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST,
                w!("CuAxLiveZoo"),
                w!("cu-ax live zoo"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                60,
                60,
                900,
                600,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            let make = |parent: HWND, class: PCWSTR, text: PCWSTR, style: u32, id: usize, x, y, w, h| {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    text,
                    WS_CHILD | WINDOW_STYLE(style),
                    x,
                    y,
                    w,
                    h,
                    Some(parent),
                    Some(HMENU(id as *mut _)),
                    Some(instance.into()),
                    None,
                )
                .unwrap_or_default()
            };
            let shown = (WS_VISIBLE | WS_TABSTOP).0;
            let child = |class, text, style: i32, id, x, y, w, h| {
                make(hwnd, class, text, shown | style as u32, id, x, y, w, h)
            };
            child(w!("BUTTON"), w!("&Save"), BS_DEFPUSHBUTTON, 1, 10, 10, 100, 30);
            child(w!("BUTTON"), w!("Push"), BS_PUSHBUTTON, 2, 120, 10, 100, 30);
            child(w!("BUTTON"), w!("Off"), BS_PUSHBUTTON | WS_DISABLED.0 as i32, 3, 230, 10, 100, 30);
            let check = child(w!("BUTTON"), w!("Agree"), BS_AUTOCHECKBOX, 4, 340, 10, 100, 30);
            SendMessageW(check, BM_SETCHECK, Some(WPARAM(1)), None);
            child(w!("BUTTON"), w!("Tri"), BS_AUTO3STATE, 5, 450, 10, 100, 30);
            let radio =
                child(w!("BUTTON"), w!("One"), BS_AUTORADIOBUTTON | WS_GROUP.0 as i32, 6, 10, 50, 100, 30);
            SendMessageW(radio, BM_SETCHECK, Some(WPARAM(1)), None);
            child(w!("BUTTON"), w!("Two"), BS_AUTORADIOBUTTON, 7, 120, 50, 100, 30);
            child(w!("BUTTON"), w!("Group"), BS_GROUPBOX, 8, 230, 50, 200, 60);
            child(w!("STATIC"), w!("&Label:"), 0, 9, 10, 90, 100, 20);
            let edit =
                child(w!("EDIT"), w!("hello"), ES_AUTOHSCROLL | WS_BORDER.0 as i32, 10, 10, 120, 150, 24);
            child(w!("EDIT"), w!("secret"), ES_PASSWORD | WS_BORDER.0 as i32, 11, 170, 120, 150, 24);
            child(w!("EDIT"), w!("fixed"), ES_READONLY | WS_BORDER.0 as i32, 12, 330, 120, 150, 24);
            child(w!("BUTTON"), w!("Before edit"), BS_PUSHBUTTON, 21, 490, 120, 100, 24);
            child(w!("EDIT"), w!("after a button"), WS_BORDER.0 as i32, 22, 600, 120, 150, 24);
            child(w!("STATIC"), w!("Centred & literal"), 1 | 0x80, 23, 10, 290, 150, 20);
            child(w!("STATIC"), w!("No id"), 0, 0xFFFF, 170, 290, 100, 20);
            child(
                w!("EDIT"),
                w!("line one\r\nline two"),
                ES_MULTILINE | WS_VSCROLL.0 as i32 | WS_BORDER.0 as i32,
                13,
                10,
                150,
                200,
                60,
            );
            let list = child(w!("LISTBOX"), w!(""), LBS_NOTIFY | WS_BORDER.0 as i32, 15, 380, 150, 120, 80);
            for item in [w!("first"), w!("second")] {
                SendMessageW(list, LB_ADDSTRING, None, Some(LPARAM(item.0 as isize)));
            }
            make(hwnd, w!("BUTTON"), w!("Hidden"), BS_PUSHBUTTON as u32, 16, 10, 220, 100, 30);
            // Enough plain buttons for the fast path to pay off on this window.
            for i in 0..24usize {
                let (x, y) = (520 + (i % 6) as i32 * 60, 300 + (i / 6) as i32 * 34);
                child(w!("BUTTON"), w!("Z"), BS_PUSHBUTTON, 100 + i, x, y, 56, 30);
            }
            let panel = child(w!("CuAxLiveZoo"), w!("panel"), 0, 18, 10, 320, 300, 100);
            make(panel, w!("BUTTON"), w!("Inner"), shown | BS_PUSHBUTTON as u32, 19, 10, 10, 100, 30);
            make(panel, w!("STATIC"), w!("Inner label"), shown, 20, 120, 10, 100, 20);
            let off = child(w!("CuAxLiveZoo"), w!("off panel"), WS_DISABLED.0 as i32, 24, 320, 320, 300, 100);
            make(off, w!("BUTTON"), w!("In disabled"), shown | BS_PUSHBUTTON as u32, 25, 10, 10, 100, 30);
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetFocus(Some(edit));
            tx.send(hwnd.0 as usize).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    });
    let hwnd = rx.recv_timeout(Duration::from_secs(10)).expect("zoo window");
    std::thread::sleep(Duration::from_millis(300));
    hwnd
}

/// An element tree with ids reduced to their paths (registry handles differ per backend).
fn comparable(element: &Element) -> Element {
    let mut e = element.clone();
    e.id = element.id.as_ref().map(|id| {
        let parsed = cu_ax::id::parse(id).unwrap();
        cu_core::ElementId::new(format!("{:?}", parsed.path))
    });
    e.children = element.children.iter().map(comparable).collect();
    e
}

/// The first difference between two trees, as a path of child indices and both elements.
fn first_difference(a: &Element, b: &Element, at: &str) -> Option<String> {
    let shallow = |e: &Element| Element { children: Vec::new(), ..e.clone() };
    if shallow(a) != shallow(b) || a.children.len() != b.children.len() {
        return Some(format!(
            "at {at}: {:?} ({} children)\n  vs {:?} ({} children)",
            shallow(a),
            a.children.len(),
            shallow(b),
            b.children.len()
        ));
    }
    a.children
        .iter()
        .zip(&b.children)
        .enumerate()
        .find_map(|(i, (x, y))| first_difference(x, y, &format!("{at}/{i}")))
}

/// Snapshots with the Win32 fast path equal snapshots read entirely through UI Automation,
/// level by level. (Not whole-subtree reads: on the 600-button window, UI Automation's
/// whole-subtree cache leaves out the title bar's children, which level-by-level reads and
/// the fast path both list.) Returns both times.
fn assert_same_tree(what: &str, options: &TreeOptions) -> (Duration, Duration, u64) {
    let fast = AxBackend::new();
    let slow = AxBackend::with_config(AxConfig { whole_subtree: Some(false), ..Default::default() })
        .with_win32_controls(false);
    let _ = fast.tree(options);
    let _ = slow.tree(options);
    let started = Instant::now();
    let a = fast.tree(options).unwrap();
    let fast_time = started.elapsed();
    let started = Instant::now();
    let b = slow.tree(options).unwrap();
    let slow_time = started.elapsed();
    let built = fast.win32_built();
    report(&format!(
        "{what}: {} elements, Win32 fast path {fast_time:?} ({built} built from Win32 over two snapshots), UI Automation only {slow_time:?}",
        a.root.count()
    ));
    let (a, b) = (comparable(&a.root), comparable(&b.root));
    if let Some(difference) = first_difference(&a, &b, "") {
        panic!("{what}: the Win32 fast path changed the tree {difference}");
    }
    (fast_time, slow_time, built)
}

#[test]
#[ignore = "drives UI Automation on a real desktop; Windows CI only (CU_LIVE_TESTS=1)"]
fn uia_win32_fast_path_reads_the_same_tree() {
    if !live() {
        return;
    }
    let window = |hwnd: usize| TreeOptions {
        target: TreeTarget::Window(WindowId(hwnd as u32)),
        visible_only: false,
        ..TreeOptions::default()
    };
    let zoo = zoo();
    let (_, _, built) = assert_same_tree("zoo window", &window(zoo));
    assert!(built > 0, "the fast path did not engage on the zoo");
    let fixture = Fixture::new(600);
    let (fast, slow, built) = assert_same_tree("600 buttons", &window(fixture.hwnd));
    assert!(
        built >= 1200 && fast * 3 < slow,
        "the fast path did not engage: {built} built, {fast:?} against {slow:?}"
    );
    let pid = std::process::id() as i32;
    assert_same_tree(
        "this process",
        &TreeOptions { target: TreeTarget::App(pid), visible_only: false, ..TreeOptions::default() },
    );
    // Level by level, and with a node budget.
    let level = TreeOptions { max_nodes: Some(40), ..window(zoo) };
    let _ = assert_same_tree("zoo window, 40 nodes", &level);

    // Actions on an element built from Win32 reach the control.
    let backend = AxBackend::new();
    let tree = backend.tree(&window(fixture.hwnd)).unwrap();
    let save = find(&tree.root, "AXButton", Some("Save")).id.clone().unwrap();
    let before = PRESSES.load(Ordering::SeqCst);
    backend.perform_action(&save, "AXPress").unwrap();
    assert!(wait_until(|| PRESSES.load(Ordering::SeqCst) > before), "the button was not pressed");
    backend.set_value(&find(&tree.root, "AXTextField", None).id.clone().unwrap(), "typed").unwrap();
    assert!(wait_until(|| fixture.text() == "typed"));

    // Notepad, a real classic application (its edit and status bar are read through UIA).
    if let Ok(mut notepad) = std::process::Command::new("notepad.exe").spawn() {
        let until = Instant::now() + Duration::from_secs(10);
        let mut hwnd = None;
        while hwnd.is_none() && Instant::now() < until {
            // SAFETY: plain Win32 lookup with a static wide string.
            hwnd = unsafe { FindWindowW(w!("Notepad"), PCWSTR::null()) }.ok().filter(|h| !h.0.is_null());
            std::thread::sleep(Duration::from_millis(200));
        }
        if let Some(hwnd) = hwnd {
            let _ = assert_same_tree("Notepad", &window(hwnd.0 as usize));
        }
        let _ = notepad.kill();
    }
}
