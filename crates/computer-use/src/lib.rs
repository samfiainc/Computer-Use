//! See and control a Mac or a Windows PC from Rust in a few lines.
//!
//! This crate is the front door of the toolkit: [`Computer`] wires screen capture, synthetic
//! input, accessibility, app control and OCR together, and layers observations, selectors,
//! waiting, a safety policy and recording on top.
//!
//! ```no_run
//! use computer_use::Computer;
//!
//! fn main() -> computer_use::Result<()> {
//!     let computer = Computer::new()?;                    // cheap; nothing prompts
//!     if let Some(help) = computer.permissions().help() { // what is missing and how to grant it
//!         eprintln!("{help}");
//!     }
//!     computer.screenshot()?.save("target/screen.png")?;  // frame + encoded bytes
//!     println!("{}", computer.describe());                // numbered, token-cheap UI outline
//!     computer.click_mark(3)?;                            // act on a mark by number...
//!     computer.click(r#"button[title="Save"]"#)?;         // ...or on a selector
//!     computer.type_text("hello")?;
//!     computer.key("cmd+s")?;                            // cmd is Ctrl on Windows
//!     Ok(())
//! }
//! ```
//!
//! Swap `Computer::new()` for [`Computer::mock()`] and the same code runs anywhere, touching
//! nothing — which is how to test code built on this crate.
//!
//! # What is here
//!
//! * [`Computer`] and [`ComputerBuilder`] — the facade. Sources: the real machine, a mock, a
//!   running daemon, or any [`core::Backend`]. Layers: a safety policy and a recording.
//! * [`Computer::step`] — the agent turn in one call: perform a batch, wait exactly as long
//!   as the UI takes, and get back the outline (or just what changed), the screenshot, and
//!   where the time went ([`StepResult`]).
//! * [`Computer::for_window`] — a [`WindowScope`] that drives one window without moving the
//!   user's cursor: accessibility first, then events addressed to the window's process,
//!   otherwise a refusal.
//! * [`Target`] — what an action is aimed at: a point, a selector, a mark from the last
//!   observation, an element, or text on screen.
//! * [`permissions()`], [`Permissions`], [`explain`] — what is allowed, and what to tell the
//!   user when something is not.
//! * [`system_backend()`] and [`System`] — just the wired [`core::Backend`], for code written
//!   against the `cu-core` traits.
//!
//! # Waiting
//!
//! [`Computer::settle`], [`Computer::act`], [`Computer::step`] and the `wait_*` methods return
//! the moment the UI is stable or the condition holds. On the real machine they sleep on
//! change notifications — new frames from the capture stream, an accessibility observer on
//! the frontmost application, the app and window monitor — and are subscribed by the first
//! wait, never by construction. Whatever cannot be observed (a missing permission, a mock, a
//! daemon client, a custom backend) is polled with adaptive back-off instead.
//! [`Computer::event_status`] says which it is; [`ChangeFeed`] lets any backend push events.
//!
//! # Features
//!
//! Everything is on by default; turn off `default-features` and pick what you need.
//!
//! | feature | adds | module |
//! |---|---|---|
//! | `ocr` | on-device text recognition for the real backend, fuzzy text search | [`ocr`] |
//! | `wait` | event-driven, noise-aware, cancellable settles and condition waits | [`wait`] |
//! | `safety` | policy guard, kill switch, audit log, screenshot redaction | [`safety`] |
//! | `record` | trajectory recording and replay | [`record`] |
//! | `daemon` | client for, and server of, the out-of-process daemon; server-side steps | [`daemon`] |
//! | `mcp` | Model Context Protocol server | [`mcp`] |
//! | `agent` | provider tool-schema adapters and an agent loop | [`agent`] |
//! | `agent-http` (off) | blocking HTTPS transport for the bundled model clients | |
//! | `kill-switch` (off) | `ComputerBuilder::watch_for_user`: trips the kill switch when the user takes over | |
//!
//! The sibling crates are re-exported under stable names — [`core`], [`capture`], [`input`],
//! [`ax`], [`apps`], [`image`], [`observe`], [`query`] and the feature-gated ones above — so
//! one dependency is enough.
//!
//! # Permissions
//!
//! macOS grants Screen Recording and Accessibility to the *responsible* app, usually the
//! terminal or IDE that launched your binary. Windows has nothing to grant; there
//! [`Permissions::limits`] reports what does restrict a process — a locked session, and
//! windows of elevated apps, which a process that is not elevated cannot drive (UIPI). Linux
//! uses the current X11 session; Wayland is not yet supported. Nothing in this crate prompts
//! on its own:
//! missing permissions come back as [`core::Error::PermissionDenied`], [`Computer::observe`]
//! degrades to a partial observation with notes. On macOS, [`Computer::request_permission`]
//! is the one call that may show the system dialog.

mod builder;
mod computer;
mod events;
mod permissions;
mod scope;
mod screenshot;
mod settle;
mod step;
mod system;
mod target;

/// Platform-free types and backend traits (`cu-core`).
pub use cu_core as core;

/// Screen capture (`cu-capture`).
pub use cu_capture as capture;

/// Synthetic mouse and keyboard input (`cu-input`).
pub use cu_input as input;

/// Accessibility trees and element actions (`cu-ax`).
pub use cu_ax as ax;

/// Apps, windows, displays and permissions (`cu-apps`).
pub use cu_apps as apps;

/// Local Linux desktop backend (`cu-linux`, available on Linux builds).
#[cfg(target_os = "linux")]
pub use cu_linux as linux;

/// Frame encoding, scaling, diffing and annotation (`cu-image`).
pub use cu_image as image;

/// Compact, LLM-ready observations with marks (`cu-observe`).
pub use cu_observe as observe;

/// The selector language for accessibility elements (`cu-query`).
pub use cu_query as query;

/// On-device text recognition (`cu-ocr`).
#[cfg(feature = "ocr")]
pub use cu_ocr as ocr;

/// Event-driven settle and wait primitives (`cu-wait`).
#[cfg(feature = "wait")]
pub use cu_wait as wait;

/// Policy guard, kill switch and audit log (`cu-safety`).
#[cfg(feature = "safety")]
pub use cu_safety as safety;

/// Trajectory recording and replay (`cu-record`).
#[cfg(feature = "record")]
pub use cu_record as record;

/// Wire protocol, daemon and client (`cu-daemon`).
#[cfg(feature = "daemon")]
pub use cu_daemon as daemon;

/// Model Context Protocol server (`cu-mcp`).
#[cfg(feature = "mcp")]
pub use cu_mcp as mcp;

/// Provider tool-schema adapters and the agent loop (`cu-agent`).
#[cfg(feature = "agent")]
pub use cu_agent as agent;

pub use builder::ComputerBuilder;
pub use computer::{Computer, Mode};
#[cfg(feature = "wait")]
pub use events::ChangeFeed;
pub use events::EventStatus;
pub use permissions::{explain, permission_help, permissions, PermissionScope, PermissionState, Permissions};
pub use scope::{Delivery, WindowRef, WindowScope};
pub use screenshot::Screenshot;
pub use settle::{SettleOptions, Settled};
pub use step::{ObserveMode, StepEffect, StepFailure, StepResult, StepTimings};
pub use system::{system_backend, System, SystemConfig};
pub use target::{AppRef, Found, IntoChord, Located, Target, TextHit};

pub use cu_core::{
    Action, Backend, CaptureOptions, CaptureTarget, Element, ElementId, Error, Frame, Key, KeyChord,
    Modifiers, MouseButton, Permission, Point, Rect, Result, TreeOptions, TreeTarget, WindowId,
};
