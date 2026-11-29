//! Hostile-input sweep with the workspace's shared deterministic mutator, complementing
//! `fuzz.rs` (this crate's own wire-format mutator): payloads in both encodings through every
//! decoder, and byte streams through the frame reader — now with allocation and time limits
//! per case, so a mutant that decodes "successfully" by reserving gigabytes, or spins, fails
//! too. Also deep nesting in JSON and binary payloads. Raise `CU_FUZZ_ITERS` for longer runs.

use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_core::{Accessibility, Action, CaptureOptions, ElementId, Point};
use cu_daemon::codec::{cancel_id_hint, decode, decode_client, encode, request_id_hint, Encoding};
use cu_daemon::framing::{write_frame, FrameReader, Limits};
use cu_daemon::{
    ActAndObserve, Call, ClientMessage, Condition, Event, Hello, Reply, ServerMessage, Subscribe, Topic,
    WireError,
};
use cu_wait::testing::fuzz::{fuzz, nested, FuzzConfig, PeakAlloc};

#[global_allocator]
static A: PeakAlloc = PeakAlloc;

fn messages() -> (Vec<ClientMessage>, Vec<ServerMessage>) {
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
        Call::TypeText { text: "héllo".into() },
        Call::KeyChord { chord: "cmd+shift+4".parse().unwrap() },
        Call::Batch {
            actions: vec![
                Action::click(Point::new(3.0, 4.0)),
                Action::Wait { ms: 1 },
                Action::Press { element: ElementId::new("mock:ok"), action: Some("AXPress".into()) },
            ],
            stop_on_error: true,
        },
        Call::Tree { options: Default::default() },
        Call::ElementPid { id: ElementId::new("mock:ok") },
        Call::ActAndObserve(
            ActAndObserve::new(vec![Action::key("return".parse::<cu_core::KeyChord>().unwrap())])
                .until(Condition::FrameStable { quiet_ms: 5, capture: CaptureOptions::default() }, 20),
        ),
    ];
    let mut client = vec![ClientMessage::Hello(Hello::new("sweep")), ClientMessage::Cancel { id: 9 }];
    client
        .extend(calls.into_iter().enumerate().map(|(i, call)| ClientMessage::Request { id: i as u64, call }));
    let mock = MockComputer::new();
    let server = vec![
        ServerMessage::Response { id: 1, reply: Reply::Tree(mock.tree(&Default::default()).unwrap()) },
        ServerMessage::Response {
            id: 2,
            reply: Reply::Windows(cu_core::AppControl::windows(&mock).unwrap()),
        },
        ServerMessage::Error { id: 3, error: WireError::new("not_found", "x") },
        ServerMessage::Event {
            subscription: 1,
            seq: 1,
            event: Event::KillSwitch { engaged: true, reason: Some("r".into()) },
        },
    ];
    (client, server)
}

fn corpus(encoding: Encoding) -> Vec<Vec<u8>> {
    let (client, server) = messages();
    let mut out = Vec::new();
    for m in &client {
        let mut bytes = Vec::new();
        encode(encoding, m, &mut bytes);
        out.push(bytes);
    }
    for m in &server {
        let mut bytes = Vec::new();
        encode(encoding, m, &mut bytes);
        out.push(bytes);
    }
    out
}

fn config(name: &str) -> FuzzConfig {
    // A payload is at most a few KB here; no decode of it may claim more than this at once.
    FuzzConfig::new(name).iterations(4_000).max_alloc(4 << 20).max_case_time(Duration::from_secs(2))
}

#[test]
fn every_decoder_survives_mutated_payloads() {
    for encoding in [Encoding::Json, Encoding::Binary] {
        let corpus = corpus(encoding);
        let mut decoded = 0;
        let n = fuzz(&config(&format!("decode {encoding:?}")), &corpus, |bytes| {
            for e in [Encoding::Json, Encoding::Binary] {
                decoded += usize::from(decode_client(e, bytes).is_ok());
                let _ = decode::<ClientMessage>(e, bytes);
                if let Ok(msg) = decode::<ServerMessage>(e, bytes) {
                    // What decodes must re-encode and decode again. Binary is exact; JSON
                    // only up to serde_json's float parsing, which without its
                    // `float_roundtrip` feature can mis-round long mantissas
                    // (6.999999999999999e23 reads back as 7e23).
                    let mut again = Vec::new();
                    encode(e, &msg, &mut again);
                    let back = decode::<ServerMessage>(e, &again);
                    match e {
                        // Compared as bytes: NaN coordinates survive binary but are not `==`.
                        Encoding::Binary => {
                            let mut third = Vec::new();
                            encode(e, &back.expect("binary round trip"), &mut third);
                            assert_eq!(third, again);
                        }
                        Encoding::Json => assert!(back.is_ok(), "{msg:?} does not round-trip"),
                    }
                }
                let _ = request_id_hint(e, bytes);
                let _ = cancel_id_hint(e, bytes);
            }
        });
        assert!(decoded * 100 >= n, "{encoding:?}: only {decoded} of {n} mutants decoded");
    }
}

#[test]
fn the_frame_reader_survives_mutated_streams() {
    let mut corpus = Vec::new();
    for encoding in [Encoding::Json, Encoding::Binary] {
        let payloads = corpus_for_stream(encoding);
        let mut stream = Vec::new();
        for (i, p) in payloads.iter().enumerate() {
            let blob = vec![i as u8; (i % 3) * 50];
            write_frame(&mut stream, encoding, p, (!blob.is_empty()).then_some(&blob[..])).unwrap();
        }
        corpus.push(stream);
    }
    let limits = Limits { max_payload: 1 << 16, max_blob: 1 << 16 };
    fuzz(&config("FrameReader").iterations(1_500), &corpus, |bytes| {
        for mut reader in [FrameReader::new(), FrameReader::for_untrusted_peer()] {
            let mut src = bytes;
            let mut frames = 0;
            while let Ok(Some(frame)) = reader.read_frame(&mut src, &limits) {
                frames += 1;
                assert!(frames <= bytes.len());
                let _ = decode_client(frame.encoding, frame.payload);
            }
        }
        let mut reader = FrameReader::new();
        let mut src = bytes;
        while let Ok(Some(_)) = reader.read_frame_nonblocking(&mut src, &limits) {}
    });
}

fn corpus_for_stream(encoding: Encoding) -> Vec<Vec<u8>> {
    corpus(encoding).into_iter().take(6).collect()
}

#[test]
fn deeply_nested_payloads_are_rejected_without_overflowing() {
    // Default-sized test thread on purpose: unbounded recursion would overflow here.
    let deep_json = [
        format!(
            r#"{{"type":"request","id":1,"method":"batch","params":{{"actions":{}}}}}"#,
            nested("[", "", "]", 100_000)
        ),
        nested(r#"{"type":"#, r#""hello""#, "}", 100_000),
        format!(
            r#"{{"type":"response","id":1,"result":{}}}"#,
            nested(r#"{"children":["#, "{}", "]}", 50_000)
        ),
    ];
    for json in &deep_json {
        assert!(decode_client(Encoding::Json, json.as_bytes()).is_err());
        assert!(decode::<ServerMessage>(Encoding::Json, json.as_bytes()).is_err());
        let _ = request_id_hint(Encoding::Json, json.as_bytes());
    }
    // Binary: a tree response whose every element claims one child, 100 000 levels deep.
    let (_, server) = messages();
    let mut prefix = Vec::new();
    encode(Encoding::Binary, &server[0], &mut prefix);
    let mut deep = Vec::new();
    for _ in 0..100_000 {
        deep.extend_from_slice(&[0x80, 0x09, 0x01, b'x', 0x01]); // flags: enabled|children, role "x", 1 child
    }
    let mut bytes = prefix[..8.min(prefix.len())].to_vec();
    bytes.extend_from_slice(&deep);
    let _ = decode::<ServerMessage>(Encoding::Binary, &bytes);
    let _ = decode_client(Encoding::Binary, &bytes);
}
