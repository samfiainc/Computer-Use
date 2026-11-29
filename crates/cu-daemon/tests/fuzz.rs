//! Deterministic mutation fuzzing of both encodings, the framing layer and a live daemon.
//!
//! Every message the protocol defines is encoded in both encodings and then mutated in ways
//! that target the binary format's weak spots — bit flips, boundary bytes, inflated varints,
//! insertions, deletions, truncation, splices between messages. Each mutant must decode to an
//! error or a value, never a panic, and the client-message decoder must stay within its
//! allocation budget. A sample of mutants is then thrown at a running daemon, which must stay
//! up and keep answering.
#![cfg(unix)]

mod common;

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use common::Daemon;
use cu_core::{Action, CaptureOptions, ElementId, Point};
use cu_daemon::codec::{
    cancel_id_hint, client_budget, decode, decode_client, encode, request_id_hint, Encoding,
};
use cu_daemon::framing::{write_frame, FrameReader, Limits};
use cu_daemon::{
    ActAndObserve, Call, ClientMessage, Condition, Event, Hello, Reply, ServerMessage, Subscribe, Topic,
    WireError,
};

/// xorshift64*, seeded: the same mutants on every run and machine.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn corpus() -> Vec<Vec<u8>> {
    let calls = vec![
        Call::Ping,
        Call::Subscribe(Subscribe::new([Topic::Frames, Topic::Focus])),
        Call::Capture { options: CaptureOptions::default(), transport: cu_daemon::Transport::Auto },
        Call::Click {
            at: Point::new(1.0, 2.0),
            button: Default::default(),
            count: 2,
            modifiers: Default::default(),
        },
        Call::TypeText { text: "héllo wörld".into() },
        Call::KeyChord { chord: "cmd+shift+4".parse().unwrap() },
        Call::Drag {
            path: vec![Point::new(0.0, 0.0), Point::new(5.0, 5.0)],
            button: Default::default(),
            duration_ms: 0,
        },
        Call::Batch {
            actions: vec![
                Action::click(Point::new(3.0, 4.0)),
                Action::Wait { ms: 1 },
                Action::Press { element: ElementId::new("mock:ok"), action: Some("AXPress".into()) },
            ],
            stop_on_error: true,
        },
        Call::SetValue { id: ElementId::new("mock:field"), value: "x".into() },
        Call::Tree { options: Default::default() },
        Call::ElementPid { id: ElementId::new("mock:ok") },
        Call::ActAndObserve(
            ActAndObserve::new(vec![Action::key("return".parse::<cu_core::KeyChord>().unwrap())])
                .until(Condition::FrameStable { quiet_ms: 5, capture: CaptureOptions::default() }, 20),
        ),
    ];
    let mut messages: Vec<ClientMessage> =
        vec![ClientMessage::Hello(Hello::new("fuzz")), ClientMessage::Cancel { id: 99 }];
    messages.extend(
        calls.into_iter().enumerate().map(|(i, call)| ClientMessage::Request { id: i as u64 + 1, call }),
    );
    let mut out = Vec::new();
    for encoding in [Encoding::Json, Encoding::Binary] {
        for m in &messages {
            let mut bytes = Vec::new();
            encode(encoding, m, &mut bytes);
            out.push(bytes);
        }
        let mock = cu_core::mock::MockComputer::new();
        let tree = cu_core::Accessibility::tree(&mock, &Default::default()).unwrap();
        for m in [
            ServerMessage::Response { id: 1, reply: Reply::Tree(tree) },
            ServerMessage::Error { id: 2, error: WireError::new("not_found", "x") },
            ServerMessage::Event {
                subscription: 1,
                seq: 1,
                event: Event::KillSwitch { engaged: true, reason: Some("r".into()) },
            },
        ] {
            let mut bytes = Vec::new();
            encode(encoding, &m, &mut bytes);
            out.push(bytes);
        }
    }
    out
}

fn mutate(rng: &mut Rng, corpus: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = corpus[rng.below(corpus.len())].clone();
    for _ in 0..1 + rng.below(4) {
        let len = bytes.len();
        match rng.below(8) {
            0 if len > 0 => {
                let i = rng.below(len);
                bytes[i] ^= 1 << rng.below(8);
            }
            1 if len > 0 => {
                let i = rng.below(len);
                bytes[i] = [0x00, 0x01, 0x7f, 0x80, 0xff, b'"', b'{', b'['][rng.below(8)];
            }
            2 => {
                // An inflated varint: a length or count that claims far more than is there.
                let i = rng.below(len + 1);
                let huge: &[u8] =
                    [&[0xff, 0xff, 0xff, 0xff, 0x0f][..], &[0xff; 10], &[0x80, 0x80, 0x80, 0x80, 0x01]]
                        [rng.below(3)];
                bytes.splice(i..i, huge.iter().copied());
            }
            3 if len > 0 => {
                let i = rng.below(len);
                bytes.truncate(i);
            }
            4 if len > 0 => {
                let i = rng.below(len);
                let n = rng.below(8).min(len - i);
                bytes.drain(i..i + n);
            }
            5 => {
                let i = rng.below(len + 1);
                let other = &corpus[rng.below(corpus.len())];
                let a = rng.below(other.len());
                bytes.splice(i..i, other[a..].iter().take(rng.below(64)).copied());
            }
            6 if len > 1 => {
                // Repeat a chunk: deep nesting, long arrays.
                let a = rng.below(len);
                let b = (a + 1 + rng.below(16)).min(len);
                let chunk = bytes[a..b].to_vec();
                for _ in 0..rng.below(64) {
                    bytes.splice(b..b, chunk.iter().copied());
                }
            }
            _ => bytes.push(rng.next() as u8),
        }
    }
    bytes
}

#[test]
fn mutated_payloads_never_panic_any_decoder() {
    let corpus = corpus();
    let mut rng = Rng(0x00C0_FFEE_D00D_F00D);
    let mut decoded = 0usize;
    for _ in 0..40_000 {
        let bytes = mutate(&mut rng, &corpus);
        for encoding in [Encoding::Json, Encoding::Binary] {
            decoded += usize::from(decode_client(encoding, &bytes).is_ok());
            let _ = decode::<ClientMessage>(encoding, &bytes);
            let _ = decode::<ServerMessage>(encoding, &bytes);
            let _ = request_id_hint(encoding, &bytes);
            let _ = cancel_id_hint(encoding, &bytes);
        }
    }
    // Sanity: the mutator is not so destructive that nothing ever decodes.
    assert!(decoded > 1000, "only {decoded} mutants decoded");
}

#[test]
fn mutated_frames_never_panic_the_frame_reader() {
    let corpus = corpus();
    let mut rng = Rng(0xF8A3_11E5);
    let limits = Limits { max_payload: 1 << 20, max_blob: 1 << 20 };
    for _ in 0..5_000 {
        let mut stream = Vec::new();
        for _ in 0..1 + rng.below(4) {
            let payload = mutate(&mut rng, &corpus);
            let blob = vec![7u8; rng.below(3) * 100];
            write_frame(&mut stream, Encoding::Binary, &payload, (!blob.is_empty()).then_some(&blob[..]))
                .unwrap();
        }
        // Then damage the framing itself.
        for _ in 0..rng.below(3) {
            if !stream.is_empty() {
                let i = rng.below(stream.len());
                stream[i] = rng.next() as u8;
            }
        }
        for untrusted in [false, true] {
            let mut reader = if untrusted { FrameReader::for_untrusted_peer() } else { FrameReader::new() };
            let mut src = &stream[..];
            while let Ok(Some(_)) = reader.read_frame(&mut src, &limits) {}
            let mut reader = FrameReader::new();
            let mut src = &stream[..];
            while let Ok(Some(_)) = reader.read_frame_nonblocking(&mut src, &limits) {}
        }
    }
}

#[test]
fn tiny_elements_cannot_amplify_into_huge_allocations() {
    // 200 000 two-byte `wait` actions: 400 KB on the wire, ~11 MB as `Vec<Action>`.
    let n = 200_000usize;
    let mut payload = vec![2u8]; // client message tag: request
    payload.push(1); // id 1
    payload.push(33); // method: batch
    let mut count = Vec::new();
    let mut v = n as u64;
    while v >= 0x80 {
        count.push(v as u8 | 0x80);
        v >>= 7;
    }
    count.push(v as u8);
    payload.extend(count);
    for _ in 0..n {
        payload.extend([10u8, 0]); // Action::Wait { ms: 0 }
    }
    payload.push(1); // stop_on_error
    assert!(n * std::mem::size_of::<Action>() > client_budget(payload.len()));
    // A trusted decode accepts it; the server's budgeted decode refuses it cheaply.
    assert!(decode::<ClientMessage>(Encoding::Binary, &payload).is_ok());
    let err = decode_client(Encoding::Binary, &payload).unwrap_err();
    assert!(err.to_string().contains("memory"), "{err}");
    // Ordinary large batches are well within budget.
    let batch = ClientMessage::Request {
        id: 1,
        call: Call::Batch { actions: vec![Action::click(Point::new(1.0, 1.0)); 10_000], stop_on_error: true },
    };
    let mut bytes = Vec::new();
    encode(Encoding::Binary, &batch, &mut bytes);
    assert_eq!(decode_client(Encoding::Binary, &bytes).unwrap(), batch);
}

#[test]
fn a_live_daemon_survives_mutated_traffic() {
    let daemon = Daemon::start();
    let corpus = corpus();
    let mut rng = Rng(0x005E_ED0F_DA7A);
    for round in 0..150 {
        let mut stream = UnixStream::connect(&daemon.path).unwrap();
        stream.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let mut hello = Vec::new();
        encode(Encoding::Binary, &ClientMessage::Hello(Hello::new("fuzz")), &mut hello);
        write_frame(&mut stream, Encoding::Binary, &hello, None).unwrap();
        let mut bytes = Vec::new();
        for _ in 0..1 + rng.below(6) {
            let payload = mutate(&mut rng, &corpus);
            let encoding = if round % 2 == 0 { Encoding::Binary } else { Encoding::Json };
            write_frame(&mut bytes, encoding, &payload, None).unwrap();
        }
        let _ = stream.write_all(&bytes);
        let _ = stream.shutdown(std::net::Shutdown::Write);
        // Read whatever comes back until the daemon closes or goes quiet.
        let mut reader = FrameReader::new();
        let limits = Limits { max_payload: u32::MAX, max_blob: u32::MAX };
        while let Ok(Some(_)) = reader.read_frame(&mut stream, &limits) {}
    }
    let client = daemon.client();
    client.ping().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while client.stats().unwrap().connections != 1 {
        assert!(std::time::Instant::now() < deadline, "fuzz connections linger");
        std::thread::sleep(Duration::from_millis(5));
    }
}
