//! Wire protocol, persistent daemon and client for out-of-process control.
//!
//! A long-lived daemon holds the macOS permissions, the warm capture stream and the caches;
//! any process, in any language, connects over a local socket and drives the machine through
//! it. That keeps permission prompts to one process, and makes the toolkit usable from Python,
//! Node, Go or a shell script. The protocol is specified in `PROTOCOL.md` next to this crate,
//! and `examples/client.py` is a complete client using only the Python standard library.
//!
//! * [`server`] — [`Server`], generic over any [`cu_core::Backend`]: Unix socket (same user
//!   only), optional token-protected TCP, event subscriptions (polled, or pushed by the host
//!   through [`ServerHandle::notify`]), atomic batches, `act_and_observe` (act, wait for a
//!   condition, capture — one round trip), cancellation, kill switch, single-instance lock,
//!   idle timeout. `SECURITY.md` next to this crate has the threat model.
//! * [`client`] — [`Client`], a blocking client that implements every `cu-core` backend trait,
//!   so [`Client::backend`] is a drop-in [`cu_core::Backend`]; plus pipelining, zero-copy
//!   frames ([`FrameView`]) and [`Subscription`]s.
//! * [`nonblocking`] — [`NonBlockingClient`], the same protocol for event loops: a raw fd plus
//!   `submit` / `on_readable` / `next_message`, no runtime dependency.
//! * [`pool`] — [`ClientPool`], one connection per concurrent caller, as a `Backend` too.
//! * [`shm`] — the shared-memory frame ring that keeps pixels off the socket.
//! * [`proto`], [`codec`], [`framing`] — messages, the JSON and binary encodings, and frames.
//! * [`launchd`] — generate / install / remove a LaunchAgent for the daemon.
//!
//! The server, client and shared-memory modules are Unix-only; the protocol types and codecs
//! build everywhere.
//!
//! ```
//! # #[cfg(unix)] fn main() -> cu_core::Result<()> {
//! use cu_core::{mock::MockComputer, Action, Point};
//! use cu_daemon::{Client, Server, ServerConfig};
//!
//! // Daemon side: any `Backend` will do; here, the in-memory mock.
//! let socket = std::env::temp_dir().join(format!("cu-doc-{}.sock", std::process::id()));
//! let daemon = Server::bind(MockComputer::new().backend(), ServerConfig::at(&socket))?.spawn();
//!
//! // Client side, typically another process: an ordinary `Backend`.
//! let computer = Client::connect(&socket)?.into_backend();
//! computer.perform(&Action::click(Point::new(320.0, 415.0)))?;
//! let frame = computer.screenshot()?; // pixels arrive through shared memory
//! assert_eq!((frame.width, frame.height), (2560, 1600));
//!
//! daemon.stop()?;
//! # Ok(()) }
//! # #[cfg(not(unix))] fn main() {}
//! ```

#[cfg(unix)]
pub mod client;
pub mod codec;
pub mod framing;
pub mod launchd;
#[cfg(unix)]
mod net;
#[cfg(unix)]
pub mod nonblocking;
#[cfg(unix)]
pub mod pool;
pub mod proto;
#[cfg(unix)]
pub mod server;
#[cfg(unix)]
pub mod shm;
#[cfg(unix)]
mod tree;

#[cfg(unix)]
pub use client::{connect, Client, ClientOptions, Endpoint, FrameView, Notification, Subscription};
pub use codec::Encoding;
#[cfg(unix)]
pub use net::{default_socket_path, SOCKET_ENV};
#[cfg(unix)]
pub use nonblocking::{Incoming, NonBlockingClient};
#[cfg(unix)]
pub use pool::{ClientPool, PooledClient};
pub use proto::{
    capability, code, ActAndObserve, BatchReport, Call, ClientMessage, Condition, Event, FrameData,
    FrameInfo, Hello, HelloOk, Observation, OcrSource, Permissions, Reply, ServerMessage, ShmRef, Stats,
    StepResult, StepStatus, Subscribe, Topic, Transport, VersionInfo, WaitOutcome, WireError,
    MIN_PROTOCOL_VERSION, PROTOCOL_VERSION,
};
#[cfg(unix)]
pub use server::{Change, RunningServer, Server, ServerConfig, ServerHandle, ShmConfig, TcpConfig};
