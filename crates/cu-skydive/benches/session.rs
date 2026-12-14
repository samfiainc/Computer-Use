//! Synthetic hot-path benchmarks for audio, overlay commands, and mock sessions.
//!
//! All computer input and provider traffic stays in memory; these benchmarks never touch a
//! microphone, network, screen capture device, or real input backend.

use std::hint::black_box;
use std::time::Duration;

use criterion::{criterion_group, criterion_main, BatchSize, Criterion, Throughput};
use cu_core::mock::MockComputer;
use cu_core::{Action, Point};
use cu_skydive::{
    pcm16_24khz, rms, MockProvider, OverlayCommand, OverlayStyle, ProposedAction, ProviderEvent,
    RealtimeConfig, Session, SessionEvent, SessionState,
};

const PCM_SAMPLES: usize = 48_000;

fn synthetic_pcm() -> Vec<i16> {
    (0..PCM_SAMPLES).map(|index| index.wrapping_mul(2_549) as i16).collect()
}

fn audio(c: &mut Criterion) {
    let samples = synthetic_pcm();
    let mut group = c.benchmark_group("audio");
    group.throughput(Throughput::Elements(PCM_SAMPLES as u64));

    group.bench_function("resample_48k_to_24k", |b| {
        let mut output = Vec::with_capacity(PCM_SAMPLES / 2);
        b.iter(|| {
            pcm16_24khz(black_box(samples.as_slice()), black_box(48_000), &mut output).unwrap();
            black_box(output.len())
        })
    });

    group.bench_function("rms_48k", |b| b.iter(|| black_box(rms(black_box(samples.as_slice())))));
    group.finish();
}

fn overlay(c: &mut Criterion) {
    let command = OverlayCommand::Text {
        text: "🙂a".repeat(1_000),
        at: Some(Point::new(20.0, 40.0)),
        style: OverlayStyle::default(),
        ttl_ms: u32::MAX,
    };

    c.bench_function("overlay/sanitize_oversized_utf8", |b| {
        b.iter_batched(|| command.clone(), |command| black_box(command.sanitized()), BatchSize::SmallInput)
    });
}

fn config() -> RealtimeConfig {
    RealtimeConfig { model: "mock".into(), voice: "mock".into(), instructions: String::new() }
}

fn mock_session() -> (Session, MockProvider, MockComputer) {
    let provider = MockProvider::new();
    let computer = MockComputer::new();
    let session = Session::connect(provider.clone(), computer.backend(), config()).unwrap();
    (session, provider, computer)
}

fn drain_events(session: &Session) {
    while session.try_recv().is_some() {}
}

fn action_dispatch(c: &mut Criterion) {
    let (session, provider, computer) = mock_session();
    let handle = session.handle();
    let mut next_call = 0_u64;

    c.bench_function("mock_session/action_dispatch", |b| {
        b.iter_batched(
            || {
                drain_events(&session);
                provider.clear_commands();
                computer.clear_events();
                handle.send_text("dispatch one action").unwrap();
                drain_events(&session);

                next_call += 1;
                format!("call-{next_call}")
            },
            |call_id| {
                provider
                    .emit(ProviderEvent::Action {
                        call_id: call_id.clone(),
                        action: ProposedAction::Computer {
                            action: Action::MouseMove { to: Point::new(10.0, 20.0) },
                        },
                    })
                    .unwrap();

                // ActionFinished precedes the final Responding state. Waiting for both ensures
                // the next iteration cannot race tool-result delivery or event cleanup.
                let mut finished = false;
                loop {
                    match session.recv().expect("mock session stopped during dispatch") {
                        SessionEvent::ActionFinished { call_id: finished_id, ok, .. }
                            if finished_id == call_id =>
                        {
                            assert!(ok, "mock action failed");
                            finished = true;
                        }
                        SessionEvent::State { state: SessionState::Responding } if finished => break,
                        _ => {}
                    }
                }
                black_box(handle.state())
            },
            BatchSize::PerIteration,
        )
    });
}

fn interruption(c: &mut Criterion) {
    let (session, provider, computer) = mock_session();
    let handle = session.handle();

    c.bench_function("mock_session/interrupt_turn", |b| {
        b.iter_batched(
            || {
                drain_events(&session);
                provider.clear_commands();
                computer.clear_events();
                handle.send_text("interrupt this turn").unwrap();
                drain_events(&session);
            },
            |()| {
                assert!(handle.interrupt());
                black_box(handle.state())
            },
            BatchSize::PerIteration,
        )
    });
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(20)
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(2));
    targets = audio, overlay, action_dispatch, interruption
}
criterion_main!(benches);
