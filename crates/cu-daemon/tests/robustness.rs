//! Concurrency, disconnects, hostile input, access control and daemon lifecycle.

mod common;

use cu_daemon::LocalStream as UnixStream;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use common::{Daemon, Raw};
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{Action, CaptureOptions, Error, InputDriver, Point, ScreenCapture};
use cu_daemon::codec::{encode, Encoding};
use cu_daemon::framing::{write_frame, FrameReader, Limits, HEADER_LEN, MAGIC};
use cu_daemon::{
    Call, Client, ClientMessage, ClientOptions, Event, Hello, Server, ServerConfig, Subscribe, TcpConfig,
    Topic,
};
use serde_json::{json, Value};

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Everything the daemon sends until it closes the connection.
fn drain(stream: &mut UnixStream) -> Vec<Value> {
    // Setting options on a socket the peer has already closed fails on macOS; reads still work.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut reader = FrameReader::new();
    let limits = Limits { max_payload: u32::MAX, max_blob: u32::MAX };
    let mut messages = Vec::new();
    while let Ok(Some(frame)) = reader.read_frame(stream, &limits) {
        // The daemon answers in the encoding it was addressed in; normalise to JSON.
        let message: cu_daemon::ServerMessage =
            cu_daemon::codec::decode(frame.encoding, frame.payload).unwrap();
        messages.push(serde_json::to_value(&message).unwrap());
    }
    messages
}

#[test]
fn many_clients_and_threads_at_once() {
    let daemon = Daemon::start();
    let shared = daemon.arc_client();
    let barrier = Arc::new(Barrier::new(12));
    let mut threads = Vec::new();
    for t in 0..12u32 {
        // Half the threads share one connection, half bring their own.
        let client = if t % 2 == 0 { shared.clone() } else { daemon.arc_client() };
        let barrier = barrier.clone();
        threads.push(std::thread::spawn(move || {
            barrier.wait();
            for i in 0..200u32 {
                let at = Point::new(f64::from(t), f64::from(i));
                match i % 4 {
                    0 => client.mouse_move(at).unwrap(),
                    1 => assert!(client.cursor_position().is_ok()),
                    2 => client.type_text(&format!("{t}:{i}")).unwrap(),
                    _ => assert_eq!(client.displays().unwrap().len(), 1),
                }
            }
        }));
    }
    threads.into_iter().for_each(|t| t.join().unwrap());
    let events = daemon.mock.take_events();
    assert_eq!(events.len(), 12 * 100);
    // Each thread's own requests arrived in the order it sent them.
    for t in 0..12u32 {
        let typed: Vec<u32> = events
            .iter()
            .filter_map(|e| match e {
                InputEvent::TypeText(s) => s.strip_prefix(&format!("{t}:")).map(|i| i.parse().unwrap()),
                _ => None,
            })
            .collect();
        assert_eq!(typed, (0..200).filter(|i| i % 4 == 2).collect::<Vec<_>>());
    }
    let stats = shared.stats().unwrap();
    assert_eq!((stats.requests, stats.errors, stats.connections_total), (12 * 200, 0, 7));
}

#[test]
fn batches_from_different_clients_never_interleave() {
    let daemon = Daemon::start();
    let barrier = Arc::new(Barrier::new(6));
    let threads: Vec<_> = (0..6u32)
        .map(|t| {
            let client = daemon.client();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                for _ in 0..30 {
                    let actions = (0..8).map(|step| Action::type_text(format!("{t}/{step}"))).collect();
                    assert!(client.batch(actions, true).unwrap().is_ok());
                }
            })
        })
        .collect();
    threads.into_iter().for_each(|t| t.join().unwrap());
    let events = daemon.mock.take_events();
    assert_eq!(events.len(), 6 * 30 * 8);
    for batch in events.chunks(8) {
        let InputEvent::TypeText(first) = &batch[0] else { panic!() };
        let owner = first.split('/').next().unwrap();
        let expected: Vec<InputEvent> =
            (0..8).map(|s| InputEvent::TypeText(format!("{owner}/{s}"))).collect();
        assert_eq!(batch, expected, "another client's input landed inside a batch");
    }
}

#[test]
fn clients_that_vanish_do_not_disturb_the_daemon() {
    let daemon = Daemon::start();
    let observer = daemon.client();

    // Disconnect before the hello, mid-hello, mid-header, mid-payload and mid-blob.
    drop(UnixStream::connect(&daemon.path).unwrap());
    let mut hello = Vec::new();
    write_frame(&mut hello, Encoding::Json, br#"{"type":"hello"}"#, None).unwrap();
    for cut in [1, HEADER_LEN, hello.len() - 1] {
        let mut s = UnixStream::connect(&daemon.path).unwrap();
        s.write_all(&hello[..cut]).unwrap();
    }
    let mut request = Vec::new();
    let payload = serde_json::to_vec(
        &json!({"type": "request", "id": 1, "method": "type_text", "params": {"text": "never"}}),
    )
    .unwrap();
    write_frame(&mut request, Encoding::Json, &payload, Some(&[0u8; 64])).unwrap();
    for cut in [3, HEADER_LEN + 5, request.len() - 10] {
        let mut raw = daemon.raw();
        raw.hello(&[]);
        raw.stream.write_all(&request[..cut]).unwrap();
    }
    // Disconnect with a request in flight and with responses unread.
    let mut raw = daemon.raw();
    raw.hello(&[]);
    raw.send(json!({"type": "request", "id": 1, "method": "perform", "params": {"action": {"type": "wait", "ms": 40}}}));
    drop(raw);
    let mut raw = daemon.raw();
    raw.hello(&[]);
    for id in 0..500 {
        raw.send(json!({"type": "request", "id": id, "method": "tree", "params": {}}));
    }
    drop(raw);
    // A subscriber that disappears.
    let mut request = Subscribe::new([Topic::Frames]);
    request.interval_ms = 1;
    drop(observer.subscribe(request).unwrap());

    wait_until("abandoned connections to be reaped", || {
        let stats = observer.stats().unwrap();
        stats.connections == 1 && stats.subscriptions == 0
    });
    assert!(daemon.mock.take_events().is_empty(), "a truncated request must not run");
    observer.type_text("still serving").unwrap();
    assert_eq!(daemon.mock.take_events().len(), 1);
}

#[test]
fn client_reconnects_when_the_daemon_restarts() {
    let dir = common::temp_dir();
    let path = dir.join("d.sock");
    let start = || Server::bind(MockComputer::new().backend(), ServerConfig::at(&path)).unwrap().spawn();

    let server = start();
    let client = Client::connect(&path).unwrap();
    let first_session = client.server().session;
    let frame = client.capture(&CaptureOptions::default()).unwrap();
    server.stop().unwrap();

    // Daemon down: calls fail with an I/O error instead of hanging.
    assert!(matches!(client.ping(), Err(Error::Io(_))));
    assert!(matches!(client.type_text("lost"), Err(Error::Io(_))));

    let server = start();
    // Read-only and side-effecting calls both go through on the new connection, and the
    // shared-memory mapping follows the new daemon's ring.
    client.ping().unwrap();
    client.type_text("after restart").unwrap();
    assert!(client.capture(&CaptureOptions::default()).unwrap().data[..] == frame.data[..]);
    assert_eq!(client.server().session, 1);
    assert_eq!(first_session, 1);

    // Restart while the client sits idle: the very next call reconnects by itself.
    server.stop().unwrap();
    let server = start();
    client.type_text("transparent").unwrap();
    assert_eq!(client.cursor_position().unwrap(), Point::new(640.0, 400.0));

    // With reconnect off nothing is retried: the call that hits the dead connection fails.
    let strict = Client::with_options({
        let mut o = ClientOptions::unix(&path);
        o.reconnect = false;
        o
    })
    .unwrap();
    server.stop().unwrap();
    let server = start();
    assert!(matches!(strict.ping(), Err(Error::Io(_))));
    // (A failed call drops the connection; the following call dials again.)
    strict.ping().unwrap();

    server.stop().unwrap();
    assert!(Client::connect(&path).is_err(), "nothing is listening");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn subscription_survives_a_daemon_restart() {
    let dir = common::temp_dir();
    let path = dir.join("d.sock");
    let start = || Server::bind(MockComputer::new().backend(), ServerConfig::at(&path)).unwrap().spawn();
    let server = start();
    let client = Client::connect(&path).unwrap();
    let mut request = Subscribe::new([Topic::Frames]);
    request.interval_ms = 5;
    let mut sub = client.subscribe(request).unwrap();
    assert!(matches!(sub.recv().unwrap().event, Event::Frame(_)));

    server.stop().unwrap();
    // The goodbye arrives (possibly after frames already in flight), then the stream ends.
    let mut said_goodbye = false;
    let ended = loop {
        match sub.recv_timeout(Duration::from_secs(5)) {
            Ok(Some(n)) => said_goodbye |= matches!(n.event, Event::Shutdown { .. }),
            Ok(None) => panic!("subscription went quiet instead of ending"),
            Err(e) => break e,
        }
    };
    assert!(said_goodbye, "no shutdown event before {ended}");
    assert!(sub.recv_timeout(Duration::from_millis(10)).is_err(), "daemon is still down");

    let server = start();
    let n = sub.recv_timeout(Duration::from_secs(5)).unwrap().expect("events resume after reconnect");
    assert!(matches!(n.event, Event::Frame(_)));
    assert!(n.frame.unwrap().is_current() || n.seq >= 1);
    server.stop().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn malformed_input_gets_a_fatal_error_or_an_error_reply_never_a_crash() {
    let daemon = Daemon::start();
    let fatal_code = |bytes: &[u8]| {
        let mut s = UnixStream::connect(&daemon.path).unwrap();
        s.write_all(bytes).unwrap();
        let messages = drain(&mut s);
        let last = messages.last().unwrap_or_else(|| panic!("no reply to {bytes:?}")).clone();
        assert_eq!(last["type"], "fatal", "{last}");
        last["error"]["code"].as_str().unwrap().to_string()
    };
    let framed = |encoding: u8, payload: &[u8]| {
        let mut out = vec![MAGIC, encoding, 0, 0];
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(payload);
        out
    };

    // Not our protocol at all.
    assert_eq!(fatal_code(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n"), "protocol_error");
    assert_eq!(fatal_code(&[0u8; 64]), "protocol_error");
    // Unknown encoding byte; oversized pre-handshake payload; a blob before the hello.
    assert_eq!(fatal_code(&framed(9, b"{}")), "protocol_error");
    let mut huge = vec![MAGIC, 1, 0, 0];
    huge.extend_from_slice(&u32::MAX.to_le_bytes());
    huge.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(fatal_code(&huge), "protocol_error");
    let mut early_blob = vec![MAGIC, 1, 0, 0];
    early_blob.extend_from_slice(&2u32.to_le_bytes());
    early_blob.extend_from_slice(&8u32.to_le_bytes());
    assert_eq!(fatal_code(&early_blob), "protocol_error");
    // Well-framed nonsense, and a first message that is not a hello.
    assert_eq!(fatal_code(&framed(1, b"{not json")), "protocol_error");
    assert_eq!(fatal_code(&framed(2, &[0xff, 0xff, 0xff])), "protocol_error");
    assert_eq!(fatal_code(&framed(1, br#"{"type":"request","id":1,"method":"ping"}"#)), "protocol_error");
    // No protocol revision in common.
    assert_eq!(
        fatal_code(&framed(1, br#"{"type":"hello","protocol_min":7,"protocol_max":9}"#)),
        "unsupported_version"
    );

    // After the handshake: a bad request is answered and the connection lives on...
    let mut raw = daemon.raw();
    raw.hello(&[]);
    for (id, method, params) in [
        (1, "teleport", json!({})),
        (2, "click", json!({"at": "somewhere"})),
        (3, "click", Value::Null),
        (4, "key_chord", json!({"chord": "hyper+x"})),
        (5, "perform", json!({"action": {"type": "explode"}})),
    ] {
        let reply = raw.request(id, method, params);
        assert_eq!((reply["type"].as_str(), reply["id"].as_u64()), (Some("error"), Some(id)), "{reply}");
        assert_eq!(reply["error"]["code"], "invalid_request");
    }
    assert_eq!(raw.request(6, "ping", Value::Null)["kind"], "pong");
    // ...also in the binary encoding...
    let mut bad = Vec::new();
    encode(Encoding::Binary, &ClientMessage::Request { id: 7, call: Call::Ping }, &mut bad);
    *bad.last_mut().unwrap() = 200;
    raw.stream.write_all(&framed(2, &bad)).unwrap();
    let mut header = [0u8; HEADER_LEN];
    raw.stream.read_exact(&mut header).unwrap();
    assert_eq!(header[1], 2, "answered in the encoding of the request");
    let mut body = vec![0u8; u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize];
    raw.stream.read_exact(&mut body).unwrap();
    let reply: cu_daemon::ServerMessage = cu_daemon::codec::decode(Encoding::Binary, &body).unwrap();
    assert!(
        matches!(reply, cu_daemon::ServerMessage::Error { id: 7, error } if error.code == "invalid_request")
    );
    // ...but a message with no usable id, a second hello, or broken framing ends it.
    raw.send(json!({"type": "nonsense"}));
    assert_eq!(raw.recv()["type"], "fatal");
    assert!(raw.try_recv().is_none());

    let mut raw = daemon.raw();
    raw.hello(&[]);
    raw.send(json!({"type": "hello"}));
    assert_eq!(raw.recv()["error"]["code"], "protocol_error");
    assert!(raw.try_recv().is_none());

    let mut raw = daemon.raw();
    raw.hello(&[]);
    raw.stream.write_all(b"\x00garbage after a good handshake").unwrap();
    assert_eq!(raw.recv()["type"], "fatal");

    // Deterministic noise after the handshake, in both encodings.
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut noise = |len: usize| -> Vec<u8> {
        (0..len)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect()
    };
    for round in 0..60 {
        let mut raw = daemon.raw();
        raw.hello(&[]);
        let junk = noise(1 + round * 7);
        let bytes = if round % 3 == 0 { junk } else { framed(1 + (round % 2) as u8, &junk) };
        raw.stream.write_all(&bytes).unwrap();
        let _ = raw.stream.shutdown(std::net::Shutdown::Write);
        drain(&mut raw.stream);
    }

    let client = daemon.client();
    client.ping().unwrap();
    wait_until("hostile connections to be closed", || client.stats().unwrap().connections == 1);
    assert!(daemon.mock.take_events().is_empty());
}

/// A fatal is always followed by end of stream, at once, however the client's reads and the
/// daemon's close interleave: straight after the handshake or after a request, with the client
/// already waiting for the answer or reading it only after the daemon has closed.
#[test]
fn every_fatal_is_followed_by_end_of_stream() {
    let daemon = Daemon::start();
    for i in 0..2000 {
        let second_hello = i % 2 == 0;
        let after_request = i % 3 == 1;
        let read_late = i % 4 >= 2;
        let mut raw = daemon.raw();
        raw.stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        raw.hello(&[]);
        if after_request {
            assert_eq!(raw.request(1, "ping", Value::Null)["kind"], "pong");
        }
        raw.send(if second_hello { json!({"type": "hello"}) } else { json!({"type": "nonsense"}) });
        if read_late {
            std::thread::sleep(Duration::from_millis(3));
        }
        assert_eq!(raw.recv()["type"], "fatal");
        let started = Instant::now();
        let mut byte = [0u8; 1];
        let outcome = raw.stream.read(&mut byte);
        let took = started.elapsed();
        if !matches!(outcome, Ok(0)) {
            // Was the connection still open on the daemon's side, or closed without the
            // client seeing it?
            let open = daemon.handle().stats().connections;
            panic!(
                "round {i} (second hello: {second_hello}, after a request: {after_request}, read late: \
                 {read_late}): {outcome:?} after {took:?} instead of end of stream; the daemon has \
                 {open} connection(s) open"
            );
        }
    }
}

#[test]
fn slow_handshakes_are_cut_off() {
    let daemon = Daemon::with(|c| c.handshake_timeout = Duration::from_millis(50));
    let mut silent = UnixStream::connect(&daemon.path).unwrap();
    let mut partial = UnixStream::connect(&daemon.path).unwrap();
    partial.write_all(&[MAGIC, 1, 0]).unwrap();
    let started = Instant::now();
    assert!(drain(&mut silent).is_empty());
    assert!(drain(&mut partial).is_empty());
    assert!(started.elapsed() < Duration::from_secs(5));
    daemon.client().ping().unwrap();
}

/// The handshake timeout bounds the whole hello, not each read: a peer that keeps the
/// connection busy with one byte at a time is still cut off on time.
#[test]
fn a_hello_dribbled_byte_by_byte_is_cut_off_at_the_deadline() {
    let daemon = Daemon::with(|c| c.handshake_timeout = Duration::from_millis(200));
    let stream = Arc::new(UnixStream::connect(&daemon.path).unwrap());
    // A valid header announcing a 4 KiB payload, then the payload, a byte every 20 ms: each
    // read the daemon makes succeeds well within the timeout, for well over a minute.
    let mut hello = vec![MAGIC, 1, 0, 0];
    hello.extend_from_slice(&4096u32.to_le_bytes());
    hello.extend_from_slice(&0u32.to_le_bytes());
    hello.resize(HEADER_LEN + 4096, b' ');
    let dribbler = {
        let stream = stream.clone();
        std::thread::spawn(move || {
            let started = Instant::now();
            for byte in hello {
                if (&*stream).write_all(&[byte]).is_err() || started.elapsed() > Duration::from_secs(5) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };
    let started = Instant::now();
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut sink = [0u8; 64];
    // The daemon closes without a word (a timed-out hello gets no answer).
    while matches!((&*stream).read(&mut sink), Ok(n) if n > 0) {}
    let took = started.elapsed();
    assert!(took < Duration::from_secs(2), "connection held for {took:?}");
    dribbler.join().unwrap();
    daemon.client().ping().unwrap();
}

#[test]
fn connection_limit_is_enforced() {
    let daemon = Daemon::with(|c| c.max_connections = 2);
    let a = daemon.client();
    let b = daemon.client();
    let err = Client::connect(&daemon.path).unwrap_err();
    assert!(err.to_string().contains("too_many_connections"), "{err}");
    drop(a);
    wait_until("the slot to free up", || b.stats().unwrap().connections == 1);
    daemon.client().ping().unwrap();
}

#[test]
fn socket_is_private_and_single_instance() {
    let daemon = Daemon::start();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&daemon.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // A second daemon on the same path is refused while the first lives...
    let err = Server::bind(MockComputer::new().backend(), ServerConfig::at(&daemon.path)).unwrap_err();
    assert!(err.to_string().contains("already serving"), "{err}");
    assert!(err.to_string().contains(&std::process::id().to_string()));
    daemon.client().ping().unwrap();

    // ...and welcome once it is gone, even if a stale socket file was left behind.
    let (dir, path) = (daemon.dir.clone(), daemon.path.clone());
    let mut daemon = daemon;
    daemon.stop();
    assert!(!path.exists(), "socket removed on shutdown");
    std::fs::create_dir_all(&dir).unwrap();
    // (Windows: the stale-socket case is covered by cu-daemon's own `net` unit tests.)
    #[cfg(unix)]
    {
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists(), "a crashed daemon leaves its socket file");
    }
    let server = Server::bind(MockComputer::new().backend(), ServerConfig::at(&path)).unwrap().spawn();
    Client::connect(&path).unwrap().ping().unwrap();
    server.stop().unwrap();
}

#[test]
fn stale_shared_memory_from_a_crashed_daemon_is_reclaimed() {
    let dir = common::temp_dir();
    let path = dir.join("d.sock");
    // What a daemon killed with SIGKILL leaves behind: a ring nobody unlinked and its note.
    let orphan = cu_daemon::shm::ShmRing::create(1, 4096).unwrap();
    let name = orphan.name().to_string();
    std::mem::forget(orphan);
    std::fs::write(dir.join("d.sock.shm"), &name).unwrap();
    assert!(cu_daemon::shm::ShmReader::open(&name).is_ok());

    let server = Server::bind(MockComputer::new().backend(), ServerConfig::at(&path)).unwrap().spawn();
    assert!(!dir.join("d.sock.shm").exists(), "the note is consumed at startup");
    // Windows has no unlink: a section lives exactly as long as a handle or view of it, so a
    // crashed daemon's ring vanishes with its process. Here the "crashed daemon" is this test
    // process, which still holds the forgotten view, so only Unix can check the reclaim.
    #[cfg(unix)]
    assert!(cu_daemon::shm::ShmReader::open(&name).is_err(), "orphaned ring unlinked at startup");
    // A note that does not look like one of our names is ignored, not unlinked.
    server.stop().unwrap();
    std::fs::write(dir.join("d.sock.shm"), "/some-other-apps-memory").unwrap();
    Server::bind(MockComputer::new().backend(), ServerConfig::at(&path)).unwrap().spawn().stop().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn tcp_requires_the_token_and_never_offers_shared_memory() {
    let token = "correct horse battery staple";
    let daemon = Daemon::with(|c| {
        c.tcp = Some(TcpConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            token: token.into(),
            allow_non_loopback: false,
        })
    });
    let addr = daemon.handle().tcp_addr().unwrap();
    assert!(addr.ip().is_loopback() && addr.port() != 0);

    let client = Client::connect_tcp(addr, token).unwrap();
    assert!(!client.has_capability("shm") && client.has_capability("events"));
    client.type_text("over tcp").unwrap();
    let view = client.capture_view(&CaptureOptions::default()).unwrap();
    assert!(!view.is_shared());
    let frame = client.capture(&CaptureOptions::default()).unwrap();
    assert!(frame.data[..] == daemon.mock.capture(&CaptureOptions::default()).unwrap().data[..]);
    // The remote client may not stop the daemon.
    assert!(matches!(client.shutdown_daemon(), Err(Error::Blocked(_))));

    for bad in ["", "wrong", "correct horse battery stapl", "correct horse battery staple "] {
        let err = Client::connect_tcp(addr, bad).unwrap_err();
        assert!(err.to_string().contains("unauthorized"), "{bad:?}: {err}");
    }
    // A hello without any token, by hand.
    let mut stream = TcpStream::connect(addr).unwrap();
    let mut payload = Vec::new();
    encode(Encoding::Json, &ClientMessage::Hello(Hello::new("no token")), &mut payload);
    write_frame(&mut stream, Encoding::Json, &payload, None).unwrap();
    let mut reply = Vec::new();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    stream.read_to_end(&mut reply).unwrap();
    assert!(String::from_utf8_lossy(&reply).contains("unauthorized"));

    assert_eq!(daemon.mock.take_events(), vec![InputEvent::TypeText("over tcp".into())]);

    // Unsafe TCP configurations are rejected up front.
    let bind = |tcp: TcpConfig| {
        let dir = common::temp_dir();
        let mut config = ServerConfig::at(dir.join("d.sock"));
        config.tcp = Some(tcp);
        let result = Server::bind(MockComputer::new().backend(), config).map(|_| ());
        std::fs::remove_dir_all(dir).unwrap();
        result
    };
    let loopback = "127.0.0.1:0".parse().unwrap();
    assert!(matches!(
        bind(TcpConfig { addr: loopback, token: "short".into(), allow_non_loopback: false }),
        Err(Error::InvalidArgument(_))
    ));
    assert!(matches!(
        bind(TcpConfig {
            addr: "0.0.0.0:0".parse().unwrap(),
            token: token.into(),
            allow_non_loopback: false
        }),
        Err(Error::InvalidArgument(_))
    ));
}

#[test]
fn idle_timeout_stops_an_unused_daemon() {
    let mut daemon = Daemon::with(|c| c.idle_timeout = Some(Duration::from_millis(150)));
    let path = daemon.path.clone();
    // A connected client keeps it alive past the timeout.
    let client = daemon.client();
    std::thread::sleep(Duration::from_millis(300));
    client.ping().unwrap();
    drop(client);
    let started = Instant::now();
    daemon.join();
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "the clock restarts when the last client leaves"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!path.exists());
}

#[test]
fn shutdown_by_request_and_by_handle() {
    // A client may ask the daemon to stop...
    let mut daemon = Daemon::start();
    let client = daemon.client();
    let mut sub = client.subscribe(Subscribe::new([Topic::KillSwitch])).unwrap();
    client.shutdown_daemon().unwrap();
    daemon.join();
    assert!(!daemon.path.exists());
    let n = sub.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert_eq!(n.event, Event::Shutdown { reason: "requested by a client".into() });

    // ...unless the daemon is configured not to listen to that.
    let daemon = Daemon::with(|c| c.allow_client_shutdown = false);
    let client = daemon.client();
    assert!(matches!(client.shutdown_daemon(), Err(Error::Blocked(_))));
    client.ping().unwrap();

    // The host's handle stops it and interrupts a batch that is mid-wait, with a report.
    let mut daemon = Daemon::start();
    let client = daemon.client_with(|o| o.reconnect = false);
    let handle = daemon.handle().clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        handle.shutdown();
    });
    let report = client.batch(vec![Action::type_text("a"), Action::Wait { ms: 30_000 }], true).unwrap();
    assert_eq!((report.completed, report.aborted.as_deref()), (1, Some("shutting_down")));
    stopper.join().unwrap();
    daemon.join();
    assert!(daemon.handle_is_gone());
    assert!(matches!(client.ping(), Err(Error::Io(_))));
}

trait Gone {
    fn handle_is_gone(&self) -> bool;
}

impl Gone for Daemon {
    fn handle_is_gone(&self) -> bool {
        !self.path.exists() && UnixStream::connect(&self.path).is_err()
    }
}

#[test]
fn a_plain_json_client_can_drive_everything() {
    let daemon = Daemon::start();
    let mut raw: Raw = daemon.raw();
    let hello = raw.hello(&["events", "batch"]);
    assert_eq!(hello["protocol"], 1);
    assert_eq!(hello["capabilities"], json!(["events", "batch"]));
    assert_eq!(hello["pid"], std::process::id());

    assert_eq!(raw.request(1, "cursor_position", Value::Null)["result"], json!({"x": 640.0, "y": 400.0}));
    let reply = raw.request(2, "click", json!({"at": {"x": 320, "y": 415}}));
    assert_eq!(reply, json!({"type": "response", "id": 2, "kind": "unit"}));
    let reply = raw.request(3, "key_chord", json!({"chord": "cmd+shift+z"}));
    assert_eq!(reply["kind"], "unit");
    let reply = raw.request(4, "element_at", json!({"point": {"x": 320, "y": 415}}));
    assert_eq!((reply["kind"].as_str(), reply["result"]["title"].as_str()), (Some("element"), Some("OK")));
    let reply = raw.request(5, "element", json!({"id": "missing"}));
    assert_eq!(
        reply["error"],
        json!({"code": "stale_element", "message": "stale element: missing", "detail": "missing"})
    );
    let reply = raw.request(
        6,
        "batch",
        json!({"actions": [
            {"type": "type_text", "text": "hi"},
            {"type": "press", "element": "mock:ok"},
            {"type": "scroll", "dy": 40}
        ]}),
    );
    assert_eq!(reply["result"]["completed"], 3);
    assert_eq!(reply["result"]["steps"][0]["status"], "ok");

    // Without shared memory, pixels arrive as the raw blob after the JSON payload.
    raw.send(json!({"type": "request", "id": 7, "method": "capture", "params": {}}));
    let (reply, blob) = raw.try_recv().unwrap();
    assert_eq!(reply["result"]["width"], 2560);
    assert_eq!(reply["result"]["data"], json!({"inline": {"len": 16_384_000}}));
    let expected = daemon.mock.capture(&CaptureOptions::default()).unwrap();
    assert!(blob.unwrap()[..] == expected.data[..]);

    let reply = raw.request(8, "recognize", json!({"source": {"capture": {}}}));
    assert_eq!(reply["result"][0]["text"], "OK");
    let reply = raw.request(9, "stats", Value::Null);
    assert_eq!(reply["result"]["requests"], 8);
    assert_eq!(daemon.mock.take_events().len(), 3 + 2 + 3);
}
