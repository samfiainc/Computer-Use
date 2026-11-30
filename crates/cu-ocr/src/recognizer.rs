//! [`VisionOcr`]: the `TextRecognizer` implementation, with caching, dirty-region updates,
//! banding and search helpers.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use cu_core::{Error, Frame, Rect, Result, TextRecognizer, TextRegion};

use crate::cache::{merge_dirty, plan_dirty, FrameKey, ResultCache};
use crate::geometry::{plan_bands, region_to_pixels, PixelRect};
use crate::scale::{downscale, scaled_size};
use crate::search::{find_best, find_in_lines, FindOptions, TextMatch};
use crate::types::{ComputeDevice, OcrOptions, OcrResult, ReadingOrder, RecognitionLevel, TextLine};

/// Padding (points) added around dirty rectangles before re-recognising them.
const DIRTY_PAD: f64 = 4.0;

/// On-device OCR: Apple's Vision framework on macOS, `Windows.Media.Ocr` on Windows.
///
/// * Cheap to share: `Send + Sync`, callable from any thread (Vision does not need the main
///   thread). Concurrent calls each use their own pooled `VNRecognizeTextRequest`.
/// * Caches recent results keyed by `Frame::sequence` (or a pixel hash when the sequence is 0)
///   plus the options, so asking twice about the same frame — e.g. `recognize` then several
///   `find_text` calls — runs Vision once.
/// * On Windows, recognition runs the on-device `Windows.Media.Ocr` engine, with these
///   differences: there is one recognition path, so `level` is ignored and `hybrid` runs a
///   single pass; the engine reports no confidence, so every line gets
///   [`WINDOWS_OCR_CONFIDENCE`](crate::WINDOWS_OCR_CONFIDENCE); word boxes are always
///   measured; `languages` picks the engine (the first installed tag wins, else the user's
///   profile languages, else en-US) and `auto_detect_language`, `language_correction`,
///   `custom_words`, `compute` and `revision` have no effect; `rotated` is never set. Crops
///   larger than `OcrEngine.MaxImageDimension` are downscaled (too wide) and banded (too
///   tall) automatically. With no OCR language pack installed, recognition returns
///   [`Error::Unsupported`] explaining how to add one.
/// * On other targets every recognition call returns [`Error::Unsupported`].
pub struct VisionOcr {
    options: OcrOptions,
    cache: Mutex<ResultCache>,
    #[cfg(target_os = "macos")]
    pool: crate::vision::RequestPool,
    #[cfg(windows)]
    win: crate::winrt_ocr::WinOcr,
}

impl std::fmt::Debug for VisionOcr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VisionOcr").field("options", &self.options).finish_non_exhaustive()
    }
}

impl Default for VisionOcr {
    fn default() -> Self {
        Self::new()
    }
}

impl VisionOcr {
    /// Default cache capacity (results kept).
    pub const DEFAULT_CACHE: usize = 8;

    /// A recogniser with [`OcrOptions::default`] (fast level, no language correction).
    pub fn new() -> Self {
        Self::with_options(OcrOptions::default())
    }

    /// A recogniser whose [`TextRecognizer::recognize`] and search helpers use `options`.
    pub fn with_options(options: OcrOptions) -> Self {
        Self {
            options,
            cache: Mutex::new(ResultCache::new(Self::DEFAULT_CACHE)),
            #[cfg(target_os = "macos")]
            pool: crate::vision::RequestPool::new(),
            #[cfg(windows)]
            win: crate::winrt_ocr::WinOcr::new(),
        }
    }

    /// Keep up to `n` results (0 disables caching).
    pub fn with_cache_capacity(self, n: usize) -> Self {
        *self.lock_cache() = ResultCache::new(n);
        self
    }

    /// The options used by `recognize`, `find_text` and `find_all`.
    pub fn options(&self) -> &OcrOptions {
        &self.options
    }

    /// Whether this platform has an OCR engine (Vision on macOS, `Windows.Media.Ocr` on
    /// Windows). On Windows recognition still needs an OCR language pack; see
    /// [`supported_languages`](Self::supported_languages).
    pub fn is_supported() -> bool {
        cfg!(any(target_os = "macos", windows))
    }

    /// Language codes the engine can recognise at `level`, best first. Vision silently ignores
    /// codes outside this list, so validate user-supplied languages against it.
    ///
    /// On Windows: the installed OCR languages (`OcrEngine.AvailableRecognizerLanguages`,
    /// `level` is ignored), or [`Error::Unsupported`] when no OCR language pack is installed.
    pub fn supported_languages(level: crate::RecognitionLevel) -> Result<Vec<String>> {
        #[cfg(target_os = "macos")]
        {
            crate::vision::supported_languages(level)
        }
        #[cfg(windows)]
        {
            let _ = level;
            crate::winrt_ocr::supported_languages()
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = level;
            Err(unsupported())
        }
    }

    /// `VNRecognizeTextRequest` revisions this system supports (ascending) and the default
    /// one, for [`OcrOptions::revision`].
    pub fn supported_revisions() -> Result<(Vec<usize>, usize)> {
        #[cfg(target_os = "macos")]
        {
            Ok(crate::vision::supported_revisions())
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(unsupported())
        }
    }

    /// The processors each compute stage of text recognition can be pinned to at `level`, as
    /// `(stage, devices)` pairs, for [`OcrOptions::compute`]. Empty before macOS 14, and
    /// always empty on Windows (its engine cannot be pinned).
    pub fn supported_compute_devices(level: RecognitionLevel) -> Result<Vec<(String, Vec<ComputeDevice>)>> {
        #[cfg(target_os = "macos")]
        {
            Ok(crate::vision::supported_compute_devices(level))
        }
        #[cfg(windows)]
        {
            let _ = level;
            Ok(Vec::new())
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = level;
            Err(unsupported())
        }
    }

    /// Whether this OS has an Objective-C class called `name`. Vision's newer Swift-only
    /// requests have no public Objective-C counterpart; this lets diagnostics report what the
    /// runtime actually ships. Always `false` off macOS.
    pub fn has_vision_class(name: &str) -> bool {
        #[cfg(target_os = "macos")]
        {
            crate::vision::class_exists(name)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = name;
            false
        }
    }

    pub fn clear_cache(&self) {
        self.lock_cache().clear();
    }

    fn lock_cache(&self) -> std::sync::MutexGuard<'_, ResultCache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Recognise `frame` with this recogniser's options, using the cache.
    pub fn recognize_full(&self, frame: &Frame) -> Result<Arc<OcrResult>> {
        self.recognize_with(frame, &self.options)
    }

    /// Recognise `frame` with `opts`, using the cache.
    pub fn recognize_with(&self, frame: &Frame, opts: &OcrOptions) -> Result<Arc<OcrResult>> {
        let fp = opts.fingerprint();
        let key = FrameKey::of(frame);
        if let Some(hit) = self.lock_cache().get(&key, fp) {
            return Ok(hit);
        }
        let result = Arc::new(self.recognize_uncached(frame, opts)?);
        self.lock_cache().insert(key, fp, result.clone());
        Ok(result)
    }

    /// Recognise `frame` with `opts`, bypassing the cache entirely.
    pub fn recognize_uncached(&self, frame: &Frame, opts: &OcrOptions) -> Result<OcrResult> {
        let start = Instant::now();
        let area = match opts.region {
            Some(r) => region_to_pixels(frame.bounds, frame.width, frame.height, r),
            None => {
                (frame.width > 0 && frame.height > 0).then(|| PixelRect::new(0, 0, frame.width, frame.height))
            }
        };
        let lines = match area {
            Some(area) => match opts.max_scale.and_then(|s| scaled_size(frame, area, s)) {
                Some((w, h)) => {
                    let small = downscale(frame, area, w, h);
                    self.run_area(&small, PixelRect::new(0, 0, small.width, small.height), opts)?
                }
                None => self.run_area(frame, area, opts)?,
            },
            None => Vec::new(),
        };
        Ok(self.finish(frame, lines, start, opts))
    }

    /// Recognise several regions (global points) of one frame in a single Vision call: one
    /// request per region on a shared image, which avoids the per-call setup that dominates
    /// small crops. The result is aligned with `regions` (regions outside the frame yield no
    /// lines); each list is in reading order. Not cached; `opts.region`, `tiling` and
    /// `max_scale` are ignored.
    pub fn recognize_regions(
        &self,
        frame: &Frame,
        regions: &[Rect],
        opts: &OcrOptions,
    ) -> Result<Vec<Vec<TextLine>>> {
        let crops: Vec<PixelRect> = regions
            .iter()
            .map(|r| {
                region_to_pixels(frame.bounds, frame.width, frame.height, *r)
                    .unwrap_or(PixelRect::new(0, 0, 0, 0))
            })
            .collect();
        let mut out = self.run_batch(frame, &crops, opts)?;
        out.iter_mut().for_each(|lines| order_lines(lines, opts.order));
        Ok(out)
    }

    /// Re-recognise only the `dirty` rectangles (global points) of `frame`, reusing
    /// `previous` — a result for an earlier frame with the same geometry — for everything else.
    ///
    /// Each dirty rectangle is grown to cover any previous line it touches so no line is read
    /// from half its pixels. Use the rectangles a frame differ reports (e.g. `cu-image`).
    pub fn recognize_incremental(
        &self,
        frame: &Frame,
        previous: &OcrResult,
        dirty: &[Rect],
        opts: &OcrOptions,
    ) -> Result<OcrResult> {
        let start = Instant::now();
        if previous.frame_bounds != frame.bounds {
            return Err(Error::InvalidArgument(
                "previous result is for a frame with different bounds".into(),
            ));
        }
        let scope = opts.region.and_then(|r| r.intersection(&frame.bounds)).unwrap_or(frame.bounds);
        // Text flows horizontally: give each dirty rect some slack left and right (relative to
        // its height, i.e. roughly a glyph or two) so a changed word that grew is read whole.
        let clipped: Vec<Rect> = dirty
            .iter()
            .filter_map(|d| {
                let slack = 1.5 * d.height;
                Rect::new(d.x - slack, d.y, d.width + 2.0 * slack, d.height).intersection(&scope)
            })
            .collect();
        let grown = self.recognize_grown(frame, &previous.lines, &clipped, scope, opts)?;
        let lines = merge_dirty(&previous.lines, &grown.regions, grown.fresh);
        Ok(self.finish(frame, lines, start, opts))
    }

    /// The regions to re-read for `dirty` (already clipped to `scope`), before any growth:
    /// padded, grown to whole previous lines and merged.
    pub(crate) fn plan_regions(previous: &[TextLine], dirty: &[Rect], scope: Rect) -> Vec<Rect> {
        plan_dirty(previous, dirty, scope, DIRTY_PAD)
    }

    /// Recognise the regions planned for `dirty`, growing any region whose new text runs past
    /// its edge (the dirty rects were too tight and the crop cut a line) and retrying, a
    /// bounded number of times. Returns the final regions, the lines read in them and the
    /// number of recognition rounds.
    pub(crate) fn recognize_grown(
        &self,
        frame: &Frame,
        previous: &[TextLine],
        dirty: &[Rect],
        scope: Rect,
        opts: &OcrOptions,
    ) -> Result<Grown> {
        let mut regions = Self::plan_regions(previous, dirty, scope);
        let mut rounds = 0;
        loop {
            if regions.is_empty() {
                return Ok(Grown { regions, fresh: Vec::new(), rounds });
            }
            let crops: Vec<PixelRect> = regions
                .iter()
                .map(|r| {
                    region_to_pixels(frame.bounds, frame.width, frame.height, *r)
                        .unwrap_or(PixelRect::new(0, 0, 0, 0))
                })
                .collect();
            let per_region = self.recognize_crops(frame, &crops, opts)?;
            rounds += 1;
            let grown: Vec<Rect> = regions
                .iter()
                .zip(&per_region)
                .map(|(r, lines)| grow_for_cut_lines(frame, *r, lines, scope))
                .collect();
            if rounds == 3 || grown == regions {
                return Ok(Grown { regions, fresh: per_region.into_iter().flatten().collect(), rounds });
            }
            regions = plan_dirty(previous, &grown, scope, 0.0);
        }
    }

    /// Recognise several crops of one frame, honouring `max_scale` (each crop is downscaled on
    /// its own). The result is aligned with `crops`.
    pub(crate) fn recognize_crops(
        &self,
        frame: &Frame,
        crops: &[PixelRect],
        opts: &OcrOptions,
    ) -> Result<Vec<Vec<TextLine>>> {
        let Some(max_scale) = opts.max_scale.filter(|&s| s < 0.98 * frame.scale_x().max(frame.scale_y()))
        else {
            return if crops.len() > 1 {
                self.run_batch(frame, crops, opts)
            } else {
                self.run_each(frame, crops, opts)
            };
        };
        let one = |crop: PixelRect| -> Result<Vec<TextLine>> {
            if crop.width < MIN_CROP_PX || crop.height < MIN_CROP_PX {
                return Ok(Vec::new());
            }
            match scaled_size(frame, crop, max_scale) {
                Some((w, h)) => {
                    let small = downscale(frame, crop, w, h);
                    self.run_one(&small, PixelRect::new(0, 0, small.width, small.height), opts)
                }
                None => self.run_one(frame, crop, opts),
            }
        };
        if crops.len() <= 1 {
            return crops.iter().map(|&c| one(c)).collect();
        }
        std::thread::scope(|s| {
            let handles: Vec<_> = crops.iter().map(|&c| s.spawn(move || one(c))).collect();
            handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(worker_panicked()))).collect()
        })
    }

    /// Like [`recognize_with`](Self::recognize_with), but when the cache holds a result for an
    /// earlier frame of the same geometry and options, only the `dirty` rectangles are
    /// re-recognised and merged into it. Falls back to a full pass otherwise.
    pub fn recognize_dirty(
        &self,
        frame: &Frame,
        dirty: &[Rect],
        opts: &OcrOptions,
    ) -> Result<Arc<OcrResult>> {
        let fp = opts.fingerprint();
        let key = FrameKey::of(frame);
        let (hit, base) = {
            let mut cache = self.lock_cache();
            (cache.get(&key, fp), cache.latest_like(&key, fp))
        };
        if let Some(hit) = hit {
            return Ok(hit);
        }
        let result = match base {
            Some(base) => self.recognize_incremental(frame, &base, dirty, opts)?,
            None => self.recognize_uncached(frame, opts)?,
        };
        let result = Arc::new(result);
        self.lock_cache().insert(key, fp, result.clone());
        Ok(result)
    }

    /// The best match for `query` in `frame` (recognised with this recogniser's options, cached).
    /// See [`find_best`] for the ranking. `Ok(None)` when nothing matches.
    pub fn find_text(&self, frame: &Frame, query: &str, find: &FindOptions) -> Result<Option<TextMatch>> {
        Ok(find_best(&self.recognize_full(frame)?.lines, query, find))
    }

    /// Every match for `query` in `frame`, best first.
    pub fn find_all(&self, frame: &Frame, query: &str, find: &FindOptions) -> Result<Vec<TextMatch>> {
        Ok(find_in_lines(&self.recognize_full(frame)?.lines, query, find))
    }

    /// Find `anchor` in `frame` and describe what lies in `direction` from it — "the value
    /// right of 'Email'", "the field below 'Password'" (see
    /// [`TextIndex::relative`](crate::TextIndex::relative)). The click point is snapped to the
    /// first visible edge in the gap ([`RelativeMatch::snap_to_edge`](crate::RelativeMatch::snap_to_edge)),
    /// so it lands inside an empty field. Uses the cached recognition result; for several
    /// lookups on one frame build a [`TextIndex`](crate::TextIndex) once instead.
    pub fn find_relative(
        &self,
        frame: &Frame,
        anchor: &str,
        direction: crate::Direction,
        find: &FindOptions,
    ) -> Result<Option<crate::RelativeMatch>> {
        let mut found =
            crate::TextIndex::new(&*self.recognize_full(frame)?).relative(anchor, direction, find);
        if let Some(m) = &mut found {
            m.snap_to_edge(frame);
        }
        Ok(found)
    }

    /// Boxes (global points) where Vision sees text, without reading it
    /// (`VNDetectTextRectanglesRequest`). Much cheaper than recognition; useful to decide
    /// whether a changed region needs OCR at all.
    ///
    /// Windows has no detection-only call: this runs recognition with this recogniser's
    /// languages and returns the line boxes, so it costs as much as recognising the area.
    pub fn detect_text_boxes(&self, frame: &Frame, region: Option<Rect>) -> Result<Vec<Rect>> {
        let Some(area) = Self::area(frame, region) else { return Ok(Vec::new()) };
        #[cfg(any(target_os = "macos", windows))]
        {
            #[cfg(target_os = "macos")]
            let mut boxes = crate::vision::detect_text_boxes(frame, area)?;
            #[cfg(windows)]
            let mut boxes: Vec<Rect> =
                self.win.recognize(frame, area, &self.options)?.into_iter().map(|l| l.bounds).collect();
            boxes.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
            Ok(boxes)
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = area;
            Err(unsupported())
        }
    }

    /// Axis-aligned rectangles (global points, with confidence) found by
    /// `VNDetectRectanglesRequest`, e.g. panels, cards, text fields and large buttons.
    ///
    /// `min_size` is the smallest rectangle as a fraction of the shorter image side (Vision's
    /// `minimumSize`). Vision is built for photographed documents: on flat UI it reliably finds
    /// high-contrast bordered boxes and misses borderless controls, so prefer the
    /// accessibility tree when it is available. Not available on Windows ([`Error::Unsupported`]).
    pub fn detect_rectangles(
        &self,
        frame: &Frame,
        region: Option<Rect>,
        min_size: f32,
        max_results: usize,
    ) -> Result<Vec<(Rect, f32)>> {
        let Some(area) = Self::area(frame, region) else { return Ok(Vec::new()) };
        #[cfg(target_os = "macos")]
        {
            crate::vision::detect_rectangles(frame, area, min_size, max_results, 0.0)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (area, min_size, max_results);
            Err(unsupported())
        }
    }

    fn area(frame: &Frame, region: Option<Rect>) -> Option<PixelRect> {
        match region {
            Some(r) => region_to_pixels(frame.bounds, frame.width, frame.height, r),
            None => {
                (frame.width > 0 && frame.height > 0).then(|| PixelRect::new(0, 0, frame.width, frame.height))
            }
        }
    }

    pub(crate) fn finish(
        &self,
        frame: &Frame,
        mut lines: Vec<TextLine>,
        start: Instant,
        opts: &OcrOptions,
    ) -> OcrResult {
        order_lines(&mut lines, opts.order);
        OcrResult { lines, frame_bounds: frame.bounds, sequence: frame.sequence, elapsed: start.elapsed() }
    }

    /// Recognise `area`, banding it first if tiling is enabled and it is tall enough.
    fn run_area(&self, frame: &Frame, area: PixelRect, opts: &OcrOptions) -> Result<Vec<TextLine>> {
        match opts.tiling {
            Some(t) if area.height > t.max_band_px => {
                let bands = plan_bands(area.width, area.height, t.max_band_px, t.overlap_px);
                let crops: Vec<PixelRect> = bands
                    .iter()
                    .map(|(b, _)| PixelRect::new(area.x + b.x, area.y + b.y, b.width, b.height))
                    .collect();
                let cores: Vec<(u32, u32)> =
                    bands.iter().map(|(_, c)| (area.y + c.0, area.y + c.1)).collect();
                self.run_crops(frame, &crops, opts, Some(&cores))
            }
            _ => self.run_crops(frame, &[area], opts, None),
        }
    }

    /// Recognise several crops (in parallel when there is more than one). With `cores`, a
    /// line from crop `i` is kept only if its vertical centre (in frame pixels) lies in
    /// `cores[i]`, which de-duplicates lines seen by two overlapping bands.
    fn run_crops(
        &self,
        frame: &Frame,
        crops: &[PixelRect],
        opts: &OcrOptions,
        cores: Option<&[(u32, u32)]>,
    ) -> Result<Vec<TextLine>> {
        let mut out = Vec::new();
        for (i, lines) in self.run_each(frame, crops, opts)?.into_iter().enumerate() {
            match cores.and_then(|c| c.get(i)) {
                Some(&(top, bottom)) => {
                    let sy = frame.scale_y();
                    out.extend(lines.into_iter().filter(|l| {
                        let cy = (l.bounds.center().y - frame.bounds.y) * sy;
                        cy >= top as f64 && cy < bottom as f64
                    }));
                }
                None => out.extend(lines),
            }
        }
        Ok(out)
    }

    /// Recognise each crop; the result is aligned with `crops`. Crops too small for Vision
    /// yield no lines. Several crops run on parallel threads, one image each.
    fn run_each(&self, frame: &Frame, crops: &[PixelRect], opts: &OcrOptions) -> Result<Vec<Vec<TextLine>>> {
        if crops.len() <= 1 {
            return crops.iter().map(|&c| self.run_one(frame, c, opts)).collect();
        }
        std::thread::scope(|s| {
            let handles: Vec<_> =
                crops.iter().map(|&c| s.spawn(move || self.run_one(frame, c, opts))).collect();
            handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(worker_panicked()))).collect()
        })
    }

    /// Recognise one crop at the configured level, or at both levels in parallel when
    /// `opts.hybrid` is set.
    fn run_one(&self, frame: &Frame, crop: PixelRect, opts: &OcrOptions) -> Result<Vec<TextLine>> {
        if crop.width < MIN_CROP_PX || crop.height < MIN_CROP_PX {
            return Ok(Vec::new());
        }
        // Windows has a single recognition path: a hybrid pass would read the same pixels twice.
        if !opts.hybrid || cfg!(windows) {
            return self.run_level(frame, crop, opts);
        }
        let (fast, accurate) = hybrid_levels(opts);
        let (fast, accurate) = std::thread::scope(|s| {
            let fast = s.spawn(|| self.run_level(frame, crop, &fast));
            let accurate = self.run_level(frame, crop, &accurate);
            (fast.join().unwrap_or_else(|_| Err(worker_panicked())), accurate)
        });
        Ok(merge_hybrid(accurate?, fast?))
    }

    fn run_level(&self, frame: &Frame, crop: PixelRect, opts: &OcrOptions) -> Result<Vec<TextLine>> {
        #[cfg(target_os = "macos")]
        {
            self.pool.recognize(frame, crop, opts, opts.fingerprint())
        }
        #[cfg(windows)]
        {
            self.win.recognize(frame, crop, opts)
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = (frame, crop, opts);
            Err(unsupported())
        }
    }

    /// Recognise each crop as a region of interest of one shared image in one Vision call.
    /// Aligned with `crops`; crops too small for Vision yield no lines.
    /// On Windows, whose engine takes no region of interest, each crop is recognised on its
    /// own (in parallel), which is what the shared image would cost anyway.
    fn run_batch(&self, frame: &Frame, crops: &[PixelRect], opts: &OcrOptions) -> Result<Vec<Vec<TextLine>>> {
        if cfg!(windows) {
            return self.run_each(frame, crops, opts);
        }
        let mut out: Vec<Vec<TextLine>> = vec![Vec::new(); crops.len()];
        let live: Vec<usize> = (0..crops.len())
            .filter(|&i| crops[i].width >= MIN_CROP_PX && crops[i].height >= MIN_CROP_PX)
            .collect();
        if live.is_empty() {
            return Ok(out);
        }
        // The image handed to Vision is the bounding box of the regions, not the whole frame.
        let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
        for &i in &live {
            let c = crops[i];
            (x0, y0, x1, y1) = (x0.min(c.x), y0.min(c.y), x1.max(c.right()), y1.max(c.bottom()));
        }
        let image = PixelRect::new(x0, y0, x1 - x0, y1 - y0);
        let rois: Vec<PixelRect> = live.iter().map(|&i| crops[i]).collect();
        let pass = |o: &OcrOptions| -> Result<Vec<Vec<TextLine>>> {
            #[cfg(target_os = "macos")]
            {
                self.pool.recognize_rois(frame, image, &rois, o, o.fingerprint())
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (frame, image, &rois, o);
                Err(unsupported())
            }
        };
        let results = if opts.hybrid {
            let (fast, accurate) = hybrid_levels(opts);
            let (fast, accurate) = std::thread::scope(|s| {
                let fast = s.spawn(|| pass(&fast));
                let accurate = pass(&accurate);
                (fast.join().unwrap_or_else(|_| Err(worker_panicked())), accurate)
            });
            accurate?.into_iter().zip(fast?).map(|(a, f)| merge_hybrid(a, f)).collect()
        } else {
            pass(opts)?
        };
        for (i, lines) in live.into_iter().zip(results) {
            out[i] = lines;
        }
        Ok(out)
    }
}

/// The outcome of [`VisionOcr::recognize_grown`].
pub(crate) struct Grown {
    /// The regions that were finally recognised (global points).
    pub regions: Vec<Rect>,
    /// Every line read inside them.
    pub fresh: Vec<TextLine>,
    /// Recognition rounds it took (0 when there was nothing to read).
    pub rounds: usize,
}

/// Vision rejects images only a few pixels across.
const MIN_CROP_PX: u32 = 4;

fn worker_panicked() -> Error {
    Error::other("OCR worker panicked")
}

fn order_lines(lines: &mut [TextLine], order: ReadingOrder) {
    match order {
        ReadingOrder::Columns => crate::layout::sort_reading_order_columns(lines),
        ReadingOrder::Rows => crate::layout::sort_reading_order(lines),
    }
}

/// The two single-level option sets a hybrid pass runs.
fn hybrid_levels(opts: &OcrOptions) -> (OcrOptions, OcrOptions) {
    let fast = OcrOptions { level: RecognitionLevel::Fast, hybrid: false, ..opts.clone() };
    let accurate = OcrOptions { level: RecognitionLevel::Accurate, hybrid: false, ..opts.clone() };
    (fast, accurate)
}

/// Union of an accurate and a fast pass over the same pixels: every accurate line, plus each
/// fast line less than half covered by accurate lines (text the accurate level skipped).
///
/// The accurate level's detector can take a column of short stacked labels (a sidebar) for
/// one line of vertical text; it then reports either nothing or a tall, rotated, low-
/// confidence line of garbage over the column. Such a line — rotated by more than 30 degrees
/// with two or more horizontal fast lines inside it — is discarded in favour of the fast lines.
pub(crate) fn merge_hybrid(mut accurate: Vec<TextLine>, fast: Vec<TextLine>) -> Vec<TextLine> {
    accurate.retain(|a| {
        a.angle_degrees().abs() <= 30.0
            || fast.iter().filter(|f| a.bounds.contains(f.bounds.center())).take(2).count() < 2
    });
    let n = accurate.len();
    for line in fast {
        let covered: f64 =
            accurate[..n].iter().filter_map(|a| a.bounds.intersection(&line.bounds)).map(|r| r.area()).sum();
        if covered < 0.5 * line.bounds.area() {
            accurate.push(line);
        }
    }
    accurate
}

/// Thickness (points) of the sliver examined just above or below a region for ink crossing
/// its edge.
const EDGE_STRIP: f64 = 1.5;

/// Whether anything is drawn in `strip` (global points) of `frame`: any pixel that differs
/// visibly from the strip's first.
fn has_ink(frame: &Frame, strip: Rect) -> bool {
    let Some(p) = region_to_pixels(frame.bounds, frame.width, frame.height, strip) else { return false };
    let x = p.x as usize * 4..p.right() as usize * 4;
    let first = &frame.row(p.y)[x.start..x.start + 3];
    (p.y..p.bottom()).any(|y| {
        frame.row(y)[x.clone()]
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| (0..3).map(|c| px[c].abs_diff(first[c]) as u32).sum::<u32>() > 24)
    })
}

/// `region` grown by three line heights on every side where the crop cut a line it read.
///
/// A line counts as cut on a side when it comes close to that edge of the region *and* there
/// is ink in `frame` just outside the edge, next to the line — which tells text that
/// continues past the crop from text that simply starts or ends there. "Close" is 1.2 line
/// heights left and right (Vision usually drops a glyph the crop cut through, so a truncated
/// line stops up to an em short) and a couple of points above and below (a line cut
/// horizontally still reaches the edge). The strip examined is 0.6 line heights wide beside
/// the line (wider than a word space) and a thin sliver above or below it (ink crossing the
/// edge itself, so the next line a few points away does not count); beside the line it is a
/// little taller than the line so even a solid bar shows against its surroundings. Edges on
/// `scope`'s border never grow.
fn grow_for_cut_lines(frame: &Frame, region: Rect, lines: &[TextLine], scope: Rect) -> Rect {
    let (mut l, mut t, mut r, mut b) = (region.x, region.y, region.right(), region.bottom());
    for line in lines {
        let lb = line.bounds;
        let h = lb.height.max(1.0);
        let g = 3.0 * h;
        let tol = (1.2 * h).max(DIRTY_PAD / 2.0);
        let beside = |x: f64| Rect::new(x, lb.y - 0.15 * h, 0.6 * h, 1.3 * h);
        if lb.x - region.x < tol && region.x > scope.x && has_ink(frame, beside(region.x - 0.6 * h)) {
            l = l.min(region.x - g);
        }
        if region.right() - lb.right() < tol
            && region.right() < scope.right()
            && has_ink(frame, beside(region.right()))
        {
            r = r.max(region.right() + g);
        }
        let vtol = DIRTY_PAD / 2.0;
        let across = |y: f64| Rect::new(lb.x, y, lb.width, EDGE_STRIP);
        if lb.y - region.y < vtol && region.y > scope.y && has_ink(frame, across(region.y - EDGE_STRIP)) {
            t = t.min(region.y - g);
        }
        if region.bottom() - lb.bottom() < vtol
            && region.bottom() < scope.bottom()
            && has_ink(frame, across(region.bottom()))
        {
            b = b.max(region.bottom() + g);
        }
    }
    Rect::new(l, t, r - l, b - t).intersection(&scope).unwrap_or(region)
}

#[cfg(not(target_os = "macos"))]
fn unsupported() -> Error {
    Error::Unsupported(if cfg!(windows) {
        "this Vision feature has no Windows.Media.Ocr counterpart".into()
    } else {
        "text recognition is only available on macOS (Vision) and Windows (Windows.Media.Ocr)".into()
    })
}

impl TextRecognizer for VisionOcr {
    /// One region per recognised line, in reading order, using this recogniser's options.
    fn recognize(&self, frame: &Frame) -> Result<Vec<TextRegion>> {
        Ok(self.recognize_full(frame)?.to_regions())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_send_sync_and_object_safe() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<VisionOcr>();
        let _: Arc<dyn TextRecognizer> = Arc::new(VisionOcr::new());
    }

    #[test]
    fn grows_regions_that_cut_text() {
        use cu_core::PixelFormat;
        // A white 1000x200 pt frame at 1x with "ink" (a dark bar on the text row, y 105..115)
        // from x = 115 to `ink_end`.
        let frame = |ink_end: usize| {
            let (w, h) = (1000usize, 200usize);
            let mut data = vec![255u8; w * h * 4];
            for y in 105..115 {
                data[(y * w + 115) * 4..(y * w + ink_end) * 4].fill(20);
            }
            Frame::new(
                w as u32,
                h as u32,
                w * 4,
                PixelFormat::Bgra8,
                Rect::new(0.0, 0.0, 1000.0, 200.0),
                data,
            )
        };
        let scope = Rect::new(0.0, 0.0, 1000.0, 200.0);
        let region = Rect::new(100.0, 100.0, 100.0, 20.0);
        // A line read up to just short of the right edge, with ink continuing past it: the
        // crop cut the word, so grow right by 3 * 10.
        let cut = TextLine::new("Confir", Rect::new(115.0, 105.0, 84.5, 10.0), 1.0);
        assert_eq!(
            grow_for_cut_lines(&frame(230), region, std::slice::from_ref(&cut), scope),
            Rect::new(100.0, 100.0, 130.0, 20.0)
        );
        // The same reading with nothing drawn beyond the edge: the line just ends there.
        assert_eq!(grow_for_cut_lines(&frame(199), region, &[cut], scope), region);
        // Comfortably inside: unchanged whatever lies outside.
        let ok = TextLine::new("Hi", Rect::new(115.0, 105.0, 50.0, 10.0), 1.0);
        assert_eq!(grow_for_cut_lines(&frame(230), region, &[ok], scope), region);
        // Touching the top edge grows upward only if ink continues above the region.
        let tall = TextLine::new("Tall", Rect::new(130.0, 100.5, 40.0, 12.0), 1.0);
        assert_eq!(grow_for_cut_lines(&frame(170), region, std::slice::from_ref(&tall), scope), region);
        let mut above = frame(170);
        let mut data = above.data.to_vec();
        for y in 98..101 {
            data[(y * 1000 + 140) * 4..(y * 1000 + 160) * 4].fill(20);
        }
        above.data = data.into();
        assert_eq!(grow_for_cut_lines(&above, region, &[tall], scope), Rect::new(100.0, 64.0, 100.0, 56.0));
        // An edge on the scope border cannot grow.
        let edge = Rect::new(900.0, 100.0, 100.0, 20.0);
        let at_edge = TextLine::new("x", Rect::new(940.0, 105.0, 59.5, 10.0), 1.0);
        assert_eq!(grow_for_cut_lines(&frame(1000), edge, &[at_edge], scope), edge);
    }

    #[test]
    fn hybrid_adds_only_uncovered_fast_lines() {
        let accurate = vec![TextLine::new("Network Preferences", Rect::new(240.0, 50.0, 200.0, 22.0), 1.0)];
        let fast = vec![
            // Same text seen by both levels (slightly different box): dropped.
            TextLine::new("Network Preferences", Rect::new(241.0, 51.0, 198.0, 20.0), 0.5),
            // A sidebar label only the fast level found: kept.
            TextLine::new("Battery", Rect::new(16.0, 74.0, 45.0, 13.0), 1.0),
        ];
        let merged = merge_hybrid(accurate, fast);
        let texts: Vec<_> = merged.iter().map(|l| (l.text.as_str(), l.confidence)).collect();
        assert_eq!(texts, [("Network Preferences", 1.0), ("Battery", 1.0)]);
    }

    #[test]
    fn hybrid_discards_a_sidebar_misread_as_vertical_text() {
        use crate::types::Quad;
        use cu_core::Point;
        // What the accurate level returns for a column of stacked labels: one tall line of
        // garbage reading bottom to top.
        let mut garbage = TextLine::new("ШЕОНИЕЦ!?", Rect::new(11.0, 0.0, 64.0, 789.0), 0.3);
        garbage.rotated = Some(Quad {
            top_left: Point::new(11.0, 789.0),
            top_right: Point::new(11.0, 0.0),
            bottom_right: Point::new(75.0, 0.0),
            bottom_left: Point::new(75.0, 789.0),
        });
        // A genuinely vertical label with nothing horizontal inside it survives.
        let mut vertical = TextLine::new("Revenue", Rect::new(500.0, 100.0, 14.0, 80.0), 1.0);
        vertical.rotated = garbage.rotated.map(|_| Quad {
            top_left: Point::new(500.0, 180.0),
            top_right: Point::new(500.0, 100.0),
            bottom_right: Point::new(514.0, 100.0),
            bottom_left: Point::new(514.0, 180.0),
        });
        let fast: Vec<TextLine> = ["General", "Appearance", "Bluetooth"]
            .iter()
            .enumerate()
            .map(|(i, t)| TextLine::new(*t, Rect::new(16.0, 46.0 + 24.0 * i as f64, 60.0, 10.0), 0.5))
            .collect();
        let merged = merge_hybrid(vec![garbage, vertical], fast);
        let texts: Vec<_> = merged.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["Revenue", "General", "Appearance", "Bluetooth"]);
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    fn unsupported_off_macos() {
        let f = cu_core::mock::MockComputer::test_pattern(8, 8, Rect::new(0.0, 0.0, 8.0, 8.0));
        assert!(matches!(VisionOcr::new().recognize(&f), Err(Error::Unsupported(_))));
        let ocr = Arc::new(VisionOcr::new());
        let regions = [Rect::new(0.0, 0.0, 8.0, 8.0)];
        assert!(matches!(
            ocr.recognize_regions(&f, &regions, &OcrOptions::hybrid()),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(VisionOcr::supported_revisions(), Err(Error::Unsupported(_))));
        assert!(!VisionOcr::has_vision_class("VNRecognizeTextRequest"));
        let tracker = crate::TextTracker::new(ocr, crate::TrackerOptions::default());
        assert!(matches!(tracker.update(&f), Err(Error::Unsupported(_))));
        assert!(tracker.latest().is_none());
    }
}
