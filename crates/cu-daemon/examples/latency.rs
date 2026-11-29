//! Prints round-trip latency percentiles for the daemon's hot paths, against an in-process
//! daemon with a do-nothing input driver. Criterion (`cargo bench -p cu-daemon`) gives means
//! with confidence intervals; this gives the distribution, which is what matters on a busy
//! machine.
//!
//! ```sh
//! cargo run --release -p cu-daemon --example latency
//! ```

#[cfg(unix)]
fn main() -> cu_core::Result<()> {
    unix::main()
}

#[cfg(not(unix))]
fn main() {}

#[cfg(unix)]
mod unix {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use cu_core::mock::MockComputer;
    use cu_core::{
        Action, CaptureOptions, DisplayInfo, Frame, InputDriver, Key, Modifiers, MouseButton, Point, Result,
        ScreenCapture,
    };
    use cu_daemon::{
        ActAndObserve, Call, Client, ClientOptions, Encoding, NonBlockingClient, Server, ServerConfig,
        Transport,
    };

    struct NullInput;

    impl InputDriver for NullInput {
        fn cursor_position(&self) -> Result<Point> {
            Ok(Point::ZERO)
        }
        fn mouse_move(&self, _: Point) -> Result<()> {
            Ok(())
        }
        fn mouse_down(&self, _: Point, _: MouseButton, _: u8, _: Modifiers) -> Result<()> {
            Ok(())
        }
        fn mouse_up(&self, _: Point, _: MouseButton, _: u8, _: Modifiers) -> Result<()> {
            Ok(())
        }
        fn mouse_drag_to(&self, _: Point, _: MouseButton) -> Result<()> {
            Ok(())
        }
        fn scroll(&self, _: Option<Point>, _: f64, _: f64) -> Result<()> {
            Ok(())
        }
        fn key_down(&self, _: Key, _: Modifiers) -> Result<()> {
            Ok(())
        }
        fn key_up(&self, _: Key, _: Modifiers) -> Result<()> {
            Ok(())
        }
        fn type_text(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    /// Hands out a different pre-rendered 2560x1600 frame on every call.
    struct Fresh {
        frames: Vec<Frame>,
        calls: AtomicU64,
    }

    impl ScreenCapture for Fresh {
        fn displays(&self) -> Result<Vec<DisplayInfo>> {
            Ok(Vec::new())
        }
        fn capture(&self, options: &CaptureOptions) -> Result<Frame> {
            // `max_age_ms` doubles as the switch between "new frame" and "unchanged frame".
            if options.max_age_ms > 0 {
                return Ok(self.frames[0].clone());
            }
            let n = self.calls.fetch_add(1, Ordering::Relaxed);
            let mut frame = self.frames[1 + (n % (self.frames.len() as u64 - 1)) as usize].clone();
            frame.sequence = n + 1000;
            Ok(frame)
        }
    }

    fn measure(name: &str, iterations: usize, mut f: impl FnMut()) {
        for _ in 0..iterations / 10 + 1 {
            f();
        }
        let mut samples: Vec<Duration> = (0..iterations)
            .map(|_| {
                let started = Instant::now();
                f();
                started.elapsed()
            })
            .collect();
        samples.sort_unstable();
        let at = |q: f64| samples[((samples.len() - 1) as f64 * q) as usize].as_secs_f64() * 1e6;
        println!(
            "{name:<44} min {:>9.2}  p50 {:>9.2}  p90 {:>9.2}  p99 {:>9.2}  µs",
            at(0.0),
            at(0.5),
            at(0.9),
            at(0.99)
        );
    }

    pub(super) fn main() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("cu-latency-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("d.sock");
        let mut backend = MockComputer::new().backend();
        backend.input = Arc::new(NullInput);
        backend.screen = Arc::new(Fresh {
            frames: (0..7).map(|_| MockComputer::test_pattern(2560, 1600, MockComputer::DISPLAY)).collect(),
            calls: AtomicU64::new(0),
        });
        let direct = backend.clone();
        let server = Server::bind(backend, ServerConfig::at(&path))?.spawn();

        let client = Client::connect(&path)?;
        let with = |configure: &dyn Fn(&mut ClientOptions)| {
            let mut options = ClientOptions::unix(&path);
            configure(&mut options);
            Client::with_options(options)
        };
        let json = with(&|o| o.encoding = Encoding::Json)?;
        let at = Point::new(640.0, 400.0);
        let fresh = CaptureOptions::default();
        let unchanged = CaptureOptions { max_age_ms: 16, ..CaptureOptions::default() };

        println!("round trips over a Unix socket to an in-process daemon (microseconds)\n");
        measure("ping, binary", 20_000, || drop(client.call(Call::Ping)));
        measure("ping, JSON", 20_000, || drop(json.call(Call::Ping)));
        measure("click, in process (no daemon)", 20_000, || {
            drop(direct.input.click(at, MouseButton::Left, 1, Modifiers::NONE))
        });
        measure("click, binary", 20_000, || drop(client.click(at, MouseButton::Left, 1, Modifiers::NONE)));
        measure("click, JSON", 20_000, || drop(json.click(at, MouseButton::Left, 1, Modifiers::NONE)));
        measure("100 pings pipelined (total)", 500, || drop(client.pipeline(vec![Call::Ping; 100])));
        measure("batch of 10 clicks (total)", 5_000, || {
            drop(client.batch(vec![Action::click(at); 10], true))
        });
        println!("    (divide the two rows above by 100 and 10 for the per-call cost)\n");

        println!("one agent step: click, then look (shared memory, unchanged frame)");
        measure("batch + capture_view (2 round trips)", 5_000, || {
            drop(client.batch(vec![Action::click(at)], true));
            drop(client.capture_view(&unchanged));
        });
        measure("act_and_observe (1 round trip)", 5_000, || {
            let step =
                ActAndObserve { capture: Some(unchanged), ..ActAndObserve::new(vec![Action::click(at)]) };
            drop(client.act_and_observe(step));
        });
        let mut nonblocking = NonBlockingClient::connect(&ClientOptions::unix(&path))?;
        measure("ping, non-blocking client (submit + poll)", 20_000, || {
            drop(nonblocking.call(Call::Ping, Duration::from_secs(5)));
        });
        println!();

        println!("2560x1600 BGRA frame, 16.4 MB");
        measure("in process (Arc clone)", 2_000, || drop(direct.screen.capture(&fresh)));
        measure("shm view, unchanged frame (pointer read)", 5_000, || {
            let view = client.capture_view(&unchanged).unwrap();
            assert!(view.with_bytes(|b| b[b.len() / 2]).is_some());
        });
        measure("metadata only", 5_000, || drop(client.capture_with(&unchanged, Transport::None)));
        measure("shm view, new frame (daemon copies once)", 300, || {
            let view = client.capture_view(&fresh).unwrap();
            assert!(view.with_bytes(|b| b[b.len() / 2]).is_some());
        });
        measure("shm + copy into an owned Frame, new frame", 300, || drop(client.capture(&fresh)));
        measure("inline through the socket, new frame", 300, || {
            drop(client.capture_with(&fresh, Transport::Inline).unwrap().to_frame())
        });

        server.stop()?;
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}
