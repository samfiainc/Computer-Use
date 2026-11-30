//! macOS accessibility tree snapshots and element actions (AXUIElement).
//!
//! [`AxBackend`] implements [`cu_core::Accessibility`] directly over the `AXUIElement` C API.
//! Reading an element is a synchronous round trip to the target application, and nearly all of
//! a snapshot's time is that application computing its answers — which this crate cannot make
//! faster. It can only **ask for less** and **not ask again**:
//!
//! * every element costs one batched request for its attributes
//!   (`AXUIElementCopyMultipleAttributeValues`), with its frame read as the single `AXFrame`
//!   attribute where the application has it ([`AxConfig::frame_attribute`]), plus one request
//!   for its action names unless [`ActionMode`] says otherwise;
//! * with [`TreeOptions::visible_only`](cu_core::TreeOptions) whole subtrees are skipped without
//!   being read: closed menus, minimised windows, rows a table does not list as visible, and
//!   anything whose frame falls outside its window, its scroll area or every display
//!   ([`cull`]); inside scrolling containers elements are read structure-first, so the ones
//!   that are culled never have their details read ([`walk::Phases`]);
//! * lists too long to read (a table with a hundred thousand rows) are read through their
//!   visible part, or capped ([`AxConfig::max_children`]);
//! * depth, node and time limits are honoured and reported through
//!   [`Tree::truncated`](cu_core::Tree), and a walk that a limit will cut short starts at the
//!   focused window and works outwards from the focused element ([`AxConfig::prioritise`]);
//! * the tree is walked by a small pool of threads sized to the application's measured latency
//!   ([`walk`]);
//! * optionally ([`AxConfig::cache_max_age`]) an `AXObserver` per application records which
//!   element every change notification is about, and the next snapshot re-reads only those
//!   subtrees ([`patch`]) — or nothing at all, when nothing was posted
//!   ([`AxBackend::tree_shared`] then is a reference-count bump);
//! * [`AxBackend::tree_delta`] returns a snapshot together with a [`TreeDiff`] against the
//!   previous one.
//!
//! The same notifications are available to callers: [`AxBackend::watch`] gives a waitable
//! [`ChangeSubscription`] (with [`wait_quiet`](ChangeSubscription::wait_quiet) for "the UI has
//! settled") and [`AxBackend::on_change`] a callback; see [`change`].
//!
//! Real applications misbehave, so the walker detects elements that are their own descendants,
//! a hung application costs one messaging timeout and then fails fast ([`breaker`]), and
//! everything takes a deadline.
//!
//! Element ids are described in [`id`]: a registry handle for speed, plus a child-index path
//! that can be re-resolved after the registry has forgotten the element.
//!
//! # Permissions
//!
//! Reading another application needs the Accessibility permission; without it every call
//! returns [`Error::PermissionDenied`](cu_core::Error) and nothing ever prompts. A process may
//! always inspect *itself* (`TreeTarget::App(own pid)`), which AppKit answers in-process on the
//! calling thread — call from the main thread in that case. (AppKit exposes no windows of a
//! process while the screen is locked.)
//!
//! # Windows
//!
//! The same [`AxBackend`] API is implemented over UI Automation: one cache request per
//! element (by default one round trip for a whole application), AX role names mapped from
//! control types ([`uia`]), `RuntimeId`-based ids, pattern-based actions and UIA event
//! handlers feeding the same [`ChangeEvent`]s.
//!
//! # Other platforms
//!
//! Everything compiles and returns [`Error::Unsupported`](cu_core::Error).

pub mod breaker;
pub mod change;
pub mod cull;
pub mod diff;
pub mod error;
pub mod id;
pub mod patch;
pub mod registry;
pub mod uia;
pub mod value;
pub mod walk;

mod config;
pub use change::{
    ChangeCallback, ChangeEvent, ChangeHub, ChangeKind, ChangeMask, ChangeSource, ChangeSubscription,
};
pub use config::{
    ActionMode, AttributeCost, AttributeProfile, AxConfig, RoleClass, SnapshotSource, SnapshotStats,
};
pub use diff::{TreeDelta, TreeDiff};
pub use walk::{Phases, WalkStats};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{AxBackend, EnhancedUi};

#[cfg(windows)]
#[path = "windows/mod.rs"]
mod win;
#[cfg(windows)]
pub use win::{AxBackend, EnhancedUi};

#[cfg(not(any(target_os = "macos", windows)))]
mod stub;
#[cfg(not(any(target_os = "macos", windows)))]
pub use stub::{AxBackend, EnhancedUi};
