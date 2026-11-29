//! macOS accessibility tree snapshots and element actions (AXUIElement).
//!
//! [`AxBackend`] implements [`cu_core::Accessibility`] directly over the `AXUIElement` C API and
//! is built to make full-tree snapshots cheap:
//!
//! * every element costs **one** round trip to the target application for all of its
//!   attributes (`AXUIElementCopyMultipleAttributeValues`), plus one for its action names
//!   unless [`ActionMode`] says otherwise;
//! * the tree is walked breadth-first by several threads sharing one queue, so requests to the
//!   target application are pipelined instead of strictly serial;
//! * with [`TreeOptions::visible_only`](cu_core::TreeOptions) whole subtrees are skipped without
//!   being read: closed menus, minimised windows, rows a table does not list in `AXVisibleRows`,
//!   and anything whose frame falls outside its window, its scroll area or every display;
//! * depth, node and time limits are honoured and reported through
//!   [`Tree::truncated`](cu_core::Tree);
//! * optionally ([`AxConfig::cache_max_age`]) an `AXObserver` per application counts change
//!   notifications, and a snapshot of an application that has posted none since the last one is
//!   served from memory ([`AxBackend::tree_shared`] makes that a reference-count bump).
//!
//! The cost that remains is the target application computing its attributes, which this crate
//! cannot make faster; it can only ask for less (culling, limits) or not ask again (the cache).
//!
//! Element ids are described in [`id`]: a registry handle for speed, plus a child-index path
//! that can be re-resolved after the registry has forgotten the element.
//!
//! # Permissions
//!
//! Reading another application needs the Accessibility permission; without it every call
//! returns [`Error::PermissionDenied`](cu_core::Error) and nothing ever prompts. A process may
//! always inspect *itself* (`TreeTarget::App(own pid)`), which AppKit answers in-process on the
//! calling thread — call from the main thread in that case.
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

#[cfg(not(target_os = "macos"))]
mod stub;
#[cfg(not(target_os = "macos"))]
pub use stub::{AxBackend, EnhancedUi};
