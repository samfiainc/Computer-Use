//! The Windows translation hot path: planned events → `SendInput` records / window messages.
//! Platform-free (runs on every OS against `FixedEnv`); on Windows it also measures the real
//! sink's translation (live layout and monitor reads, nothing sent).

use std::hint::black_box;

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use cu_core::{InputDriver, Point};
use cu_input::event::{EventType, KeyEvent, MouseEvent, UnicodeChunk};
use cu_input::keycode::{kvk, UNICODE_KEYCODE};
use cu_input::win::coords::{normalize_axis, Monitor, PhysRect, ScreenMap};
use cu_input::win::post::PostPlanner;
use cu_input::win::translate::{FixedEnv, Translator, WinInput};
use cu_input::{Driver, Flags, InputConfig, NullSink, SynthEvent, Timing};

fn events() -> Vec<SynthEvent> {
    let chunk = UnicodeChunk::new("The quick brown fox!").unwrap();
    vec![
        SynthEvent::Key(KeyEvent {
            kind: EventType::FlagsChanged,
            keycode: kvk::COMMAND,
            down: true,
            flags: Flags::COMMAND,
            unicode: None,
        }),
        SynthEvent::Key(KeyEvent {
            kind: EventType::KeyDown,
            keycode: kvk::ANSI_S,
            down: true,
            flags: Flags::COMMAND,
            unicode: None,
        }),
        SynthEvent::Key(KeyEvent {
            kind: EventType::KeyUp,
            keycode: kvk::ANSI_S,
            down: false,
            flags: Flags::COMMAND,
            unicode: None,
        }),
        SynthEvent::Key(KeyEvent {
            kind: EventType::FlagsChanged,
            keycode: kvk::COMMAND,
            down: false,
            flags: Flags::NONE,
            unicode: None,
        }),
        SynthEvent::Key(KeyEvent {
            kind: EventType::KeyDown,
            keycode: UNICODE_KEYCODE,
            down: true,
            flags: Flags::NONE,
            unicode: Some(chunk),
        }),
    ]
}

fn translate(c: &mut Criterion) {
    let env = FixedEnv::default();
    let mut tr = Translator::default();
    let mut out: Vec<WinInput> = Vec::with_capacity(64);
    let evs = events();
    let mut g = c.benchmark_group("win_translate");
    g.bench_function("cmd_s_chord_4_events", |b| {
        b.iter(|| {
            for e in &evs[..4] {
                out.clear();
                tr.translate(black_box(e), &env, &mut out).unwrap();
            }
        })
    });
    g.throughput(Throughput::Elements(20));
    g.bench_function("unicode_chunk_20", |b| {
        b.iter(|| {
            out.clear();
            tr.translate(black_box(&evs[4]), &env, &mut out).unwrap();
        })
    });
    g.throughput(Throughput::Elements(1));
    let mv = SynthEvent::Mouse(MouseEvent {
        kind: EventType::MouseMoved,
        at: Point::new(640.0, 400.0),
        button: 0,
        click_state: 0,
        flags: Flags::NONE,
        delta: (0.0, 0.0),
    });
    g.bench_function("mouse_move", |b| {
        b.iter(|| {
            out.clear();
            tr.translate(black_box(&mv), &env, &mut out).unwrap();
        })
    });
    let mut planner = PostPlanner::default();
    let mut msgs = Vec::with_capacity(32);
    g.bench_function("post_plan_unicode_chunk_20", |b| {
        b.iter(|| {
            msgs.clear();
            planner.plan(black_box(&evs[4]), None, &env, &mut msgs).unwrap();
        })
    });
    g.finish();

    let map = ScreenMap::new(
        vec![
            Monitor::new(PhysRect::new(0, 0, 3840, 2160), 144),
            Monitor::new(PhysRect::new(-1920, 300, 1920, 1080), 96),
            Monitor::new(PhysRect::new(3840, 0, 2560, 1440), 120),
        ],
        PhysRect::default(),
    );
    let mut g = c.benchmark_group("win_coords");
    g.bench_function("logical_to_absolute_3_monitors", |b| {
        b.iter(|| map.logical_to_absolute(black_box(Point::new(2700.0, 300.0))))
    });
    g.bench_function("normalize_axis", |b| b.iter(|| normalize_axis(black_box(1234), -1920, 8320)));
    g.finish();

    // The planner plus translation for a 1 KiB type_text, end to end except the system call.
    let d = Driver::with_sink(NullSink, InputConfig { timing: Timing::ZERO, ..InputConfig::default() });
    let text = "The quick brown fox jumps over the lazy dog. ".repeat(23);
    let mut g = c.benchmark_group("win_text");
    g.throughput(Throughput::Bytes(text.len() as u64));
    g.bench_function("plan_type_text_1k", |b| b.iter(|| d.type_text(black_box(&text)).unwrap()));
    g.finish();

    #[cfg(windows)]
    {
        let sink = cu_input::CgSink::new(Default::default()).unwrap();
        let mut g = c.benchmark_group("win_system");
        g.bench_function("sink_translate_mouse_move", |b| b.iter(|| sink.translate(black_box(&mv)).unwrap()));
        g.bench_function("screen_map_read", |b| b.iter(cu_input::screen_map));
        g.finish();
    }
}

criterion_group!(benches, translate);
criterion_main!(benches);
