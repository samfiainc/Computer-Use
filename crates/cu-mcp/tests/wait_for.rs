//! `wait_for`: one condition per call — an element (by label, index or selector) appears,
//! disappears, is enabled / disabled / focused or has a value; text is on screen; an app or a
//! window is frontmost; the screen is stable — with a deadline, cancellation, and (with the
//! `wait` feature and a host hub) event-driven re-checks.

mod common;

use std::time::{Duration, Instant};

use common::{quiet, text, Client};
use cu_core::mock::MockComputer;
use cu_core::{Accessibility, Rect, TextRegion, TreeOptions};
use cu_mcp::Config;
use serde_json::{json, Value};

#[test]
fn every_condition_is_met_or_times_out() {
    let mut c = Client::new();
    // (arguments, met?) — unmet ones use a short deadline.
    let table: &[(Value, bool)] = &[
        (json!({ "element": "OK" }), true),
        (json!({ "element": "ok", "state": "enabled" }), true),
        (json!({ "element": "OK", "state": "disabled", "timeout_ms": 50 }), false),
        (json!({ "element": "Name", "value": "" }), true),
        (json!({ "element": "Name", "value": "ada", "timeout_ms": 50 }), false),
        (json!({ "element": "Nope", "timeout_ms": 50 }), false),
        (json!({ "element": "Nope", "gone": true }), true),
        (json!({ "element": "OK", "gone": true, "timeout_ms": 50 }), false),
        (json!({ "text": "ok" }), true),
        (json!({ "text": "Loading", "gone": true }), true),
        (json!({ "text": "Never", "timeout_ms": 50 }), false),
        (json!({ "app": "MockApp" }), true),
        (json!({ "app": "com.example.mockapp" }), true),
        (json!({ "app": "Finder", "timeout_ms": 50 }), false),
        (json!({ "app": "Finder", "gone": true }), true),
        (json!({ "window": "mock window" }), true),
        (json!({ "window": "Inbox", "timeout_ms": 50 }), false),
        (json!({ "stable": true, "timeout_ms": 2000 }), true),
    ];
    for (args, met) in table {
        let r = c.call("wait_for", args.clone());
        let t = text(&r);
        if *met {
            assert_eq!(r["isError"], false, "{args}: {t}");
            assert!(t.starts_with("ok: ") || t.starts_with("screen stable"), "{args}: {t}");
        } else {
            assert_eq!(r["isError"], true, "{args}: {t}");
            assert!(t.starts_with("timed out after 50 ms waiting for"), "{args}: {t}");
        }
    }
    assert!(c.mock.events().is_empty(), "waiting never sends input");
}

#[test]
fn element_indices_and_handles_are_reread_directly() {
    let mut c = Client::new();
    let tree = text(&c.ok("get_ui_tree", json!({})));
    let index = if cfg!(feature = "observe") { 2 } else { 4 };
    assert!(tree.contains(&format!("[{index}]")), "{tree}");
    assert!(
        text(&c.ok("wait_for", json!({ "element": index, "state": "enabled" }))).contains("to be enabled")
    );
    assert!(text(&c.ok("wait_for", json!({ "element": "mock:ok" }))).contains("element mock:ok"));
    assert!(c.tool_error("wait_for", json!({ "element": 999 })).contains("unknown element index"));
}

#[test]
fn arguments_are_checked() {
    let mut c = Client::new();
    for (args, needle) in [
        (json!({}), "exactly one of"),
        (json!({ "text": "a", "app": "b" }), "exactly one of"),
        (json!({ "text": "a", "state": "enabled" }), "apply to element"),
        (json!({ "text": "  " }), "must not be empty"),
        (json!({ "element": "OK", "state": "visible" }), "invalid arguments"),
        (json!({ "text": "x".repeat(1001) }), "too long"),
    ] {
        assert!(c.tool_error("wait_for", args.clone()).contains(needle), "{args}");
    }
}

#[cfg(feature = "query")]
#[test]
fn selectors_are_recognised_by_their_syntax() {
    let mut c = Client::new();
    assert!(text(&c.ok("wait_for", json!({ "element": "button[title=\"OK\"]", "state": "enabled" })))
        .starts_with("ok: "));
    assert!(c.tool_error("wait_for", json!({ "element": "button[" })).contains("invalid selector"));
}

#[test]
fn conditions_that_become_true_later_are_found() {
    let mut c = Client::new();
    let mock = c.mock.clone();
    let setter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        let mut tree = mock.tree(&TreeOptions::default()).unwrap();
        tree.root.children[0].children[1].enabled = false;
        mock.set_tree(tree);
        mock.set_frame(MockComputer::test_pattern(64, 40, MockComputer::DISPLAY));
        mock.set_text(vec![TextRegion {
            text: "Saved".into(),
            bounds: Rect::new(0.0, 0.0, 9.0, 9.0),
            confidence: 1.0,
        }]);
    });
    let started = Instant::now();
    let r = c.ok("wait_for", json!({ "element": "OK", "state": "disabled", "timeout_ms": 3000 }));
    assert!(started.elapsed() >= Duration::from_millis(150), "{}", text(&r));
    assert!(text(&c.ok("wait_for", json!({ "text": "saved", "timeout_ms": 3000 }))).starts_with("ok: "));
    setter.join().unwrap();
}

#[test]
fn wait_for_runs_in_batches_and_on_read_only_servers() {
    let mut c = Client::new();
    let r = c.ok(
        "batch",
        json!({ "actions": [{ "tool": "click", "x": 1, "y": 1 }, { "tool": "wait_for", "element": "OK" }], "observe": "none" }),
    );
    assert!(text(&r).contains("2. wait_for: ok: element \"OK\" to appear"), "{}", text(&r));
    let mut ro = Client::with_config(Config { read_only: true, ..quiet() });
    assert!(text(&ro.ok("wait_for", json!({ "app": "MockApp" }))).starts_with("ok: "));
}

#[test]
fn cancelling_a_wait_for_ends_it() {
    let mut c = Client::new();
    let started = Instant::now();
    c.send(&json!({ "jsonrpc": "2.0", "id": "w", "method": "tools/call", "params": common::with_meta(json!({ "name": "wait_for", "arguments": { "element": "Never", "timeout_ms": 60000 } }), json!({})) }));
    std::thread::sleep(Duration::from_millis(50));
    c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": "w" } }));
    assert!(c.modern("tools/list", Value::Null)["result"]["tools"].is_array());
    assert!(c.recv_timeout(Duration::from_millis(200)).is_none(), "a cancelled call is not answered");
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// With a hub that pushes accessibility changes the wait sleeps until the event instead of
/// polling the tree.
#[cfg(feature = "wait")]
#[test]
fn a_change_hub_makes_element_waits_event_driven() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use cu_core::{Element, ElementId, Result, Tree};
    use cu_mcp::cu_wait::{ChangeHub, ChangeKind, ChangeKinds, Clock as _, ManualClock, Waiter};
    use cu_mcp::Server;

    struct Counting {
        inner: MockComputer,
        reads: AtomicUsize,
    }
    impl Accessibility for Counting {
        fn is_trusted(&self) -> bool {
            true
        }
        fn tree(&self, options: &TreeOptions) -> Result<Tree> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.inner.tree(options)
        }
        fn element_at(&self, p: cu_core::Point) -> Result<Element> {
            self.inner.element_at(p)
        }
        fn focused_element(&self) -> Result<Element> {
            self.inner.focused_element()
        }
        fn element(&self, id: &ElementId) -> Result<Element> {
            self.inner.element(id)
        }
        fn perform_action(&self, id: &ElementId, action: &str) -> Result<()> {
            self.inner.perform_action(id, action)
        }
        fn set_value(&self, id: &ElementId, value: &str) -> Result<()> {
            self.inner.set_value(id, value)
        }
        fn focus(&self, id: &ElementId) -> Result<()> {
            self.inner.focus(id)
        }
    }

    let mock = MockComputer::new();
    let ax = Arc::new(Counting { inner: mock.clone(), reads: AtomicUsize::new(0) });
    let mut backend = mock.backend();
    backend.accessibility = ax.clone();
    let clock = ManualClock::new();
    let hub = ChangeHub::new();
    hub.declare(ChangeKinds::ACCESSIBILITY);
    let (sender, later) = (hub.sender(), mock.clone());
    clock.at(Duration::from_millis(300), move || {
        let mut tree = later.tree(&TreeOptions::default()).unwrap();
        tree.root.children[0].children[1].title = Some("Done".into());
        later.set_tree(tree);
        sender.send(ChangeKind::Accessibility);
    });
    let waiter = Waiter::new(backend.clone()).with_clock(Arc::new(clock.clone())).with_hub(hub);
    let server = Server::new(backend, quiet()).with_waiter(waiter);
    let mut c = Client::with_server(mock, server);
    let r = c.ok("wait_for", json!({ "element": "Done" }));
    assert_eq!(text(&r), "ok: element \"Done\" to appear after 300 ms");
    assert_eq!(clock.now(), Duration::from_millis(300));
    assert_eq!(ax.reads.load(Ordering::SeqCst), 2, "one check up front, one on the event");
}
