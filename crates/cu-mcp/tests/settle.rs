//! Settling on cu-wait (`wait` feature): observations wait exactly as long as the screen takes,
//! the action's effect is reported, the settled frame becomes the screenshot, an externally
//! supplied waiter (event sources, virtual clock) is honoured and cancellation wakes a settle.
#![cfg(feature = "wait")]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{quiet, Client};
use cu_core::mock::MockComputer;
use cu_core::{Frame, Rect};
use cu_mcp::cu_wait::testing::{paint, solid, ScriptedScreen};
use cu_mcp::cu_wait::{ChangeHub, ChangeKind, ChangeKinds, Clock as _, ManualClock, Waiter};
use cu_mcp::{Config, Server};
use serde_json::{json, Value};

const MS: Duration = Duration::from_millis(1);
const SCREEN: Rect = Rect::new(0.0, 0.0, 160.0, 96.0);

fn blank() -> Frame {
    solid(320, 192, SCREEN, [40, 40, 40, 255])
}

fn texts(result: &Value) -> Vec<String> {
    result["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["text"].as_str().map(str::to_string))
        .collect()
}

/// A server whose screen follows `script` on a virtual clock, settling through a waiter on
/// that clock (so every settle is instant and deterministic).
fn scripted(script: impl Fn(Duration) -> Frame + Send + Sync + 'static) -> (ManualClock, Client) {
    let clock = ManualClock::new();
    let screen = Arc::new(ScriptedScreen::new(&clock, script));
    let mock = MockComputer::new();
    let backend = ScriptedScreen::backend(&screen, &mock);
    let waiter = Waiter::new(backend.clone()).with_clock(Arc::new(clock.clone()));
    let server = Server::new(backend, Config { max_dimension: 320, ..quiet() }).with_waiter(waiter);
    (clock, Client::with_server(mock, server))
}

#[test]
fn an_action_with_no_visible_effect_says_so_after_the_reaction_window() {
    let (clock, mut c) = scripted(|_| blank());
    let r = c.ok("click", json!({ "x": 10, "y": 10, "observe": "tree" }));
    let t = texts(&r);
    assert_eq!(t.len(), 2, "{r}");
    assert!(t[0].starts_with("clicked (10, 10)") && t[0].ends_with("; no visible change"), "{}", t[0]);
    assert_eq!(clock.now(), 250 * MS, "reported after exactly the reaction window");
    // Without an observation there is no settle and no effect line.
    let r = c.ok("click", json!({ "x": 10, "y": 10 }));
    assert_eq!(texts(&r), ["clicked (10, 10) = (5, 5) pt"]);
}

#[test]
fn a_reacting_screen_is_reported_changed_and_the_settled_frame_is_the_screenshot() {
    // The screen repaints 30 ms after the click (virtual time starts at 0 for the click).
    let (clock, mut c) = scripted(|now| {
        if now >= 30 * MS {
            paint(&blank(), Rect::new(0.0, 0.0, 80.0, 48.0), [255, 255, 255, 255])
        } else {
            blank()
        }
    });
    let r = c.ok("click", json!({ "x": 5, "y": 5, "observe": "screenshot" }));
    let t = texts(&r);
    assert!(t[0].ends_with("; screen changed"), "{}", t[0]);
    // Quiet period after the last change, not a fixed delay.
    let elapsed = clock.now();
    assert!(elapsed >= 130 * MS && elapsed <= 150 * MS, "{elapsed:?}");
    assert!(r["content"].as_array().unwrap().iter().any(|b| b["type"] == "image"));
    // The same through a batch, as PNG so the observation's pixels can be checked.
    let r = c.ok(
        "batch",
        json!({ "actions": [{ "tool": "click", "x": 5, "y": 5 }], "observe": "screenshot", "format": "png" }),
    );
    let summary = &texts(&r)[0];
    assert!(summary.contains("effect: no visible change"), "already painted before the batch: {summary}");
    let png = r["content"].as_array().unwrap().iter().find(|b| b["type"] == "image").unwrap();
    let data = cu_mcp::base64::decode(png["data"].as_str().unwrap()).unwrap();
    let decoder = png::Decoder::new(std::io::Cursor::new(data));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (320, 192));
    assert_eq!(&buf[..3], &[255, 255, 255], "the observation shows the settled screen");
}

#[test]
fn a_screen_that_never_stops_changing_is_reported_as_still_changing() {
    let (clock, mut c) = scripted(|now| {
        let phase = (now.as_millis() / 10 % 200) as u8;
        paint(&blank(), Rect::new(0.0, 0.0, 160.0, 48.0), [phase, 0, 0, 255])
    });
    let r = c.ok("press_key", json!({ "key": "tab", "observe": "diff" }));
    assert!(texts(&r)[0].ends_with("; screen still changing"), "{r}");
    assert_eq!(clock.now(), 600 * MS, "cut off by settle_ms");
}

#[test]
fn structured_results_get_the_effect_as_a_block_of_their_own() {
    let (_clock, mut c) = scripted(|_| blank());
    let r = c.ok("launch_app", json!({ "app": "MockApp", "observe": "tree" }));
    let t = texts(&r);
    assert_eq!(serde_json::from_str::<Value>(&t[0]).unwrap()["pid"], 4242, "JSON mirror stays JSON");
    assert_eq!(t[1], "no visible change");
}

#[test]
fn a_change_hub_makes_the_settle_event_driven() {
    let clock = ManualClock::new();
    let changed = paint(&blank(), Rect::new(0.0, 0.0, 80.0, 48.0), [255, 255, 255, 255]);
    let screen =
        Arc::new(ScriptedScreen::timeline(&clock, vec![(Duration::ZERO, blank()), (40 * MS, changed)]));
    let mock = MockComputer::new();
    let backend = ScriptedScreen::backend(&screen, &mock);
    let hub = ChangeHub::new();
    hub.declare(ChangeKinds::SCREEN);
    let sender = hub.sender();
    clock.at(40 * MS, move || {
        sender.send(ChangeKind::Screen);
    });
    let waiter = Waiter::new(backend.clone()).with_clock(Arc::new(clock.clone())).with_hub(hub);
    let server = Server::new(backend, Config { max_dimension: 320, ..quiet() }).with_waiter(waiter);
    let mut c = Client::with_server(mock, server);
    let r = c.ok("click", json!({ "x": 5, "y": 5, "observe": "tree" }));
    assert!(texts(&r)[0].ends_with("; screen changed"), "{r}");
    assert_eq!(clock.now(), 140 * MS);
    // Baseline, the capture after the action's settle starts, one on the event, one proving
    // the quiet period: no polling in between.
    assert!(screen.captures() <= 5, "{} captures", screen.captures());
}

#[test]
fn cancellation_wakes_a_settle_at_once() {
    // Real clock, a static screen and a reaction window far longer than the test.
    let config = Config { settle_ms: 60_000, settle_reaction_ms: 60_000, ..quiet() };
    let mut c = Client::with_config(config);
    let started = Instant::now();
    c.send(&json!({ "jsonrpc": "2.0", "id": "slow", "method": "tools/call", "params": common::with_meta(json!({ "name": "click", "arguments": { "x": 1, "y": 1, "observe": "tree" } }), json!({})) }));
    std::thread::sleep(Duration::from_millis(50));
    c.send(
        &json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": "slow" } }),
    );
    // The server is free again promptly, and the cancelled call is never answered.
    let r = c.modern("tools/list", Value::Null);
    assert!(r["result"]["tools"].is_array());
    assert!(c.recv_timeout(Duration::from_millis(200)).is_none());
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(c.mock.events().len(), 3, "the click itself was sent before the cancel");
}

#[test]
fn settling_off_reports_nothing() {
    let mut c = Client::with_config(Config { settle_ms: 0, ..quiet() });
    let r = c.ok("click", json!({ "x": 1, "y": 1, "observe": "tree" }));
    assert!(!texts(&r)[0].contains("change"), "{r}");
}
