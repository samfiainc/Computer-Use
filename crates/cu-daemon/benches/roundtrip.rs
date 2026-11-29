//! Round-trip latency through a real Unix socket to an in-process daemon.
//!
//! * `noop/*` — `ping`: pure protocol overhead (encode, two context switches, decode).
//! * `action/*` — a click against a backend whose input driver does nothing, so the figure is
//!   what the daemon adds on top of the real `CGEvent` cost.
//! * `frame_2560x1600/*` — a full Retina frame (16.4 MB) by every route: shared memory with
//!   and without a copy on either side, inline through the socket, and in-process for scale.
//!
//! Run with `cargo bench -p cu-daemon`.

#[cfg(unix)]
criterion::criterion_main!(unix::benches);

#[cfg(not(unix))]
fn main() {}

#[cfg(unix)]
mod unix {
    use std::hint::black_box;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use criterion::{criterion_group, Criterion, Throughput};
    use cu_core::mock::MockComputer;
    use cu_core::{
        Action, Backend, CaptureOptions, DisplayInfo, Frame, InputDriver, Key, Modifiers, MouseButton, Point,
        Result, ScreenCapture, TreeOptions,
    };
    use cu_daemon::codec::{decode, encode, Encoding};
    use cu_daemon::{
        Call, Client, ClientMessage, ClientOptions, RunningServer, Server, ServerConfig, Transport,
    };

    /// An input driver that accepts everything and does nothing.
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

    /// A capture backend that hands out pre-rendered 2560x1600 frames: either a new one on every
    /// call (so nothing downstream can skip work) or the same one (a warm capture cache).
    struct Frames {
        frames: Vec<Frame>,
        calls: AtomicU64,
        fresh: bool,
    }

    impl Frames {
        fn new(fresh: bool) -> Frames {
            let bounds = MockComputer::DISPLAY;
            // More distinct buffers than the ring has slots, so a "fresh" frame is never found
            // already sitting in shared memory.
            let frames = (0..if fresh { 6 } else { 1 })
                .map(|i| {
                    let mut f = MockComputer::test_pattern(2560, 1600, bounds);
                    f.sequence = i;
                    f
                })
                .collect();
            Frames { frames, calls: AtomicU64::new(0), fresh }
        }
    }

    impl ScreenCapture for Frames {
        fn displays(&self) -> Result<Vec<DisplayInfo>> {
            Ok(Vec::new())
        }

        fn capture(&self, _: &CaptureOptions) -> Result<Frame> {
            if !self.fresh {
                return Ok(self.frames[0].clone());
            }
            let n = self.calls.fetch_add(1, Ordering::Relaxed);
            let mut frame = self.frames[(n % self.frames.len() as u64) as usize].clone();
            frame.sequence = n + 1;
            Ok(frame)
        }
    }

    struct Rig {
        backend: Backend,
        client: Arc<Client>,
        json: Client,
        _server: RunningServer,
        dir: std::path::PathBuf,
    }

    impl Rig {
        fn new(tag: &str, screen: Arc<dyn ScreenCapture>) -> Rig {
            let dir = std::env::temp_dir().join(format!("cu-bench-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("d.sock");
            let mut backend = MockComputer::new().backend();
            backend.input = Arc::new(NullInput);
            backend.screen = screen;
            let server = Server::bind(backend.clone(), ServerConfig::at(&path)).unwrap().spawn();
            let client = Arc::new(Client::connect(&path).unwrap());
            let mut json = ClientOptions::unix(&path);
            json.encoding = Encoding::Json;
            Rig { backend, client, json: Client::with_options(json).unwrap(), _server: server, dir }
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn click() -> Call {
        Call::Click {
            at: Point::new(640.0, 400.0),
            button: MouseButton::Left,
            count: 1,
            modifiers: Modifiers::NONE,
        }
    }

    fn codec(c: &mut Criterion) {
        let mut group = c.benchmark_group("codec");
        let msg = ClientMessage::Request { id: 7, call: click() };
        let mut buf = Vec::with_capacity(256);
        for (name, encoding) in [("binary", Encoding::Binary), ("json", Encoding::Json)] {
            group.bench_function(format!("click_encode_decode/{name}"), |b| {
                b.iter(|| {
                    buf.clear();
                    encode(encoding, black_box(&msg), &mut buf);
                    decode::<ClientMessage>(encoding, &buf).unwrap()
                })
            });
        }
        group.finish();
    }

    fn calls(c: &mut Criterion) {
        let rig = Rig::new("calls", Arc::new(MockComputer::new()));
        let at = Point::new(640.0, 400.0);

        let mut group = c.benchmark_group("noop");
        group.bench_function("ping/binary", |b| b.iter(|| rig.client.call(Call::Ping).unwrap()));
        group.bench_function("ping/json", |b| b.iter(|| rig.json.call(Call::Ping).unwrap()));
        group.throughput(Throughput::Elements(100));
        group.bench_function("ping_x100_pipelined/binary", |b| {
            b.iter(|| rig.client.pipeline(vec![Call::Ping; 100]).unwrap())
        });
        group.finish();

        let mut group = c.benchmark_group("action");
        group.bench_function("click/in_process", |b| {
            b.iter(|| rig.backend.input.click(black_box(at), MouseButton::Left, 1, Modifiers::NONE).unwrap())
        });
        group.bench_function("click/binary", |b| {
            b.iter(|| rig.client.click(black_box(at), MouseButton::Left, 1, Modifiers::NONE).unwrap())
        });
        group.bench_function("click/json", |b| {
            b.iter(|| rig.json.click(black_box(at), MouseButton::Left, 1, Modifiers::NONE).unwrap())
        });
        let remote = rig.client.backend();
        group.bench_function("perform_click/binary", |b| {
            b.iter(|| remote.perform(black_box(&Action::click(at))).unwrap())
        });
        group.bench_function("act_and_observe_click_no_capture/binary", |b| {
            b.iter(|| {
                let step = cu_daemon::ActAndObserve {
                    capture: None,
                    ..cu_daemon::ActAndObserve::new(vec![Action::click(at)])
                };
                rig.client.act_and_observe(step).unwrap()
            })
        });
        group.throughput(Throughput::Elements(10));
        group.bench_function("batch_of_10_clicks/binary", |b| {
            b.iter(|| rig.client.batch(vec![Action::click(at); 10], true).unwrap())
        });
        group.finish();

        let mut group = c.benchmark_group("query");
        group.bench_function("cursor_position/binary", |b| b.iter(|| rig.client.cursor_position().unwrap()));
        group.bench_function("tree/binary", |b| {
            b.iter(|| cu_core::Accessibility::tree(&*rig.client, &TreeOptions::default()).unwrap())
        });
        group.bench_function("tree/json", |b| {
            b.iter(|| cu_core::Accessibility::tree(&rig.json, &TreeOptions::default()).unwrap())
        });
        group.finish();
    }

    fn frames(c: &mut Criterion) {
        let options = CaptureOptions::default();
        let mut group = c.benchmark_group("frame_2560x1600");
        group.sample_size(30).measurement_time(Duration::from_secs(4)).warm_up_time(Duration::from_secs(1));

        {
            // The same frame every time: the daemon finds it already in a slot, the client reads
            // it in place. This is the steady state between screen updates.
            let rig = Rig::new("cached", Arc::new(Frames::new(false)));
            group.bench_function("in_process", |b| b.iter(|| rig.backend.screen.capture(&options).unwrap()));
            group.bench_function("shm_view/unchanged_frame", |b| {
                b.iter(|| {
                    let view = rig.client.capture_view(&options).unwrap();
                    view.with_bytes(|bytes| black_box(bytes[bytes.len() / 2])).unwrap()
                })
            });
            group.bench_function("metadata_only", |b| {
                b.iter(|| rig.client.capture_with(&options, Transport::None).unwrap())
            });
        }
        {
            // A new frame every time: the daemon must copy it into the ring.
            let rig = Rig::new("fresh", Arc::new(Frames::new(true)));
            group.bench_function("shm_view/new_frame", |b| {
                b.iter(|| {
                    let view = rig.client.capture_view(&options).unwrap();
                    view.with_bytes(|bytes| black_box(bytes[bytes.len() / 2])).unwrap()
                })
            });
            // The same, plus the copy into an owned `cu_core::Frame` that the trait requires.
            group.bench_function("shm_to_owned_frame/new_frame", |b| {
                b.iter(|| rig.client.capture(&options).unwrap())
            });
            group.bench_function("inline/new_frame", |b| {
                b.iter(|| {
                    rig.client.capture_with(&options, Transport::Inline).unwrap().to_frame().unwrap().unwrap()
                })
            });
        }
        group.finish();
    }

    criterion_group!(benches, codec, calls, frames);
}
