//! Hot paths of the VNC client against an in-process RFB server on loopback: no VM needed.
//!
//! * `frame_unchanged` — what a settle loop pays per poll while nothing happens.
//! * `small_change_to_frame` — a 64x64 update: server write, client compare, new frame.
//! * `full_frame_change_to_frame` — a whole 1920x1080 screen as Raw (8.3 MB over loopback),
//!   compared against the old contents and copied into a new frame.
//!
//! `cargo bench -p cu-osworld --bench vnc`

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use criterion::{criterion_group, criterion_main, Criterion};
use cu_osworld::VncClient;

const W: u16 = 1920;
const H: u16 = 1080;

#[derive(Default)]
struct Server {
    stream: Option<TcpStream>,
    /// Rectangle to send (x, y, w, h) once an incremental request is waiting.
    dirty: Option<(u16, u16, u16, u16)>,
    pending: bool,
    fill: u8,
    sparse: bool,
}

impl Server {
    fn rect(&self, (x, y, w, h): (u16, u16, u16, u16), out: &mut Vec<u8>) {
        for v in [x, y, w, h] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out.extend_from_slice(&0i32.to_be_bytes());
        let pixels = out.len();
        out.resize(pixels + w as usize * h as usize * 4, if self.sparse { 0 } else { self.fill });
        if self.sparse {
            let marker = (w as usize / 2) * 4;
            for row in 0..h as usize {
                let start = pixels + row * w as usize * 4 + marker;
                out[start..start + 4].fill(self.fill);
            }
        }
    }

    fn send(&mut self, rect: (u16, u16, u16, u16)) {
        let mut message = vec![0u8, 0, 0, 1];
        self.rect(rect, &mut message);
        if let Some(stream) = self.stream.as_mut() {
            let _ = stream.write_all(&message);
        }
    }

    fn flush(&mut self) {
        if self.pending {
            if let Some(rect) = self.dirty.take() {
                self.pending = false;
                self.send(rect);
            }
        }
    }
}

fn serve(server: &Mutex<Server>, mut stream: TcpStream) -> std::io::Result<()> {
    let skip = |stream: &mut TcpStream, n: usize| stream.read_exact(&mut vec![0u8; n]);
    stream.set_nodelay(true)?;
    stream.write_all(b"RFB 003.008\n")?;
    skip(&mut stream, 12)?;
    stream.write_all(&[1, 1])?;
    skip(&mut stream, 1)?;
    stream.write_all(&[0, 0, 0, 0])?;
    skip(&mut stream, 1)?;
    let mut init = Vec::new();
    init.extend_from_slice(&W.to_be_bytes());
    init.extend_from_slice(&H.to_be_bytes());
    init.extend_from_slice(&[0; 16]);
    init.extend_from_slice(&5u32.to_be_bytes());
    init.extend_from_slice(b"bench");
    stream.write_all(&init)?;
    server.lock().unwrap().stream = Some(stream.try_clone()?);
    loop {
        let mut kind = [0u8; 1];
        stream.read_exact(&mut kind)?;
        match kind[0] {
            0 => skip(&mut stream, 19)?,
            2 => {
                let mut head = [0u8; 3];
                stream.read_exact(&mut head)?;
                skip(&mut stream, u16::from_be_bytes([head[1], head[2]]) as usize * 4)?;
            }
            3 => {
                let mut b = [0u8; 9];
                stream.read_exact(&mut b)?;
                let word = |i: usize| u16::from_be_bytes([b[i], b[i + 1]]);
                let mut s = server.lock().unwrap();
                if b[0] == 0 {
                    s.send((word(1), word(3), word(5), word(7)));
                } else {
                    s.pending = true;
                    s.flush();
                }
            }
            other => panic!("unexpected client message {other}"),
        }
    }
}

fn bench(c: &mut Criterion) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = Arc::new(Mutex::new(Server::default()));
    let shared = server.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = serve(&shared, stream);
        }
    });
    let vnc = VncClient::connect(&addr, Duration::from_secs(5)).unwrap();
    let change = |rect: (u16, u16, u16, u16), sparse: bool| {
        let before = vnc.sequence();
        {
            let mut s = server.lock().unwrap();
            s.fill = s.fill.wrapping_add(1).max(1);
            s.sparse = sparse;
            s.dirty = Some(rect);
            s.flush();
        }
        vnc.wait_change(before, Duration::from_secs(5)).expect("the change arrives");
        vnc.frame(Duration::ZERO).unwrap()
    };

    c.bench_function("vnc/frame_unchanged", |b| b.iter(|| vnc.frame(Duration::ZERO).unwrap()));
    c.bench_function("vnc/small_change_to_frame", |b| b.iter(|| change((400, 300, 64, 64), false)));
    c.bench_function("vnc/full_frame_change_to_frame", |b| b.iter(|| change((0, 0, W, H), false)));
    c.bench_function("vnc/sparse_full_frame_change_to_frame", |b| {
        b.iter(|| change((0, 0, W, H), true))
    });
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(20).measurement_time(Duration::from_secs(3));
    targets = bench
}
criterion_main!(benches);
