//! One MCP step — `click` with `observe: "screenshot"` through the full protocol stack — on a
//! screen that reacts 0, 30 or 120 ms after the mouse goes down (or never). With the default
//! `wait` feature the settle runs on cu-wait; run with `--no-default-features` for the previous
//! local loop (40 ms grace, then reads 30 ms apart until two agree). Wall-clock time per
//! step, plus whether the returned screenshot showed the final screen and the reported effect
//! (printed once per case before measuring).
//!
//! `cargo bench -p cu-mcp --bench settle` and `cargo bench -p cu-mcp --bench settle --no-default-features`

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use criterion::{criterion_group, criterion_main, Criterion};
use cu_core::mock::MockComputer;
use cu_core::{
    Backend, CaptureOptions, DisplayId, DisplayInfo, Frame, InputDriver, Key, Modifiers, MouseButton, Point,
    Rect, Result, ScreenCapture,
};
use cu_mcp::{Config, Server};
use serde_json::{json, Value};

const BOUNDS: Rect = Rect::new(0.0, 0.0, 320.0, 200.0);

/// A screen that switches to `after` once the time set by `react` has come.
struct Reacting {
    before: Frame,
    after: Frame,
    at: Mutex<Option<Instant>>,
    delay: Mutex<Option<Duration>>,
    showed_after: AtomicBool,
}

impl Reacting {
    /// Show `before`, and switch `delay` after the next mouse press (never with `None`).
    fn arm(&self, delay: Option<Duration>) {
        *self.at.lock().unwrap() = None;
        *self.delay.lock().unwrap() = delay;
        self.showed_after.store(false, Ordering::SeqCst);
    }

    fn pressed(&self) {
        let delay = *self.delay.lock().unwrap();
        let mut at = self.at.lock().unwrap();
        if at.is_none() {
            *at = delay.map(|d| Instant::now() + d);
        }
    }
}

/// The mock's input driver, telling the screen when the mouse goes down.
struct Input {
    mock: MockComputer,
    screen: Arc<Reacting>,
}

impl InputDriver for Input {
    fn cursor_position(&self) -> Result<Point> {
        self.mock.cursor_position()
    }
    fn mouse_move(&self, to: Point) -> Result<()> {
        self.mock.mouse_move(to)
    }
    fn mouse_down(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> Result<()> {
        self.screen.pressed();
        self.mock.mouse_down(at, b, n, m)
    }
    fn mouse_up(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> Result<()> {
        self.mock.mouse_up(at, b, n, m)
    }
    fn mouse_drag_to(&self, to: Point, b: MouseButton) -> Result<()> {
        self.mock.mouse_drag_to(to, b)
    }
    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        self.mock.scroll(at, dx, dy)
    }
    fn key_down(&self, key: Key, m: Modifiers) -> Result<()> {
        self.mock.key_down(key, m)
    }
    fn key_up(&self, key: Key, m: Modifiers) -> Result<()> {
        self.mock.key_up(key, m)
    }
    fn type_text(&self, text: &str) -> Result<()> {
        self.mock.type_text(text)
    }
}

impl ScreenCapture for Reacting {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        Ok(vec![DisplayInfo { id: DisplayId(1), bounds: BOUNDS, scale: 1.0, is_main: true, name: None }])
    }

    fn capture(&self, _: &CaptureOptions) -> Result<Frame> {
        let changed = self.at.lock().unwrap().is_some_and(|at| Instant::now() >= at);
        self.showed_after.store(changed, Ordering::SeqCst);
        Ok(if changed { self.after.clone() } else { self.before.clone() })
    }
}

fn settle(c: &mut Criterion) {
    let mut data = MockComputer::test_pattern(320, 200, BOUNDS).data.to_vec();
    data[..320 * 4 * 40].fill(255);
    let screen = Arc::new(Reacting {
        before: MockComputer::test_pattern(320, 200, BOUNDS),
        after: Frame::new(320, 200, 320 * 4, cu_core::PixelFormat::Bgra8, BOUNDS, data),
        at: Mutex::new(None),
        delay: Mutex::new(None),
        showed_after: AtomicBool::new(false),
    });
    let mock = MockComputer::new();
    let input = Arc::new(Input { mock: mock.clone(), screen: screen.clone() });
    let backend = Backend { screen: screen.clone(), input, ..mock.backend() };
    let server = Server::new(backend, Config { log_level: None, max_dimension: 320, ..Config::default() });
    let conn = server.connection();
    let line = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "_meta": { "io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {} },
        "name": "click", "arguments": { "x": 10, "y": 10, "observe": "screenshot" } } })
    .to_string();
    let strategy = if cfg!(feature = "wait") { "cu-wait" } else { "local" };
    let mut group = c.benchmark_group("step_settle");
    group.sample_size(10).warm_up_time(Duration::from_millis(500)).measurement_time(Duration::from_secs(3));
    for (label, delay) in [("0ms", Some(0)), ("30ms", Some(30)), ("120ms", Some(120)), ("never", None)] {
        let delay = delay.map(Duration::from_millis);
        let step = || {
            screen.arm(delay);
            let started = Instant::now();
            let reply: Value = serde_json::from_str(&conn.handle_line(&line).unwrap()).unwrap();
            let elapsed = started.elapsed();
            let first = reply["result"]["content"][0]["text"].as_str().unwrap_or_default().to_string();
            (elapsed, screen.showed_after.load(Ordering::SeqCst), first)
        };
        let runs: Vec<_> = (0..5).map(|_| step()).collect();
        let mut times: Vec<Duration> = runs.iter().map(|r| r.0).collect();
        times.sort();
        let fresh = runs.iter().filter(|r| r.1 == delay.is_some()).count();
        eprintln!(
            "step_settle/{strategy}/{label}: median {:.0} ms, screenshot showed the final screen {fresh}/5, {:?}",
            times[2].as_secs_f64() * 1e3,
            runs[2].2
        );
        group.bench_function(format!("{strategy}/{label}"), |b| {
            b.iter_custom(|iters| (0..iters).map(|_| step().0).sum())
        });
    }
    group.finish();
}

criterion_group!(benches, settle);
criterion_main!(benches);
