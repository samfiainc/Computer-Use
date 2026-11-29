//! Options and result types. Platform-free.

use std::hash::{Hash, Hasher};
use std::time::Duration;

use cu_core::{Point, Rect, TextRegion};
use serde::{Deserialize, Serialize};

/// Vision's two recognition paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecognitionLevel {
    /// Character-detector path: several times faster, good on crisp UI text, weaker on
    /// small, stylised or low-contrast text. Confidence is coarse (0.3 / 0.5 / 1.0).
    #[default]
    Fast,
    /// Neural path: slower, best quality, supports language correction and per-word boxes.
    Accurate,
}

/// Split very large frames into horizontal bands before recognition.
///
/// Vision downsamples big inputs internally, so small text on 5K/6K frames can be missed.
/// Bands span the full frame width (text lines are never cut horizontally) and overlap
/// vertically so every line lies wholly inside at least one band.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Tiling {
    /// Only tile when the frame is taller than this many pixels; bands are at most this tall.
    pub max_band_px: u32,
    /// Vertical overlap between adjacent bands, in pixels. Should exceed the tallest line.
    pub overlap_px: u32,
}

impl Default for Tiling {
    fn default() -> Self {
        Self { max_band_px: 1600, overlap_px: 96 }
    }
}

/// How to run recognition. The defaults are tuned for screen content and speed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OcrOptions {
    pub level: RecognitionLevel,
    /// BCP-47 language codes in priority order (e.g. `["en-US", "de-DE"]`). Empty keeps
    /// Vision's default (English). Unknown codes are silently ignored by Vision; see
    /// [`VisionOcr::supported_languages`](crate::VisionOcr::supported_languages).
    pub languages: Vec<String>,
    /// Let Vision detect the language (macOS 13+). Costs time; off by default.
    pub auto_detect_language: bool,
    /// Dictionary-based correction (accurate level only). Off by default: UI text is full of
    /// identifiers, paths and numbers that correction "fixes" into words.
    pub language_correction: bool,
    /// Extra vocabulary that biases recognition (only applied with language correction).
    pub custom_words: Vec<String>,
    /// Ignore text shorter than this, in points. Raising it speeds recognition up.
    pub min_text_height: Option<f64>,
    /// Only recognise text inside this rectangle (global points). The crop is done on the
    /// pixel buffer without copying, so this is also the cheapest way to OCR a sub-area.
    pub region: Option<Rect>,
    /// Number of candidate strings to keep per line (1..=10). The first is the line's text.
    pub candidates: usize,
    /// Ask Vision to measure per-word boxes (one extra call per word on multi-word lines;
    /// roughly +10% on the fast level). On by default because it makes sub-line search hits
    /// (and so click points) exact. When off, word boxes are interpolated from the line box by
    /// character count.
    pub word_boxes: bool,
    /// Drop lines below this confidence (0.0..=1.0).
    pub min_confidence: f32,
    /// Band very tall frames; `None` sends the whole frame to Vision in one go.
    pub tiling: Option<Tiling>,
}

impl Default for OcrOptions {
    fn default() -> Self {
        Self {
            level: RecognitionLevel::Fast,
            languages: Vec::new(),
            auto_detect_language: false,
            language_correction: false,
            custom_words: Vec::new(),
            min_text_height: None,
            region: None,
            candidates: 1,
            word_boxes: true,
            min_confidence: 0.0,
            tiling: None,
        }
    }
}

impl OcrOptions {
    /// Fast level, no correction, measured word boxes: the default.
    pub fn fast() -> Self {
        Self::default()
    }

    /// Accurate level, no correction, measured word boxes.
    pub fn accurate() -> Self {
        Self { level: RecognitionLevel::Accurate, ..Self::default() }
    }

    /// Restrict recognition to `region` (global points).
    pub fn with_region(mut self, region: Rect) -> Self {
        self.region = Some(region);
        self
    }

    /// Stable fingerprint of everything that affects recognition output, for cache keys.
    pub(crate) fn fingerprint(&self) -> u64 {
        let mut h = xxhash_rust::xxh3::Xxh3Default::new();
        self.level.hash(&mut h);
        self.languages.hash(&mut h);
        self.auto_detect_language.hash(&mut h);
        self.language_correction.hash(&mut h);
        self.custom_words.hash(&mut h);
        self.min_text_height.map(f64::to_bits).hash(&mut h);
        self.region.map(|r| [r.x, r.y, r.width, r.height].map(f64::to_bits)).hash(&mut h);
        self.candidates.hash(&mut h);
        self.word_boxes.hash(&mut h);
        self.min_confidence.to_bits().hash(&mut h);
        self.tiling.hash(&mut h);
        h.finish()
    }
}

/// One alternative reading of a line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub text: String,
    pub confidence: f32,
}

/// A whitespace-delimited word within a [`TextLine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextWord {
    pub text: String,
    /// Bounds in global points.
    pub bounds: Rect,
    /// Byte range of the word within the line's `text`.
    pub start: usize,
    pub end: usize,
    /// True when Vision measured this box; false when it was interpolated from the line box.
    pub measured: bool,
}

/// One line of recognised text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextLine {
    pub text: String,
    /// Bounds in global points.
    pub bounds: Rect,
    /// 0.0..=1.0. Vision's fast level reports only 0.3, 0.5 or 1.0.
    pub confidence: f32,
    /// Words in order. Boxes are measured by Vision when `word_boxes` was requested,
    /// otherwise interpolated along the line by character count (see `TextWord::measured`).
    pub words: Vec<TextWord>,
    /// Up to `OcrOptions::candidates` readings, best first (the first equals `text`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<Candidate>,
}

impl TextLine {
    /// Build a line whose word boxes are interpolated from the line box.
    pub fn new(text: impl Into<String>, bounds: Rect, confidence: f32) -> Self {
        let text = text.into();
        let words = crate::layout::interpolate_words(&text, bounds);
        Self { text, bounds, confidence, words, candidates: Vec::new() }
    }

    /// Where to click to hit this line.
    pub fn click_point(&self) -> Point {
        self.bounds.center()
    }
}

/// Lines grouped into a paragraph-like block (same column, consistent spacing).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextBlock {
    /// Bounds in global points.
    pub bounds: Rect,
    /// Indices into [`OcrResult::lines`], in reading order.
    pub lines: Vec<usize>,
    /// The block's lines joined with `\n`.
    pub text: String,
}

/// Everything one recognition pass produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrResult {
    /// Lines in reading order (top-to-bottom, then left-to-right within a row).
    pub lines: Vec<TextLine>,
    /// `Frame::bounds` of the source frame.
    pub frame_bounds: Rect,
    /// `Frame::sequence` of the source frame.
    pub sequence: u64,
    /// Wall time spent in Vision (zero for a cache hit's copy of the original timing).
    #[serde(with = "duration_ms")]
    pub elapsed: Duration,
}

impl OcrResult {
    /// All text in reading order, one line per `\n`.
    pub fn text(&self) -> String {
        let mut out = String::with_capacity(self.lines.iter().map(|l| l.text.len() + 1).sum());
        for (i, l) in self.lines.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&l.text);
        }
        out
    }

    /// Group lines into paragraph-like blocks.
    pub fn blocks(&self) -> Vec<TextBlock> {
        crate::layout::group_blocks(&self.lines)
    }

    /// The trait-level view: one [`TextRegion`] per line.
    pub fn to_regions(&self) -> Vec<TextRegion> {
        self.lines
            .iter()
            .map(|l| TextRegion { text: l.text.clone(), bounds: l.bounds, confidence: l.confidence })
            .collect()
    }

    /// Lines whose bounds intersect `area` (global points).
    pub fn lines_in(&self, area: Rect) -> impl Iterator<Item = &TextLine> {
        self.lines.iter().filter(move |l| l.bounds.intersects(&area))
    }

    /// Best match for `query`; see [`crate::find_in_lines`].
    pub fn find(&self, query: &str, opts: &crate::FindOptions) -> Option<crate::TextMatch> {
        crate::search::find_best(&self.lines, query, opts)
    }

    /// Every match for `query`, best first.
    pub fn find_all(&self, query: &str, opts: &crate::FindOptions) -> Vec<crate::TextMatch> {
        crate::search::find_in_lines(&self.lines, query, opts)
    }
}

mod duration_ms {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(d.as_secs_f64() * 1000.0)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        let ms = f64::deserialize(d)?;
        Ok(Duration::from_secs_f64(ms.max(0.0) / 1000.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_tracks_relevant_fields() {
        let a = OcrOptions::default();
        let mut b = a.clone();
        assert_eq!(a.fingerprint(), b.fingerprint());
        b.level = RecognitionLevel::Accurate;
        assert_ne!(a.fingerprint(), b.fingerprint());
        let c = a.clone().with_region(Rect::new(1.0, 2.0, 3.0, 4.0));
        assert_ne!(a.fingerprint(), c.fingerprint());
    }

    #[test]
    fn result_json_round_trips() {
        let r = OcrResult {
            lines: vec![TextLine::new("Hello world", Rect::new(0.0, 0.0, 110.0, 10.0), 1.0)],
            frame_bounds: Rect::new(0.0, 0.0, 100.0, 100.0),
            sequence: 3,
            elapsed: Duration::from_millis(12),
        };
        let json = serde_json::to_string(&r).unwrap();
        let back: OcrResult = serde_json::from_str(&json).unwrap();
        assert_eq!(back.lines, r.lines);
        assert_eq!(back.elapsed, r.elapsed);
        assert_eq!(r.text(), "Hello world");
        assert_eq!(r.to_regions()[0].text, "Hello world");
    }

    #[test]
    fn options_deserialize_with_defaults() {
        let o: OcrOptions = serde_json::from_str(r#"{"level":"accurate"}"#).unwrap();
        assert_eq!(o.level, RecognitionLevel::Accurate);
        assert_eq!(o.candidates, 1);
    }
}
