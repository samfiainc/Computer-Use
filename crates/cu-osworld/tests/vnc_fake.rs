//! The VNC client, screen and input driver against an in-process RFB server.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cu_core::{
    CaptureOptions, CaptureTarget, InputDriver, Key, KeyChord, Modifiers, MouseButton, Point, Rect,
    ScreenCapture,
};
use cu_osworld::vnc::{VncClient, VncInput, VncScreen};
use cu_osworld::Guest;

/// What the fake server has been sent, besides setup and update requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    Key(u32, bool),
    Pointer(u8, u16, u16),
}

#[derive(Default)]
struct World {
    width: u16,
    height: u16,
    /// `B G R x` with a junk fourth byte, as a real server may send.
    pixels: Vec<u8>,
    dirty: Vec<(u16, u16, u16, u16)>,
    resized: bool,
    /// An incremental request is waiting for something to change.
    pending: bool,
    stream: Option<TcpStream>,
    inputs: Vec<Input>,
    kicks: usize,
    connections: usize,
}

impl World {
    fn rect_bytes(&self, (x, y, w, h): (u16, u16, u16, u16)) -> Vec<u8> {
        let mut out = Vec::new();
        for v in [x, y, w, h] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out.extend_from_slice(&0i32.to_be_bytes());
        for row in y..y + h {
            let start = (row as usize * self.width as usize + x as usize) * 4;
            out.extend_from_slice(&self.pixels[start..start + w as usize * 4]);
        }
        out
    }

    fn send_update(&mut self, rects: &[(u16, u16, u16, u16)]) {
        let mut message = vec![0u8, 0];
        message.extend_from_slice(&(rects.len() as u16 + u16::from(self.resized)).to_be_bytes());
        if std::mem::take(&mut self.resized) {
            message.extend_from_slice(&[0, 0, 0, 0]);
            message.extend_from_slice(&self.width.to_be_bytes());
            message.extend_from_slice(&self.height.to_be_bytes());
            message.extend_from_slice(&(-223i32).to_be_bytes());
        }
        for rect in rects {
            message.extend_from_slice(&self.rect_bytes(*rect));
        }
        if let Some(stream) = self.stream.as_mut() {
            let _ = stream.write_all(&message);
        }
    }

    fn flush(&mut self) {
        if self.pending && (!self.dirty.is_empty() || self.resized) {
            self.pending = false;
            let rects = std::mem::take(&mut self.dirty);
            self.send_update(&rects);
        }
    }
}

#[derive(Clone)]
struct FakeServer {
    world: Arc<Mutex<World>>,
    addr: String,
}

fn read_exact(stream: &mut TcpStream, n: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

fn serve(world: &Arc<Mutex<World>>, mut stream: TcpStream) -> std::io::Result<()> {
    stream.write_all(b"RFB 003.008\n")?;
    read_exact(&mut stream, 12)?;
    stream.write_all(&[1, 1])?;
    read_exact(&mut stream, 1)?;
    stream.write_all(&[0, 0, 0, 0])?;
    read_exact(&mut stream, 1)?;
    {
        let mut w = world.lock().unwrap();
        let mut init = Vec::new();
        init.extend_from_slice(&w.width.to_be_bytes());
        init.extend_from_slice(&w.height.to_be_bytes());
        init.extend_from_slice(&[0; 16]);
        init.extend_from_slice(&11u32.to_be_bytes());
        init.extend_from_slice(b"QEMU (fake)");
        stream.write_all(&init)?;
        w.stream = Some(stream.try_clone()?);
        w.pending = false;
        w.dirty.clear();
        w.resized = false;
        w.connections += 1;
    }
    loop {
        let kind = read_exact(&mut stream, 1)?[0];
        match kind {
            0 => drop(read_exact(&mut stream, 19)?),
            2 => {
                let head = read_exact(&mut stream, 3)?;
                let count = u16::from_be_bytes([head[1], head[2]]) as usize;
                read_exact(&mut stream, count * 4)?;
            }
            3 => {
                let b = read_exact(&mut stream, 9)?;
                let word = |i: usize| u16::from_be_bytes([b[i], b[i + 1]]);
                let mut w = world.lock().unwrap();
                if b[0] == 0 {
                    // Non-incremental: answer at once with the area asked for and all damage.
                    let (width, height) = (w.width, w.height);
                    let (x, y) = (word(1).min(width - 1), word(3).min(height - 1));
                    let area = (x, y, word(5).min(width - x), word(7).min(height - y));
                    let mut rects = std::mem::take(&mut w.dirty);
                    rects.push(area);
                    w.pending = false;
                    w.send_update(&rects);
                } else {
                    w.pending = true;
                    w.flush();
                }
            }
            4 => {
                let b = read_exact(&mut stream, 7)?;
                let keysym = u32::from_be_bytes([b[3], b[4], b[5], b[6]]);
                world.lock().unwrap().inputs.push(Input::Key(keysym, b[0] != 0));
            }
            5 => {
                let b = read_exact(&mut stream, 5)?;
                let (x, y) = (u16::from_be_bytes([b[1], b[2]]), u16::from_be_bytes([b[3], b[4]]));
                world.lock().unwrap().inputs.push(Input::Pointer(b[0], x, y));
            }
            255 => {
                assert_eq!(
                    read_exact(&mut stream, 11)?,
                    [0; 11],
                    "only the key-code-0 release kick is expected"
                );
                world.lock().unwrap().kicks += 1;
            }
            other => panic!("fake server got client message {other}"),
        }
    }
}

impl FakeServer {
    fn start(width: u16, height: u16) -> FakeServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let mut pixels = Vec::new();
        for y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&[x as u8, y as u8, 7, 0]);
            }
        }
        let world = Arc::new(Mutex::new(World { width, height, pixels, ..World::default() }));
        let shared = world.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let world = shared.clone();
                std::thread::spawn(move || {
                    let _ = serve(&world, stream);
                });
            }
        });
        FakeServer { world, addr }
    }

    fn client(&self) -> Arc<VncClient> {
        VncClient::connect(&self.addr, Duration::from_secs(5)).unwrap()
    }

    /// Fill a rectangle with one colour and report it as damage.
    fn paint(&self, x: u16, y: u16, w: u16, h: u16, bgr: [u8; 3]) {
        let mut world = self.world.lock().unwrap();
        for row in y..y + h {
            for col in x..x + w {
                let i = (row as usize * world.width as usize + col as usize) * 4;
                world.pixels[i..i + 4].copy_from_slice(&[bgr[0], bgr[1], bgr[2], 0x55]);
            }
        }
        world.dirty.push((x, y, w, h));
        world.flush();
    }

    /// Report a rectangle as damage without changing it.
    fn resend(&self, x: u16, y: u16, w: u16, h: u16) {
        let mut world = self.world.lock().unwrap();
        world.dirty.push((x, y, w, h));
        world.flush();
    }

    fn resize(&self, width: u16, height: u16) {
        let mut world = self.world.lock().unwrap();
        world.width = width;
        world.height = height;
        world.pixels = vec![9; width as usize * height as usize * 4];
        world.dirty.clear();
        world.resized = true;
        world.flush();
    }

    fn drop_connection(&self) {
        if let Some(stream) = self.world.lock().unwrap().stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn inputs(&self) -> Vec<Input> {
        std::mem::take(&mut self.world.lock().unwrap().inputs)
    }

    /// Inputs once the server has read `count` of them.
    fn inputs_after(&self, count: usize) -> Vec<Input> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.world.lock().unwrap().inputs.len() < count && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        self.inputs()
    }
}

const ZERO: Duration = Duration::ZERO;

#[test]
fn first_frame_and_identical_captures_share_a_sequence() {
    let server = FakeServer::start(64, 40);
    let vnc = server.client();
    assert_eq!(vnc.size(), Some((64, 40)));
    let a = vnc.frame(ZERO).unwrap();
    assert_eq!((a.width, a.height, a.sequence), (64, 40, 1));
    assert_eq!(a.bounds, Rect::new(0.0, 0.0, 64.0, 40.0));
    // Stored B G R: (x, y, 7); alpha is forced opaque whatever the server sent.
    assert_eq!(a.rgba(10, 3), [7, 3, 10, 255]);
    let b = vnc.frame(ZERO).unwrap();
    assert_eq!(b.sequence, a.sequence);
    assert!(Arc::ptr_eq(&a.data, &b.data), "an unchanged screen is not copied again");
    assert_eq!(vnc.connections(), 1);
}

#[test]
fn damage_is_exact_and_only_real_changes_count() {
    let server = FakeServer::start(64, 40);
    let vnc = server.client();
    let before = vnc.frame(ZERO).unwrap();

    // The damaged rectangle is larger than what actually differs inside it.
    {
        let mut world = server.world.lock().unwrap();
        for (x, y) in [(20u16, 10u16), (25, 12)] {
            let i = (y as usize * 64 + x as usize) * 4;
            world.pixels[i..i + 3].copy_from_slice(&[200, 100, 50]);
        }
        world.dirty.push((16, 8, 32, 8));
        world.flush();
    }
    let change = vnc.wait_change(before.sequence, Duration::from_secs(5)).expect("the change arrives");
    assert_eq!(change.sequence, before.sequence + 1);
    assert_eq!(change.rect, Some(Rect::new(20.0, 10.0, 6.0, 3.0)));
    assert_eq!(vnc.damage_since(before.sequence), Some(Rect::new(20.0, 10.0, 6.0, 3.0)));
    assert_eq!(vnc.damage_since(change.sequence), None);
    let after = vnc.frame(ZERO).unwrap();
    assert_eq!(after.rgba(20, 10), [50, 100, 200, 255]);
    assert_eq!(before.rgba(20, 10), [7, 10, 20, 255], "an earlier frame is immutable");

    // The same pixels again: no new sequence, and the frame is still the same buffer.
    server.resend(0, 0, 64, 40);
    assert_eq!(vnc.wait_change(after.sequence, Duration::from_millis(150)), None);
    let again = vnc.frame(ZERO).unwrap();
    assert_eq!(again.sequence, after.sequence);
    assert!(Arc::ptr_eq(&again.data, &after.data));

    // Two changes: damage since the first frame is their union.
    server.paint(0, 0, 2, 2, [1, 1, 1]);
    vnc.wait_change(after.sequence, Duration::from_secs(5)).unwrap();
    assert_eq!(vnc.damage_since(before.sequence), Some(Rect::new(0.0, 0.0, 26.0, 13.0)));
    assert_eq!(vnc.damage().rect, Some(Rect::new(0.0, 0.0, 2.0, 2.0)));
    assert!(vnc.damage().age.unwrap() < Duration::from_secs(5));
}

#[test]
fn sparse_full_width_update_preserves_unchanged_pixels() {
    let server = FakeServer::start(64, 40);
    let vnc = server.client();
    let before = vnc.frame(ZERO).unwrap();

    {
        let mut world = server.world.lock().unwrap();
        for y in 0..world.height {
            let x = 32usize;
            let i = (y as usize * world.width as usize + x) * 4;
            world.pixels[i..i + 3].copy_from_slice(&[200, y as u8, 50]);
        }
        let (width, height) = (world.width, world.height);
        world.dirty.push((0, 0, width, height));
        world.flush();
    }

    let change = vnc.wait_change(before.sequence, Duration::from_secs(5)).unwrap();
    assert_eq!(change.rect, Some(Rect::new(32.0, 0.0, 1.0, 40.0)));
    let after = vnc.frame(ZERO).unwrap();
    assert_eq!(after.rgba(32, 17), [50, 17, 200, 255]);
    assert_eq!(after.rgba(31, 17), before.rgba(31, 17));
    assert_eq!(after.rgba(33, 17), before.rgba(33, 17));
    assert_eq!(before.rgba(32, 17), [7, 17, 32, 255]);
}

#[test]
fn wait_stable_returns_after_the_last_change() {
    let server = FakeServer::start(64, 40);
    let vnc = server.client();
    let start = vnc.sequence();

    // Nothing happening: stable after the quiet period, well before the limit.
    let idle = vnc.wait_stable(Duration::from_millis(60), Duration::from_secs(5));
    assert!(idle.stable && idle.changes == 0 && idle.damage.is_none(), "{idle:?}");
    assert!(idle.waited >= Duration::from_millis(60) && idle.waited < Duration::from_secs(2), "{idle:?}");
    assert!(server.world.lock().unwrap().kicks > 0, "a QEMU server gets refresh kicks while waiting");

    // Three changes 40 ms apart, then nothing. The quiet period is far longer than the gaps:
    // hosted CI runners have been seen to stall a thread for over 100 ms, and a stalled painter
    // would otherwise look like a screen that has settled.
    let painter = server.clone();
    let thread = std::thread::spawn(move || {
        for i in 0..3u8 {
            std::thread::sleep(Duration::from_millis(40));
            painter.paint(u16::from(i) * 4, 0, 4, 4, [i + 100, 0, 0]);
        }
    });
    let settled = vnc.wait_stable(Duration::from_millis(400), Duration::from_secs(5));
    thread.join().unwrap();
    assert!(settled.stable, "{settled:?}");
    assert_eq!(settled.changes, 3);
    assert_eq!(settled.sequence, start + 3);
    assert_eq!(settled.damage, Some(Rect::new(0.0, 0.0, 12.0, 4.0)));
    assert!(settled.waited >= Duration::from_millis(240), "{settled:?}");

    // A screen that never rests runs into the limit.
    let painter = server.clone();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    let thread = std::thread::spawn(move || {
        let mut i = 0u8;
        while !flag.load(std::sync::atomic::Ordering::Relaxed) {
            i = i.wrapping_add(1);
            painter.paint(30, 30, 2, 2, [i, i, i]);
            std::thread::sleep(Duration::from_millis(15));
        }
    });
    // (A quiet period well above the 15 ms paint interval, for the same reason as above.)
    let busy = vnc.wait_stable(Duration::from_millis(250), Duration::from_millis(600));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    thread.join().unwrap();
    assert!(!busy.stable && busy.changes > 0, "{busy:?}");
    assert!(busy.waited >= Duration::from_millis(600) && busy.waited < Duration::from_secs(3));
}

#[test]
fn reconnects_and_keeps_the_sequence_of_an_unchanged_screen() {
    let server = FakeServer::start(64, 40);
    let vnc = server.client();
    let first = vnc.frame(ZERO).unwrap();

    server.drop_connection();
    let deadline = Instant::now() + Duration::from_secs(10);
    while vnc.connections() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(vnc.connections(), 2);
    let same = vnc.frame(ZERO).unwrap();
    assert_eq!(same.sequence, first.sequence, "the same picture after a reconnect is the same frame");

    // The screen changes while the connection is down: seen after the reconnect.
    server.drop_connection();
    server.paint(5, 5, 3, 3, [9, 9, 9]);
    let changed = vnc.wait_change(first.sequence, Duration::from_secs(10)).expect("change after reconnect");
    assert_eq!(changed.rect, Some(Rect::new(5.0, 5.0, 3.0, 3.0)));
    assert_eq!(vnc.frame(ZERO).unwrap().rgba(6, 6), [9, 9, 9, 255]);
    assert!(vnc.connections() >= 3);
}

#[test]
fn follows_a_resize() {
    let server = FakeServer::start(64, 40);
    let vnc = server.client();
    let before = vnc.sequence();
    server.resize(32, 16);
    let deadline = Instant::now() + Duration::from_secs(5);
    while vnc.size() != Some((32, 16)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let frame = vnc.frame(ZERO).unwrap();
    assert_eq!((frame.width, frame.height), (32, 16));
    assert_eq!(frame.rgba(31, 15), [9, 9, 9, 255]);
    assert!(frame.sequence > before);
    assert_eq!(frame.data.len(), 32 * 16 * 4);
}

#[test]
fn an_unreachable_server_is_an_error_not_a_hang() {
    // A listener that is closed again: the port refuses connections.
    let addr = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
    let started = Instant::now();
    let error = VncClient::connect(&addr, Duration::from_millis(600)).unwrap_err();
    assert!(error.to_string().contains(&addr), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

fn screen_and_input(server: &FakeServer) -> (VncScreen, VncInput, Arc<VncClient>) {
    let vnc = server.client();
    // Nothing listens here: any fallback to the HTTP driver fails instead of doing something.
    let guest = Arc::new(Guest::new("http://127.0.0.1:1"));
    (VncScreen::new(vnc.clone(), guest.clone()), VncInput::new(vnc.clone(), guest), vnc)
}

#[test]
fn screen_capture_targets_keep_the_sequence() {
    let server = FakeServer::start(64, 40);
    let (screen, _input, vnc) = screen_and_input(&server);
    let displays = screen.displays().unwrap();
    assert_eq!(displays[0].bounds, Rect::new(0.0, 0.0, 64.0, 40.0));

    let full = screen.capture(&CaptureOptions::default()).unwrap();
    assert_eq!(full.sequence, vnc.sequence());
    let region = CaptureOptions::target(CaptureTarget::Region(Rect::new(8.0, 4.0, 16.0, 10.0)));
    let crop = screen.capture(&region).unwrap();
    assert_eq!((crop.width, crop.height, crop.sequence), (16, 10, full.sequence));
    assert_eq!(crop.bounds, Rect::new(8.0, 4.0, 16.0, 10.0));
    assert_eq!(crop.rgba(0, 0), [7, 4, 8, 255]);
    let crop_again = screen.capture(&region).unwrap();
    assert!(Arc::ptr_eq(&crop.data, &crop_again.data), "the crop of an unchanged screen is cached");

    let small = screen.capture(&CaptureOptions { max_dimension: Some(32), ..Default::default() }).unwrap();
    assert_eq!((small.width, small.height, small.sequence), (32, 20, full.sequence));
    assert_eq!(small.bounds, full.bounds);

    server.paint(8, 4, 1, 1, [1, 2, 3]);
    vnc.wait_change(full.sequence, Duration::from_secs(5)).unwrap();
    let crop = screen.capture(&region).unwrap();
    assert_eq!(crop.sequence, full.sequence + 1);
    assert_eq!(crop.rgba(0, 0), [3, 2, 1, 255]);
    assert!(screen.capture(&CaptureOptions::target(CaptureTarget::Display(cu_core::DisplayId(4)))).is_err());
}

#[test]
fn pointer_events() {
    use Input::Pointer;
    let server = FakeServer::start(200, 100);
    let (_screen, input, _vnc) = screen_and_input(&server);

    input.click(Point::new(10.4, 20.6), MouseButton::Left, 2, Modifiers::SHIFT).unwrap();
    assert_eq!(
        server.inputs_after(7),
        [
            Input::Key(0xffe1, true),
            Pointer(0, 10, 21),
            Pointer(1, 10, 21),
            Pointer(0, 10, 21),
            Pointer(1, 10, 21),
            Pointer(0, 10, 21),
            Input::Key(0xffe1, false),
        ]
    );
    assert_eq!(input.cursor_position().unwrap(), Point::new(10.0, 21.0));

    // Right button; points outside the screen are clamped onto it.
    input.click(Point::new(500.0, -3.0), MouseButton::Right, 1, Modifiers::NONE).unwrap();
    assert_eq!(server.inputs_after(3), [Pointer(0, 199, 0), Pointer(4, 199, 0), Pointer(0, 199, 0)]);

    // Positive dy reveals content further down: wheel-down (button 5), one press per notch.
    input.scroll(Some(Point::new(50.0, 50.0)), 0.0, 80.0).unwrap();
    assert_eq!(
        server.inputs_after(5),
        [
            Pointer(0, 50, 50),
            Pointer(16, 50, 50),
            Pointer(0, 50, 50),
            Pointer(16, 50, 50),
            Pointer(0, 50, 50)
        ]
    );
    input.scroll(None, 0.0, -40.0).unwrap();
    assert_eq!(server.inputs_after(3), [Pointer(0, 50, 50), Pointer(8, 50, 50), Pointer(0, 50, 50)]);

    // Press, move in steps with the button held, release.
    input.mouse_down(Point::new(10.0, 10.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    input.mouse_drag_to(Point::new(110.0, 10.0), MouseButton::Left).unwrap();
    input.mouse_up(Point::new(110.0, 10.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    let events = server.inputs_after(8);
    assert_eq!(events[..2], [Pointer(0, 10, 10), Pointer(1, 10, 10)]);
    assert_eq!(events.last(), Some(&Pointer(0, 110, 10)));
    let moves = &events[2..events.len() - 1];
    assert!(moves.len() >= 4, "{events:?}");
    assert!(moves.iter().all(|e| matches!(e, Pointer(1, _, 10))), "{events:?}");
    assert_eq!(moves.last(), Some(&Pointer(1, 110, 10)));

    assert!(input.click(Point::new(1.0, 1.0), MouseButton::Other(4), 1, Modifiers::NONE).is_err());
}

#[test]
fn drag_presses_dwells_moves_and_releases() {
    use Input::Pointer;
    let server = FakeServer::start(400, 300);
    let (_screen, input, _vnc) = screen_and_input(&server);
    let path = [Point::new(10.0, 10.0), Point::new(210.0, 10.0), Point::new(210.0, 110.0)];
    let started = Instant::now();
    input.drag(&path, MouseButton::Left, Duration::ZERO).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(150), "a drag is never instantaneous");
    std::thread::sleep(Duration::from_millis(50));
    let events = server.inputs();
    assert_eq!(events[..2], [Pointer(0, 10, 10), Pointer(1, 10, 10)]);
    assert_eq!(events[events.len() - 2..], [Pointer(1, 210, 110), Pointer(0, 210, 110)]);
    assert!(events.contains(&Pointer(1, 210, 10)), "the path's corner is visited: {events:?}");
    assert!(events[1..events.len() - 1].iter().all(|e| matches!(e, Pointer(1, ..))));
    assert!(input.drag(&[], MouseButton::Left, Duration::ZERO).is_err());
}

#[test]
fn keyboard_events() {
    use Input::Key as K;
    let server = FakeServer::start(64, 40);
    let (_screen, input, _vnc) = screen_and_input(&server);

    input.key_chord("ctrl+shift+T".parse::<KeyChord>().unwrap()).unwrap();
    assert_eq!(
        server.inputs_after(6),
        [
            K(0xffe3, true),
            K(0xffe1, true),
            K(u32::from('T'), true),
            K(u32::from('T'), false),
            K(0xffe1, false),
            K(0xffe3, false),
        ]
    );
    input.key_chord(Key::Return.into()).unwrap();
    assert_eq!(server.inputs_after(2), [K(0xff0d, true), K(0xff0d, false)]);

    input.type_text("Hi!\n").unwrap();
    assert_eq!(
        server.inputs_after(12),
        [
            K(0xffe1, true),
            K(u32::from('H'), true),
            K(u32::from('H'), false),
            K(0xffe1, false),
            K(u32::from('i'), true),
            K(u32::from('i'), false),
            K(0xffe1, true),
            K(u32::from('!'), true),
            K(u32::from('!'), false),
            K(0xffe1, false),
            K(0xff0d, true),
            K(0xff0d, false),
        ]
    );

    // Held keys are released by release_all, modifiers included.
    input.key_down(Key::Char('a'), Modifiers::ALT).unwrap();
    assert_eq!(server.inputs_after(2), [K(0xffe9, true), K(u32::from('a'), true)]);
    input.release_all().unwrap();
    let released = server.inputs_after(5);
    assert!(
        released.contains(&K(u32::from('a'), false)) && released.contains(&K(0xffe9, false)),
        "{released:?}"
    );
    assert!(released.iter().all(|e| matches!(e, K(_, false))), "{released:?}");

    // What QEMU's keyboard cannot express goes to the HTTP driver (unreachable in this test).
    assert!(input.type_text("é").unwrap_err().to_string().contains("unreachable"));
    assert!(input.key_chord(Key::VolumeUp.into()).is_err());
    // So does a text long enough that the helper's typing beats the keyboard's 10 ms poll.
    assert!(input.type_text(&"a".repeat(200)).unwrap_err().to_string().contains("unreachable"));
    assert!(server.inputs().is_empty(), "nothing was sent over VNC for them");
}
