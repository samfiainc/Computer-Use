//! Request -> response latency through the full protocol stack against `MockComputer`:
//! JSON parse, `_meta` validation, dispatch, backend call, result shaping, serialization.
//!
//! * `click`: the minimum per-action overhead the server adds.
//! * `screenshot/*`: dominated by downscale + encode + base64 of the mock's 2560x1600 frame.
//! * `encode/*`: the encoder alone, to separate it from protocol overhead.
//! * `stdio_roundtrip/click`: the same click through `serve_io` and an in-memory pipe, including
//!   the worker-thread handoff.

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::mpsc::{channel, Receiver, Sender};

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use cu_core::mock::MockComputer;
use cu_core::Frame;
use cu_mcp::{Config, DefaultEncoder, EncodeOptions, ImageEncoder, ImageFormat, Server};
use serde_json::json;

fn meta() -> serde_json::Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

fn call_line(tool: &str, args: serde_json::Value) -> String {
    json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args, "_meta": meta() } })
        .to_string()
}

fn server(config: Config) -> (MockComputer, Server) {
    let mock = MockComputer::new();
    // No settle after actions: these benches measure the server's own work per call, and the
    // mock's screen never changes, so every settle would wait out the reaction window.
    // `benches/script.rs` and `benches/settle.rs` measure settling.
    let server = Server::new(mock.backend(), Config { log_level: None, settle_actions: false, ..config });
    (mock, server)
}

fn bench_dispatch(c: &mut Criterion) {
    let (mock, srv) = server(Config::default());
    let conn = srv.connection();
    let click = call_line("click", json!({ "x": 100, "y": 100 }));
    c.bench_function("click", |b| {
        b.iter(|| {
            let r = conn.handle_line(black_box(&click)).unwrap();
            mock.take_events();
            r
        })
    });

    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": meta() } })
        .to_string();
    c.bench_function("tools_list", |b| b.iter(|| conn.handle_line(black_box(&list)).unwrap()));

    let mut group = c.benchmark_group("screenshot");
    group.sample_size(30);
    for (name, args) in [
        ("jpeg_1280", json!({})),
        ("png_1280", json!({ "format": "png" })),
        ("jpeg_1024", json!({ "max_dimension": 1024 })),
    ] {
        let line = call_line("screenshot", args);
        group.bench_function(name, |b| b.iter(|| conn.handle_line(black_box(&line)).unwrap()));
    }
    group.finish();
}

fn bench_encoder(c: &mut Criterion) {
    let frame: Frame = MockComputer::test_pattern(2560, 1600, MockComputer::DISPLAY);
    let mut group = c.benchmark_group("encode");
    group.sample_size(30);
    for (name, format) in [("jpeg_1280", ImageFormat::Jpeg), ("png_1280", ImageFormat::Png)] {
        let opts = EncodeOptions { format, quality: 80, max_width: 1280, max_height: 1280 };
        group.bench_function(name, |b| b.iter(|| DefaultEncoder.encode(black_box(&frame), &opts).unwrap()));
    }
    let mut rgb = Vec::new();
    group.bench_function("resize_2560_to_1280", |b| {
        b.iter(|| cu_mcp::image::resize_to_rgb(black_box(&frame), 1280, 800, &mut rgb))
    });
    let bytes = vec![7u8; 300_000];
    group.bench_function("base64_300k", |b| b.iter(|| cu_mcp::base64::encode(black_box(&bytes))));
    group.finish();
}

struct PipeReader {
    rx: Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl Read for PipeReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let n = {
            let a = self.fill_buf()?;
            let n = a.len().min(out.len());
            out[..n].copy_from_slice(&a[..n]);
            n
        };
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for PipeReader {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.pos >= self.buf.len() {
            match self.rx.recv() {
                Ok(b) => {
                    self.buf = b;
                    self.pos = 0;
                }
                Err(_) => return Ok(&[]),
            }
        }
        Ok(&self.buf[self.pos..])
    }

    fn consume(&mut self, n: usize) {
        self.pos += n;
    }
}

struct ChanWriter(Sender<Vec<u8>>);

impl Write for ChanWriter {
    fn write(&mut self, d: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.send(d.to_vec());
        Ok(d.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn bench_stdio(c: &mut Criterion) {
    let (mock, srv) = server(Config::default());
    let (in_tx, in_rx) = channel::<Vec<u8>>();
    let (out_tx, out_rx) = channel::<Vec<u8>>();
    let s = srv.clone();
    let handle = std::thread::spawn(move || {
        s.serve_io(PipeReader { rx: in_rx, buf: Vec::new(), pos: 0 }, ChanWriter(out_tx))
    });
    let mut line = call_line("click", json!({ "x": 100, "y": 100 })).into_bytes();
    line.push(b'\n');
    let mut out = BufReader::new(PipeReader { rx: out_rx, buf: Vec::new(), pos: 0 });
    let mut resp = String::new();
    c.bench_function("stdio_roundtrip/click", |b| {
        b.iter(|| {
            in_tx.send(line.clone()).unwrap();
            resp.clear();
            out.read_line(&mut resp).unwrap();
            mock.take_events();
        })
    });
    drop(in_tx);
    let _ = handle.join();
}

/// One agent step in one round trip: the action plus the observation returned with it.
/// `settle_ms: 0` measures the server's own cost (one read, render, diff); the settle wait
/// itself is bounded by the configured budget and dominated by the app, not the server.
fn bench_observe(c: &mut Criterion) {
    let (mock, srv) = server(Config { settle_ms: 0, ..Config::default() });
    let conn = srv.connection();
    let mut group = c.benchmark_group("step");
    for (name, tool, args) in [
        ("get_ui_tree", "get_ui_tree", json!({})),
        ("click+tree", "click", json!({ "x": 100, "y": 100, "observe": "tree" })),
        ("click+diff", "click", json!({ "x": 100, "y": 100, "observe": "diff" })),
        ("find_elements", "find_elements", json!({ "role": "button" })),
    ] {
        let line = call_line(tool, args);
        group.bench_function(name, |b| {
            b.iter(|| {
                let r = conn.handle_line(black_box(&line)).unwrap();
                mock.take_events();
                r
            })
        });
    }
    group.sample_size(30);
    let line = call_line("click", json!({ "x": 100, "y": 100, "observe": "screenshot" }));
    group.bench_function("click+screenshot", |b| {
        b.iter(|| {
            let r = conn.handle_line(black_box(&line)).unwrap();
            mock.take_events();
            r
        })
    });
    group.finish();

    let (_, minimal) = server(Config { profile: cu_mcp::ToolProfile::Minimal, ..Config::default() });
    let conn = minimal.connection();
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": meta() } })
        .to_string();
    c.bench_function("tools_list_minimal", |b| b.iter(|| conn.handle_line(black_box(&list)).unwrap()));
}

/// The `image` feature's encoder against the built-in one, on the same frame and options.
#[cfg(feature = "image")]
fn bench_fast_encoder(c: &mut Criterion) {
    let frame: Frame = MockComputer::test_pattern(2560, 1600, MockComputer::DISPLAY);
    let mut group = c.benchmark_group("encode_fast");
    group.sample_size(30);
    for (name, format) in [("jpeg_1280", ImageFormat::Jpeg), ("png_1280", ImageFormat::Png)] {
        let opts = EncodeOptions { format, quality: 80, max_width: 1280, max_height: 1280 };
        group.bench_function(name, |b| {
            b.iter(|| cu_mcp::FastEncoder.encode(black_box(&frame), &opts).unwrap())
        });
    }
    group.finish();
}

#[cfg(not(feature = "image"))]
fn bench_fast_encoder(_: &mut Criterion) {}

criterion_group!(benches, bench_dispatch, bench_observe, bench_encoder, bench_fast_encoder, bench_stdio);
criterion_main!(benches);
