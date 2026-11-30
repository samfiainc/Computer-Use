//! What the agent loop itself costs per turn, around a model that answers instantly: a
//! scripted in-process transport, a synthetic Retina desktop that repaints on every click,
//! real scaling and encoding, no settle (settling is deliberate waiting, measured by the
//! `settle` bench and `tests/loop_overhead.rs`).
//!
//! Each iteration is a whole run of N one-click turns plus the final answer; divide by N for
//! the per-turn figure. Longer runs cost more per turn exactly as far as the loop re-does work
//! over the history.
//!
//! `cargo bench -p cu-agent --bench loop_overhead`

use std::time::Duration;

use criterion::{criterion_group, criterion_main, Criterion};
use cu_agent::anthropic::{AnthropicClient, AnthropicConfig};
use cu_agent::scripted::{self, ScriptedTransport, SyntheticDesktop};
use cu_agent::{Agent, Executor, ExecutorConfig, Settle};
use serde_json::json;

fn run(desktop: &SyntheticDesktop, turns: u32, calls_per_turn: u32) {
    run_with(desktop, turns, calls_per_turn, false);
}

fn run_with(desktop: &SyntheticDesktop, turns: u32, calls_per_turn: u32, stream: bool) {
    let transport = ScriptedTransport::new();
    for i in 0..turns {
        let calls: Vec<_> = (0..calls_per_turn)
            .map(|c| {
                scripted::computer_call(
                    &format!("c{i}_{c}"),
                    "left_click",
                    json!({"coordinate": [600 + c, 400]}),
                )
            })
            .collect();
        let message = scripted::message(&format!("m{i}"), json!(calls), "tool_use");
        if stream {
            transport.push_stream(scripted::sse_events(&message));
        } else {
            transport.push_json(&message);
        }
    }
    let end = scripted::message("end", json!([{"type": "text", "text": "Done."}]), "end_turn");
    if stream {
        transport.push_stream(scripted::sse_events(&end));
    } else {
        transport.push_json(&end);
    }
    let mut client_config = AnthropicConfig::new("no-key", "claude-opus-5-5");
    client_config.stream = stream;
    let client = AnthropicClient::new(client_config, transport);
    let config = ExecutorConfig { settle: Settle::None, ..ExecutorConfig::default() };
    let mut agent = Agent::new(client, Executor::new(desktop.backend(), config));
    agent.run("Click through the wizard").unwrap();
}

fn loop_overhead(c: &mut Criterion) {
    let desktop = SyntheticDesktop::retina(4);
    let mut group = c.benchmark_group("loop_overhead");
    group.sample_size(10).warm_up_time(Duration::from_millis(500)).measurement_time(Duration::from_secs(4));
    for turns in [1u32, 10, 30] {
        group.bench_function(format!("{turns} turns x 1 click"), |b| b.iter(|| run(&desktop, turns, 1)));
    }
    group.bench_function("10 turns x 3 clicks", |b| b.iter(|| run(&desktop, 10, 3)));
    group.bench_function("10 turns x 3 clicks, streamed", |b| b.iter(|| run_with(&desktop, 10, 3, true)));
    group.finish();
}

criterion_group!(benches, loop_overhead);
criterion_main!(benches);
