//! Compact, LLM-ready observations fused from the accessibility tree, OCR and window metadata.
//!
//! Token count and round trips dominate real computer-use latency. A raw accessibility tree is
//! tens of thousands of tokens of layout wrappers; a screenshot is ~1.5k tokens and still has to
//! be grounded. This crate turns raw observations into a few hundred tokens of indexed,
//! actionable elements ("marks") an agent can refer to by number:
//!
//! ```text
//! app: Finder
//! windows: "Documents", "Rust Programming Language" (Safari)
//! window "Documents"
//!   toolbar
//!     [9] button "Back"
//!     [10] button "Forward" (disabled)
//!     [19] searchfield "Search"
//!   outline "list view"
//!     (rows 1–25 of 40 · scroll down for 15 more)
//!     [49] row "report-00.pdf · Nov 1, 2026 at 9:00 AM · 12 KB · PDF Document"
//! ```
//!
//! On the bundled [`fixtures`] the balanced outline is 15–50× smaller than the raw tree as JSON
//! (Finder: 31k → 1.3k tokens; a 10,000-row table: 5.2M → 1.0k; see `tests/golden/sizes.txt`).
//!
//! # Pipeline
//!
//! [`prune()`] the tree → [`marks::extract`] interactive elements in reading order → [`fuse()`]
//! OCR text the tree missed → [`render()`] in one of five formats under a token budget →
//! [`diff`] against the previous observation so follow-up turns send only what changed.
//! [`observe()`] runs the whole pipeline against a [`cu_core::Backend`], tolerating missing
//! permissions.
//!
//! ```
//! use cu_core::mock::MockComputer;
//! use cu_observe::{observe, Format, ObserveOptions, RenderOptions};
//!
//! let mock = MockComputer::new();
//! let obs = observe(&mock.backend(), &ObserveOptions::default());
//! let text = obs.render(&RenderOptions::new(Format::Outline)).text;
//! assert!(text.contains(r#"[2] button "OK""#));
//! // "click 2" → an accessibility press on the OK button.
//! let action = obs.click_action(2).unwrap();
//! assert_eq!(action.kind(), "press");
//! ```
//!
//! # Across turns
//!
//! An agent loop should observe through an [`Observer`]: marks then keep their numbers for as
//! long as the element is on screen (retired numbers are never reused), and each turn after
//! the first renders as a delta when that is the smaller message.
//!
//! # Beyond the element list
//!
//! * Content scrolled out of view is summarised where it is — `(rows 40–60 of 10,000 · scroll
//!   up for 39 more, down for 9,940 more · 2 selected out of view)` — instead of being dumped
//!   or silently dropped ([`prune::HINT_ROLE`]).
//! * [`Observation::affordances`] answers "what can I do here": the modal sheet or menu taking
//!   input, the default and cancel buttons, text entry points, current selection, menus, and
//!   scroll positions.
//! * Under a token budget, [`render()`] keeps the focused element, everything in a modal, text
//!   inputs, selection and the head of every list (the tail when focus is past its end, as in
//!   a chat), and says how much it left out of each container.
//! * [`Observation::crop_suggestions`] names the rectangles worth sending as images: canvases
//!   and other elements that expose nothing, clusters of unlabelled icon buttons, and text only
//!   OCR could see.
//! * Token counts come from [`tokens::heuristic`], an allocation-free model of GPT-4-family
//!   BPE tokenizers measured to within a few percent of a real one.

pub mod afford;
pub mod crops;
pub mod diff;
pub mod fixtures;
pub mod fuse;
pub mod fuzzy;
mod hash;
pub mod marks;
pub mod observe;
pub mod observer;
pub mod prune;
pub mod render;
pub mod role;
pub mod tokens;

pub use afford::Affordances;
pub use crops::{crop_suggestions, CropOptions, CropReason, CropSuggestion};
pub use diff::{diff_marks, match_marks, stabilize, Delta, DeltaRenderOptions, MatchOptions};
pub use fuse::{fuse, FuseOptions, FuseStats};
pub use marks::{Mark, MarkOptions, OverlayBox, Source, States, Target};
pub use observe::{
    observe, observe_with_frame, AppSummary, FocusSummary, Observation, ObservationStats, ObserveOptions,
    OcrMode, Parts, ScreenshotMeta, Timings, WindowSummary,
};
pub use observer::{Observer, TurnText};
pub use prune::{
    prune, prune_owned, prune_report, prune_tree, sort_reading_order, Profile, PruneOptions, PruneStats,
    Pruned,
};
pub use render::{render, Coords, Format, RenderOptions, Rendered};
pub use role::{interaction, short_role, Interaction, Kind, Strength};
pub use tokens::Estimator;
