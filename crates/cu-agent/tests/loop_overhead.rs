//! Where one loop iteration's time goes, measured with a scripted in-process model: no
//! network, a synthetic Retina desktop that repaints on every click, the real encoders.
//!
//! The numbers print with `cargo test -p cu-agent --release --test loop_overhead -- --nocapture`;
//! `docs/latency.md` records them. The assertions are structural (what was sent, how often),
//! never about wall-clock time, so the test is not flaky.

use std::time::Duration;

use cu_agent::anthropic::{AnthropicClient, AnthropicConfig};
use cu_agent::profile::{Profiler, TurnTiming};
use cu_agent::scripted::{self, RequestRecord, ScriptedTransport, SyntheticDesktop};
use cu_agent::{Agent, Executor, ExecutorConfig, Settle, StopReason};
use serde_json::json;

/// A run of `turns` one-click turns followed by a final answer.
fn run(turns: u32, config: ExecutorConfig, client: AnthropicConfig) -> (Vec<TurnTiming>, Vec<RequestRecord>) {
    run_on(SyntheticDesktop::retina(4), turns, config, client)
}

fn run_on(
    desktop: SyntheticDesktop,
    turns: u32,
    config: ExecutorConfig,
    client: AnthropicConfig,
) -> (Vec<TurnTiming>, Vec<RequestRecord>) {
    let transport = ScriptedTransport::new();
    for i in 0..turns {
        let call = scripted::computer_call(&format!("c{i}"), "left_click", json!({"coordinate": [640, 400]}));
        transport.push_json(&scripted::message(&format!("m{i}"), json!([call]), "tool_use"));
    }
    transport.push_json(&scripted::message("end", json!([{"type": "text", "text": "Done."}]), "end_turn"));
    let profiler = Profiler::new();
    let client = AnthropicClient::new(client, transport.clone());
    let mut agent =
        Agent::new(client, Executor::new(desktop.backend(), config)).with_recorder(profiler.clone());
    let outcome = agent.run("Click through the wizard").unwrap();
    assert_eq!((outcome.stop, outcome.steps), (StopReason::Completed, turns + 1));
    (profiler.turns(), transport.log())
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

fn table(label: &str, turns: &[TurnTiming], log: &[RequestRecord]) {
    println!("\n{label}");
    println!("turn   build  serialize  parse    act  observe   other   total   request");
    for (t, r) in turns.iter().zip(log) {
        if ![1, 2, 5, 10, 20, 30].contains(&t.step) {
            continue;
        }
        // The transport answers instantly, so the request span is build + serialize + parse.
        let build = r.at.duration_since(t.started);
        let parse = t.request.saturating_sub(build + r.serialize);
        let other = t.total.saturating_sub(t.request + t.tools + t.observe);
        println!(
            "{:>4} {:>7.2} {:>10.2} {:>6.2} {:>6.2} {:>8.2} {:>7.2} {:>7.2} {:>7} KB",
            t.step,
            ms(build),
            ms(r.serialize),
            ms(parse),
            ms(t.tools),
            ms(t.observe),
            ms(other),
            ms(t.total),
            r.bytes / 1024
        );
    }
    let n = turns.len().saturating_sub(1).max(1) as f64;
    let total: Duration = turns.iter().take(turns.len() - 1).map(|t| t.total).sum();
    println!("mean per acting turn: {:.2} ms", ms(total) / n);
}

#[test]
fn per_turn_overhead() {
    let turns = if cfg!(debug_assertions) { 3 } else { 30 };
    let config = ExecutorConfig { settle: Settle::None, ..ExecutorConfig::default() };
    let (timings, log) = run(turns, config, AnthropicConfig::new("no-key", "claude-opus-5-5"));
    table("default configuration, settle off", &timings, &log);
    assert_eq!(log.len() as u32, turns + 1);
    // Every acting turn sent exactly one new screenshot: requests grow, and by similar steps.
    assert!(log.windows(2).all(|w| w[1].bytes > w[0].bytes));

    // In a message thread each request after the first carries only its own turn.
    let mut threaded = AnthropicConfig::new("no-key", "claude-opus-5-5");
    threaded.threads = true;
    let config = ExecutorConfig { settle: Settle::None, ..ExecutorConfig::default() };
    let (timings, log) = run(turns, config, threaded);
    table("message threads on, settle off", &timings, &log);
    let largest = log[1..log.len() - 1].iter().map(|r| r.bytes).max().unwrap();
    assert!(largest < log[0].bytes * 2, "{largest} vs {}", log[0].bytes);
}

/// The settle is real waiting, by design: how long it holds a turn on a screen that reacts at
/// once, after 80 ms, and never.
#[test]
fn settle_cost_per_turn() {
    let turns = if cfg!(debug_assertions) { 2 } else { 6 };
    let client = || AnthropicConfig::new("no-key", "claude-opus-5-5");
    for (label, desktop) in [
        ("default settle, screen repaints at once", SyntheticDesktop::retina(4)),
        (
            "default settle, screen repaints 80 ms after input",
            SyntheticDesktop::retina(4).react_after(Duration::from_millis(80)),
        ),
        ("default settle, screen never changes", SyntheticDesktop::retina(1)),
    ] {
        let (timings, log) = run_on(desktop, turns, ExecutorConfig::default(), client());
        table(label, &timings, &log);
    }
}

/// What each encoder costs for one screenshot of the synthetic desktop: time and bytes on the
/// wire (base64). Bytes matter more than they look: every turn uploads the whole history.
#[test]
fn encoders_time_and_bytes() {
    use cu_agent::image::{downscale, EncodedImage};
    use cu_agent::{ImageEncoder, ImageSize, PngEncoder};
    let frame = scripted::desktop_frame(2560, 1600, cu_core::mock::MockComputer::DISPLAY, 1);
    let started = std::time::Instant::now();
    let rgb = downscale(&frame, ImageSize::new(1280, 800));
    println!("\ndownscale 2560x1600 -> 1280x800: {:.2} ms", ms(started.elapsed()));
    #[allow(unused_mut)]
    let mut encoders: Vec<(String, Box<dyn ImageEncoder>)> =
        vec![("built-in PNG (level 3)".into(), Box::new(PngEncoder::default()))];
    #[cfg(feature = "image")]
    {
        encoders.push(("cu-image PNG".into(), Box::new(cu_agent::CuImageEncoder::png())));
        for quality in [60u8, 75, 85] {
            encoders.push((
                format!("cu-image JPEG q{quality}"),
                Box::new(cu_agent::CuImageEncoder::jpeg(quality)),
            ));
        }
    }
    println!("encoder                    encode+base64      bytes");
    for (name, encoder) in &encoders {
        let runs = if cfg!(debug_assertions) { 1 } else { 10 };
        let _ = EncodedImage::encode(&rgb, encoder.as_ref()).unwrap();
        let started = std::time::Instant::now();
        let mut bytes = 0;
        for _ in 0..runs {
            bytes = EncodedImage::encode(&rgb, encoder.as_ref()).unwrap().base64.len();
        }
        println!("{name:<26} {:>10.2} ms {:>7} KB", ms(started.elapsed()) / f64::from(runs), bytes / 1024);
        assert!(bytes > 0);
    }
}

/// A model that asks for a fixed wait after acting: how long the turn takes when the screen
/// finishes repainting 300 ms in, with waits that end on the change and with plain sleeps.
#[test]
fn requested_waits() {
    let wait_seconds = if cfg!(debug_assertions) { 0.6 } else { 2.0 };
    for (label, adaptive) in [("click + wait, adaptive waits", true), ("click + wait, waits sleep", false)] {
        let desktop = SyntheticDesktop::retina(4).react_after(Duration::from_millis(300));
        let transport = ScriptedTransport::new();
        let calls = json!([
            scripted::computer_call("c", "left_click", json!({"coordinate": [640, 400]})),
            scripted::computer_call("w", "wait", json!({"duration": wait_seconds}))
        ]);
        transport.push_json(&scripted::message("m", calls, "tool_use"));
        transport.push_json(&scripted::message(
            "end",
            json!([{"type": "text", "text": "Done."}]),
            "end_turn",
        ));
        let profiler = Profiler::new();
        let config = ExecutorConfig { adaptive_waits: adaptive, ..ExecutorConfig::default() };
        let client = AnthropicClient::new(AnthropicConfig::new("no-key", "claude-opus-5-5"), transport);
        let mut agent =
            Agent::new(client, Executor::new(desktop.backend(), config)).with_recorder(profiler.clone());
        agent.run("Open the page").unwrap();
        let turn = profiler.turns()[0];
        println!("\n{label}: {:.0} ms for a {wait_seconds} s wait", ms(turn.total));
        // (Unoptimized builds spend longer than the wait just scaling the screenshot.)
        if cfg!(debug_assertions) {
        } else if adaptive {
            assert!(turn.total < Duration::from_secs_f64(wait_seconds), "{:?}", turn.total);
        } else {
            assert!(turn.total >= Duration::from_secs_f64(wait_seconds), "{:?}", turn.total);
        }
    }
}

/// Three calls in one streamed turn, the model taking 150 ms to write each, the first a drag
/// (200 ms of real gesture time). Run as they arrive, the drag overlaps the writing of the
/// calls after it; held to the end, it follows the reply. Calls that are only input events
/// take microseconds, so for them the order makes no measurable difference: what streaming
/// execution buys is the run time of every call but the last.
#[test]
fn streamed_turn_overlap() {
    let pace = Duration::from_millis(if cfg!(debug_assertions) { 20 } else { 150 });
    let mut totals = Vec::new();
    for early in [true, false] {
        let desktop = SyntheticDesktop::retina(4);
        let transport = ScriptedTransport::new();
        let calls = json!([
            scripted::computer_call(
                "a",
                "left_click_drag",
                json!({"start_coordinate": [100, 100], "coordinate": [400, 300]})
            ),
            scripted::computer_call("b", "type", json!({"text": "hello"})),
            scripted::computer_call("c", "key", json!({"text": "Return"}))
        ]);
        // One chunk per call (its four events at once), so the pace is per call.
        let events = scripted::sse_events(&scripted::message("m", calls, "tool_use"));
        let mut chunks = vec![events[0].clone()];
        chunks.extend(events[1..13].chunks(4).map(|c| c.concat()));
        chunks.push(events[13..].concat());
        transport.push_stream(chunks);
        transport.push_stream(scripted::sse_events(&scripted::message(
            "end",
            json!([{"type": "text", "text": "Done."}]),
            "end_turn",
        )));
        transport.set_chunk_delay(pace);
        let mut client_config = AnthropicConfig::new("no-key", "claude-opus-5-5");
        client_config.stream = true;
        let profiler = Profiler::new();
        let mut agent = Agent::new(
            AnthropicClient::new(client_config, transport),
            Executor::new(desktop.backend(), ExecutorConfig::default()),
        )
        .with_recorder(profiler.clone())
        .with_execute_while_streaming(early);
        agent.run("Fill the field").unwrap();
        let turn = profiler.turns()[0];
        println!(
            "\ncalls run {}: turn {:.0} ms (reply {:.0} ms, after the reply {:.0} ms)",
            if early { "as they stream" } else { "after the reply" },
            ms(turn.total),
            ms(turn.request),
            ms(turn.total.saturating_sub(turn.request))
        );
        totals.push(turn.total);
    }
    assert!(cfg!(debug_assertions) || totals[0] < totals[1], "{totals:?}");
}
