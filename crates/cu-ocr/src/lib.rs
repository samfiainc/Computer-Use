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
//! * accuracy on real UI: [`OcrOptions::hybrid`] runs both levels and unions them, which
//!   recovers sidebars of short stacked labels that the accurate level misreads as vertical
//!   text; lines come back in column-aware reading order ([`ReadingOrder`]); rotated text
//!   carries its corner [`Quad`];
//! * change-driven recognition: [`TextTracker`] hashes frames in tiles and sends only what
//!   changed to Vision — an unchanged 2560x1600 frame costs about a millisecond — and gives
//!   every line a stable [`RegionId`] with a per-frame [`TextDiff`];
//! * lookups for agents: [`TextIndex`] answers many `find` queries on one frame, hit-tests
//!   points, and resolves text-anchored requests such as "the field right of 'Email'"
//!   ([`TextIndex::relative`], [`VisionOcr::find_relative`]);
//! * every Vision knob, measured (see `BENCHMARKS.md`): [`OcrOptions::max_scale`] to
//!   downscale Retina frames, [`ComputeDevice`], request revision,
//!   [`VisionOcr::recognize_regions`] for several regions in one Vision call. None of them
//!   makes a full pass meaningfully faster on current macOS, and Vision does not scale with
//!   parallel requests (the crate gates them); the speed comes from not re-reading pixels
//!   that did not change.
//!
//! Nothing here needs the main thread or a run loop: every call runs synchronously on the
//! calling thread (plus short-lived scoped worker threads for banding and the hybrid level),
//! and [`VisionOcr`], [`TextTracker`] and [`TextIndex`] are `Send + Sync`.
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
//! On Windows the same API runs the on-device `Windows.Media.Ocr` engine instead of Vision:
//! the frame's pixels are copied once into a `SoftwareBitmap`, frames beyond the engine's
//! `MaxImageDimension` are downscaled or banded, and word boxes come back measured. The engine
//! reports no confidence ([`WINDOWS_OCR_CONFIDENCE`] is used) and has one recognition level;
//! see [`VisionOcr`] for which options apply. It needs an OCR language pack
//! ([`VisionOcr::supported_languages`]).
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
#[cfg_attr(not(windows), allow(dead_code))]
mod winocr;
#[cfg(windows)]
mod winrt_ocr;

pub use cache::content_hash;
pub use geometry::{Mapper, PixelRect};
pub use identity::{ChangedRegion, MovedRegion, RegionId, RegionTracker, RemovedRegion, TextDiff};
pub use index::{Direction, Neighbor, RelativeMatch, TextIndex};
pub use layout::{column_order, group_blocks, sort_reading_order, sort_reading_order_columns};
pub use recognizer::VisionOcr;
pub use scale::{downscale, downscale_box, scaled_size};
pub use search::{find_best, find_in_lines, span_bounds, FindOptions, MatchFit, MatchMode, TextMatch};
pub use tracker::{TextTracker, TextUpdate, TrackerOptions, TrackerStats};
pub use types::{
    Candidate, ComputeDevice, OcrOptions, OcrResult, Quad, ReadingOrder, RecognitionLevel, TextBlock,
    TextLine, TextWord, Tiling,
};
pub use winocr::WINDOWS_OCR_CONFIDENCE;
