//! The fast `wait_for` tool: one condition per call (text, a mark or label in a state or with
//! a value, a frontmost app or window, a stable screen), inverted by `gone`, with a deadline,
//! the observation in the answer, and — with the `wait` feature and a host hub — event-driven
//! re-checks.

use std::time::Duration;

use cu_agent::fast::FastTools;
use cu_agent::{Executor, ExecutorConfig, Settle};
use cu_core::mock::MockComputer;
use cu_core::{Accessibility, TreeOptions};
use serde_json::{json, Value};

/// Fast tools over the mock whose sleeps are virtual, so timeouts cost nothing.
fn tools() -> (MockComputer, FastTools) {
    let mock = MockComputer::new();
    let exec =
        Executor::new(mock.backend(), ExecutorConfig { settle: Settle::None, ..ExecutorConfig::default() })
            .with_sleeper(|_| {});
    (mock, FastTools::new(exec))
}

#[test]
fn every_condition_is_met_or_times_out() {
    let (mock, mut tools) = tools();
    tools.handle("observe", &json!({})).unwrap();
    let ok = tools.marks().iter().find(|m| m.label.as_deref() == Some("OK")).map(|m| m.index);
    let table: Vec<(Value, bool)> = vec![
        (json!({"text": "ok"}), true),
        (json!({"text": "never shown", "timeout_ms": 50}), false),
        (json!({"text": "never shown", "gone": true}), true),
        (json!({"label": "ok"}), true),
        (json!({"label": "OK", "state": "enabled"}), true),
        (json!({"label": "OK", "state": "disabled", "timeout_ms": 50}), false),
        (json!({"label": "OK", "state": "focused", "timeout_ms": 50}), false),
        (json!({"label": "Name", "value": ""}), true),
        (json!({"label": "Name", "value": "ada", "timeout_ms": 50}), false),
        (json!({"label": "Nope", "gone": true}), true),
        (json!({"label": "OK", "gone": true, "timeout_ms": 50}), false),
        (json!({"app": "MockApp"}), true),
        (json!({"app": "com.example.mockapp"}), true),
        (json!({"app": "Finder", "timeout_ms": 50}), false),
        (json!({"app": "Finder", "gone": true}), true),
        (json!({"window": "mock window"}), true),
        (json!({"window": "Inbox", "timeout_ms": 50}), false),
        (json!({"stable": true, "timeout_ms": 2000}), true),
    ];
    let mut table = table;
    if let Some(ok) = ok {
        table.push((json!({"mark": ok, "state": "enabled"}), true));
        table.push((json!({"mark": ok, "state": "disabled", "timeout_ms": 50}), false));
    }
    for (args, met) in table {
        let r = tools.handle("wait_for", &args).unwrap();
        assert_eq!(r.is_error, !met, "{args}: {}", r.text);
        if met {
            assert!(r.text.starts_with("ok after "), "{args}: {}", r.text);
        } else {
            assert!(r.text.starts_with("timed out after 50 ms waiting for"), "{args}: {}", r.text);
        }
        // The answer carries the observation either way.
        assert!(r.text.lines().count() > 1, "{args}: {}", r.text);
    }
    assert!(mock.events().is_empty(), "waiting never sends input");
}

#[test]
fn arguments_are_checked() {
    let (_mock, mut tools) = tools();
    for (args, needle) in [
        (json!({}), "exactly one of"),
        (json!({"text": "a", "app": "b"}), "exactly one of"),
        (json!({"label": "OK", "state": "visible"}), "unknown state"),
        (json!({"mark": 99}), "no mark [99]"),
    ] {
        let r = tools.handle("wait_for", &args).unwrap();
        assert!(r.is_error && r.text.contains(needle), "{args}: {}", r.text);
    }
}

#[test]
fn a_condition_that_becomes_true_later_is_found() {
    let mock = MockComputer::new();
    let exec =
        Executor::new(mock.backend(), ExecutorConfig { settle: Settle::None, ..ExecutorConfig::default() });
    let mut tools = FastTools::new(exec);
    let later = mock.clone();
    let setter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        let mut tree = later.tree(&TreeOptions::default()).unwrap();
        tree.root.children[0].children[1].enabled = false;
        later.set_tree(tree);
    });
    let started = std::time::Instant::now();
    let r =
        tools.handle("wait_for", &json!({"label": "OK", "state": "disabled", "timeout_ms": 3000})).unwrap();
    assert!(!r.is_error, "{}", r.text);
    assert!(started.elapsed() >= Duration::from_millis(150));
    setter.join().unwrap();
}

#[cfg(feature = "wait")]
#[test]
fn a_change_hub_makes_waits_event_driven() {
    use std::sync::Arc;

    use cu_agent::cu_wait::{ChangeHub, ChangeKind, ChangeKinds, Clock as _, ManualClock, Waiter};

    let mock = MockComputer::new();
    let clock = ManualClock::new();
    let hub = ChangeHub::new();
    hub.declare(ChangeKinds::FRONTMOST_APP);
    let (sender, later) = (hub.sender(), mock.clone());
    clock.at(Duration::from_millis(300), move || {
        // Another app comes to the front.
        let mut apps = cu_core::AppControl::running_apps(&later).unwrap();
        apps[0].active = false;
        later.set_apps(apps);
        sender.send(ChangeKind::FrontmostApp);
    });
    let waiter = Waiter::new(mock.backend()).with_clock(Arc::new(clock.clone())).with_hub(hub);
    let exec =
        Executor::new(mock.backend(), ExecutorConfig { settle: Settle::None, ..ExecutorConfig::default() })
            .with_waiter(waiter);
    let mut tools = FastTools::new(exec);
    let r = tools.handle("wait_for", &json!({"app": "MockApp", "gone": true})).unwrap();
    assert!(r.text.starts_with("ok after"), "{}", r.text);
    assert_eq!(clock.now(), Duration::from_millis(300), "woken by the event, not a poll");
}
