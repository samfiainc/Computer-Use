//! Deterministic tests of the condition waits: a `MockComputer` whose state is changed by
//! callbacks scheduled on a `ManualClock`.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_core::{
    Accessibility, AppControl, AppInfo, Element, ElementId, Error, Rect, TextRegion, Tree, TreeOptions,
    WindowId, WindowInfo,
};

use crate::testing::{paint, solid};
use crate::*;

const MS: Duration = Duration::from_millis(1);

struct Rig {
    clock: ManualClock,
    mock: MockComputer,
    waiter: Waiter,
}

fn rig() -> Rig {
    let clock = ManualClock::new();
    let mock = MockComputer::new();
    // A small screen keeps captures cheap.
    mock.set_frame(solid(160, 96, Rect::new(0.0, 0.0, 160.0, 96.0), [0, 0, 0, 255]));
    let waiter = Waiter::new(mock.backend()).with_clock(Arc::new(clock.clone()));
    Rig { clock, mock, waiter }
}

impl Rig {
    /// At virtual time `at_ms`, edit the accessibility tree.
    fn edit_tree_at(&self, at_ms: u32, edit: impl FnOnce(&mut Tree) + Send + 'static) {
        let mock = self.mock.clone();
        self.clock.at(at_ms * MS, move || {
            let mut tree = mock.tree(&TreeOptions::default()).unwrap();
            edit(&mut tree);
            mock.set_tree(tree);
        });
    }
}

fn window_of(tree: &mut Tree) -> &mut Element {
    &mut tree.root.children[0]
}

fn button(title: &str) -> Element {
    let mut e = Element::new("AXButton");
    e.id = Some(ElementId::new(format!("mock:{}", title.to_lowercase())));
    e.title = Some(title.into());
    e.frame = Some(Rect::new(400.0, 400.0, 80.0, 30.0));
    e
}

fn opts(timeout_ms: u32) -> WaitOptions {
    WaitOptions::timeout(timeout_ms * MS)
}

fn ok_button() -> ElementMatcher {
    ElementMatcher::role_title("AXButton", "OK")
}

#[test]
fn a_condition_that_already_holds_returns_without_sleeping() {
    let r = rig();
    let found = r.waiter.wait_for_element(ok_button(), ElementState::Exists, &opts(1000)).unwrap();
    assert_eq!((found.elapsed, found.polls), (Duration::ZERO, 1));
    let element = found.value.unwrap();
    assert_eq!(element.title.as_deref(), Some("OK"));
    assert!(element.children.is_empty());
    assert_eq!(r.clock.now(), Duration::ZERO);
}

#[test]
fn element_appears_and_polling_backs_off() {
    let r = rig();
    r.edit_tree_at(300, |tree| window_of(tree).children.push(button("Save")));
    let matcher = ElementMatcher::role_title("AXButton", "Save");
    let found = r.waiter.wait_for_element(matcher, ElementState::Exists, &opts(2000)).unwrap();
    assert_eq!(found.value.unwrap().id, Some(ElementId::new("mock:save")));
    // Polls at 0, 8, 20, 38, 65, 105.5, 166.25, then every 64 ms: 230.25, 294.25, 358.25.
    assert_eq!(found.polls, 10);
    assert_eq!(found.elapsed, Duration::from_micros(358_250));
}

#[test]
fn element_states() {
    let r = rig();
    let ok = ElementId::new("mock:ok");
    let field = ElementId::new("mock:field");

    r.edit_tree_at(0, |tree| window_of(tree).children[1].enabled = false);
    r.clock.advance(MS);
    let w = r.waiter.wait_for_element(ok_button(), ElementState::Disabled, &opts(100)).unwrap();
    assert_eq!(w.polls, 1);

    r.edit_tree_at(50, |tree| window_of(tree).children[1].enabled = true);
    let w = r
        .waiter
        .wait_for_element(ElementMatcher::id(ok.clone()), ElementState::Enabled, &opts(1000))
        .unwrap();
    assert!(w.value.unwrap().enabled && w.elapsed >= 49 * MS && w.elapsed < 120 * MS);

    r.edit_tree_at(200, |tree| window_of(tree).children[0].value = Some("Hello Sam".into()));
    let state = ElementState::Value(TextMatch::contains("Sam"));
    let w = r.waiter.wait_for_element(ElementMatcher::label("Name"), state, &opts(1000)).unwrap();
    assert_eq!(w.value.unwrap().value.as_deref(), Some("Hello Sam"));

    let mock = r.mock.clone();
    let id = field.clone();
    r.clock.after(40 * MS, move || mock.focus(&id).unwrap());
    let w = r.waiter.wait_for_element(field.into(), ElementState::Focused, &opts(1000)).unwrap();
    assert!(w.value.unwrap().focused);

    r.edit_tree_at(600, |tree| {
        window_of(tree).children.pop();
    });
    let w = r.waiter.wait_for_element(ok_button(), ElementState::Gone, &opts(1000)).unwrap();
    assert!(w.value.is_none());
    // A handle to the removed element is stale, which also counts as gone...
    let w = r.waiter.wait_for_element(ElementMatcher::id(ok.clone()), ElementState::Gone, &opts(10)).unwrap();
    assert_eq!(w.polls, 1);
    // ...and waiting for it to exist times out rather than failing with StaleElement.
    let err = r.waiter.wait_for_element(ElementMatcher::id(ok), ElementState::Exists, &opts(50)).unwrap_err();
    assert!(matches!(err, Error::Timeout(..)));
}

#[test]
fn when_several_elements_match_any_satisfying_one_wins() {
    let r = rig();
    r.edit_tree_at(0, |tree| {
        let mut first = button("Go");
        first.enabled = false;
        let mut second = button("Go");
        second.id = Some(ElementId::new("mock:go2"));
        window_of(tree).children.extend([first, second]);
    });
    r.clock.advance(MS);
    let any_go = || ElementMatcher::predicate("a Go button", |e| e.title.as_deref() == Some("Go"));
    let w = r.waiter.wait_for_element(any_go(), ElementState::Enabled, &opts(10)).unwrap();
    assert_eq!(w.value.unwrap().id, Some(ElementId::new("mock:go2")));
    let w = r.waiter.wait_for_element(any_go(), ElementState::Disabled, &opts(10)).unwrap();
    assert_eq!(w.value.unwrap().id, Some(ElementId::new("mock:go")));
    assert!(r.waiter.wait_for_element(any_go(), ElementState::Gone, &opts(10)).is_err());
}

#[test]
fn timeout_reports_what_was_awaited_and_checks_once_more_at_the_deadline() {
    let r = rig();
    let matcher = ElementMatcher::role_title("AXButton", "Save");
    let err = r.waiter.wait_for_element(matcher.clone(), ElementState::Exists, &opts(500)).unwrap_err();
    match err {
        Error::Timeout(after, what) => {
            assert_eq!(after, 500 * MS);
            assert_eq!(what, r#"AXButton "Save" to appear"#);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(r.clock.now(), 500 * MS);

    // The element shows up 1 ms before the deadline, between two polls: the final check
    // catches it.
    r.edit_tree_at(500 + 499, |tree| window_of(tree).children.push(button("Save")));
    let found = r.waiter.wait_for_element(matcher, ElementState::Exists, &opts(500)).unwrap();
    assert_eq!(found.elapsed, 500 * MS);

    // A zero timeout is a single check.
    let err = r.waiter.wait_for_element(ok_button(), ElementState::Gone, &opts(0)).unwrap_err();
    assert!(matches!(err, Error::Timeout(d, _) if d.is_zero()));
}

#[test]
fn abort_cancels_mid_wait_and_before_the_first_check() {
    let r = rig();
    let abort = AbortSignal::new();
    let waiter = r.waiter.clone().with_abort(abort.clone());
    let trigger = abort.clone();
    r.clock.at(137 * MS, move || trigger.abort_with("user pressed escape"));
    let err = waiter.wait_for_element(ok_button(), ElementState::Gone, &opts(5000)).unwrap_err();
    assert!(matches!(&err, Error::Cancelled(reason) if reason == "user pressed escape"), "{err:?}");
    assert_eq!(r.clock.now(), 137 * MS, "the sleep was interrupted, not run out");

    let checks = AtomicU32::new(0);
    let err = waiter
        .wait_until(
            "never",
            |_| {
                checks.fetch_add(1, Ordering::SeqCst);
                Ok(None::<()>)
            },
            &opts(100),
        )
        .unwrap_err();
    assert!(matches!(err, Error::Cancelled(_)));
    assert_eq!(checks.load(Ordering::SeqCst), 0);
}

#[test]
fn probe_errors_end_the_wait() {
    let r = rig();
    r.mock.set_trusted(false);
    let err = r.waiter.wait_for_element(ok_button(), ElementState::Exists, &opts(1000)).unwrap_err();
    assert!(matches!(err, Error::PermissionDenied(_)));
    assert_eq!(r.clock.now(), Duration::ZERO);
}

fn window(id: u32, title: &str) -> WindowInfo {
    WindowInfo {
        id: WindowId(id),
        pid: MockComputer::PID,
        app_name: "MockApp".into(),
        title: title.into(),
        bounds: Rect::new(0.0, 0.0, 300.0, 200.0),
        layer: 0,
        on_screen: true,
    }
}

#[test]
fn windows_appear_come_to_front_and_close() {
    let r = rig();
    let sheet = || WindowMatch::of_app("mockapp").with_title(TextMatch::contains("Export"));
    let mock = r.mock.clone();
    r.clock.at(100 * MS, move || {
        let mut windows = mock.windows().unwrap();
        windows.push(window(2, "Export…"));
        windows.push(WindowInfo { on_screen: false, ..window(3, "Export hidden") });
        mock.set_windows(windows);
    });
    let w = r.waiter.wait_for_window(sheet(), WindowState::Exists, &opts(1000)).unwrap();
    assert_eq!(w.value.unwrap().id, WindowId(2));
    assert!(w.elapsed >= 100 * MS && w.elapsed < 170 * MS);

    // It exists but is behind the main window until focused.
    assert!(r.waiter.wait_for_window(sheet(), WindowState::Frontmost, &opts(20)).is_err());
    let mock = r.mock.clone();
    r.clock.after(50 * MS, move || mock.focus_window(WindowId(2)).unwrap());
    let w = r.waiter.wait_for_window(sheet(), WindowState::Frontmost, &opts(1000)).unwrap();
    assert_eq!(w.value.unwrap().title, "Export…");

    let mock = r.mock.clone();
    r.clock.after(80 * MS, move || {
        let hidden = WindowInfo { on_screen: false, ..window(3, "Export hidden") };
        mock.set_windows(vec![window(1, "Mock Window"), hidden]);
    });
    let w = r.waiter.wait_for_window(WindowMatch::id(WindowId(2)), WindowState::Gone, &opts(1000)).unwrap();
    assert!(w.value.is_none());

    // Off-screen windows only match when asked for.
    assert!(r.waiter.wait_for_window(WindowMatch::id(WindowId(3)), WindowState::Exists, &opts(10)).is_err());
    let offscreen = WindowMatch { include_offscreen: true, ..WindowMatch::id(WindowId(3)) };
    assert!(r.waiter.wait_for_window(offscreen, WindowState::Exists, &opts(10)).is_ok());
    assert!(r.waiter.wait_for_window(WindowMatch::of_pid(1), WindowState::Gone, &opts(10)).is_ok());
    assert!(r.waiter.wait_for_window(WindowMatch::any(), WindowState::Exists, &opts(10)).is_ok());
}

fn app(pid: i32, name: &str, active: bool) -> AppInfo {
    AppInfo {
        pid,
        name: name.into(),
        bundle_id: Some(format!("com.example.{name}")),
        path: None,
        active,
        hidden: false,
    }
}

#[test]
fn apps_launch_come_to_front_and_quit() {
    let r = rig();
    let mock = r.mock.clone();
    r.clock.at(120 * MS, move || mock.set_apps(vec![app(4242, "MockApp", true), app(77, "Notes", false)]));
    let w = r.waiter.wait_for_app(AppMatch::named("notes"), AppState::Running, &opts(1000)).unwrap();
    assert_eq!(w.value.unwrap().pid, 77);

    assert!(r.waiter.wait_for_app(AppMatch::Pid(77), AppState::Frontmost, &opts(20)).is_err());
    let mock = r.mock.clone();
    r.clock.after(60 * MS, move || mock.activate(77).unwrap());
    let by_bundle = AppMatch::BundleId("com.example.notes".into());
    let w = r.waiter.wait_for_app(by_bundle, AppState::Frontmost, &opts(1000)).unwrap();
    assert!(w.value.unwrap().active);

    let mock = r.mock.clone();
    r.clock.after(90 * MS, move || mock.quit(77).unwrap());
    let w = r.waiter.wait_for_app(AppMatch::Name("Notes".into()), AppState::Gone, &opts(1000)).unwrap();
    assert!(w.value.is_none());

    // No frontmost application at all is "not yet", not an error.
    r.mock.set_apps(vec![app(4242, "MockApp", false)]);
    let err = r.waiter.wait_for_app(AppMatch::Pid(4242), AppState::Frontmost, &opts(30)).unwrap_err();
    assert!(matches!(err, Error::Timeout(..)));
}

fn text(s: &str, x: f64) -> TextRegion {
    TextRegion { text: s.into(), bounds: Rect::new(x, 10.0, 60.0, 12.0), confidence: 0.9 }
}

#[test]
fn text_waits_only_recognise_when_the_screen_changed() {
    let r = rig();
    let mock = r.mock.clone();
    r.clock.at(300 * MS, move || {
        let frame = mock.backend().screenshot().unwrap();
        mock.set_frame(paint(&frame, Rect::new(10.0, 10.0, 60.0, 12.0), [255, 255, 255, 255]));
        mock.set_text(vec![text("OK", 100.0), text("Download Complete", 10.0)]);
    });
    let mut probe = TextProbe::new(TextMatch::contains_ignore_case("download complete"), None);
    let found = r.waiter.wait_for(&mut probe, &opts(2000)).unwrap();
    assert_eq!(found.value.unwrap().text, "Download Complete");
    assert!(found.polls >= 10);
    // Once at the start, once after the screen changed — not once per poll.
    assert_eq!(probe.recognitions, 2);

    // The convenience wrappers, with a region that excludes the "OK" at x = 100.
    let left = Some(Rect::new(0.0, 0.0, 80.0, 96.0));
    let w = r.waiter.wait_for_text(TextMatch::contains("Download"), left, &opts(100)).unwrap();
    assert_eq!(w.value.bounds.x, 10.0);
    assert!(matches!(
        r.waiter.wait_for_text(TextMatch::exact("OK"), left, &opts(50)),
        Err(Error::Timeout(_, what)) if what == r#"text "OK" to appear on screen"#
    ));
    assert!(r.waiter.wait_for_text_gone(TextMatch::exact("OK"), left, &opts(50)).is_ok());

    let mock = r.mock.clone();
    r.clock.after(70 * MS, move || {
        mock.set_frame(solid(160, 96, Rect::new(0.0, 0.0, 160.0, 96.0), [9, 9, 9, 255]));
        mock.set_text(vec![]);
    });
    let gone = r.waiter.wait_for_text_gone(TextMatch::contains("Download"), None, &opts(1000)).unwrap();
    assert!(gone.elapsed >= 70 * MS);

    // Low-confidence text can be ignored.
    r.mock.set_text(vec![TextRegion { confidence: 0.2, ..text("Maybe", 10.0) }]);
    let mut picky = TextProbe::new(TextMatch::exact("Maybe"), None);
    picky.min_confidence = 0.5;
    assert!(r.waiter.wait_for(picky, &opts(20)).is_err());
}

#[test]
fn text_wait_without_a_recognizer_is_unsupported() {
    let r = rig();
    let backend = cu_core::Backend { ocr: None, ..r.mock.backend() };
    let waiter = Waiter::new(backend).with_clock(Arc::new(r.clock.clone()));
    let err = waiter.wait_for_text(TextMatch::exact("x"), None, &opts(100)).unwrap_err();
    assert!(matches!(err, Error::Unsupported(_)));
}

#[test]
fn screen_change_waits() {
    let r = rig();
    let before = r.mock.backend().screenshot().unwrap();
    let mock = r.mock.clone();
    let base = before.clone();
    r.clock
        .at(90 * MS, move || mock.set_frame(paint(&base, Rect::new(0.0, 0.0, 32.0, 32.0), [1, 2, 3, 255])));
    let mock = r.mock.clone();
    let base = before.clone();
    r.clock.at(400 * MS, move || {
        let f = paint(&base, Rect::new(0.0, 0.0, 32.0, 32.0), [1, 2, 3, 255]);
        mock.set_frame(paint(&f, Rect::new(128.0, 64.0, 32.0, 32.0), [1, 2, 3, 255]));
    });
    let w = r.waiter.wait_for_screen_change(None, &opts(1000)).unwrap();
    assert_eq!(w.value, [Rect::new(0.0, 0.0, 32.0, 32.0)]);
    assert!(w.elapsed >= 90 * MS && w.elapsed < 160 * MS);

    // Only the bottom-right region: the first change is elsewhere and already past.
    let region = Rect::new(96.0, 32.0, 64.0, 64.0);
    let w = r.waiter.wait_for_screen_change(Some(region), &opts(1000)).unwrap();
    assert_eq!(w.value, [Rect::new(128.0, 64.0, 32.0, 32.0)]);
    assert!(r.clock.now() >= 400 * MS);

    // Against an earlier frame, a change that already happened is found on the first check.
    let w = r.waiter.wait_for(ScreenChangeProbe::since(before.clone(), None), &opts(1000)).unwrap();
    assert_eq!((w.polls, w.value.len()), (1, 2));
    // Masks and a minimum area filter it out again.
    let mut probe = ScreenChangeProbe::since(before.clone(), None);
    probe.masks = vec![Rect::new(0.0, 0.0, 32.0, 32.0)];
    probe.min_area = 32.0 * 32.0;
    assert!(
        matches!(r.waiter.wait_for(probe, &opts(30)), Err(Error::Timeout(_, what)) if what == "screen to change")
    );
}

#[test]
fn focus_change_waits() {
    let r = rig();
    // Nothing is focused to begin with; focus arrives on the field, then moves to the button.
    let (mock, id) = (r.mock.clone(), ElementId::new("mock:field"));
    r.clock.at(50 * MS, move || mock.focus(&id).unwrap());
    let w = r.waiter.wait_for_focus_change(&opts(1000)).unwrap();
    assert_eq!(w.value.as_ref().unwrap().id, Some(ElementId::new("mock:field")));

    let before = w.value;
    r.mock.focus(&ElementId::new("mock:ok")).unwrap();
    let w = r.waiter.wait_for(FocusChangeProbe::since(before.as_ref()), &opts(1000)).unwrap();
    assert_eq!((w.polls, w.value.unwrap().role.as_str()), (1, "AXButton"));

    // Focus that stays put times out.
    let err = r.waiter.wait_for_focus_change(&opts(100)).unwrap_err();
    assert!(matches!(err, Error::Timeout(_, what) if what == "keyboard focus to move"));

    // Focus going away entirely is a change to `None`.
    r.edit_tree_at(r.clock.now().as_millis() as u32 + 30, |tree| window_of(tree).children[1].focused = false);
    assert!(r.waiter.wait_for_focus_change(&opts(1000)).unwrap().value.is_none());
}

#[test]
fn with_a_change_source_the_wait_is_event_driven() {
    let r = rig();
    let hub = ChangeHub::new();
    hub.declare(ChangeKinds::ACCESSIBILITY);
    let waiter = r.waiter.clone().with_hub(hub.clone());
    let matcher = ElementMatcher::role_title("AXButton", "Save");

    // An unrelated event at 100 ms, then the element and its notification at 300 ms.
    let sender = hub.sender();
    r.clock.at(100 * MS, move || {
        sender.send(ChangeKind::Windows);
    });
    r.edit_tree_at(300, |tree| window_of(tree).children.push(button("Save")));
    let sender = hub.sender();
    r.clock.at(300 * MS, move || {
        sender.send(ChangeEvent::new(ChangeKind::Accessibility).with_pid(MockComputer::PID));
    });
    let found = waiter.wait_for_element(matcher.clone(), ElementState::Exists, &opts(5000)).unwrap();
    assert_eq!((found.elapsed, found.polls), (300 * MS, 2), "one check up front, one on the event");

    // A lost notification is caught by the slow fallback poll.
    r.edit_tree_at(300 + 700, |tree| {
        window_of(tree).children.pop();
    });
    let gone = waiter.wait_for_element(matcher.clone(), ElementState::Gone, &opts(5000)).unwrap();
    assert_eq!((gone.elapsed, gone.polls), (1000 * MS, 3));

    // A probe that also depends on a kind nobody pushes keeps polling.
    let focused = waiter.wait_for_element(matcher, ElementState::Focused, &opts(200)).unwrap_err();
    assert!(matches!(focused, Error::Timeout(..)));
    assert!(r.clock.now() == 1500 * MS);
}

#[test]
fn an_expensive_probe_is_not_run_back_to_back() {
    let r = rig();
    let clock = r.clock.clone();
    let checks = AtomicU32::new(0);
    let err = r
        .waiter
        .wait_until(
            "a slow check",
            |_| {
                checks.fetch_add(1, Ordering::SeqCst);
                clock.advance(40 * MS);
                Ok(None::<()>)
            },
            &opts(1000),
        )
        .unwrap_err();
    assert!(matches!(err, Error::Timeout(_, what) if what == "a slow check"));
    // Each 40 ms check is followed by at least 40 ms of sleep: at most 1000 / 80 + 2 checks.
    let n = checks.load(Ordering::SeqCst);
    assert!((10..=14).contains(&n), "{n} checks");
}

#[test]
fn wait_until_yields_the_closure_value_and_fn_probe_can_be_event_driven() {
    let r = rig();
    let w = r
        .waiter
        .wait_until("cursor to exist", |b| b.input.cursor_position().map(Some), &WaitOptions::default())
        .unwrap();
    assert_eq!(w.value, cu_core::Point::new(640.0, 400.0));

    let hub = ChangeHub::new();
    hub.declare(ChangeKinds::APPS);
    let sender = hub.sender();
    let mock = r.mock.clone();
    r.clock.at(250 * MS, move || {
        mock.set_apps(vec![]);
        sender.send(ChangeKind::Apps);
    });
    let probe = FnProbe {
        description: "all apps to quit".into(),
        interest: ChangeKinds::APPS,
        check: |b: &cu_core::Backend| Ok(b.apps.running_apps()?.is_empty().then_some(())),
    };
    let w = r.waiter.clone().with_hub(hub).wait_for(probe, &Duration::from_secs(2).into()).unwrap();
    assert_eq!((w.elapsed, w.polls), (250 * MS, 2));
}

#[test]
fn text_match_semantics() {
    assert!(TextMatch::exact("Save").matches("Save") && !TextMatch::exact("Save").matches("Save As"));
    assert!(TextMatch::contains("ave").matches("Save") && !TextMatch::contains("SAVE").matches("Save"));
    assert!(TextMatch::contains_ignore_case("ÉCOLE").matches("une école"));
    let digits =
        TextMatch::predicate("all digits", |s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));
    assert!(digits.matches("2026") && !digits.matches("20x6"));
    assert_eq!(format!("{digits:?}"), "all digits");
    assert_eq!(format!("{:?}", TextMatch::contains("a")), r#"containing "a""#);
}

#[cfg(feature = "query")]
#[test]
fn selectors_drive_element_waits() {
    let r = rig();
    r.edit_tree_at(150, |tree| window_of(tree).children.push(button("Save")));
    let matcher = ElementMatcher::selector(r#"window button[title="Save"]:enabled"#).unwrap();
    let found = r.waiter.wait_for_element(matcher, ElementState::Exists, &opts(1000)).unwrap();
    assert_eq!(found.value.unwrap().title.as_deref(), Some("Save"));
    assert!(found.elapsed >= 150 * MS);
    assert!(matches!(ElementMatcher::selector("button[["), Err(Error::InvalidArgument(_))));
    let gone = ElementMatcher::selector("button[title=\"Nope\"]").unwrap();
    let err = r.waiter.wait_for_element(gone, ElementState::Exists, &opts(20)).unwrap_err();
    assert!(err.to_string().contains("selector"), "{err}");
}

#[test]
fn abort_from_another_thread_interrupts_real_sleeps() {
    let mock = MockComputer::new();
    mock.set_frame(solid(64, 64, Rect::new(0.0, 0.0, 64.0, 64.0), [0, 0, 0, 255]));
    let abort = AbortSignal::new();
    let waiter = Waiter::new(mock.backend()).with_abort(abort.clone());
    let started = std::time::Instant::now();
    let killer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        abort.abort();
    });
    // A slow fixed poll, so only a real wake-up can end the wait early.
    let slow =
        WaitOptions { timeout: Duration::from_secs(60), poll: PollPolicy::fixed(Duration::from_secs(60)) };
    let err = waiter.wait_for_element(ok_button(), ElementState::Gone, &slow).unwrap_err();
    assert!(matches!(err, Error::Cancelled(_)));
    killer.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(20));

    // Settle under the same (already fired) signal reports cancellation without capturing.
    let report = waiter.settle(&SettleOptions::default()).unwrap();
    assert_eq!(report.outcome, SettleOutcome::Cancelled);
}

#[test]
fn a_foreign_cancel_flag_is_noticed_within_its_poll_interval() {
    let r = rig();
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waiter = r.waiter.clone().with_abort(AbortSignal::from_flag(flag.clone()));
    r.clock.at(333 * MS, move || flag.store(true, Ordering::SeqCst));
    let slow =
        WaitOptions { timeout: Duration::from_secs(60), poll: PollPolicy::fixed(Duration::from_secs(60)) };
    let err = waiter.wait_for_element(ok_button(), ElementState::Gone, &slow).unwrap_err();
    assert!(matches!(err, Error::Cancelled(_)));
    assert_eq!(r.clock.now(), 340 * MS);
    assert_eq!(waiter.settle(&SettleOptions::default()).unwrap().outcome, SettleOutcome::Cancelled);
}

/// An accessibility backend whose tree is far deeper than `Element`'s recursive `Drop`
/// survives, built fresh (without cloning) on every call, as a hostile app could expose.
struct Abyss;

impl cu_core::Accessibility for Abyss {
    fn is_trusted(&self) -> bool {
        true
    }
    fn tree(&self, _: &cu_core::TreeOptions) -> Result<cu_core::Tree> {
        let mut e = cu_core::Element::new("AXButton");
        e.title = Some("bottom".into());
        for _ in 0..200_000 {
            let mut p = cu_core::Element::new("AXGroup");
            p.children.push(e);
            e = p;
        }
        Ok(cu_core::Tree { pid: 1, app_name: "abyss".into(), root: e, truncated: false })
    }
    fn element_at(&self, _: cu_core::Point) -> Result<cu_core::Element> {
        Err(cu_core::Error::NotFound("none".into()))
    }
    fn focused_element(&self) -> Result<cu_core::Element> {
        Err(cu_core::Error::NotFound("none".into()))
    }
    fn element(&self, _: &cu_core::ElementId) -> Result<cu_core::Element> {
        Err(cu_core::Error::NotFound("none".into()))
    }
    fn perform_action(&self, _: &cu_core::ElementId, _: &str) -> Result<()> {
        Ok(())
    }
    fn set_value(&self, _: &cu_core::ElementId, _: &str) -> Result<()> {
        Ok(())
    }
    fn focus(&self, _: &cu_core::ElementId) -> Result<()> {
        Ok(())
    }
    fn element_pid(&self, _: &cu_core::ElementId) -> Result<Option<cu_core::Pid>> {
        Ok(None)
    }
}

#[test]
fn element_waits_survive_trees_deeper_than_the_stack() {
    let backend = Backend { accessibility: Arc::new(Abyss), ..MockComputer::new().backend() };
    let waiter = Waiter::new(backend).with_clock(Arc::new(ManualClock::new()));
    let found = waiter
        .wait_for_element(
            ElementMatcher::role_title("AXButton", "bottom"),
            ElementState::Exists,
            &WaitOptions::timeout(Duration::from_secs(1)),
        )
        .unwrap();
    assert_eq!(found.value.unwrap().title.as_deref(), Some("bottom"));
}
