//! Event planning and construction benchmarks. Nothing here posts an event: planning runs
//! against `NullSink`, and on macOS real `CGEvent`s are built and dropped.

use std::hint::black_box;

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use cu_core::{InputDriver, KeyChord, Modifiers, MouseButton, Point};
use cu_input::text::{NewlineMode, TabMode, TextChunker};
use cu_input::{Driver, InputConfig, NullSink, Timing};

fn planner() -> Driver<NullSink> {
    Driver::with_sink(NullSink, InputConfig { timing: Timing::ZERO, ..InputConfig::default() })
}

fn plan(c: &mut Criterion) {
    let d = planner();
    let at = Point::new(640.0, 400.0);
    let chord: KeyChord = "cmd+shift+t".parse().unwrap();
    let text: String = "The quick brown fox jumps over the lazy dog. 👋🏽 ".repeat(20);

    let mut g = c.benchmark_group("plan");
    g.bench_function("mouse_move", |b| b.iter(|| d.mouse_move(black_box(at)).unwrap()));
    g.bench_function("click", |b| {
        b.iter(|| d.click(black_box(at), MouseButton::Left, 1, Modifiers::NONE).unwrap())
    });
    g.bench_function("double_click", |b| {
        b.iter(|| d.click(black_box(at), MouseButton::Left, 2, Modifiers::NONE).unwrap())
    });
    g.bench_function("key_chord_cmd_shift_t", |b| b.iter(|| d.key_chord(black_box(chord)).unwrap()));
    g.bench_function("scroll", |b| b.iter(|| d.scroll(None, 0.0, black_box(120.0)).unwrap()));
    g.throughput(Throughput::Bytes(text.len() as u64));
    g.bench_function("type_text_1k", |b| b.iter(|| d.type_text(black_box(&text)).unwrap()));
    g.bench_function("chunk_text_1k", |b| {
        b.iter(|| TextChunker::new(black_box(&text), 20, NewlineMode::Return, TabMode::Key).count())
    });
    let ascii: String = "fn main() { println!(\"hello, world\"); } // https://example.com/a?b=c ".repeat(16);
    g.throughput(Throughput::Bytes(ascii.len() as u64));
    g.bench_function("chunk_ascii_1k", |b| {
        b.iter(|| TextChunker::new(black_box(&ascii), 20, NewlineMode::Return, TabMode::Key).count())
    });
    g.bench_function("type_ascii_1k", |b| b.iter(|| d.type_text(black_box(&ascii)).unwrap()));
    g.finish();
}

#[cfg(target_os = "macos")]
fn construct(c: &mut Criterion) {
    use cu_input::event::{EventType, KeyEvent, MediaEvent, MouseEvent, ScrollEvent, UnicodeChunk};
    use cu_input::{CgSink, EventSink, Flags, PostOptions, SynthEvent};

    let sink = CgSink::new(PostOptions::default()).unwrap();
    let mouse = SynthEvent::Mouse(MouseEvent {
        kind: EventType::LeftMouseDown,
        at: Point::new(640.0, 400.0),
        button: 0,
        click_state: 1,
        flags: Flags::NONE,
        delta: (0.0, 0.0),
    });
    let key = SynthEvent::Key(KeyEvent {
        kind: EventType::KeyDown,
        keycode: 0,
        down: true,
        flags: Flags::COMMAND,
        unicode: None,
    });
    let text = SynthEvent::Key(KeyEvent {
        kind: EventType::KeyDown,
        keycode: 0,
        down: true,
        flags: Flags::NONE,
        unicode: UnicodeChunk::new("twenty utf16 units!!"),
    });
    let scroll = SynthEvent::Scroll(ScrollEvent { at: None, wheel_y: -120, wheel_x: 0, flags: Flags::NONE });
    let media = SynthEvent::Media(MediaEvent { key: 16, down: true });

    let mut g = c.benchmark_group("cgevent");
    g.bench_function("mouse", |b| b.iter(|| sink.construct(black_box(&mouse)).unwrap()));
    g.bench_function("key", |b| b.iter(|| sink.construct(black_box(&key)).unwrap()));
    g.bench_function("unicode_20", |b| b.iter(|| sink.construct(black_box(&text)).unwrap()));
    g.bench_function("scroll", |b| b.iter(|| sink.construct(black_box(&scroll)).unwrap()));
    g.bench_function("media", |b| b.iter(|| sink.construct(black_box(&media)).unwrap()));
    g.bench_function("cursor_position", |b| b.iter(|| sink.cursor_position().unwrap()));
    g.bench_function("layout_lookup", |b| b.iter(|| sink.layout_lookup(black_box('a'))));
    g.bench_function("layout_rebuild", |b| {
        b.iter(|| {
            sink.invalidate_layout_cache();
            sink.layout_lookup(black_box('a'))
        })
    });
    g.finish();
}

#[cfg(not(target_os = "macos"))]
fn construct(_c: &mut Criterion) {}

criterion_group!(benches, plan, construct);
criterion_main!(benches);
