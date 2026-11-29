//! macOS accessibility tree snapshots and element actions (AXUIElement).
//!
//! [`AxBackend`] implements [`cu_core::Accessibility`] directly over the `AXUIElement` C API and
//! is built to make full-tree snapshots cheap:
//!
//! * every element costs **one** IPC round trip for all of its attributes
//!   (`AXUIElementCopyMultipleAttributeValues`), plus one for its action names unless disabled;
//! * subtrees are walked breadth-first by several threads sharing one queue, so requests to the
//!   target application are pipelined instead of strictly serial;
//! * with [`TreeOptions::visible_only`](cu_core::TreeOptions) whole subtrees are skipped without
//!   being read: closed menus, minimised windows, table rows that are not in `AXVisibleRows`,
//!   and anything whose frame falls outside its window, its scroll area or every display;
//! * depth, node and time limits are honoured exactly and reported through
//!   [`Tree::truncated`](cu_core::Tree);
//! * optionally ([`AxConfig::cache_max_age`]) an `AXObserver` per application tracks change
//!   notifications, and a snapshot of an application that has posted none since the last one is
//!   served from memory.
//!
//! Element ids are described in [`id`]: a registry handle for speed, plus a child-index path
//! that can be re-resolved after the registry has forgotten the element.
//!
//! On platforms other than macOS everything compiles and returns
//! [`Error::Unsupported`](cu_core::Error).

pub mod cull;
pub mod error;
pub mod id;
pub mod registry;
pub mod value;
pub mod walk;

mod config;
pub use config::{ActionMode, AxConfig};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{AxBackend, EnhancedUi};

#[cfg(not(target_os = "macos"))]
mod stub;
#[cfg(not(target_os = "macos"))]
pub use stub::{AxBackend, EnhancedUi};
