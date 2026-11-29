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

/// Which processor Vision should run recognition on (`-[VNRequest setComputeDevice:forComputeStage:]`,
/// macOS 14+). A device a request does not support is ignored and Vision chooses, as with `Auto`;
/// see [`VisionOcr::supported_compute_devices`](crate::VisionOcr::supported_compute_devices).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeDevice {
    /// Let Vision choose (its default).
    #[default]
    Auto,
    Cpu,
    Gpu,
    NeuralEngine,
}

/// How recognised lines are ordered in an [`OcrResult`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingOrder {
    /// Column-aware: side-by-side columns whose lines do not line up row by row (a sidebar next
    /// to content, two text columns) are read one after the other; grids whose rows do line up
    /// (tables, label/value forms) are read row by row. See
    /// [`sort_reading_order_columns`](crate::sort_reading_order_columns).
    #[default]
    Columns,
    /// Strictly rows top to bottom, left to right within a row.
    Rows,
}

/// A possibly rotated box: the four corners of a line in global points, named for the text's
/// own orientation (`top_left` is where the first glyph's top is, wherever that is on screen).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Quad {
    pub top_left: Point,
    pub top_right: Point,
    pub bottom_right: Point,
    pub bottom_left: Point,
}

impl Quad {
    /// The quad of an axis-aligned rectangle.
    pub fn from_rect(r: Rect) -> Self {
        Self {
            top_left: Point::new(r.x, r.y),
            top_right: Point::new(r.right(), r.y),
            bottom_right: Point::new(r.right(), r.bottom()),
            bottom_left: Point::new(r.x, r.bottom()),
        }
    }

    /// The corners clockwise from `top_left`.
    pub fn corners(&self) -> [Point; 4] {
        [self.top_left, self.top_right, self.bottom_right, self.bottom_left]
    }

    /// The smallest axis-aligned rectangle containing the quad.
    pub fn bounding_rect(&self) -> Rect {
        let c = self.corners();
        let (x0, x1) = c.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| (lo.min(p.x), hi.max(p.x)));
        let (y0, y1) = c.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| (lo.min(p.y), hi.max(p.y)));
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// Where to click: the intersection of the diagonals' midpoints.
    pub fn center(&self) -> Point {
        let c = self.corners();
        Point::new(c.iter().map(|p| p.x).sum::<f64>() / 4.0, c.iter().map(|p| p.y).sum::<f64>() / 4.0)
    }

    /// Clockwise rotation of the baseline in degrees on screen (y down): 0 for ordinary
    /// horizontal text, 90 for text reading top to bottom, -90 for bottom to top.
    pub fn angle_degrees(&self) -> f64 {
        let (dx, dy) = (self.top_right.x - self.top_left.x, self.top_right.y - self.top_left.y);
        dy.atan2(dx).to_degrees()
    }

    /// Length of the top edge: the text's width along its own baseline.
    pub fn width(&self) -> f64 {
        self.top_left.distance(self.top_right)
    }

    /// Length of the left edge: the text's height across its baseline.
    pub fn height(&self) -> f64 {
        self.top_left.distance(self.bottom_left)
    }

    /// Whether `p` lies inside the quad (convex, either winding).
    pub fn contains(&self, p: Point) -> bool {
        let c = self.corners();
        let mut sign = 0i8;
        for i in 0..4 {
            let (a, b) = (c[i], c[(i + 1) % 4]);
            let cross = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
            let s = if cross > 0.0 {
                1
            } else if cross < 0.0 {
                -1
            } else {
                0
            };
            if s != 0 {
                if sign != 0 && s != sign {
                    return false;
                }
                sign = s;
            }
        }
        true
    }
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
    /// Feed Vision at most this many pixels per point: denser frames (Retina captures are 2.0)
    /// are resampled down first. `None` (the default) sends native pixels. Results stay in
    /// global points either way.
    ///
    /// Measured (`BENCHMARKS.md`): Vision resamples its input itself, so this saves memory but
    /// almost no time. The fast level loses accuracy below 1.75 (9 to 10 pt text first); the
    /// accurate and hybrid levels are unaffected down to 1.25.
    pub max_scale: Option<f64>,
    /// Processor to run on; [`ComputeDevice::Auto`] lets Vision choose.
    pub compute: ComputeDevice,
    /// Pin a `VNRecognizeTextRequest` revision (see
    /// [`VisionOcr::supported_revisions`](crate::VisionOcr::supported_revisions)); `None` or an
    /// unsupported number uses the newest.
    pub revision: Option<usize>,
    /// Run the fast and the accurate level side by side and return the accurate lines plus
    /// every fast line the accurate level has nothing for. `level` is ignored. Costs the two
    /// passes added together (about 25% more than accurate alone): they are issued in
    /// parallel, but Vision does not run concurrent requests any faster.
    pub hybrid: bool,
    /// Line order of the result.
    pub order: ReadingOrder,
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
            max_scale: None,
            compute: ComputeDevice::Auto,
            revision: None,
            hybrid: false,
            order: ReadingOrder::Columns,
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

    /// Fast and accurate levels unioned (see [`OcrOptions::hybrid`]): the most complete reading
    /// of UI text, for about 25% more time than the accurate level.
    pub fn hybrid() -> Self {
        Self { level: RecognitionLevel::Accurate, hybrid: true, ..Self::default() }
    }

    /// Cap the pixel density fed to Vision (see [`OcrOptions::max_scale`]).
    pub fn with_max_scale(mut self, pixels_per_point: f64) -> Self {
        self.max_scale = Some(pixels_per_point);
        self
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
        self.max_scale.map(f64::to_bits).hash(&mut h);
        self.compute.hash(&mut h);
        self.revision.hash(&mut h);
        self.hybrid.hash(&mut h);
        self.order.hash(&mut h);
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
    /// The line's corners when it is rotated by more than about a degree; `None` for ordinary
    /// horizontal text, whose quad is just `bounds` (see [`TextLine::quad`]). `bounds` is always
    /// the axis-aligned box around it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotated: Option<Quad>,
}

impl TextLine {
    /// Build a line whose word boxes are interpolated from the line box.
    pub fn new(text: impl Into<String>, bounds: Rect, confidence: f32) -> Self {
        let text = text.into();
        let words = crate::layout::interpolate_words(&text, bounds);
        Self { text, bounds, confidence, words, candidates: Vec::new(), rotated: None }
    }

    /// Where to click to hit this line.
    pub fn click_point(&self) -> Point {
        self.bounds.center()
    }

    /// The line's four corners: the measured quad for rotated text, else the corners of `bounds`.
    pub fn quad(&self) -> Quad {
        self.rotated.unwrap_or_else(|| Quad::from_rect(self.bounds))
    }

    /// Clockwise rotation of the baseline in degrees (0 for horizontal text).
    pub fn angle_degrees(&self) -> f64 {
        self.rotated.map_or(0.0, |q| q.angle_degrees())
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
    fn quad_geometry() {
        let q = Quad::from_rect(Rect::new(10.0, 20.0, 100.0, 10.0));
        assert_eq!(q.angle_degrees(), 0.0);
        assert_eq!(q.bounding_rect(), Rect::new(10.0, 20.0, 100.0, 10.0));
        assert_eq!(q.center(), Point::new(60.0, 25.0));
        assert!(q.contains(Point::new(50.0, 25.0)) && !q.contains(Point::new(50.0, 35.0)));
        // Text reading top to bottom (rotated 90 degrees clockwise on screen).
        let v = Quad {
            top_left: Point::new(20.0, 0.0),
            top_right: Point::new(20.0, 100.0),
            bottom_right: Point::new(10.0, 100.0),
            bottom_left: Point::new(10.0, 0.0),
        };
        assert!((v.angle_degrees() - 90.0).abs() < 1e-9);
        assert_eq!((v.width(), v.height()), (100.0, 10.0));
        assert_eq!(v.bounding_rect(), Rect::new(10.0, 0.0, 10.0, 100.0));
        assert!(v.contains(Point::new(15.0, 50.0)) && !v.contains(Point::new(25.0, 50.0)));
        let line = TextLine::new("x", Rect::new(0.0, 0.0, 8.0, 8.0), 1.0);
        assert_eq!(line.quad(), Quad::from_rect(line.bounds));
        assert_eq!(line.angle_degrees(), 0.0);
    }

    #[test]
    fn options_deserialize_with_defaults() {
        let o: OcrOptions = serde_json::from_str(r#"{"level":"accurate"}"#).unwrap();
        assert_eq!(o.level, RecognitionLevel::Accurate);
        assert_eq!(o.candidates, 1);
    }
}
