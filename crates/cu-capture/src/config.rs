//! Capture configuration.

use std::time::Duration;

use cu_core::PixelFormat;

/// The colour space captured pixels are delivered in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorSpace {
    /// Convert to sRGB — what image encoders and vision models assume.
    #[default]
    Srgb,
    /// Keep each display's native colour space (no conversion on the capture path).
    Display,
}

/// When a stream copies frames out of the capture system's buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CopyMode {
    /// Copy every changed frame as it arrives. Captures are a pointer load; a busy screen costs
    /// one buffer copy per frame whether or not anybody captures.
    #[default]
    Eager,
    /// Keep the newest capture buffer retained and copy only when a capture asks for that
    /// frame (once per frame, however many captures share it). A stream nobody reads from
    /// costs nothing but one retained buffer; the first capture of each new frame pays the copy
    /// (about a millisecond for a Retina display), and
    /// [`ScreenCapturer::with_frame`](crate::ScreenCapturer::with_frame) reads the buffer in
    /// place without copying at all.
    OnDemand,
}

/// How a [`ScreenCapturer`](crate::ScreenCapturer) captures. Build one with
/// [`ScreenCapturer::builder`](crate::ScreenCapturer::builder) or start from `Default`.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureConfig {
    /// Keep a ScreenCaptureKit stream running per display so captures come from memory. When
    /// false every capture is a one-shot (tens of milliseconds) and nothing runs in between.
    pub streaming: bool,
    /// Upper bound on stream frames per second (1..=240). Higher means fresher frames and a
    /// shorter wait for `max_age_ms == 0`, at the cost of one buffer copy per changed frame.
    pub max_fps: u32,
    /// Frames ScreenCaptureKit may queue for the stream (3..=8).
    pub queue_depth: u32,
    /// Byte order of delivered frames. `Bgra8` is native; `Rgba8` swaps channels during the
    /// copy out of the capture buffer.
    pub pixel_format: PixelFormat,
    /// Leave this process's own windows out of display captures.
    pub exclude_own_windows: bool,
    pub color_space: ColorSpace,
    /// Stop a stream nobody has read from for this long; the next capture restarts it. `None`
    /// keeps streams running until the capturer is dropped.
    pub idle_stop: Option<Duration>,
    /// How long a `max_age_ms == 0` capture waits for the stream to deliver (or confirm) a frame
    /// shown after the call before falling back to a one-shot capture.
    pub fresh_wait: Duration,
    /// How long to wait for ScreenCaptureKit to start a stream, answer a content query or
    /// finish a one-shot capture.
    pub timeout: Duration,
    /// Streams kept alive at once (distinct display / size / cursor combinations); the least
    /// recently used one is stopped beyond this.
    pub max_streams: usize,
    /// When stream frames are copied, see [`CopyMode`].
    pub copy_mode: CopyMode,
    /// Serve window captures from a persistent per-window stream (which keeps delivering the
    /// window's own pixels while it is covered by other windows) instead of a one-shot per
    /// capture. Each captured window then holds one of [`max_streams`](Self::max_streams).
    pub window_streams: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            streaming: true,
            max_fps: 60,
            queue_depth: 3,
            pixel_format: PixelFormat::Bgra8,
            exclude_own_windows: false,
            color_space: ColorSpace::Srgb,
            idle_stop: Some(Duration::from_secs(60)),
            fresh_wait: Duration::from_millis(100),
            timeout: Duration::from_secs(3),
            max_streams: 4,
            copy_mode: CopyMode::Eager,
            window_streams: false,
        }
    }
}

impl CaptureConfig {
    /// The same configuration with every value forced into its supported range.
    pub fn normalized(mut self) -> Self {
        self.max_fps = self.max_fps.clamp(1, 240);
        self.queue_depth = self.queue_depth.clamp(3, 8);
        self.max_streams = self.max_streams.max(1);
        self.timeout = self.timeout.max(Duration::from_millis(50));
        self
    }

    /// The shortest time between two stream frames.
    pub fn frame_interval(&self) -> Duration {
        Duration::from_secs(1) / self.max_fps.clamp(1, 240)
    }
}

/// Fluent construction of a [`ScreenCapturer`](crate::ScreenCapturer).
#[derive(Debug, Clone, Default)]
pub struct ScreenCapturerBuilder {
    pub(crate) config: CaptureConfig,
}

impl ScreenCapturerBuilder {
    /// See [`CaptureConfig::streaming`].
    pub fn streaming(mut self, streaming: bool) -> Self {
        self.config.streaming = streaming;
        self
    }

    /// See [`CaptureConfig::max_fps`].
    pub fn max_fps(mut self, fps: u32) -> Self {
        self.config.max_fps = fps;
        self
    }

    /// See [`CaptureConfig::queue_depth`].
    pub fn queue_depth(mut self, depth: u32) -> Self {
        self.config.queue_depth = depth;
        self
    }

    /// See [`CaptureConfig::pixel_format`].
    pub fn pixel_format(mut self, format: PixelFormat) -> Self {
        self.config.pixel_format = format;
        self
    }

    /// See [`CaptureConfig::exclude_own_windows`].
    pub fn exclude_own_windows(mut self, exclude: bool) -> Self {
        self.config.exclude_own_windows = exclude;
        self
    }

    /// See [`CaptureConfig::color_space`].
    pub fn color_space(mut self, color_space: ColorSpace) -> Self {
        self.config.color_space = color_space;
        self
    }

    /// See [`CaptureConfig::idle_stop`].
    pub fn idle_stop(mut self, after: Option<Duration>) -> Self {
        self.config.idle_stop = after;
        self
    }

    /// See [`CaptureConfig::fresh_wait`].
    pub fn fresh_wait(mut self, wait: Duration) -> Self {
        self.config.fresh_wait = wait;
        self
    }

    /// See [`CaptureConfig::timeout`].
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.config.timeout = timeout;
        self
    }

    /// See [`CaptureConfig::max_streams`].
    pub fn max_streams(mut self, streams: usize) -> Self {
        self.config.max_streams = streams;
        self
    }

    /// See [`CaptureConfig::copy_mode`].
    pub fn copy_mode(mut self, mode: CopyMode) -> Self {
        self.config.copy_mode = mode;
        self
    }

    /// See [`CaptureConfig::window_streams`].
    pub fn window_streams(mut self, enabled: bool) -> Self {
        self.config.window_streams = enabled;
        self
    }

    /// Replace the whole configuration.
    pub fn config(mut self, config: CaptureConfig) -> Self {
        self.config = config;
        self
    }

    /// Create the capturer. Nothing is started and no permission is touched until the first
    /// capture.
    pub fn build(self) -> crate::ScreenCapturer {
        crate::ScreenCapturer::with_config(self.config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_clamps_out_of_range_values() {
        let config = CaptureConfig {
            max_fps: 0,
            queue_depth: 100,
            max_streams: 0,
            timeout: Duration::ZERO,
            ..CaptureConfig::default()
        }
        .normalized();
        assert_eq!((config.max_fps, config.queue_depth, config.max_streams), (1, 8, 1));
        assert_eq!(config.timeout, Duration::from_millis(50));
        assert_eq!(CaptureConfig::default().normalized(), CaptureConfig::default());
    }

    #[test]
    fn frame_interval_follows_the_rate_cap() {
        let at = |fps| CaptureConfig { max_fps: fps, ..CaptureConfig::default() }.frame_interval();
        assert_eq!(at(60), Duration::from_secs(1) / 60);
        assert_eq!(at(1), Duration::from_secs(1));
        assert_eq!(at(0), Duration::from_secs(1));
    }

    #[test]
    fn builder_sets_every_field() {
        let built = ScreenCapturerBuilder::default()
            .streaming(false)
            .max_fps(30)
            .queue_depth(5)
            .pixel_format(PixelFormat::Rgba8)
            .exclude_own_windows(true)
            .color_space(ColorSpace::Display)
            .idle_stop(None)
            .fresh_wait(Duration::from_millis(40))
            .timeout(Duration::from_secs(1))
            .max_streams(2)
            .copy_mode(CopyMode::OnDemand)
            .window_streams(true)
            .config;
        assert_eq!(
            built,
            CaptureConfig {
                streaming: false,
                max_fps: 30,
                queue_depth: 5,
                pixel_format: PixelFormat::Rgba8,
                exclude_own_windows: true,
                color_space: ColorSpace::Display,
                idle_stop: None,
                fresh_wait: Duration::from_millis(40),
                timeout: Duration::from_secs(1),
                max_streams: 2,
                copy_mode: CopyMode::OnDemand,
                window_streams: true,
            }
        );
    }
}
