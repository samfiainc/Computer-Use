//! Shared test harness: an in-process daemon over a temp socket, backed by the mock computer.
#![allow(dead_code)]

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use cu_core::mock::MockComputer;
use cu_daemon::codec::Encoding;
use cu_daemon::framing::{write_frame, FrameReader, Limits};
use cu_daemon::{Client, ClientOptions, RunningServer, Server, ServerConfig, ServerHandle};
use serde_json::Value;

pub struct Daemon {
    pub mock: MockComputer,
    pub path: PathBuf,
    pub dir: PathBuf,
    server: Option<RunningServer>,
}

static NEXT: AtomicU32 = AtomicU32::new(0);

/// A fresh private directory with a short path (Unix socket addresses are limited to ~100 bytes).
pub fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "cud-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

impl Daemon {
    pub fn start() -> Daemon {
        Self::with(|_| {})
    }

    pub fn with(configure: impl FnOnce(&mut ServerConfig)) -> Daemon {
        Self::with_mock(MockComputer::new(), configure)
    }

    pub fn with_mock(mock: MockComputer, configure: impl FnOnce(&mut ServerConfig)) -> Daemon {
        let dir = temp_dir();
        let path = dir.join("d.sock");
        let mut config = ServerConfig::at(&path);
        // Small slots keep the tests light; frames from the mock are 16 MB.
        config.shm.slot_capacity = 17 << 20;
        configure(&mut config);
        let server = Server::bind(mock.backend(), config).unwrap().spawn();
        Daemon { mock, path, dir, server: Some(server) }
    }

    pub fn handle(&self) -> &ServerHandle {
        self.server.as_ref().unwrap().handle()
    }

    pub fn client(&self) -> Client {
        Client::connect(&self.path).unwrap()
    }

    pub fn arc_client(&self) -> Arc<Client> {
        Arc::new(self.client())
    }

    pub fn client_with(&self, configure: impl FnOnce(&mut ClientOptions)) -> Client {
        let mut options = ClientOptions::unix(&self.path);
        configure(&mut options);
        Client::with_options(options).unwrap()
    }

    pub fn json_client(&self) -> Client {
        self.client_with(|o| o.encoding = Encoding::Json)
    }

    pub fn raw(&self) -> Raw {
        Raw::connect(&self.path)
    }

    /// Stop the daemon and wait for it; the temp directory stays until drop.
    pub fn stop(&mut self) {
        if let Some(server) = self.server.take() {
            server.stop().unwrap();
        }
    }

    /// Wait for the daemon to stop by itself.
    pub fn join(&mut self) {
        if let Some(server) = self.server.take() {
            server.join().unwrap();
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.server.take();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A hand-rolled client speaking JSON frames, the way a client in another language would.
pub struct Raw {
    pub stream: UnixStream,
    reader: FrameReader,
}

impl Raw {
    pub fn connect(path: &std::path::Path) -> Raw {
        let stream = UnixStream::connect(path).unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
        Raw { stream, reader: FrameReader::new() }
    }

    pub fn send(&mut self, message: Value) {
        self.send_with_blob(message, None);
    }

    pub fn send_with_blob(&mut self, message: Value, blob: Option<&[u8]>) {
        let payload = serde_json::to_vec(&message).unwrap();
        write_frame(&mut self.stream, Encoding::Json, &payload, blob).unwrap();
    }

    /// The next message, or `None` once the daemon has closed the connection.
    pub fn try_recv(&mut self) -> Option<(Value, Option<Arc<[u8]>>)> {
        let limits = Limits { max_payload: u32::MAX, max_blob: u32::MAX };
        match self.reader.read_frame(&mut self.stream, &limits) {
            Ok(Some(frame)) => {
                assert_eq!(frame.encoding, Encoding::Json);
                Some((serde_json::from_slice(frame.payload).unwrap(), frame.blob))
            }
            Ok(None) => None,
            Err(e) => panic!("read failed: {e}"),
        }
    }

    pub fn recv(&mut self) -> Value {
        self.try_recv().expect("daemon closed the connection").0
    }

    pub fn hello(&mut self, capabilities: &[&str]) -> Value {
        self.send(serde_json::json!({"type": "hello", "client": "raw", "capabilities": capabilities}));
        let ok = self.recv();
        assert_eq!(ok["type"], "hello_ok", "{ok}");
        ok
    }

    pub fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        let mut message = serde_json::json!({"type": "request", "id": id, "method": method});
        if !params.is_null() {
            message["params"] = params;
        }
        self.send(message);
        self.recv()
    }
}
