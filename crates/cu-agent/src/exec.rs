//! Runs lowered tool calls against a [`Backend`] and produces observations.
//!
//! The provider modules add the `execute_*` entry points that parse a provider tool call, run
//! it here, and shape the result the way that provider expects.

use std::sync::Arc;
use std::time::{Duration, Instant};

use cu_core::{Action, Backend, CaptureOptions, CaptureTarget, DisplayId, Error, Frame, Key, Result};

use crate::image::{self, EncodedImage, ImageEncoder, PixelRect, PngEncoder, RgbImage};
use crate::keys::{modifiers_of, KeyOptions};
use crate::ops::{InputTuning, Op};
use crate::scale::{CoordMap, ImageSize, ScalePolicy};

/// How long to let the UI react after input before taking the screenshot the model will see.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Settle {
    /// Capture immediately.
    None,
    /// Sleep a fixed time.
    Fixed(Duration),
    /// Poll small captures until the screen stops changing.
    UntilStable {
        /// Time between polls.
        poll: Duration,
        /// Consecutive unchanged comparisons required.
        quiet_polls: u32,
        /// Give up waiting after this long and capture anyway.
        timeout: Duration,
        /// Fraction of sampled pixels allowed to differ and still count as unchanged (a
        /// blinking caret or a clock should not hold the agent up).
        threshold: f32,
    },
}

impl Default for Settle {
    fn default() -> Self {
        Settle::UntilStable {
            poll: Duration::from_millis(60),
            quiet_polls: 2,
            timeout: Duration::from_millis(2500),
            threshold: 0.002,
        }
    }
}

/// Executor settings. `Default` suits Anthropic's current models on the main display; use
/// the provider constructors for the others.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutorConfig {
    /// Image constraints of the model that will see the screenshots.
    pub policy: ScalePolicy,
    /// What to capture. Model coordinates are relative to this target.
    pub target: CaptureTarget,
    /// Draw the cursor into screenshots.
    pub show_cursor: bool,
    pub settle: Settle,
    /// Upper bound on any single model-requested wait or key hold.
    pub max_wait: Duration,
    /// Keep an in-memory thumbnail (this long edge) with each observation so an agent loop can
    /// later swap old screenshots for small ones without decoding PNGs.
    pub thumbnail_long_edge: Option<u32>,
    /// Attach a fresh screenshot to the last result of a turn that did not end with one
    /// (Anthropic: saves the model a round trip, as its docs suggest).
    pub screenshot_after_actions: bool,
    pub tuning: InputTuning,
    pub keys: KeyOptions,
}

impl Default for ExecutorConfig {
    fn default() -> Self {
        Self {
            policy: ScalePolicy::anthropic_high_res(),
            target: CaptureTarget::MainDisplay,
            show_cursor: true,
            settle: Settle::default(),
            max_wait: Duration::from_secs(30),
            thumbnail_long_edge: None,
            screenshot_after_actions: true,
            tuning: InputTuning::default(),
            keys: KeyOptions::default(),
        }
    }
}

impl ExecutorConfig {
    /// Defaults with a specific image policy.
    pub fn with_policy(policy: ScalePolicy) -> Self {
        Self { policy, ..Self::default() }
    }

    /// Drive a specific display instead of the main one.
    pub fn on_display(mut self, display: DisplayId) -> Self {
        self.target = CaptureTarget::Display(display);
        self
    }
}

/// A screenshot as sent to the model, with the mapping needed to interpret its answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    pub image: EncodedImage,
    pub map: CoordMap,
    /// Present when [`ExecutorConfig::thumbnail_long_edge`] is set.
    pub thumbnail: Option<Arc<RgbImage>>,
}

/// Something an [`Op`] produced for the model.
#[derive(Debug, Clone, PartialEq)]
pub enum Produced {
    Screenshot(Observation),
    Zoom(EncodedImage),
    /// Cursor position in model coordinates.
    Cursor {
        x: u32,
        y: u32,
    },
}

type Sleeper = Arc<dyn Fn(Duration) + Send + Sync>;

/// Executes tool calls against a backend. One executor drives one capture target; keep it for
/// the whole conversation so coordinates are interpreted against the screenshot the model saw.
#[derive(Clone)]
pub struct Executor {
    backend: Backend,
    pub(crate) config: ExecutorConfig,
    encoder: Arc<dyn ImageEncoder>,
    sleeper: Sleeper,
    map: Option<CoordMap>,
    /// Input has happened since the last settle.
    dirty: bool,
}

impl std::fmt::Debug for Executor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Executor")
            .field("config", &self.config)
            .field("map", &self.map)
            .finish_non_exhaustive()
    }
}

impl Executor {
    pub fn new(backend: Backend, config: ExecutorConfig) -> Self {
        Self {
            backend,
            config,
            encoder: Arc::new(PngEncoder::default()),
            sleeper: Arc::new(std::thread::sleep),
            map: None,
            dirty: false,
        }
    }

    /// Replace the built-in PNG encoder.
    pub fn with_encoder(mut self, encoder: Arc<dyn ImageEncoder>) -> Self {
        self.encoder = encoder;
        self
    }

    /// Replace `std::thread::sleep` (tests; cooperative runtimes).
    pub fn with_sleeper(mut self, sleeper: impl Fn(Duration) + Send + Sync + 'static) -> Self {
        self.sleeper = Arc::new(sleeper);
        self
    }

    pub fn backend(&self) -> &Backend {
        &self.backend
    }

    pub fn config(&self) -> &ExecutorConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut ExecutorConfig {
        &mut self.config
    }

    fn capture(&self, max_dimension: Option<u32>, show_cursor: bool) -> Result<Frame> {
        let frame = self.backend.screen.capture(&CaptureOptions {
            target: self.config.target,
            max_dimension,
            show_cursor,
            max_age_ms: 0,
        })?;
        if frame.width == 0 || frame.height == 0 || frame.bounds.is_empty() {
            return Err(Error::other("capture returned an empty frame"));
        }
        Ok(frame)
    }

    fn sent_size(&self, frame: &Frame) -> ImageSize {
        self.config.policy.target_for(ImageSize::new(frame.width, frame.height), frame.bounds)
    }

    /// The mapping for model pixel coordinates: that of the last screenshot, or — before any
    /// screenshot was taken — the one a screenshot taken now would have.
    pub fn coord_map(&mut self) -> Result<CoordMap> {
        if let Some(map) = self.map {
            return Ok(map);
        }
        let frame = self.capture(None, false)?;
        let map = CoordMap::pixels(frame.bounds, self.sent_size(&frame));
        self.map = Some(map);
        Ok(map)
    }

    /// The mapping for a normalized grid (Gemini) over the capture target.
    pub fn grid_map(&mut self, cells: u32) -> Result<CoordMap> {
        Ok(CoordMap::grid(self.coord_map()?.bounds, cells))
    }

    /// Wait per the settle strategy if input happened since the last wait.
    pub fn settle(&mut self) {
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        match self.config.settle {
            Settle::None => {}
            Settle::Fixed(d) => (self.sleeper)(d),
            Settle::UntilStable { poll, quiet_polls, timeout, threshold } => {
                let started = Instant::now();
                let mut waited = Duration::ZERO;
                let mut quiet = 0;
                let Ok(mut previous) = self.capture(Some(256), false) else { return };
                // `waited` counts requested sleeps so an injected no-op sleeper still terminates.
                while quiet < quiet_polls.max(1) && waited < timeout && started.elapsed() < timeout {
                    (self.sleeper)(poll);
                    waited += poll.max(Duration::from_millis(1));
                    let Ok(next) = self.capture(Some(256), false) else { return };
                    if image::changed_fraction(&previous, &next, 48) <= threshold {
                        quiet += 1;
                    } else {
                        quiet = 0;
                    }
                    previous = next;
                }
            }
        }
    }

    /// Settle if needed, then capture, resize and encode a screenshot. Updates the coordinate
    /// map used for subsequent calls.
    pub fn observe(&mut self) -> Result<Observation> {
        self.settle();
        let frame = self.capture(None, self.config.show_cursor)?;
        let size = self.sent_size(&frame);
        let rgb = image::downscale(&frame, size);
        let encoded = EncodedImage::encode(&rgb, self.encoder.as_ref())?;
        let map = CoordMap::pixels(frame.bounds, size);
        self.map = Some(map);
        let thumbnail = self.config.thumbnail_long_edge.filter(|edge| *edge > 0).map(|edge| {
            let long = size.width.max(size.height);
            if long <= edge {
                Arc::new(rgb.clone())
            } else {
                let scale = f64::from(edge) / f64::from(long);
                let t = ImageSize::new(
                    ((f64::from(size.width) * scale).round() as u32).max(1),
                    ((f64::from(size.height) * scale).round() as u32).max(1),
                );
                Arc::new(image::downscale_rgb(&rgb, t))
            }
        });
        Ok(Observation { image: encoded, map, thumbnail })
    }

    /// Capture `region` (global points) at up to native resolution, scaled to fit within the
    /// current screenshot size and the image policy.
    pub fn zoom(&mut self, region: cu_core::Rect) -> Result<EncodedImage> {
        self.settle();
        let limit = self.coord_map()?.space;
        let frame = self.capture(None, false)?;
        let region = region
            .intersection(&frame.bounds)
            .ok_or_else(|| Error::InvalidArgument("zoom region is outside the screen".into()))?;
        let (x0, y0) = frame.point_to_pixel(region.origin());
        let (x1, y1) = frame.point_to_pixel(cu_core::Point::new(region.right(), region.bottom()));
        let src = PixelRect {
            x: x0.floor().max(0.0) as u32,
            y: y0.floor().max(0.0) as u32,
            width: ((x1.ceil() - x0.floor()).max(1.0)) as u32,
            height: ((y1.ceil() - y0.floor()).max(1.0)) as u32,
        };
        // Never enlarge; shrink to fit inside the usual screenshot dimensions, keeping aspect.
        let scale = (f64::from(limit.width) / f64::from(src.width))
            .min(f64::from(limit.height) / f64::from(src.height))
            .min(1.0);
        let fitted = ImageSize::new(
            ((f64::from(src.width) * scale).round() as u32).max(1),
            ((f64::from(src.height) * scale).round() as u32).max(1),
        );
        let policy = ScalePolicy { cap_to_points: false, ..self.config.policy };
        let size = policy.fit(fitted.width, fitted.height);
        let rgb = image::resample(&frame, src, size);
        EncodedImage::encode(&rgb, self.encoder.as_ref())
    }

    fn held(&mut self, keys: &[Key], body: &[Op], out: &mut Vec<Produced>) -> Result<()> {
        let mut pressed: Vec<Key> = Vec::with_capacity(keys.len());
        let mut result = Ok(());
        for &key in keys {
            // Each event carries the modifiers already held, as a real keyboard would report.
            match self.backend.input.key_down(key, modifiers_of(&pressed)) {
                Ok(()) => pressed.push(key),
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        if result.is_ok() {
            self.dirty = true;
            result = self.run_into(body, out);
        }
        // Always release what went down, last pressed first.
        while let Some(key) = pressed.pop() {
            let released = self.backend.input.key_up(key, modifiers_of(&pressed));
            if result.is_ok() {
                result = released;
            }
        }
        result
    }

    fn run_into(&mut self, ops: &[Op], out: &mut Vec<Produced>) -> Result<()> {
        for op in ops {
            match op {
                Op::Act(Action::Wait { ms }) => {
                    (self.sleeper)(Duration::from_millis(u64::from(*ms)).min(self.config.max_wait))
                }
                Op::Act(action) => {
                    self.dirty = true;
                    self.backend.perform(action)?;
                }
                Op::Sleep(d) => (self.sleeper)((*d).min(self.config.max_wait)),
                Op::Held { keys, body } => self.held(keys, body, out)?,
                Op::Screenshot => out.push(Produced::Screenshot(self.observe()?)),
                Op::Zoom(region) => out.push(Produced::Zoom(self.zoom(*region)?)),
                Op::CursorPosition => {
                    let map = self.coord_map()?;
                    let (x, y) = map.to_model(self.backend.input.cursor_position()?);
                    out.push(Produced::Cursor { x, y });
                }
                Op::Open(target) => {
                    self.dirty = true;
                    self.backend.apps.open(target)?;
                }
                Op::Launch(app) => {
                    self.dirty = true;
                    self.backend.apps.launch(app)?;
                }
            }
        }
        Ok(())
    }

    /// Run ops in order, stopping at the first failure. Whatever was produced before a failure
    /// is discarded; held keys are always released.
    pub fn run(&mut self, ops: &[Op]) -> Result<Vec<Produced>> {
        let mut out = Vec::new();
        self.run_into(ops, &mut out)?;
        Ok(out)
    }

    /// Whether input has happened since the last settle (so the screen may still be changing).
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;
    use cu_core::mock::MockComputer;
    use std::sync::Mutex;

    /// An executor over a fresh mock with no real sleeping; returns the recorded sleeps too.
    pub fn mock_executor(config: ExecutorConfig) -> (MockComputer, Executor, Arc<Mutex<Vec<Duration>>>) {
        let mock = MockComputer::new();
        let sleeps = Arc::new(Mutex::new(Vec::new()));
        let log = sleeps.clone();
        let config =
            ExecutorConfig { tuning: InputTuning { drag_duration_ms: 0, ..config.tuning }, ..config };
        let exec = Executor::new(mock.backend(), config).with_sleeper(move |d| log.lock().unwrap().push(d));
        (mock, exec, sleeps)
    }

    pub fn fast_config() -> ExecutorConfig {
        ExecutorConfig { settle: Settle::None, ..ExecutorConfig::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;
    use crate::image::testutil::{base64_decode, decode_png};
    use crate::ops;
    use cu_core::mock::{InputEvent, MockComputer};
    use cu_core::{Modifiers, MouseButton, Point, Rect};

    #[test]
    fn observe_downscales_retina_and_maps_back() {
        let (_mock, mut exec, _) = mock_executor(fast_config());
        let obs = exec.observe().unwrap();
        // The mock is 1280x800 points at 2x; the model gets point-sized pixels.
        assert_eq!(obs.image.size, ImageSize::new(1280, 800));
        assert_eq!(obs.map, CoordMap::pixels(MockComputer::DISPLAY, ImageSize::new(1280, 800)));
        let png = decode_png(&base64_decode(&obs.image.base64));
        assert_eq!(png.size(), ImageSize::new(1280, 800));
        // Box-filtered 2x2 block of the gradient at model pixel (10, 20): b=x, g=y, r=x+y.
        assert_eq!(png.pixel(10, 20), [61, 41, 21]);
        assert!(obs.thumbnail.is_none());
        assert_eq!(obs.map.to_point(640.0, 400.0), Point::new(640.5, 400.5));
    }

    #[test]
    fn thumbnails_and_standard_tier() {
        let config = ExecutorConfig {
            thumbnail_long_edge: Some(320),
            policy: ScalePolicy { max_long_edge: 1000, ..ScalePolicy::anthropic_standard() },
            ..fast_config()
        };
        let (_mock, mut exec, _) = mock_executor(config);
        let obs = exec.observe().unwrap();
        assert_eq!(obs.image.size, ImageSize::new(980, 612));
        assert_eq!(obs.thumbnail.unwrap().size(), ImageSize::new(320, 200));
        // One model pixel is now 1280/980 points wide.
        let p = exec.coord_map().unwrap().to_point(979.0, 612.0);
        assert!(MockComputer::DISPLAY.contains(p) && p.x > 1278.0 && p.y > 798.0);
    }

    #[test]
    fn held_keys_are_released_even_on_failure() {
        let (mock, mut exec, sleeps) = mock_executor(fast_config());
        let ops = [Op::Held {
            keys: vec![Key::Control, Key::Shift],
            body: vec![
                Op::Sleep(Duration::from_secs(90)),
                ops::click(Some(Point::new(5.0, 6.0)), MouseButton::Left, 1, Modifiers::NONE),
            ],
        }];
        exec.run(&ops).unwrap();
        let events = mock.take_events();
        assert_eq!(events[0], InputEvent::KeyDown { key: Key::Control, modifiers: Modifiers::NONE });
        assert_eq!(events[1], InputEvent::KeyDown { key: Key::Shift, modifiers: Modifiers::CTRL });
        assert_eq!(
            events[events.len() - 2],
            InputEvent::KeyUp { key: Key::Shift, modifiers: Modifiers::CTRL }
        );
        assert_eq!(
            events[events.len() - 1],
            InputEvent::KeyUp { key: Key::Control, modifiers: Modifiers::NONE }
        );
        // The hold was capped at max_wait.
        assert_eq!(*sleeps.lock().unwrap(), [Duration::from_secs(30)]);

        // A failing body (stale element) still releases.
        let failing = [Op::Held {
            keys: vec![Key::Alt],
            body: vec![Op::Act(Action::Press { element: cu_core::ElementId::new("gone"), action: None })],
        }];
        assert!(matches!(exec.run(&failing), Err(Error::StaleElement(_))));
        assert_eq!(
            mock.take_events(),
            [
                InputEvent::KeyDown { key: Key::Alt, modifiers: Modifiers::NONE },
                InputEvent::KeyUp { key: Key::Alt, modifiers: Modifiers::NONE }
            ]
        );
    }

    #[test]
    fn cursor_zoom_open_and_launch() {
        let (mock, mut exec, _) = mock_executor(fast_config());
        let out = exec
            .run(&[
                Op::Act(Action::MouseMove { to: Point::new(100.5, 200.5) }),
                Op::CursorPosition,
                Op::Zoom(Rect::new(100.0, 100.0, 200.0, 100.0)),
                Op::Open("https://example.com".into()),
                Op::Launch("MockApp".into()),
            ])
            .unwrap();
        assert_eq!(out[0], Produced::Cursor { x: 100, y: 200 });
        // 200x100 points is 400x200 native pixels: returned at native resolution.
        let Produced::Zoom(zoom) = &out[1] else { panic!() };
        assert_eq!(zoom.size, ImageSize::new(400, 200));
        let png = decode_png(&base64_decode(&zoom.base64));
        assert_eq!(png.pixel(0, 0), [144, 200, 200]);
        assert_eq!(
            mock.events()[1..],
            [InputEvent::Open("https://example.com".into()), InputEvent::Launch("MockApp".into())]
        );
        assert!(matches!(exec.zoom(Rect::new(5000.0, 0.0, 10.0, 10.0)), Err(Error::InvalidArgument(_))));
        // A region larger than the screenshot is shrunk to fit inside it.
        assert_eq!(exec.zoom(MockComputer::DISPLAY).unwrap().size, ImageSize::new(1280, 800));
    }

    #[test]
    fn settle_strategies() {
        // Fixed: one sleep, only when something happened.
        let (_mock, mut exec, sleeps) = mock_executor(ExecutorConfig {
            settle: Settle::Fixed(Duration::from_millis(300)),
            ..fast_config()
        });
        exec.observe().unwrap();
        assert!(sleeps.lock().unwrap().is_empty());
        exec.run(&[Op::Act(Action::type_text("hi"))]).unwrap();
        assert!(exec.is_dirty());
        exec.observe().unwrap();
        exec.observe().unwrap();
        assert_eq!(*sleeps.lock().unwrap(), [Duration::from_millis(300)]);

        // UntilStable on a static screen: exactly `quiet_polls` polls.
        let stable = Settle::UntilStable {
            poll: Duration::from_millis(10),
            quiet_polls: 3,
            timeout: Duration::from_secs(5),
            threshold: 0.0,
        };
        let (_mock, mut exec, sleeps) = mock_executor(ExecutorConfig { settle: stable, ..fast_config() });
        exec.run(&[Op::Act(Action::type_text("hi"))]).unwrap();
        exec.settle();
        assert_eq!(sleeps.lock().unwrap().len(), 3);

        // A screen that keeps changing: polls until the timeout, then gives up.
        let (mock, exec, sleeps) = mock_executor(ExecutorConfig {
            settle: Settle::UntilStable {
                poll: Duration::from_millis(100),
                quiet_polls: 2,
                timeout: Duration::from_millis(450),
                threshold: 0.0,
            },
            ..fast_config()
        });
        let flip = std::sync::atomic::AtomicBool::new(false);
        let animating = mock.clone();
        let mut exec = exec.with_sleeper({
            let sleeps = sleeps.clone();
            move |d| {
                sleeps.lock().unwrap().push(d);
                let on = !flip.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
                let (w, h) = if on { (64, 64) } else { (64, 32) };
                animating.set_frame(MockComputer::test_pattern(w, h, MockComputer::DISPLAY));
            }
        });
        exec.run(&[Op::Act(Action::type_text("hi"))]).unwrap();
        exec.settle();
        assert_eq!(sleeps.lock().unwrap().len(), 5);
        assert!(!exec.is_dirty());
    }

    #[test]
    fn waits_go_through_the_sleeper_and_errors_propagate() {
        let (mock, mut exec, sleeps) = mock_executor(fast_config());
        exec.run(&[Op::Act(Action::Wait { ms: 1500 }), Op::Sleep(Duration::from_secs(2))]).unwrap();
        assert_eq!(*sleeps.lock().unwrap(), [Duration::from_millis(1500), Duration::from_secs(2)]);
        assert!(mock.events().is_empty());
        mock.set_frame(Frame::new(0, 0, 0, cu_core::PixelFormat::Bgra8, Rect::default(), Vec::new()));
        assert!(exec.observe().is_err());
        assert!(matches!(exec.run(&[Op::Launch("Nope".into())]), Err(Error::NotFound(_))));
    }
}
