//! Settling on cu-wait (`wait` feature, `Settle::Adaptive`): the executor waits exactly as long
//! as the screen takes, says whether the turn's input had any visible effect in the provider
//! results that allow text, honours a host's waiter and hub, and stops at once on interrupt.
#![cfg(feature = "wait")]

mod common;

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::HeaderOnlyEncoder;
use cu_agent::cu_wait::testing::{paint, solid, ScriptedScreen};
use cu_agent::cu_wait::{ChangeHub, ChangeKind, ChangeKinds, Clock as _, ManualClock, Waiter};
use cu_agent::fast::FastTools;
use cu_agent::{anthropic, gemini, Effect, Executor, ExecutorConfig, Settle, ToolCall};
use cu_core::mock::MockComputer;
use cu_core::{Frame, Rect};
use serde_json::{json, Value};

const MS: Duration = Duration::from_millis(1);
const SCREEN: Rect = Rect::new(0.0, 0.0, 160.0, 96.0);

fn blank() -> Frame {
    solid(320, 192, SCREEN, [40, 40, 40, 255])
}

fn repainted() -> Frame {
    paint(&blank(), Rect::new(0.0, 0.0, 80.0, 48.0), [255, 255, 255, 255])
}

/// An executor whose screen follows `script` on a virtual clock that its settles also run on.
fn scripted(
    script: impl Fn(Duration) -> Frame + Send + Sync + 'static,
) -> (ManualClock, MockComputer, Executor) {
    let clock = ManualClock::new();
    let screen = Arc::new(ScriptedScreen::new(&clock, script));
    let mock = MockComputer::new();
    let backend = ScriptedScreen::backend(&screen, &mock);
    let waiter = Waiter::new(backend.clone()).with_clock(Arc::new(clock.clone()));
    let exec = Executor::new(backend, ExecutorConfig::default())
        .with_encoder(Arc::new(HeaderOnlyEncoder))
        .with_waiter(waiter);
    (clock, mock, exec)
}

fn anthropic_click() -> ToolCall {
    ToolCall::Anthropic(
        serde_json::from_value(json!({"type": "tool_use", "id": "toolu_1", "name": "left_click",
            "toolset_name": "computer", "input": {"coordinate": [20, 20]}}))
        .unwrap(),
    )
}

fn texts(result: &Value) -> Vec<String> {
    result["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["text"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn the_default_settle_is_adaptive() {
    assert_eq!(ExecutorConfig::default().settle, Settle::ADAPTIVE);
}

#[test]
fn input_with_no_visible_effect_is_reported_to_anthropic_after_the_reaction_window() {
    let (clock, _mock, mut exec) = scripted(|_| blank());
    let outputs = exec.execute_batch(&[anthropic_click()]);
    let result = outputs[0].to_json();
    assert_eq!(texts(&result), ["OK", "No visible change."]);
    assert_eq!(result["content"][2]["type"], "image");
    assert_eq!(outputs[0].observation.as_ref().unwrap().effect, Some(Effect::NoChange));
    assert_eq!(clock.now(), 250 * MS);
    // A screenshot with no input since is not judged again.
    let again = exec.observe().unwrap();
    assert_eq!(again.effect, None);
}

#[test]
fn a_reaction_is_waited_for_and_reported_changed() {
    // The UI reacts 120 ms after the click: later than any fixed 40-70 ms delay, inside the
    // reaction window.
    let (clock, _mock, mut exec) = scripted(|now| if now >= 120 * MS { repainted() } else { blank() });
    let outputs = exec.execute_batch(&[anthropic_click()]);
    assert_eq!(texts(&outputs[0].to_json()), ["OK", "Screen changed."]);
    let elapsed = clock.now();
    assert!(elapsed >= 220 * MS && elapsed <= 270 * MS, "{elapsed:?}");
    assert_eq!(exec.last_screenshot().unwrap().0.size.width, 160);
}

#[test]
fn an_animation_is_reported_still_changing_at_the_timeout() {
    let (clock, _mock, mut exec) = scripted(|now| {
        let phase = (now.as_millis() / 10 % 200) as u8;
        paint(&blank(), Rect::new(0.0, 0.0, 160.0, 48.0), [phase, 0, 0, 255])
    });
    let outputs = exec.execute_batch(&[anthropic_click()]);
    assert_eq!(texts(&outputs[0].to_json()), ["OK", "Screen still changing."]);
    assert_eq!(clock.now(), 2500 * MS);
}

#[test]
fn gemini_results_carry_the_effect_in_their_json() {
    let (_clock, _mock, mut exec) = scripted(|_| blank());
    let call: gemini::FunctionCall = serde_json::from_value(
        json!({"type": "function_call", "id": "c1", "name": "click", "arguments": {"x": 500, "y": 500}}),
    )
    .unwrap();
    let outputs = exec.execute_batch(&[ToolCall::Gemini(call)]);
    let json = outputs[0].to_json();
    let body: Value = serde_json::from_str(json["result"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["effect"], "No visible change.");
}

#[test]
fn fast_tools_report_the_effect_of_an_act_batch() {
    let (_clock, _mock, exec) = scripted(|_| blank());
    let mut tools = FastTools::new(exec);
    let done = tools.handle("act", &json!({"actions": [{"key": "tab"}, {"type": "x"}]})).unwrap();
    assert!(done.text.starts_with("ok: 2 action(s) done. No visible change."), "{}", done.text);
}

#[test]
fn a_change_hub_makes_settles_event_driven() {
    let clock = ManualClock::new();
    let screen =
        Arc::new(ScriptedScreen::timeline(&clock, vec![(Duration::ZERO, blank()), (40 * MS, repainted())]));
    let mock = MockComputer::new();
    let backend = ScriptedScreen::backend(&screen, &mock);
    let hub = ChangeHub::new();
    hub.declare(ChangeKinds::SCREEN);
    let sender = hub.sender();
    clock.at(40 * MS, move || {
        sender.send(ChangeKind::Screen);
    });
    let mut exec = Executor::new(backend.clone(), ExecutorConfig::default())
        .with_encoder(Arc::new(HeaderOnlyEncoder))
        .with_waiter(Waiter::new(backend).with_clock(Arc::new(clock.clone())).with_hub(hub));
    let outputs = exec.execute_batch(&[anthropic_click()]);
    assert_eq!(texts(&outputs[0].to_json()), ["OK", "Screen changed."]);
    assert_eq!(clock.now(), 140 * MS);
    // Baseline, coordinate map, reference, the event, the quiet proof, the screenshot taken
    // during the last part of the quiet period and the look that confirms it: no polling in
    // between.
    assert!(screen.captures() <= 8, "{} captures", screen.captures());
}

#[test]
fn an_injected_sleeper_drives_the_settle_clock() {
    let mock = MockComputer::new();
    let slept = Arc::new(Mutex::new(Duration::ZERO));
    let log = slept.clone();
    let mut exec = Executor::new(mock.backend(), ExecutorConfig::default())
        .with_encoder(Arc::new(HeaderOnlyEncoder))
        .with_sleeper(move |d| *log.lock().unwrap() += d);
    let started = Instant::now();
    let outputs = exec.execute_batch(&[anthropic_click()]);
    assert_eq!(texts(&outputs[0].to_json()), ["OK", "No visible change."]);
    // The reaction window passed on the sleeper's clock, not the wall clock.
    assert_eq!(*slept.lock().unwrap(), 250 * MS);
    assert!(started.elapsed() < Duration::from_millis(200), "{:?}", started.elapsed());
}

#[test]
fn an_interrupt_stops_a_settle_at_once() {
    let mock = MockComputer::new();
    let config = ExecutorConfig {
        settle: Settle::Adaptive { quiet: 60_000 * MS, reaction: 60_000 * MS, timeout: 120_000 * MS },
        ..ExecutorConfig::default()
    };
    let flag = Arc::new(AtomicBool::new(false));
    let mut exec = Executor::new(mock.backend(), config)
        .with_encoder(Arc::new(HeaderOnlyEncoder))
        .with_interrupt(flag.clone());
    let raise = flag.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        raise.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let started = Instant::now();
    let call: anthropic::ToolUse = match anthropic_click() {
        ToolCall::Anthropic(c) => c,
        _ => unreachable!(),
    };
    exec.execute_anthropic(&call);
    let obs = exec.observe().unwrap();
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    assert_eq!(obs.effect, None, "a cancelled settle judges nothing");
}

#[test]
fn other_strategies_judge_nothing() {
    let (_clock, _mock, exec) = scripted(|_| blank());
    let mut exec = exec;
    exec.config_mut().settle = Settle::Fixed(10 * MS);
    let outputs = exec.execute_batch(&[anthropic_click()]);
    assert_eq!(texts(&outputs[0].to_json()), ["OK"]);
}

/// The observation is captured inside the quiet period. If the screen moves again while it
/// is being encoded, that screenshot is dropped and the settled screen is captured instead.
#[test]
fn an_overlapped_observation_is_dropped_when_the_screen_moves_again() {
    // Repaints at 40 ms, then once more at 95 ms: inside the last part of the quiet period
    // that began at 40 ms (which the capture overlaps from 90 ms on).
    let clock = ManualClock::new();
    let late = paint(&repainted(), Rect::new(80.0, 48.0, 40.0, 20.0), [9, 9, 9, 255]);
    let screen = Arc::new(ScriptedScreen::timeline(
        &clock,
        vec![(Duration::ZERO, blank()), (40 * MS, repainted()), (95 * MS, late.clone())],
    ));
    let mock = MockComputer::new();
    let backend = ScriptedScreen::backend(&screen, &mock);
    let mut exec = Executor::new(backend.clone(), ExecutorConfig::default())
        .with_waiter(Waiter::new(backend).with_clock(Arc::new(clock.clone())));
    let outputs = exec.execute_batch(&[anthropic_click()]);
    assert_eq!(texts(&outputs[0].to_json()), ["OK", "Screen changed."]);
    // The screenshot sent is the final screen, and a full quiet period followed its change.
    let sent = outputs[0].observation.as_ref().unwrap();
    let mut reference =
        Executor::new(mock.backend(), ExecutorConfig { settle: Settle::None, ..ExecutorConfig::default() });
    mock.set_frame(late);
    assert_eq!(sent.image, reference.observe().unwrap().image);
    assert!(clock.now() >= 195 * MS, "{:?}", clock.now());

    // Turned off, settle and capture run in series and agree on the same screenshot.
    let clock = ManualClock::new();
    let screen =
        Arc::new(ScriptedScreen::timeline(&clock, vec![(Duration::ZERO, blank()), (40 * MS, repainted())]));
    let backend = ScriptedScreen::backend(&screen, &mock);
    let config = ExecutorConfig { overlap_observation: false, ..ExecutorConfig::default() };
    let mut serial = Executor::new(backend.clone(), config)
        .with_waiter(Waiter::new(backend).with_clock(Arc::new(clock.clone())));
    let outputs = serial.execute_batch(&[anthropic_click()]);
    assert_eq!(texts(&outputs[0].to_json()), ["OK", "Screen changed."]);
    // The change at 40 ms, noticed within one poll, then one quiet period.
    assert!(clock.now() >= 140 * MS && clock.now() < 170 * MS, "{:?}", clock.now());
}

/// A model-requested wait ends once the screen has changed and settled; with nothing
/// changing it lasts its full length.
#[test]
fn waits_end_when_the_screen_has_changed_and_settled() {
    let wait = |seconds: f64| {
        cu_agent::ToolCall::Anthropic(
            serde_json::from_value(json!({"type": "tool_use", "id": "w", "name": "wait",
                "toolset_name": "computer", "input": {"duration": seconds}}))
            .unwrap(),
        )
    };
    // The page finishes loading 300 ms into a 5 s wait.
    let clock = ManualClock::new();
    let screen =
        Arc::new(ScriptedScreen::timeline(&clock, vec![(Duration::ZERO, blank()), (300 * MS, repainted())]));
    let mock = MockComputer::new();
    let backend = ScriptedScreen::backend(&screen, &mock);
    let mut exec = Executor::new(backend.clone(), ExecutorConfig::default())
        .with_encoder(Arc::new(HeaderOnlyEncoder))
        .with_waiter(Waiter::new(backend).with_clock(Arc::new(clock.clone())));
    let outputs = exec.execute_batch(&[wait(5.0)]);
    assert!(clock.now() >= 400 * MS && clock.now() < 500 * MS, "{:?}", clock.now());
    // The result says what the wait saw, and carries the settled screenshot.
    assert_eq!(texts(&outputs[0].to_json()), ["OK", "Screen changed."]);
    assert!(outputs[0].observation.is_some());

    // Nothing happens: the whole wait, and the result says so.
    let before = clock.now();
    let outputs = exec.execute_batch(&[wait(2.0)]);
    assert_eq!(clock.now() - before, 2000 * MS);
    assert_eq!(texts(&outputs[0].to_json())[..2], ["OK", "No visible change."]);

    // Turned off, a wait is a sleep.
    let (_mock, sleeper_exec, sleeps) =
        common::rig(ExecutorConfig { adaptive_waits: false, ..ExecutorConfig::default() });
    let mut sleeper_exec = sleeper_exec;
    sleeper_exec.config_mut().settle = Settle::None;
    sleeper_exec.execute_batch(&[wait(3.0)]);
    assert_eq!(*sleeps.lock().unwrap(), [3000 * MS]);
}
