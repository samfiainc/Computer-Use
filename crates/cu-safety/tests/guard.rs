//! Behaviour of `GuardedBackend` over the mock computer.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{
    Action, AppInfo, Backend, CaptureOptions, CaptureTarget, Element, ElementId, Error, Key, KeyChord,
    Modifiers, MouseButton, Pid, Point, Rect, Tree, TreeOptions, TreeTarget, WindowId, WindowInfo,
};
use cu_safety::{
    AbortHandle, AuditLog, AuditOptions, AuditReader, AuditRecord, ConfirmRequest, Decision, GuardedBackend,
    ManualClock, Op, Outcome, Policy, SensitiveMode,
};

const TERMINAL: Pid = 100;
const KEYCHAIN: Pid = 200;
const SAFARI: Pid = 300;
const TERMINAL_BOUNDS: Rect = Rect::new(850.0, 100.0, 400.0, 300.0);
const BANK_BOUNDS: Rect = Rect::new(0.0, 620.0, 400.0, 180.0);

/// Somewhere inside the mock app's own window, over nothing sensitive.
const SAFE: Point = Point::new(500.0, 300.0);
const IN_TERMINAL: Point = Point::new(900.0, 150.0);
const IN_BANK: Point = Point::new(50.0, 700.0);
const ON_DESKTOP: Point = Point::new(20.0, 20.0);

fn app(pid: Pid, name: &str, bundle: &str, active: bool) -> AppInfo {
    AppInfo { pid, name: name.into(), bundle_id: Some(bundle.into()), path: None, active, hidden: false }
}

fn window(id: u32, pid: Pid, app: &str, title: &str, bounds: Rect) -> WindowInfo {
    WindowInfo {
        id: WindowId(id),
        pid,
        app_name: app.into(),
        title: title.into(),
        bounds,
        layer: 0,
        on_screen: true,
    }
}

fn apps(front: Pid) -> Vec<AppInfo> {
    vec![
        app(MockComputer::PID, "MockApp", "com.example.MockApp", front == MockComputer::PID),
        app(TERMINAL, "Terminal", "com.apple.Terminal", front == TERMINAL),
        app(KEYCHAIN, "Keychain Access", "com.apple.keychainaccess", front == KEYCHAIN),
        app(SAFARI, "Safari", "com.apple.Safari", front == SAFARI),
    ]
}

/// The mock computer plus a terminal, a banking page and Keychain Access.
fn world() -> MockComputer {
    let mock = MockComputer::new();
    mock.set_apps(apps(MockComputer::PID));
    mock.set_windows(vec![
        window(1, MockComputer::PID, "MockApp", "Mock Window", Rect::new(200.0, 200.0, 600.0, 400.0)),
        window(2, TERMINAL, "Terminal", "zsh", TERMINAL_BOUNDS),
        window(3, SAFARI, "Safari", "Riverside Bank – Log in", BANK_BOUNDS),
        window(4, KEYCHAIN, "Keychain Access", "Keychain Access", Rect::new(900.0, 500.0, 300.0, 250.0)),
    ]);
    mock
}

fn temp_dir(label: &str) -> std::path::PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("cu-safety-it-{label}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn policy(edit: impl FnOnce(&mut Policy)) -> Policy {
    let mut policy = Policy::default();
    // Unlimited rate unless a test asks otherwise, so unrelated tests never trip the limiter.
    policy.limits.actions_per_second = 0.0;
    edit(&mut policy);
    policy
}

fn guarded(mock: &MockComputer, edit: impl FnOnce(&mut Policy)) -> (GuardedBackend, Backend) {
    let guard = GuardedBackend::new(mock.backend(), policy(edit)).unwrap();
    let backend = guard.backend();
    (guard, backend)
}

#[track_caller]
fn blocked<T: std::fmt::Debug>(result: cu_core::Result<T>) -> String {
    match result {
        Err(Error::Blocked(reason)) => reason,
        other => panic!("expected Error::Blocked, got {other:?}"),
    }
}

#[track_caller]
fn cancelled<T: std::fmt::Debug>(result: cu_core::Result<T>) -> String {
    match result {
        Err(Error::Cancelled(reason)) => reason,
        other => panic!("expected Error::Cancelled, got {other:?}"),
    }
}

fn chord(s: &str) -> KeyChord {
    s.parse().unwrap()
}

fn read_log(log: &AuditLog) -> Vec<AuditRecord<'static>> {
    AuditReader::open(log.path()).unwrap().collect::<cu_core::Result<_>>().unwrap()
}

#[test]
fn permitted_actions_pass_through_unchanged() {
    let mock = world();
    let (guard, backend) = guarded(&mock, |_| {});
    backend.perform(&Action::click(SAFE)).unwrap();
    backend.perform(&Action::type_text("hello")).unwrap();
    backend.perform(&Action::key(chord("cmd+c"))).unwrap();
    backend.perform(&Action::Scroll { at: None, dx: 0.0, dy: 40.0 }).unwrap();
    backend.perform(&Action::Press { element: ElementId::new("mock:ok"), action: None }).unwrap();
    let events = mock.take_events();
    assert_eq!(events[0], InputEvent::MouseMove(SAFE));
    assert!(matches!(events[1], InputEvent::MouseDown { click_count: 1, .. }));
    assert!(matches!(events[2], InputEvent::MouseUp { .. }));
    assert_eq!(events[3], InputEvent::TypeText("hello".into()));
    assert_eq!(events[4], InputEvent::KeyDown { key: Key::Char('c'), modifiers: Modifiers::CMD });
    // A scroll "under the cursor" is delivered at the point that was checked.
    assert!(matches!(events[6], InputEvent::Scroll { at: Some(SAFE), .. }));
    assert_eq!(
        events[7],
        InputEvent::ElementAction { id: ElementId::new("mock:ok"), action: "AXPress".into() }
    );
    assert_eq!(events.len(), 8);
    let stats = guard.stats();
    assert_eq!((stats.allowed, stats.denied), (5, 0));
    // Reads and listings work too.
    assert_eq!(backend.apps.windows().unwrap().len(), 4);
    assert_eq!(backend.screenshot().unwrap().width, 2560);
    assert_eq!(backend.accessibility.tree(&TreeOptions::default()).unwrap().pid, MockComputer::PID);
    assert!(backend.recognize_text(&backend.screenshot().unwrap()).is_ok());
    assert_eq!(backend.input.cursor_position().unwrap(), SAFE);
}

#[test]
fn denied_apps_are_off_limits_for_pointer_keyboard_and_reads() {
    let mock = world();
    let (guard, backend) = guarded(&mock, |p| p.apps.deny = vec!["com.apple.Terminal".into()]);

    let reason = blocked(backend.perform(&Action::click(IN_TERMINAL)));
    assert_eq!(reason, "app Terminal (com.apple.Terminal) is on the deny list");
    blocked(backend.input.mouse_move(IN_TERMINAL));
    blocked(backend.input.scroll(Some(IN_TERMINAL), 0.0, 10.0));
    blocked(backend.input.mouse_down(IN_TERMINAL, MouseButton::Left, 1, Modifiers::NONE));
    // A drag may neither start nor end there.
    blocked(backend.input.drag(&[SAFE, IN_TERMINAL], MouseButton::Left, Duration::ZERO));
    blocked(backend.input.drag(&[IN_TERMINAL, SAFE], MouseButton::Left, Duration::ZERO));
    blocked(backend.accessibility.element_at(IN_TERMINAL));
    blocked(
        backend.accessibility.tree(&TreeOptions { target: TreeTarget::App(TERMINAL), ..Default::default() }),
    );
    blocked(
        backend
            .accessibility
            .tree(&TreeOptions { target: TreeTarget::Window(WindowId(2)), ..Default::default() }),
    );
    blocked(backend.apps.activate(TERMINAL));
    blocked(backend.apps.focus_window(WindowId(2)));
    blocked(backend.apps.launch("Terminal"));
    blocked(backend.apps.launch("/System/Applications/Utilities/Terminal.app"));
    assert!(mock.events().is_empty(), "{:?}", mock.events());

    // Keyboard input goes to the frontmost app: fine while that is MockApp ...
    backend.perform(&Action::type_text("ls")).unwrap();
    backend.accessibility.focused_element().unwrap_err(); // nothing focused, but not blocked
                                                          // ... refused once the terminal is in front.
    mock.set_apps(apps(TERMINAL));
    // The cached app list still says MockApp is in front, but the frontmost app is re-read
    // right before delivery, so even this first key is refused.
    let reason = blocked(backend.perform(&Action::key(chord("tab"))));
    assert!(reason.starts_with("the target changed before delivery"), "{reason}");
    let reason = blocked(backend.perform(&Action::type_text("rm -rf ~")));
    assert!(reason.contains("Terminal"), "{reason}");
    blocked(backend.perform(&Action::key(chord("return"))));
    blocked(backend.input.key_down(Key::Char('a'), Modifiers::NONE));
    blocked(backend.accessibility.focused_element());
    blocked(backend.accessibility.tree(&TreeOptions::default()));
    assert!(!mock.events().iter().any(|e| matches!(e, InputEvent::TypeText(t) if t.contains("rm"))));
    assert!(guard.stats().denied >= 13);
}

#[test]
fn allow_list_denies_everything_else() {
    let mock = world();
    let (_guard, backend) = guarded(&mock, |p| p.apps.allow = vec!["com.example.*".into()]);
    backend.perform(&Action::click(SAFE)).unwrap();
    backend.perform(&Action::type_text("ok")).unwrap();
    let reason = blocked(backend.perform(&Action::click(ON_DESKTOP)));
    assert_eq!(reason, "target is not a window of an allowed app");
    let reason = blocked(backend.perform(&Action::click(IN_BANK)));
    assert_eq!(reason, "app Safari (com.apple.Safari) is not on the allow list");
    blocked(backend.apps.launch("Safari"));
    blocked(backend.apps.activate(SAFARI));
    blocked(backend.apps.activate(999)); // unknown pid: not provably allowed
    backend.apps.activate(MockComputer::PID).unwrap();
    assert_eq!(backend.apps.launch("MockApp").unwrap(), MockComputer::PID);
}

#[test]
fn window_title_rules() {
    let mock = world();
    let (_guard, backend) = guarded(&mock, |p| {
        p.windows.deny_titles = vec!["zsh".into()];
        p.sensitive.mode = SensitiveMode::Allow;
    });
    let reason = blocked(backend.perform(&Action::click(IN_TERMINAL)));
    assert_eq!(reason, "window title \"zsh\" matches denied pattern \"zsh\"");
    blocked(backend.apps.focus_window(WindowId(2)));
    backend.perform(&Action::click(IN_BANK)).unwrap();
    backend.apps.focus_window(WindowId(3)).unwrap();
}

#[test]
fn sensitive_contexts_need_confirmation() {
    let mock = world();
    // Default confirmer refuses.
    let (guard, backend) = guarded(&mock, |_| {});
    let reason = blocked(backend.perform(&Action::click(IN_BANK)));
    assert!(reason.starts_with("confirmation required and not given: window title"), "{reason}");
    assert!(reason.contains("bank"), "{reason}");
    blocked(backend.perform(&Action::click(Point::new(950.0, 550.0)))); // Keychain Access
    blocked(backend.apps.launch("Keychain Access"));
    blocked(backend.apps.activate(KEYCHAIN));
    // Hovering is harmless and allowed.
    backend.input.mouse_move(IN_BANK).unwrap();
    assert_eq!(mock.take_events(), [InputEvent::MouseMove(IN_BANK)]);
    assert_eq!(guard.stats().refused, 4);

    // A confirmer sees the operation, the reason and the target, and can approve.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_by_confirmer = seen.clone();
    let guard = GuardedBackend::builder(mock.backend(), policy(|_| {}))
        .confirmer(move |request: &ConfirmRequest<'_>| {
            seen_by_confirmer.lock().unwrap().push((
                request.op.kind(),
                request.reason.to_string(),
                request.target.app_name.map(str::to_string),
                request.target.window_title.map(str::to_string),
            ));
            matches!(request.op, Op::Click { .. })
        })
        .build()
        .unwrap();
    let backend = guard.backend();
    backend.perform(&Action::click(IN_BANK)).unwrap();
    blocked(backend.perform(&Action::Scroll { at: Some(IN_BANK), dx: 0.0, dy: 5.0 }));
    assert_eq!(mock.take_events().len(), 3);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].0, "click");
    assert_eq!(seen[0].2.as_deref(), Some("Safari"));
    assert_eq!(seen[0].3.as_deref(), Some("Riverside Bank – Log in"));
    assert_eq!(seen[1].0, "scroll");
    let stats = guard.stats();
    assert_eq!((stats.confirmed, stats.refused), (1, 1));

    // Deny mode never asks.
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let guard = GuardedBackend::builder(mock.backend(), policy(|p| p.sensitive.mode = SensitiveMode::Deny))
        .confirmer(move |_: &ConfirmRequest<'_>| {
            counter.fetch_add(1, Ordering::SeqCst);
            true
        })
        .build()
        .unwrap();
    let reason = blocked(guard.backend().perform(&Action::click(IN_BANK)));
    assert!(reason.starts_with("window title"), "{reason}");
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

fn tree_with_password_field(focused: bool) -> Tree {
    let mut password = Element::new("AXTextField");
    password.subrole = Some("AXSecureTextField".into());
    password.id = Some(ElementId::new("mock:password"));
    password.frame = Some(Rect::new(300.0, 300.0, 200.0, 24.0));
    password.focused = focused;
    let mut name = Element::new("AXTextField");
    name.id = Some(ElementId::new("mock:name"));
    name.frame = Some(Rect::new(300.0, 260.0, 200.0, 24.0));
    name.focused = !focused;
    let mut root = Element::new("AXApplication");
    root.children = vec![name, password];
    Tree { pid: MockComputer::PID, app_name: "MockApp".into(), root, truncated: false }
}

#[test]
fn password_fields_are_protected() {
    let mock = world();
    mock.set_tree(tree_with_password_field(true));
    let (_guard, backend) = guarded(&mock, |_| {});
    let reason = blocked(backend.perform(&Action::type_text("hunter2")));
    assert_eq!(reason, "confirmation required and not given: target is a secure text field (password entry)");
    blocked(backend.perform(&Action::key(chord("a"))));
    blocked(backend.input.key_down(Key::Char('a'), Modifiers::NONE));
    blocked(backend.accessibility.set_value(&ElementId::new("mock:password"), "hunter2"));
    blocked(backend.perform(&Action::Focus { element: ElementId::new("mock:password") }));
    // The neighbouring plain field is fine, and so is typing once focus is elsewhere.
    backend.accessibility.set_value(&ElementId::new("mock:name"), "Sam").unwrap();
    mock.set_tree(tree_with_password_field(false));
    backend.perform(&Action::type_text("Sam")).unwrap();
    assert_eq!(
        mock.take_events(),
        [
            InputEvent::SetValue { id: ElementId::new("mock:name"), value: "Sam".into() },
            InputEvent::TypeText("Sam".into())
        ]
    );

    // The check can be switched off.
    mock.set_tree(tree_with_password_field(true));
    let (_guard, backend) = guarded(&mock, |p| p.sensitive.secure_text_fields = false);
    backend.perform(&Action::type_text("hunter2")).unwrap();
}

#[test]
fn denied_chords_cannot_be_assembled_from_parts() {
    let mock = world();
    let (_guard, backend) = guarded(&mock, |_| {});
    assert_eq!(blocked(backend.perform(&Action::key(chord("cmd+q")))), "key chord cmd+q is denied");
    blocked(backend.input.key_chord(chord("cmd+shift+q")));
    blocked(backend.input.key_down(Key::Char('q'), Modifiers::CMD));
    blocked(backend.perform(&Action::key(chord("raw:12"))));
    assert!(mock.events().is_empty());

    // Hold cmd with one action, then try q with another.
    backend.perform(&Action::KeyDown { key: Key::Command }).unwrap();
    let reason = blocked(backend.perform(&Action::KeyDown { key: Key::Char('q') }));
    assert_eq!(reason, "key chord cmd+q is denied");
    blocked(backend.perform(&Action::key(chord("q"))));
    blocked(backend.input.key_chord(chord("shift+q")));
    backend.perform(&Action::key(chord("c"))).unwrap(); // cmd+c is fine
    backend.perform(&Action::KeyUp { key: Key::Command }).unwrap();
    // With cmd released, a bare q is just a letter.
    backend.perform(&Action::key(chord("q"))).unwrap();
    let events = mock.take_events();
    assert_eq!(events.first(), Some(&InputEvent::KeyDown { key: Key::Command, modifiers: Modifiers::NONE }));
    assert!(!events.iter().any(|e| matches!(
        e,
        InputEvent::KeyDown { key: Key::Char('q'), modifiers } if modifiers.cmd
    )));
    assert_eq!(events.len(), 1 + 2 + 1 + 2);
}

#[test]
fn off_limits_regions_and_safe_release() {
    let mock = world();
    let region = Rect::new(0.0, 0.0, 1280.0, 24.0);
    let (_guard, backend) = guarded(&mock, |p| p.regions.deny = vec![region]);
    let inside = Point::new(640.0, 10.0);
    blocked(backend.perform(&Action::click(inside)));
    blocked(backend.input.mouse_move(inside));
    blocked(backend.input.drag(&[SAFE, Point::new(640.0, 100.0), inside], MouseButton::Left, Duration::ZERO));
    // Passing through the region between two permitted points is refused too.
    let through = [Point::new(100.0, 100.0), Point::new(200.0, -50.0), Point::new(300.0, 100.0)];
    blocked(backend.input.drag(&through, MouseButton::Left, Duration::ZERO));
    assert!(mock.events().is_empty());

    // A manual drag whose release point is refused lets go where the pointer last was.
    let midway = Point::new(520.0, 320.0);
    backend.input.mouse_down(SAFE, MouseButton::Left, 1, Modifiers::NONE).unwrap();
    backend.input.mouse_drag_to(midway, MouseButton::Left).unwrap();
    blocked(backend.input.mouse_drag_to(inside, MouseButton::Left));
    let reason = blocked(backend.input.mouse_up(inside, MouseButton::Left, 1, Modifiers::NONE));
    assert!(reason.ends_with("the button was released at (520, 320) instead"), "{reason}");
    let events = mock.take_events();
    assert_eq!(
        events.last(),
        Some(&InputEvent::MouseUp {
            at: midway,
            button: MouseButton::Left,
            click_count: 1,
            modifiers: Modifiers::NONE
        })
    );
    assert_eq!(events.len(), 3);
    // Nothing is held any more: a second refused release does not release again.
    blocked(backend.input.mouse_up(inside, MouseButton::Left, 1, Modifiers::NONE));
    assert!(mock.events().is_empty());
}

#[test]
fn rate_limit_uses_the_injected_clock() {
    let mock = world();
    let clock = Arc::new(ManualClock::new());
    let guard = GuardedBackend::builder(
        mock.backend(),
        policy(|p| {
            p.limits.actions_per_second = 2.0;
            p.limits.burst = 3;
        }),
    )
    .clock(clock.clone())
    .build()
    .unwrap();
    let backend = guard.backend();
    let click = Action::click(SAFE);
    for _ in 0..3 {
        backend.perform(&click).unwrap();
    }
    assert_eq!(blocked(backend.perform(&click)), "rate limit exceeded; retry in 500 ms");
    clock.advance(Duration::from_millis(499));
    blocked(backend.perform(&click));
    clock.advance(Duration::from_millis(1));
    backend.perform(&click).unwrap();
    blocked(backend.perform(&click));
    // Releases and waits are never throttled; reads are not actions.
    backend.input.key_up(Key::Shift, Modifiers::NONE).unwrap();
    backend.input.mouse_up(SAFE, MouseButton::Left, 1, Modifiers::NONE).unwrap();
    backend.perform(&Action::Wait { ms: 0 }).unwrap();
    backend.screenshot().unwrap();
    // Refused actions still spend tokens: a model cannot probe the policy at full speed.
    clock.advance(Duration::from_secs(10));
    for _ in 0..3 {
        blocked(backend.perform(&Action::key(chord("cmd+q"))));
    }
    assert!(blocked(backend.perform(&click)).starts_with("rate limit exceeded"));
    assert_eq!(guard.stats().allowed, 4 + 3);
}

#[test]
fn rate_limit_holds_under_concurrency() {
    let mock = world();
    let clock = Arc::new(ManualClock::new());
    let guard = GuardedBackend::builder(
        mock.backend(),
        policy(|p| {
            p.limits.actions_per_second = 1.0;
            p.limits.burst = 50;
        }),
    )
    .clock(clock)
    .build()
    .unwrap();
    let admitted = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            let backend = guard.backend();
            let admitted = &admitted;
            scope.spawn(move || {
                for _ in 0..100 {
                    if backend.input.mouse_move(SAFE).is_ok() {
                        admitted.fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
        }
    });
    assert_eq!(admitted.load(Ordering::SeqCst), 50);
    assert_eq!(mock.events().len(), 50);
}

#[test]
fn session_limits_end_the_session() {
    let mock = world();
    let clock = Arc::new(ManualClock::new());
    let guard = GuardedBackend::builder(
        mock.backend(),
        policy(|p| {
            p.limits.max_actions = 2;
            p.limits.max_session_secs = 60;
        }),
    )
    .clock(clock.clone())
    .build()
    .unwrap();
    let backend = guard.backend();
    backend.perform(&Action::click(SAFE)).unwrap();
    backend.perform(&Action::click(SAFE)).unwrap();
    assert_eq!(blocked(backend.perform(&Action::click(SAFE))), "session action limit reached (2 actions)");
    backend.screenshot().unwrap();

    let guard = GuardedBackend::builder(mock.backend(), policy(|p| p.limits.max_session_secs = 60))
        .clock(clock.clone())
        .build()
        .unwrap();
    let backend = guard.backend();
    clock.advance(Duration::from_secs(59));
    backend.perform(&Action::click(SAFE)).unwrap();
    clock.advance(Duration::from_secs(1));
    assert_eq!(blocked(backend.perform(&Action::click(SAFE))), "session time limit reached (60 s)");
    blocked(backend.screenshot());
    blocked(backend.perform(&Action::Wait { ms: 0 }));
    // Releasing is still possible after the session ends.
    backend.input.key_up(Key::Shift, Modifiers::NONE).unwrap();
}

#[test]
fn kill_switch_stops_everything_and_releases_held_input() {
    let mock = world();
    let abort = AbortHandle::new();
    let dir = temp_dir("abort");
    let log = Arc::new(AuditLog::open(dir.join("audit.jsonl"), &AuditOptions::default()).unwrap());
    let guard = GuardedBackend::builder(mock.backend(), policy(|_| {}))
        .abort_handle(abort.clone())
        .audit_log(log.clone())
        .build()
        .unwrap();
    let backend = guard.backend();
    backend.input.mouse_down(SAFE, MouseButton::Left, 1, Modifiers::NONE).unwrap();
    backend.input.key_down(Key::Shift, Modifiers::NONE).unwrap();
    backend.input.key_down(Key::Char('a'), Modifiers::NONE).unwrap();
    mock.take_events();

    assert!(abort.abort("user pressed escape"));
    let released = mock.take_events();
    assert_eq!(
        released,
        [
            InputEvent::MouseUp {
                at: SAFE,
                button: MouseButton::Left,
                click_count: 1,
                modifiers: Modifiers::NONE
            },
            InputEvent::KeyUp { key: Key::Char('a'), modifiers: Modifiers::NONE },
            InputEvent::KeyUp { key: Key::Shift, modifiers: Modifiers::NONE },
        ]
    );

    let reason = cancelled(backend.perform(&Action::click(SAFE)));
    assert_eq!(reason, "aborted: user pressed escape");
    cancelled(backend.perform(&Action::type_text("x")));
    cancelled(backend.input.key_up(Key::Shift, Modifiers::NONE));
    cancelled(backend.accessibility.perform_action(&ElementId::new("mock:ok"), "AXPress"));
    cancelled(backend.apps.launch("MockApp"));
    cancelled(backend.apps.open("https://example.com"));
    cancelled(backend.screenshot());
    cancelled(backend.accessibility.tree(&TreeOptions::default()));
    cancelled(backend.accessibility.element(&ElementId::new("mock:ok")));
    cancelled(backend.perform(&Action::Wait { ms: 5 }));
    assert!(mock.events().is_empty());
    assert_eq!(guard.stats().aborted, 7);

    let records = read_log(&log);
    let abort_record = records.iter().find(|r| r.action == "abort").unwrap();
    assert_eq!(abort_record.outcome, Outcome::Aborted);
    assert_eq!(abort_record.reason.as_deref(), Some("user pressed escape"));
    assert!(records.iter().filter(|r| r.outcome == Outcome::Aborted).count() >= 8);

    // Re-arming (a human decision) restores service.
    abort.reset();
    backend.perform(&Action::click(SAFE)).unwrap();
}

#[test]
fn kill_switch_interrupts_a_wait() {
    let mock = world();
    let (guard, backend) = guarded(&mock, |_| {});
    let abort = guard.abort_handle();
    let started = std::time::Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(40));
            abort.abort("stop");
        });
        let reason = cancelled(backend.perform(&Action::Wait { ms: 30_000 }));
        assert_eq!(reason, "aborted: stop");
    });
    assert!(started.elapsed() < Duration::from_secs(5));
    // A short wait completes normally, and over-long waits are refused up front.
    let (_guard, backend) = guard_pair(&mock);
    backend.perform(&Action::Wait { ms: 15 }).unwrap();
    blocked(backend.perform(&Action::Wait { ms: 60_001 }));
}

fn guard_pair(mock: &MockComputer) -> (GuardedBackend, Backend) {
    guarded(mock, |_| {})
}

#[test]
fn held_input_is_released_when_the_guard_goes_away() {
    let mock = world();
    {
        let (guard, backend) = guarded(&mock, |_| {});
        backend.input.mouse_down(SAFE, MouseButton::Right, 1, Modifiers::NONE).unwrap();
        backend.input.key_down(Key::Alt, Modifiers::NONE).unwrap();
        mock.take_events();
        drop(guard);
        assert!(mock.events().is_empty(), "the backend clone keeps the guard alive");
    }
    assert_eq!(
        mock.take_events(),
        [
            InputEvent::MouseUp {
                at: SAFE,
                button: MouseButton::Right,
                click_count: 1,
                modifiers: Modifiers::NONE
            },
            InputEvent::KeyUp { key: Key::Alt, modifiers: Modifiers::NONE },
        ]
    );

    // Explicit release, and normal releases leave nothing behind.
    let (guard, backend) = guarded(&mock, |_| {});
    backend.input.key_down(Key::Shift, Modifiers::NONE).unwrap();
    backend.input.key_up(Key::Shift, Modifiers::NONE).unwrap();
    backend.input.key_down(Key::Control, Modifiers::NONE).unwrap();
    mock.take_events();
    guard.release_held_input();
    assert_eq!(mock.take_events(), [InputEvent::KeyUp { key: Key::Control, modifiers: Modifiers::NONE }]);
    drop((guard, backend));
    assert!(mock.events().is_empty());
}

#[test]
fn audit_log_records_requests_decisions_targets_and_timing() {
    let mock = world();
    let path = temp_dir("audit").join("audit.jsonl");
    let (guard, backend) = guarded(&mock, |p| {
        p.apps.deny = vec!["com.apple.Terminal".into()];
        p.audit.path = Some(path.clone());
    });
    let secret = "correct horse battery staple";
    backend.perform(&Action::click(SAFE)).unwrap();
    backend.perform(&Action::type_text(secret)).unwrap();
    blocked(backend.perform(&Action::click(IN_TERMINAL)));
    blocked(backend.perform(&Action::key(chord("cmd+q"))));
    backend.accessibility.set_value(&ElementId::new("mock:field"), secret).unwrap();
    blocked(backend.apps.open("file:///etc/passwd"));
    backend.apps.open("https://example.com/reset?token=s3cret").unwrap();
    backend.input.drag(&[SAFE, Point::new(510.0, 310.0)], MouseButton::Left, Duration::ZERO).unwrap();
    assert!(matches!(
        backend.perform(&Action::Press { element: ElementId::new("mock:gone"), action: None }),
        Err(Error::StaleElement(_))
    ));
    assert!(matches!(
        backend.accessibility.perform_action(&ElementId::new("mock:field"), "AXPress"),
        Err(Error::Unsupported(_))
    ));
    backend.screenshot().unwrap();

    let log = guard.audit_log().unwrap();
    let raw = std::fs::read_to_string(log.path()).unwrap();
    assert!(!raw.contains("correct horse") && !raw.contains("s3cret"), "{raw}");
    let records = read_log(log);
    let kinds: Vec<&str> = records.iter().map(|r| r.action.as_ref()).collect();
    assert_eq!(
        kinds,
        [
            "click",
            "type_text",
            "click",
            "key",
            "set_value",
            "open",
            "open",
            "drag",
            "press",
            "press",
            "capture"
        ]
    );
    assert!(records.iter().enumerate().all(|(i, r)| r.seq == i as u64 + 1 && r.session == log.session()));

    let click = &records[0];
    assert_eq!(click.outcome, Outcome::Allowed);
    assert_eq!(click.points.as_ref(), [SAFE]);
    assert_eq!(click.app.as_deref(), Some("MockApp"));
    assert_eq!(click.bundle_id.as_deref(), Some("com.example.MockApp"));
    assert_eq!((click.pid, click.window_id), (Some(MockComputer::PID), Some(1)));
    assert_eq!(click.window.as_deref(), Some("Mock Window"));
    assert!(click.check_ns > 0 && click.exec_us.is_some() && click.reason.is_none() && click.error.is_none());

    let typed = records[1].text.as_ref().unwrap();
    assert_eq!((typed.len, typed.text.as_ref()), (secret.chars().count(), None));
    assert_eq!(records[1].app.as_deref(), Some("MockApp"));
    // The same text set through accessibility hashes identically within the session.
    assert_eq!(records[4].text.as_ref().unwrap().hash, typed.hash);
    assert_eq!(records[4].element.as_deref(), Some("mock:field"));
    assert_eq!(records[4].role.as_deref(), Some("AXTextField"));

    let denied = &records[2];
    assert_eq!(denied.outcome, Outcome::Denied);
    assert_eq!(denied.reason.as_deref(), Some("app Terminal (com.apple.Terminal) is on the deny list"));
    assert_eq!(denied.app.as_deref(), Some("Terminal"));
    assert_eq!(denied.exec_us, None);
    assert_eq!((records[3].outcome, records[3].key.as_deref()), (Outcome::Denied, Some("cmd+q")));
    assert_eq!(
        (records[5].outcome, records[5].subject.as_deref()),
        (Outcome::Denied, Some("file:///etc/passwd"))
    );
    assert_eq!(
        (records[6].outcome, records[6].subject.as_deref()),
        (Outcome::Allowed, Some("https://example.com/reset"))
    );
    assert_eq!(records[7].points.len(), 2);
    // A failed lookup and a backend failure are both on record.
    assert_eq!(records[8].outcome, Outcome::Denied);
    assert!(records[8].reason.as_deref().unwrap().starts_with("target lookup failed: stale element"));
    assert_eq!(records[9].outcome, Outcome::Allowed);
    assert!(records[9].error.as_deref().unwrap().contains("does not support AXPress"));
    assert_eq!(
        (records[10].outcome, records[10].subject.as_deref()),
        (Outcome::Allowed, Some("1 region(s) blacked out"))
    );
}

#[test]
fn audit_options_control_what_is_written() {
    let mock = world();
    let path = temp_dir("audit-options").join("audit.jsonl");
    let (guard, backend) = guarded(&mock, |p| {
        p.audit.path = Some(path.clone());
        p.audit.redact_text = false;
        p.audit.redact_urls = false;
        p.audit.log_window_titles = false;
    });
    backend.perform(&Action::type_text("visible text")).unwrap();
    backend.apps.open("https://example.com/?q=kept").unwrap();
    backend.perform(&Action::click(SAFE)).unwrap();
    let records = read_log(guard.audit_log().unwrap());
    assert_eq!(records[0].text.as_ref().unwrap().text.as_deref(), Some("visible text"));
    assert_eq!(records[1].subject.as_deref(), Some("https://example.com/?q=kept"));
    assert_eq!((records[2].app.as_deref(), records[2].window.as_deref()), (Some("MockApp"), None));
}

#[cfg(unix)]
#[test]
fn a_broken_required_audit_log_blocks_actions() {
    use std::os::unix::fs::PermissionsExt;
    let mock = world();
    let dir = temp_dir("audit-broken");
    let build = |required: bool, name: &str| {
        guarded(&mock, |p| {
            p.audit.path = Some(dir.join(name));
            p.audit.max_bytes = 1; // rotate on every record, which needs a writable directory
            p.audit.required = required;
        })
    };
    let (_strict_guard, strict) = build(true, "strict.jsonl");
    let (_lax_guard, lax) = build(false, "lax.jsonl");
    strict.perform(&Action::click(SAFE)).unwrap();
    lax.perform(&Action::click(SAFE)).unwrap();

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    // The write for this action fails after the fact ...
    strict.perform(&Action::click(SAFE)).unwrap();
    // ... so the next one is refused (unless we are root and nothing failed).
    let next = strict.perform(&Action::click(SAFE));
    lax.perform(&Action::click(SAFE)).unwrap();
    lax.perform(&Action::click(SAFE)).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    if let Err(error) = next {
        let reason = blocked::<()>(Err(error));
        assert!(reason.starts_with("audit log is unavailable"), "{reason}");
        // Once the log is writable again the guard recovers by itself and notes the gap.
        strict.perform(&Action::click(SAFE)).unwrap();
        let records: Vec<_> =
            AuditReader::open_all(dir.join("strict.jsonl")).unwrap().map(|r| r.unwrap()).collect();
        assert!(records.iter().any(|r| r.action == "audit_gap"), "{records:?}");
    }
}

#[test]
fn dry_run_validates_and_logs_but_performs_nothing() {
    let mock = world();
    let path = temp_dir("dry-run").join("audit.jsonl");
    let (guard, backend) = guarded(&mock, |p| {
        p.dry_run = true;
        p.actions.quit = true;
        p.audit.path = Some(path.clone());
    });
    assert!(guard.is_dry_run());
    backend.perform(&Action::click(SAFE)).unwrap();
    backend.perform(&Action::type_text("hello")).unwrap();
    backend.input.mouse_down(SAFE, MouseButton::Left, 1, Modifiers::NONE).unwrap();
    backend.input.drag(&[SAFE, IN_BANK], MouseButton::Left, Duration::ZERO).unwrap(); // would need confirmation
    backend.accessibility.set_value(&ElementId::new("mock:field"), "x").unwrap();
    backend.apps.quit(MockComputer::PID).unwrap();
    backend.apps.open("https://example.com").unwrap();
    assert_eq!(backend.apps.launch("MockApp").unwrap(), MockComputer::PID);
    assert_eq!(backend.apps.launch("NotRunning").unwrap(), 0);
    let started = std::time::Instant::now();
    backend.perform(&Action::Wait { ms: 5_000 }).unwrap();
    assert!(started.elapsed() < Duration::from_secs(2), "a dry-run wait does not sleep");
    // Policy violations are still reported as such.
    blocked(backend.perform(&Action::key(chord("cmd+q"))));
    blocked(backend.apps.open("file:///etc/passwd"));

    assert!(mock.events().is_empty(), "{:?}", mock.events());
    assert_eq!(mock.running_apps_len(), 4);
    assert_eq!(
        backend.accessibility.element(&ElementId::new("mock:field")).unwrap().value.as_deref(),
        Some("")
    );
    // Observation still works in a dry run.
    backend.screenshot().unwrap();

    let stats = guard.stats();
    assert_eq!((stats.dry_run, stats.denied, stats.allowed), (10, 2, 0));
    let records = read_log(guard.audit_log().unwrap());
    assert!(records.iter().take(10).all(|r| r.outcome == Outcome::DryRun && r.exec_us.is_none()));
    assert!(records[3].reason.as_deref().unwrap().starts_with("would need confirmation: "));
    drop((guard, backend));
    assert!(mock.events().is_empty(), "nothing was held, so nothing is released");

    // The builder can force dry-run on top of any policy.
    let guard = GuardedBackend::builder(mock.backend(), policy(|_| {})).dry_run(true).build().unwrap();
    guard.perform(&Action::click(SAFE)).unwrap();
    assert!(mock.events().is_empty());
}

trait MockExt {
    fn running_apps_len(&self) -> usize;
}

impl MockExt for MockComputer {
    fn running_apps_len(&self) -> usize {
        cu_core::AppControl::running_apps(self).unwrap().len()
    }
}

#[test]
fn app_control_toggles_and_url_rules() {
    let mock = world();
    let (_guard, backend) = guarded(&mock, |p| p.urls.deny_domains = vec!["evil.test".into()]);
    assert_eq!(blocked(backend.apps.quit(SAFARI)), "app quit actions are disabled by policy (quit)");
    backend.apps.open("https://example.com/page").unwrap();
    assert_eq!(blocked(backend.apps.open("https://www.evil.test/")), "domain \"www.evil.test\" is denied");
    blocked(backend.apps.open("https://example.com@evil.test/"));
    blocked(backend.apps.open("x-apple.systempreferences:com.apple.preference.security"));
    blocked(backend.apps.open("/Applications/Calculator.app"));
    backend.apps.activate(SAFARI).unwrap();
    backend.apps.focus_window(WindowId(2)).unwrap();
    assert_eq!(
        mock.take_events(),
        [
            InputEvent::Open("https://example.com/page".into()),
            InputEvent::Activate(SAFARI),
            InputEvent::FocusWindow(WindowId(2))
        ]
    );

    let (_guard, backend) = guarded(&mock, |p| {
        p.actions.quit = true;
        p.actions.launch = false;
        p.actions.activate = false;
        p.actions.open = false;
    });
    backend.apps.quit(SAFARI).unwrap();
    blocked(backend.apps.launch("MockApp"));
    blocked(backend.apps.activate(MockComputer::PID));
    blocked(backend.apps.focus_window(WindowId(1)));
    blocked(backend.apps.open("https://example.com"));
    assert_eq!(mock.take_events(), [InputEvent::Quit(SAFARI)]);
}

#[test]
fn class_toggles_apply_to_every_entry_point() {
    let mock = world();
    let (_guard, backend) = guarded(&mock, |p| {
        p.actions.mouse = false;
        p.actions.element = false;
        p.actions.screenshot = false;
    });
    blocked(backend.perform(&Action::click(SAFE)));
    blocked(backend.input.click(SAFE, MouseButton::Left, 1, Modifiers::NONE));
    blocked(backend.input.mouse_move(SAFE));
    blocked(backend.input.scroll(None, 0.0, 1.0));
    blocked(backend.perform(&Action::Press { element: ElementId::new("mock:ok"), action: None }));
    blocked(backend.accessibility.focus(&ElementId::new("mock:field")));
    // Element actions sent straight to the input driver are still routed and checked.
    blocked(backend.input.perform(&Action::Focus { element: ElementId::new("mock:field") }));
    assert_eq!(blocked(backend.screenshot()), "screenshot actions are disabled by policy (capture)");
    backend.perform(&Action::type_text("keys still work")).unwrap();
    assert_eq!(mock.take_events().len(), 1);

    let (_guard, backend) = guarded(&mock, |p| p.actions.keyboard = false);
    blocked(backend.perform(&Action::type_text("x")));
    blocked(backend.input.key_chord(chord("a")));
    blocked(backend.input.key_down(Key::Shift, Modifiers::NONE));
    backend.input.perform(&Action::Focus { element: ElementId::new("mock:field") }).unwrap();
    backend.perform(&Action::click(SAFE)).unwrap();
}

#[test]
fn element_actions_are_attributed_to_the_owning_app() {
    let mock = world();
    let ok = ElementId::new("mock:ok");
    // The mock's elements sit inside the mock window: fine under a terminal deny rule.
    let (_guard, backend) = guarded(&mock, |p| p.apps.deny = vec!["com.apple.Terminal".into()]);
    backend.accessibility.perform_action(&ok, "AXPress").unwrap();
    backend.accessibility.element(&ok).unwrap();

    // Put a terminal window over the element. With no owner information the element might
    // belong to either window, so the strictest verdict applies.
    let mut windows = cu_core::AppControl::windows(&mock).unwrap();
    windows[1].bounds = Rect::new(250.0, 350.0, 400.0, 300.0);
    mock.set_windows(windows);
    let (_guard, backend) = guarded(&mock, |p| p.apps.deny = vec!["com.apple.Terminal".into()]);
    blocked(backend.accessibility.perform_action(&ok, "AXPress"));
    blocked(backend.accessibility.set_value(&ElementId::new("mock:field"), "x"));
    blocked(backend.accessibility.element(&ok));

    // An owner lookup settles it either way.
    let build = |owner: Pid| {
        GuardedBackend::builder(mock.backend(), policy(|p| p.apps.deny = vec!["com.apple.Terminal".into()]))
            .element_owner(move |_: &ElementId| Some(owner))
            .build()
            .unwrap()
    };
    let mine = build(MockComputer::PID);
    mine.backend().accessibility.perform_action(&ok, "AXPress").unwrap();
    mine.backend().accessibility.element(&ok).unwrap();
    assert_eq!(mine.evaluate(&Action::Press { element: ok.clone(), action: None }).unwrap(), Decision::Allow);
    let theirs = build(TERMINAL);
    let reason = blocked(theirs.backend().accessibility.perform_action(&ok, "AXPress"));
    assert_eq!(reason, "app Terminal (com.apple.Terminal) is on the deny list");
    blocked(theirs.backend().accessibility.element(&ok));

    // An element with no frame cannot be attributed: refused while app rules exist.
    let mut orphan = Element::new("AXButton");
    orphan.id = Some(ElementId::new("mock:orphan"));
    orphan.actions = vec!["AXPress".into()];
    let mut tree = cu_core::Accessibility::tree(&mock, &TreeOptions::default()).unwrap();
    tree.root.children.push(orphan);
    mock.set_tree(tree);
    let orphan = ElementId::new("mock:orphan");
    let reason = blocked(backend.accessibility.perform_action(&orphan, "AXPress"));
    assert!(reason.contains("cannot determine which app owns element mock:orphan"), "{reason}");
    let (_guard, relaxed) = guarded(&mock, |_| {});
    relaxed.accessibility.perform_action(&orphan, "AXPress").unwrap();
}

#[test]
fn screenshots_hide_denied_windows() {
    let mock = world();
    let plain = mock.backend().screenshot().unwrap();
    let (guard, backend) = guarded(&mock, |p| p.apps.deny = vec!["com.apple.Terminal".into()]);
    let frame = backend.screenshot().unwrap();
    // The frame is 2x: the terminal window covers pixels (1700..2500, 200..800).
    assert_eq!(frame.rgba(1700, 200), [0, 0, 0, 255]);
    assert_eq!(frame.rgba(2499, 799), [0, 0, 0, 255]);
    assert_eq!(frame.rgba(2100, 500), [0, 0, 0, 255]);
    assert_eq!(frame.rgba(1699, 200), plain.rgba(1699, 200));
    assert_eq!(frame.rgba(1700, 800), plain.rgba(1700, 800));
    assert_eq!(frame.rgba(10, 10), plain.rgba(10, 10));
    let blacked = frame
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(plain.data.as_chunks::<4>().0.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert!(blacked > 470_000 && blacked <= 800 * 600, "{blacked}");
    // Capturing the denied window directly is refused; other windows are fine.
    let reason = blocked(backend.screen.capture(&CaptureOptions::target(CaptureTarget::Window(WindowId(2)))));
    assert!(reason.contains("on the deny list"), "{reason}");
    backend.screen.capture(&CaptureOptions::target(CaptureTarget::Window(WindowId(1)))).unwrap();
    assert_eq!(guard.stats().denied, 0, "captures are not counted as actions");

    // With nothing to hide the frame comes back untouched (same pixel buffer, no copy).
    let (_guard, backend) = guarded(&mock, |_| {});
    let frame = backend.screenshot().unwrap();
    assert_eq!(frame.rgba(2100, 500), plain.rgba(2100, 500));

    // Password fields and sensitive windows on request.
    mock.set_tree(tree_with_password_field(true));
    let (_guard, backend) = guarded(&mock, |p| {
        p.screenshots.redact_secure_fields = true;
        p.screenshots.redact_sensitive_windows = true;
    });
    let frame = backend.screenshot().unwrap();
    assert_eq!(frame.rgba(700, 620), [0, 0, 0, 255]); // the password field at (300, 300) pt
    assert_eq!(frame.rgba(700, 530), plain.rgba(700, 530)); // the name field above it
    assert_eq!(frame.rgba(100, 1400), [0, 0, 0, 255]); // the banking window
    assert_eq!(frame.rgba(2100, 500), plain.rgba(2100, 500)); // the terminal is not denied here
}

#[test]
fn evaluate_has_no_side_effects() {
    let mock = world();
    let path = temp_dir("evaluate").join("audit.jsonl");
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let guard = GuardedBackend::builder(
        mock.backend(),
        policy(|p| {
            p.apps.deny = vec!["com.apple.Terminal".into()];
            p.limits.actions_per_second = 1.0;
            p.limits.burst = 1;
            p.audit.path = Some(path.clone());
        }),
    )
    .confirmer(move |_: &ConfirmRequest<'_>| {
        counter.fetch_add(1, Ordering::SeqCst);
        true
    })
    .build()
    .unwrap();
    for _ in 0..5 {
        assert_eq!(guard.evaluate(&Action::click(SAFE)).unwrap(), Decision::Allow);
        assert!(matches!(guard.evaluate(&Action::click(IN_TERMINAL)).unwrap(), Decision::Deny(_)));
        assert!(matches!(guard.evaluate(&Action::click(IN_BANK)).unwrap(), Decision::Confirm(_)));
        assert!(matches!(guard.evaluate(&Action::key(chord("cmd+q"))).unwrap(), Decision::Deny(_)));
    }
    assert!(matches!(
        guard.evaluate(&Action::Focus { element: ElementId::new("mock:gone") }),
        Err(Error::StaleElement(_))
    ));
    assert!(mock.events().is_empty());
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    assert_eq!(guard.stats(), Default::default());
    assert!(read_log(guard.audit_log().unwrap()).is_empty());
    // The single rate-limit token is still there.
    guard.perform(&Action::click(SAFE)).unwrap();
    blocked(guard.perform(&Action::click(SAFE)));
    assert_eq!(guard.policy().limits.burst, 1);
}

#[test]
fn target_cache_expires_and_is_dropped_after_focus_changes() {
    let mock = world();
    let clock = Arc::new(ManualClock::new());
    let guard =
        GuardedBackend::builder(mock.backend(), policy(|p| p.apps.deny = vec!["com.apple.Terminal".into()]))
            .clock(clock.clone())
            .build()
            .unwrap();
    let backend = guard.backend();
    backend.input.mouse_move(SAFE).unwrap();
    // The terminal moves over SAFE. Within the cache window a hover still sees the old layout.
    let mut windows = cu_core::AppControl::windows(&mock).unwrap();
    windows.swap(0, 1);
    windows[0].bounds = Rect::new(400.0, 250.0, 300.0, 200.0);
    mock.set_windows(windows.clone());
    backend.input.mouse_move(SAFE).unwrap();
    clock.advance(Duration::from_millis(100));
    blocked(backend.input.mouse_move(SAFE));
    // Move it away again: a click elsewhere (focus-changing) drops the cache immediately.
    windows[0].bounds = TERMINAL_BOUNDS;
    mock.set_windows(windows);
    blocked(backend.input.mouse_move(SAFE));
    backend.perform(&Action::click(Point::new(250.0, 250.0))).unwrap();
    backend.input.mouse_move(SAFE).unwrap();

    // With invalidation off only the timer refreshes the view.
    let guard = GuardedBackend::builder(
        mock.backend(),
        policy(|p| {
            p.apps.deny = vec!["com.apple.Terminal".into()];
            p.resolution.invalidate_on_action = false;
            p.resolution.revalidate = false;
        }),
    )
    .clock(clock.clone())
    .build()
    .unwrap();
    let backend = guard.backend();
    backend.perform(&Action::click(SAFE)).unwrap();
    let mut windows = cu_core::AppControl::windows(&mock).unwrap();
    windows[0].bounds = Rect::new(400.0, 250.0, 300.0, 200.0);
    mock.set_windows(windows);
    backend.perform(&Action::click(SAFE)).unwrap();
    clock.advance(Duration::from_millis(100));
    blocked(backend.perform(&Action::click(SAFE)));

    // Revalidation (the default) closes that window for clicks: the window under the point is
    // re-read before delivery whenever the decision came from the cache.
    let guard = GuardedBackend::builder(
        mock.backend(),
        policy(|p| {
            p.apps.deny = vec!["com.apple.Terminal".into()];
            p.resolution.invalidate_on_action = false;
        }),
    )
    .clock(clock.clone())
    .build()
    .unwrap();
    let backend = guard.backend();
    let mut windows = cu_core::AppControl::windows(&mock).unwrap();
    windows[0].bounds = TERMINAL_BOUNDS;
    mock.set_windows(windows.clone());
    backend.perform(&Action::click(SAFE)).unwrap();
    windows[0].bounds = Rect::new(400.0, 250.0, 300.0, 200.0);
    mock.set_windows(windows);
    let reason = blocked(backend.perform(&Action::click(SAFE)));
    assert!(reason.starts_with("the target changed before delivery: app Terminal"), "{reason}");
    // Hovering is not revalidated (it is harmless and frequent): the cache still applies.
    backend.input.mouse_move(Point::new(250.0, 250.0)).unwrap();

    // cache_ms = 0 always looks.
    let (_guard, backend) = guarded(&mock, |p| {
        p.apps.deny = vec!["com.apple.Terminal".into()];
        p.resolution.cache_ms = 0;
        p.resolution.invalidate_on_action = false;
    });
    blocked(backend.input.mouse_move(SAFE));
    let mut windows = cu_core::AppControl::windows(&mock).unwrap();
    windows[0].bounds = TERMINAL_BOUNDS;
    mock.set_windows(windows);
    backend.input.mouse_move(SAFE).unwrap();
}

#[test]
fn the_guard_stamps_its_own_input_for_watchers() {
    let mock = world();
    let (guard, backend) = guarded(&mock, |_| {});
    let abort = guard.abort_handle();
    // Nobody is watching: nothing is stamped.
    backend.perform(&Action::click(SAFE)).unwrap();
    assert_eq!(abort.since_synthetic_input(), None);
    abort.set_watched(true);
    backend.perform(&Action::click(SAFE)).unwrap();
    assert!(abort.since_synthetic_input().unwrap() < Duration::from_secs(5));
    assert_eq!(abort.since_synthetic_escape(), None);
    backend.perform(&Action::key(chord("escape"))).unwrap();
    assert!(abort.since_synthetic_escape().unwrap() < Duration::from_secs(5));
    // A refused action injects nothing and stamps nothing new.
    let before = abort.since_synthetic_input().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    blocked(backend.perform(&Action::key(chord("cmd+q"))));
    assert!(abort.since_synthetic_input().unwrap() >= before + Duration::from_millis(15));
}
