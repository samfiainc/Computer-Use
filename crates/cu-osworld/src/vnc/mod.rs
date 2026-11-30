//! The guest's screen and input through QEMU's VNC server (RFB 3.8) instead of the HTTP
//! control server.
//!
//! The control server takes 0.2–2 s for a screenshot (grab, PNG-encode, transfer, decode) and
//! starts a Python process for every input call. QEMU's VNC server, on the host's loopback,
//! streams framebuffer changes as they happen and takes pointer and key events directly:
//!
//! * [`VncClient`] — the connection: a background thread keeps a local framebuffer current,
//!   tracks damage, reconnects when the VM restarts; [`VncClient::wait_stable`] and
//!   [`VncClient::wait_change`] wait on the screen without polling the guest.
//! * [`VncScreen`] — [`cu_core::ScreenCapture`] from that framebuffer.
//! * [`VncInput`] — [`cu_core::InputDriver`] over PointerEvent / KeyEvent.
//!
//! [`crate::backend_with_vnc`] puts them into a [`cu_core::Backend`]; accessibility and
//! application control stay on HTTP. `docs/vnc.md` in this crate has the measurements.

pub mod client;
pub mod input;
pub mod keysym;
pub mod proto;
pub mod screen;

pub use client::{Damage, Settle, VncClient, HOT_WINDOW};
pub use input::{Pacing, VncInput};
pub use screen::VncScreen;
