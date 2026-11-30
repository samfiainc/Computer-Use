//! The event-loop client and the connection pool.

mod common;

use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use common::Daemon;
use cu_core::mock::InputEvent;
use cu_core::{Action, CaptureOptions, Point, ScreenCapture};
use cu_daemon::{
    ActAndObserve, Call, ClientOptions, ClientPool, Event, Incoming, NonBlockingClient, Reply, Subscribe,
    Topic,
};

#[test]
fn nonblocking_client_pipelines_requests_and_events_on_one_socket() {
    let daemon = Daemon::start();
    let mut client = NonBlockingClient::connect(&ClientOptions::unix(&daemon.path)).unwrap();

    // Nothing is written until the loop says the socket is writable.
    let ids: Vec<u64> = (0..200).map(|_| client.submit(Call::Ping).unwrap()).collect();
    let capture = client
        .submit(Call::Capture { options: CaptureOptions::default(), transport: Default::default() })
        .unwrap();
    let mut request = Subscribe::new([Topic::Focus]);
    request.interval_ms = 5;
    let subscribe = client.submit(Call::Subscribe(request)).unwrap();
    assert!(client.wants_write());

    // A hand-written poll loop, as an embedding event loop would run it.
    let mut answers = Vec::new();
    let mut events = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while answers.len() < ids.len() + 2 || events.is_empty() {
        assert!(
            Instant::now() < deadline,
            "loop stalled: {} answers, {} events",
            answers.len(),
            events.len()
        );
        let revents = poll_once(&client, 1000);
        if revents & POLLOUT != 0 {
            client.on_writable().unwrap();
        }
        if revents & POLLIN != 0 {
            client.on_readable().unwrap();
        }
        while let Some(message) = client.next_message() {
            match message {
                Incoming::Response { id, result, frame } => answers.push((id, result.unwrap(), frame)),
                Incoming::Event { event, .. } => events.push(event),
            }
        }
    }
    let got: Vec<u64> = answers.iter().map(|(id, ..)| *id).collect();
    let mut expected = ids.clone();
    expected.extend([capture, subscribe]);
    assert_eq!(got, expected, "answers arrive in request order");
    let (_, reply, frame) = &answers[ids.len()];
    assert!(matches!(reply, Reply::Frame(_)));
    let frame = frame.as_ref().expect("pixels for the capture");
    let expected_pixels = daemon.mock.capture(&CaptureOptions::default()).unwrap();
    assert!(frame.with_bytes(|b| b == &expected_pixels.data[..]).unwrap());
    assert!(matches!(events[0], Event::FocusChanged { .. }));

    // The blocking convenience keeps events that arrive meanwhile.
    let (reply, _) = client.call(Call::CursorPosition, Duration::from_secs(5)).unwrap();
    assert!(matches!(reply, Reply::Point(_)));
    let (reply, view) =
        client.call(Call::ActAndObserve(ActAndObserve::new(vec![])), Duration::from_secs(5)).unwrap();
    assert!(matches!(reply, Reply::Observation(_)) && view.is_some());

    // Cancellation from the loop.
    let wait = client.submit(Call::Perform { action: Action::Wait { ms: 30_000 } }).unwrap();
    client.cancel(wait);
    let started = Instant::now();
    let error = loop {
        client.wait(Some(Duration::from_secs(5))).unwrap();
        match client.next_message() {
            Some(Incoming::Response { id, result: Err(e), .. }) if id == wait => break e,
            Some(_) | None => assert!(started.elapsed() < Duration::from_secs(10)),
        }
    };
    assert_eq!(error.code, "cancelled");
}

#[test]
fn nonblocking_client_reports_a_daemon_going_away() {
    let mut daemon = Daemon::start();
    let mut client = NonBlockingClient::connect(&ClientOptions::unix(&daemon.path)).unwrap();
    client.call(Call::Ping, Duration::from_secs(5)).unwrap();
    daemon.stop();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < deadline);
        match client.wait(Some(Duration::from_millis(200))) {
            Err(_) => break,
            Ok(_) => {
                // The shutdown broadcast may arrive first.
                while let Some(m) = client.next_message() {
                    assert!(matches!(m, Incoming::Event { event: Event::Shutdown { .. }, .. }), "{m:?}");
                }
            }
        }
    }
}

#[test]
fn pool_gives_each_thread_its_own_connection_up_to_the_limit() {
    let daemon = Daemon::start();
    let pool = Arc::new(ClientPool::new(ClientOptions::unix(&daemon.path), 3));
    let backend = pool.backend().unwrap();
    assert_eq!(pool.open_connections(), 1);
    assert!(backend.ocr.is_some());

    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));
    let handles: Vec<_> = (0..threads)
        .map(|i| {
            let backend = backend.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                for _ in 0..20 {
                    backend.screen.capture(&CaptureOptions::default()).unwrap();
                    backend.input.mouse_move(Point::new(i as f64, 0.0)).unwrap();
                    assert!(backend.accessibility.is_trusted());
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert!(pool.open_connections() <= 3, "{} connections", pool.open_connections());
    let moves = daemon.mock.take_events().iter().filter(|e| matches!(e, InputEvent::MouseMove(_))).count();
    assert_eq!(moves, threads * 20);
    // Checked-out connections come back.
    let a = pool.get().unwrap();
    let b = pool.get().unwrap();
    drop((a, b));
    assert!(pool.open_connections() <= 3);
    assert_eq!(daemon.client().stats().unwrap().connections as usize, pool.open_connections() + 1);
    backend.input.release_all().unwrap();
}

#[cfg(unix)]
use libc::{POLLIN, POLLOUT};
#[cfg(windows)]
use windows::Win32::Networking::WinSock::{POLLIN as WSA_POLLIN, POLLOUT as WSA_POLLOUT};
#[cfg(windows)]
const POLLIN: i16 = WSA_POLLIN.0;
#[cfg(windows)]
const POLLOUT: i16 = WSA_POLLOUT.0;

/// One `poll(2)` (`WSAPoll` on Windows) on the client's socket, as an event loop would run it.
#[cfg(unix)]
fn poll_once(client: &cu_daemon::NonBlockingClient, ms: i32) -> i16 {
    let mut fd = libc::pollfd {
        fd: std::os::fd::AsRawFd::as_raw_fd(client),
        events: client.poll_events(),
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    assert!(unsafe { libc::poll(&mut fd, 1, ms) } >= 0);
    fd.revents
}

#[cfg(windows)]
fn poll_once(client: &cu_daemon::NonBlockingClient, ms: i32) -> i16 {
    use windows::Win32::Networking::WinSock::{WSAPoll, SOCKET, WSAPOLLFD, WSAPOLL_EVENT_FLAGS};
    let mut fd = WSAPOLLFD {
        fd: SOCKET(std::os::windows::io::AsRawSocket::as_raw_socket(client) as usize),
        events: WSAPOLL_EVENT_FLAGS(client.poll_events()),
        revents: WSAPOLL_EVENT_FLAGS(0),
    };
    // SAFETY: one valid WSAPOLLFD for a socket the client owns.
    assert!(unsafe { WSAPoll(&mut fd, 1, ms) } >= 0);
    fd.revents.0
}
