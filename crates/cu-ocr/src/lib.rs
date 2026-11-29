//! On-device text recognition via Apple's Vision framework, tuned for screen content.
//!
//! [`VisionOcr`] implements [`cu_core::TextRecognizer`] and adds what agents actually need:
//!
//! * lines with per-word boxes, confidence and alternative candidates ([`OcrResult`]),
//!   sorted in reading order and groupable into paragraphs ([`OcrResult::blocks`]);
//! * search: [`VisionOcr::find_text`] / [`VisionOcr::find_all`] with exact, case-insensitive
//!   and fuzzy matching, returning boxes and click points in global points;
//! * speed: frames are handed to Vision without copying pixels, request objects are pooled
//!   and reused, results are cached per frame, dirty regions can be re-recognised and merged
//!   ([`VisionOcr::recognize_dirty`]), and tall frames can be banded and recognised in
//!   parallel ([`Tiling`]).
//!
//! All coordinates are global logical points (top-left origin, y down), derived from
//! `Frame::bounds`, whatever the frame's pixel scale.
//!
//! ```no_run
//! use cu_ocr::{FindOptions, VisionOcr};
//! # fn demo(frame: &cu_core::Frame) -> cu_core::Result<()> {
//! let ocr = VisionOcr::new();
//! if let Some(m) = ocr.find_text(frame, "Submit", &FindOptions::fuzzy())? {
//!     println!("click at {:?}", m.click_point);
//! }
//! # Ok(()) }
//! ```
//!
//! The search, layout, caching and geometry code is platform-free; on other platforms the
//! recognition calls return [`cu_core::Error::Unsupported`].

mod cache;
mod geometry;
mod identity;
mod index;
mod layout;
mod recognizer;
mod scale;
mod search;
mod tracker;
mod types;
#[cfg(target_os = "macos")]
mod vision;

pub use cache::content_hash;
pub use geometry::{Mapper, PixelRect};
pub use identity::{ChangedRegion, MovedRegion, RegionId, RegionTracker, RemovedRegion, TextDiff};
pub use index::{Direction, Neighbor, RelativeMatch, TextIndex};
pub use layout::{column_order, group_blocks, sort_reading_order, sort_reading_order_columns};
pub use recognizer::VisionOcr;
pub use scale::{downscale, scaled_size};
pub use search::{find_best, find_in_lines, span_bounds, FindOptions, MatchFit, MatchMode, TextMatch};
pub use tracker::{TextTracker, TextUpdate, TrackerOptions, TrackerStats};
pub use types::{
    Candidate, ComputeDevice, OcrOptions, OcrResult, Quad, ReadingOrder, RecognitionLevel, TextBlock,
    TextLine, TextWord, Tiling,
};
