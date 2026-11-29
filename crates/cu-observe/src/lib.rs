//! Compact, LLM-ready observations fused from the accessibility tree, OCR and window metadata.
//!
//! Token count and round trips dominate real computer-use latency. A raw accessibility tree is
//! tens of thousands of tokens of layout wrappers; a screenshot is ~1.5k tokens and still has to
//! be grounded. This crate turns raw observations into a few hundred tokens of indexed,
//! actionable elements ("marks") an agent can refer to by number:
//!
//! ```text
//! [3] searchfield "Search" (focused)
//! [4] button "Save"
//! ```
//!
//! Pipeline: [`prune`] the tree → [`marks::extract`] interactive elements in reading order →
//! [`fuse`] OCR text the tree missed → [`render`] in one of several formats under a token budget
//! → [`diff`] against the previous observation so follow-up turns send only what changed.
//! [`observe`] runs the whole pipeline against a [`cu_core::Backend`].

pub mod diff;
pub mod fixtures;
pub mod fuse;
pub mod fuzzy;
pub mod marks;
pub mod observe;
pub mod prune;
pub mod render;
pub mod role;
pub mod tokens;

pub use diff::{diff_marks, match_marks, stabilize, Delta, DeltaRenderOptions, MatchOptions};
pub use fuse::{fuse, FuseOptions, FuseStats};
pub use marks::{Mark, MarkOptions, OverlayBox, Source, States, Target};
pub use observe::{
    observe, observe_with_frame, AppSummary, FocusSummary, Observation, ObservationStats, ObserveOptions,
    OcrMode, Parts, ScreenshotMeta, Timings, WindowSummary,
};
pub use prune::{prune, prune_tree, sort_reading_order, Profile, PruneOptions, PruneStats};
pub use render::{render, Coords, Format, RenderOptions, Rendered};
pub use role::{interaction, short_role, Interaction, Kind, Strength};
pub use tokens::Estimator;
