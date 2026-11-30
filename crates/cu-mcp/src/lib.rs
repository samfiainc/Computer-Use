//! Model Context Protocol server exposing the computer-use toolkit to any MCP client.
//!
//! The server is written against [`cu_core::Backend`], so it runs on the real macOS backends or
//! on [`cu_core::mock::MockComputer`] in tests. It implements JSON-RPC 2.0 and MCP itself (no SDK)
//! for instant startup and a tiny dependency tree.
//!
//! ```no_run
//! use cu_mcp::{Config, HttpConfig, Server};
//! # let backend = cu_core::mock::MockComputer::new().backend();
//! let server = Server::new(backend, Config::from_env());
//! // Either: stdio, for clients that launch the server as a subprocess.
//! server.serve_stdio()?;
//! // Or: Streamable HTTP on localhost.
//! let http = server.serve_http(HttpConfig::default())?;
//! http.join();
//! # Ok::<(), std::io::Error>(())
//! ```
//!
//! # Protocol support
//!
//! Dual-era: the stateless 2026-07-28 revision (`server/discover`, per-request `_meta`,
//! `resultType`, cache hints, `subscriptions/listen`) and the `initialize`-based revisions
//! 2025-11-25, 2025-06-18, 2025-03-26 and 2024-11-05. Results are shaped for the version each
//! request speaks (e.g. no `structuredContent` or annotations for 2024-11-05 clients).
//!
//! # Coordinates
//!
//! Models see downscaled screenshots. Coordinates they pass are pixels of the **most recent
//! screenshot** (or of an explicit `screenshot_id`), mapped back to global points with that
//! screenshot's bounds and size; see [`coords`]. Set [`CoordinateSpace::Points`] to use global
//! points directly.

pub mod base64;
pub mod config;
pub mod coords;
mod engine;
pub mod gate;
pub mod image;
pub mod jsonrpc;
mod keys;
pub mod log;
pub mod observe;
pub mod paging;
mod platform;
mod prompts;
pub mod protocol;
mod resources;
mod server;
pub mod tools;
mod transport;
pub mod tree;

pub use config::{Config, CoordinateSpace, ObserveMode, ToolProfile};
#[cfg(feature = "wait")]
pub use cu_wait;
pub use engine::CancelToken;
pub use gate::{ActionGate, GateOutcome, GateRequest, Intent, Verdict};
#[cfg(feature = "image")]
pub use image::FastEncoder;
pub use image::{DefaultEncoder, EncodeOptions, EncodedImage, ImageEncoder, ImageFormat};
pub use log::LogLevel;
pub use observe::Effect;
pub use protocol::Version;
pub use server::{Connection, Server};
pub use tools::ToolDef;
pub use transport::http::{HttpConfig, HttpHandle};
