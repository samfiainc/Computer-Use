//! One agent step — a click, then the screenshot the model will see — on a screen that reacts
//! 0, 30 or 120 ms after the mouse goes down (or never), settled by `Settle::ADAPTIVE` (cu-wait, the
//! default with the `wait` feature) and by `Settle::POLL` (the previous fixed-interval
//! default). Wall-clock time per step, plus whether the screenshot showed the reaction
//! (printed once per case before measuring: a fast settle that returns a stale screen is
//! not a win).
//!
//! `cargo bench -p cu-agent --bench settle`

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use criterion::{criterion_group, criterion_main, Criterion};
use cu_agent::{anthropic, Executor, ExecutorConfig, PngEncoder, Settle, ToolCall};
use cu_core::mock::MockComputer;
use cu_core::{
    Backend, CaptureOptions, DisplayId, DisplayInfo, Frame, InputDriver, Key, Modifiers, MouseButton, Point,
    Rect, Result, ScreenCapture,
};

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

fn click() -> ToolCall {
    ToolCall::Anthropic(
        serde_json::from_value::<anthropic::ToolUse>(serde_json::json!({"type": "tool_use", "id": "t",
            "name": "left_click", "toolset_name": "computer", "input": {"coordinate": [10, 10]}}))
        .unwrap(),
    )
}

fn settle(c: &mut Criterion) {
    let mut after = MockComputer::test_pattern(320, 200, BOUNDS);
    let mut data = after.data.to_vec();
    data[..320 * 4 * 40].fill(255);
    after = Frame::new(320, 200, 320 * 4, after.format, BOUNDS, data);
    let screen = Arc::new(Reacting {
        before: MockComputer::test_pattern(320, 200, BOUNDS),
        after,
        at: Mutex::new(None),
        delay: Mutex::new(None),
        showed_after: AtomicBool::new(false),
    });
    let mock = MockComputer::new();
    let input = Arc::new(Input { mock: mock.clone(), screen: screen.clone() });
    let backend = Backend { screen: screen.clone(), input, ..mock.backend() };
    let call = [click()];
    let mut group = c.benchmark_group("step_settle");
    group.sample_size(10).warm_up_time(Duration::from_millis(500)).measurement_time(Duration::from_secs(3));
    for (strategy, settle) in [("adaptive", Settle::ADAPTIVE), ("poll", Settle::POLL)] {
        let config = ExecutorConfig { settle, ..ExecutorConfig::default() };
        let mut exec = Executor::new(backend.clone(), config).with_encoder(Arc::new(PngEncoder { level: 1 }));
        for (label, delay) in [("0ms", Some(0)), ("30ms", Some(30)), ("120ms", Some(120)), ("never", None)] {
            let delay = delay.map(Duration::from_millis);
            let mut step = || {
                screen.arm(None);
                exec.observe().unwrap();
                screen.arm(delay);
                let started = Instant::now();
                let outputs = exec.execute_batch(&call);
                let effect = outputs[0].observation.as_ref().and_then(|o| o.effect);
                (started.elapsed(), screen.showed_after.load(Ordering::SeqCst), effect)
            };
            let runs: Vec<_> = (0..5).map(|_| step()).collect();
            let mut times: Vec<Duration> = runs.iter().map(|r| r.0).collect();
            times.sort();
            let fresh = runs.iter().filter(|r| r.1 == delay.is_some()).count();
            eprintln!(
                "step_settle/{strategy}/{label}: median {:.0} ms, screenshot showed the final screen {fresh}/5, effect {:?}",
                times[2].as_secs_f64() * 1e3,
                runs[2].2
            );
            group.bench_function(format!("{strategy}/{label}"), |b| {
                b.iter_custom(|iters| (0..iters).map(|_| step().0).sum())
            });
        }
    }
    group.finish();
}

criterion_group!(benches, settle);
criterion_main!(benches);
