//! Shared helpers for the integration tests.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cu_agent::{Executor, ExecutorConfig, ImageEncoder, InputTuning, PngEncoder, RgbImage, Settle};
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{Key, Modifiers, MouseButton, Point};
use serde_json::Value;

pub type Sleeps = Arc<Mutex<Vec<Duration>>>;

/// Load `tests/fixtures/<path>` as JSON.
pub fn fixture(path: &str) -> Value {
    let full = format!("{}/tests/fixtures/{path}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&full).unwrap_or_else(|e| panic!("{full}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{full}: {e}"))
}

/// The fixture cases of a file: `(case name, the block/item/step)`.
pub fn cases(path: &str, key: &str) -> Vec<(String, Value)> {
    fixture(path)
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            assert!(c["source"].as_str().unwrap().starts_with("https://"), "fixture without a source");
            (c["case"].as_str().unwrap().to_string(), c[key].clone())
        })
        .collect()
}

/// Config for event assertions: no settling, instant drags, no automatic screenshots, and
/// every screenshot sent as an image even when the (static) mock screen has not changed.
pub fn quiet_config() -> ExecutorConfig {
    ExecutorConfig {
        settle: Settle::None,
        screenshot_after_actions: false,
        skip_unchanged: false,
        tuning: InputTuning { drag_duration_ms: 0, ..InputTuning::default() },
        ..ExecutorConfig::default()
    }
}

/// Writes only the PNG signature and the image size. Building a real PNG of a full screenshot
/// dominates unoptimized test runs, and these tests are about tool-call handling, not pixels
/// (the encoder itself is tested in `image.rs` and through [`rig_retina`]).
pub struct HeaderOnlyEncoder;

impl ImageEncoder for HeaderOnlyEncoder {
    fn media_type(&self) -> &'static str {
        "image/png"
    }

    fn encode(&self, image: &RgbImage, out: &mut Vec<u8>) -> cu_core::Result<()> {
        out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        out.extend_from_slice(&image.width.to_be_bytes());
        out.extend_from_slice(&image.height.to_be_bytes());
        Ok(())
    }
}

/// A mock computer, an executor over it that never really sleeps, and the sleeps it asked for.
///
/// The mock's display is switched to 1x (1280x800 pixels for 1280x800 points) and images are
/// encoded by [`HeaderOnlyEncoder`], which keeps unoptimized test builds fast.
pub fn rig(config: ExecutorConfig) -> (MockComputer, Executor, Sleeps) {
    let mock = MockComputer::new();
    mock.set_frame(MockComputer::test_pattern(1280, 800, MockComputer::DISPLAY));
    let (executor, sleeps) = executor_on(&mock, config);
    (mock, executor, sleeps)
}

/// Like [`rig`], but with the mock's native 2x Retina frame and the real PNG encoder, for the
/// tests that are about scaling.
pub fn rig_retina(config: ExecutorConfig) -> (MockComputer, Executor, Sleeps) {
    let mock = MockComputer::new();
    let (executor, sleeps) = executor_on(&mock, config);
    (mock, executor.with_encoder(Arc::new(PngEncoder { level: 1 })), sleeps)
}

/// A fresh executor over an existing mock (building a mock paints a full Retina test pattern,
/// which is slow in unoptimized builds, so loops over many cases share one).
pub fn executor_on(mock: &MockComputer, config: ExecutorConfig) -> (Executor, Sleeps) {
    let sleeps: Sleeps = Arc::default();
    let log = sleeps.clone();
    let executor = Executor::new(mock.backend(), config)
        .with_encoder(Arc::new(HeaderOnlyEncoder))
        .with_sleeper(move |d| log.lock().unwrap().push(d));
    (executor, sleeps)
}

/// Put the mock back in its initial input state: cursor at [`CURSOR`], no recorded events.
pub fn reset(mock: &MockComputer) {
    use cu_core::InputDriver;
    mock.mouse_move(CURSOR).unwrap();
    mock.take_events();
}

/// The centre of model pixel (x, y) when the screenshot is sent at point size.
pub fn px(x: u32, y: u32) -> Point {
    Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5)
}

/// The mock's initial cursor position.
pub const CURSOR: Point = Point::new(640.0, 400.0);

pub fn click(at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Vec<InputEvent> {
    let mut events = vec![InputEvent::MouseMove(at)];
    for click_count in 1..=count {
        events.push(InputEvent::MouseDown { at, button, click_count, modifiers });
        events.push(InputEvent::MouseUp { at, button, click_count, modifiers });
    }
    events
}

pub fn key(key: Key, modifiers: Modifiers) -> Vec<InputEvent> {
    vec![InputEvent::KeyDown { key, modifiers }, InputEvent::KeyUp { key, modifiers }]
}

/// Events of a left-button drag through `points` with the default eight interpolated steps
/// per segment.
pub fn drag(points: &[Point]) -> Vec<InputEvent> {
    let (first, last) = (points[0], *points.last().unwrap());
    let none = Modifiers::NONE;
    let mut events = vec![
        InputEvent::MouseMove(first),
        InputEvent::MouseDown { at: first, button: MouseButton::Left, click_count: 1, modifiers: none },
    ];
    for pair in points.windows(2) {
        for i in 1..=8 {
            events.push(InputEvent::MouseDrag {
                to: pair[0].lerp(pair[1], f64::from(i) / 9.0),
                button: MouseButton::Left,
            });
        }
        events.push(InputEvent::MouseDrag { to: pair[1], button: MouseButton::Left });
    }
    events.push(InputEvent::MouseUp { at: last, button: MouseButton::Left, click_count: 1, modifiers: none });
    events
}

pub fn held(keys: &[Key], inner: Vec<InputEvent>) -> Vec<InputEvent> {
    let mods = |held: &[Key]| {
        let mut m = Modifiers::NONE;
        for k in held {
            match k {
                Key::Command => m.cmd = true,
                Key::Shift => m.shift = true,
                Key::Alt => m.alt = true,
                Key::Control => m.ctrl = true,
                _ => {}
            }
        }
        m
    };
    let mut events = Vec::new();
    for (i, k) in keys.iter().enumerate() {
        events.push(InputEvent::KeyDown { key: *k, modifiers: mods(&keys[..i]) });
    }
    events.extend(inner);
    for (i, k) in keys.iter().enumerate().rev() {
        events.push(InputEvent::KeyUp { key: *k, modifiers: mods(&keys[..i]) });
    }
    events
}

pub fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}
