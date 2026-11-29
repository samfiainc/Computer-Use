//! Redaction: keeping secrets out of trajectories.
//!
//! A trajectory holds whatever the agent saw and typed. [`Redaction`] decides, at record time
//! ([`RecordOptions::redaction`](crate::RecordOptions)) or after the fact
//! ([`Trajectory::scrub`](crate::Trajectory::scrub)), what is stored:
//!
//! * **Typed text and set values** follow a [`TextPolicy`]: kept, replaced by a salted hash
//!   marker (`[redacted:1f0e…]`, the default — replays can still check that the *same* text is
//!   typed, without the file containing it), or elided (`[redacted]`).
//! * **Secure fields** (`AXSecureTextField`) never have their values stored, and text or
//!   character keys typed while one has focus are always elided, whatever the text policy.
//! * **Frames** can have rectangles painted over. The rectangles come from a caller-supplied
//!   callback ([`FrameRedactor`]), so a policy engine can plug in without this crate depending
//!   on it. OCR results overlapping a redacted rectangle are dropped too.
//!
//! Redaction runs on the recorder's writer thread, in call order, so it adds nothing to the
//! latency of the calls being recorded. The real values still reach the wrapped backend: only
//! the stored copy is redacted.
//!
//! # What this does not do
//!
//! * The hash marker is for matching, not secrecy: text with little entropy (a PIN, a short
//!   password typed outside a secure field) can be guessed by hashing candidates with the salt
//!   stored in the header. Use [`TextPolicy::Elide`] when the text itself is secret.
//! * Text an agent types as individual key presses outside a secure field is recorded as keys.
//! * Screenshots are stored as captured unless a [`FrameRedactor`] is supplied; accessibility
//!   trees keep non-secure values unless [`Redaction::element_values`] says otherwise.
//! * There is no encryption at rest in this crate; see the crate docs for the recommended
//!   approach.

use std::collections::HashSet;
use std::sync::Arc;

use cu_core::{Action, Element, ElementId, Frame, Key, Modifiers, Point, Rect, TextRegion, Tree};
use serde_json::{json, Map, Value};

use crate::event::{Call, Header};

/// What to store in place of a piece of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextPolicy {
    /// Store the text as is.
    Keep,
    /// Store `[redacted:<hash>]`: a salted 64-bit hash, enough to tell whether two runs typed
    /// the same thing. Not resistant to guessing low-entropy text.
    #[default]
    Hash,
    /// Store `[redacted]`.
    Elide,
}

impl TextPolicy {
    fn name(self) -> &'static str {
        match self {
            TextPolicy::Keep => "keep",
            TextPolicy::Hash => "hash",
            TextPolicy::Elide => "elide",
        }
    }

    fn from_name(s: &str) -> Option<Self> {
        Some(match s {
            "keep" => TextPolicy::Keep,
            "hash" => TextPolicy::Hash,
            "elide" => TextPolicy::Elide,
            _ => return None,
        })
    }
}

/// Returns the rectangles (global points) to paint over in a frame before it is stored.
/// Called on the writer thread, once per distinct frame buffer.
pub type FrameRedactor = Arc<dyn Fn(&Frame) -> Vec<Rect> + Send + Sync>;

/// The marker stored for elided text.
pub const REDACTED: &str = "[redacted]";
const HASH_PREFIX: &str = "[redacted:";
/// The character recorded in place of a key typed into a secure field.
pub const REDACTED_KEY: char = '•';
const META_KEY: &str = "redaction";

/// Redaction settings. The default is private: typed text and set values are stored as salted
/// hashes, secure fields are never stored, frames are untouched.
#[derive(Clone)]
pub struct Redaction {
    /// Text passed to `type_text` (directly or as an action).
    pub typed_text: TextPolicy,
    /// Values passed to `set_value`.
    pub set_values: TextPolicy,
    /// `value`s of elements in recorded trees and element results (secure fields aside).
    pub element_values: TextPolicy,
    /// Never store secure-field values, and elide text and character keys typed while a secure
    /// field has focus. On by default; turning it off is rarely what you want.
    pub secure_fields: bool,
    /// Rectangles to paint over in each stored frame.
    pub frame_regions: Option<FrameRedactor>,
    /// The RGBA colour painted over redacted rectangles.
    pub fill: [u8; 4],
    /// Hash salt. `None` picks a random one per recording (stored in the header so replays can
    /// match); set it to make hashes comparable across recordings.
    pub salt: Option<u64>,
}

impl Default for Redaction {
    fn default() -> Self {
        Redaction {
            typed_text: TextPolicy::Hash,
            set_values: TextPolicy::Hash,
            element_values: TextPolicy::Keep,
            secure_fields: true,
            frame_regions: None,
            fill: [0, 0, 0, 255],
            salt: None,
        }
    }
}

impl std::fmt::Debug for Redaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Redaction")
            .field("typed_text", &self.typed_text)
            .field("set_values", &self.set_values)
            .field("element_values", &self.element_values)
            .field("secure_fields", &self.secure_fields)
            .field("frame_regions", &self.frame_regions.is_some())
            .finish_non_exhaustive()
    }
}

impl Redaction {
    /// Keep all text (secure fields are still protected). For recordings that must be
    /// re-executable — scripts, fixtures of synthetic sessions — and contain nothing private.
    pub fn keep_text() -> Self {
        Redaction { typed_text: TextPolicy::Keep, set_values: TextPolicy::Keep, ..Self::default() }
    }

    /// Store everything as is, secure fields included.
    pub fn none() -> Self {
        Redaction { secure_fields: false, ..Self::keep_text() }
    }

    /// Elide all text: typed text, set values, and every element value.
    pub fn strict() -> Self {
        Redaction {
            typed_text: TextPolicy::Elide,
            set_values: TextPolicy::Elide,
            element_values: TextPolicy::Elide,
            ..Self::default()
        }
    }

    /// Paint over the rectangles `f` returns for each frame.
    pub fn with_frame_regions(mut self, f: impl Fn(&Frame) -> Vec<Rect> + Send + Sync + 'static) -> Self {
        self.frame_regions = Some(Arc::new(f));
        self
    }

    /// Whether these settings change nothing.
    pub fn is_noop(&self) -> bool {
        self.typed_text == TextPolicy::Keep
            && self.set_values == TextPolicy::Keep
            && self.element_values == TextPolicy::Keep
            && !self.secure_fields
            && self.frame_regions.is_none()
    }
}

/// Whether `text` is a redaction marker rather than real text.
pub fn is_redacted(text: &str) -> bool {
    text == REDACTED
        || text
            .strip_prefix(HASH_PREFIX)
            .and_then(|r| r.strip_suffix(']'))
            .is_some_and(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn hash_marker(text: &str, salt: u64) -> String {
    format!("{HASH_PREFIX}{:016x}]", xxhash_rust::xxh3::xxh3_64_with_seed(text.as_bytes(), salt))
}

fn random_salt() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    // std seeds RandomState from the OS; mix in the clock so two recorders in one process differ.
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()),
    );
    h.finish()
}

fn is_secure(e: &Element) -> bool {
    e.role == "AXSecureTextField" || e.subrole.as_deref() == Some("AXSecureTextField")
}

/// The redaction settings a trajectory was recorded with, as far as replay needs them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecordedRedaction {
    pub salt: u64,
}

impl RecordedRedaction {
    pub(crate) fn from_header(h: &Header) -> Option<Self> {
        let salt = h.meta.get(META_KEY)?.get("salt")?.as_str()?;
        Some(RecordedRedaction { salt: u64::from_str_radix(salt, 16).ok()? })
    }
}

/// The text slots of a call: typed text and set values.
fn text_slots(call: &mut Call) -> Option<&mut String> {
    match call {
        Call::TypeText { text } => Some(text),
        Call::SetValue { value, .. } => Some(value),
        Call::Perform { action: Action::TypeText { text } } => Some(text),
        Call::Perform { action: Action::SetValue { value, .. } } => Some(value),
        _ => None,
    }
}

fn key_slot(call: &mut Call) -> Option<(&mut Key, Modifiers)> {
    match call {
        Call::KeyDown { key, modifiers } | Call::KeyUp { key, modifiers } => Some((key, *modifiers)),
        Call::KeyChord { chord } => Some((&mut chord.key, chord.modifiers)),
        Call::Perform { action: Action::Key { chord } } => Some((&mut chord.key, chord.modifiers)),
        Call::Perform { action: Action::KeyDown { key } | Action::KeyUp { key } } => {
            Some((key, Modifiers::NONE))
        }
        _ => None,
    }
}

/// Rewrite the redactable parts of an incoming call so it can be compared with a recorded,
/// redacted one: where the recording holds a marker, the incoming text is replaced by the
/// marker it would have been recorded as.
pub(crate) fn align_with_recorded(recorded: &Call, got: &mut Call, redaction: Option<RecordedRedaction>) {
    let mut rec = recorded.clone();
    if let (Some(r), Some(g)) = (text_slots(&mut rec), text_slots(got)) {
        if r == REDACTED {
            *g = REDACTED.to_string();
        } else if is_redacted(r) && !is_redacted(g) {
            if let Some(red) = redaction {
                *g = hash_marker(g, red.salt);
            }
        }
    }
    if let (Some((r, _)), Some((g, mods))) = (key_slot(&mut rec), key_slot(got)) {
        if *r == Key::Char(REDACTED_KEY) && matches!(g, Key::Char(_)) && !mods.cmd && !mods.ctrl {
            *g = Key::Char(REDACTED_KEY);
        }
    }
}

/// Source buffer, its shape, what it was redacted to, and the rectangles painted.
type LastFrame = (Arc<[u8]>, (u32, u32, usize), Option<Frame>, Vec<Rect>);

/// Applies a [`Redaction`] to a stream of calls, results, and frames, in order. It tracks which
/// elements are secure and whether one of them has focus.
pub struct Redactor {
    cfg: Redaction,
    salt: u64,
    secure_ids: HashSet<ElementId>,
    secure_rects: Vec<Rect>,
    secure_focus: bool,
    /// The last frame buffer seen and what it was redacted to (`None`: nothing to paint).
    last_frame: Option<LastFrame>,
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Redactor")
            .field("cfg", &self.cfg)
            .field("secure_elements", &self.secure_ids.len())
            .field("secure_focus", &self.secure_focus)
            .finish_non_exhaustive()
    }
}

impl Redactor {
    /// A redactor with a fresh random salt (or the configured one).
    pub fn new(cfg: Redaction) -> Self {
        let salt = cfg.salt.unwrap_or_else(random_salt);
        Redactor {
            cfg,
            salt,
            secure_ids: HashSet::new(),
            secure_rects: Vec::new(),
            secure_focus: false,
            last_frame: None,
        }
    }

    /// A redactor continuing the salt already stored in `header` (so re-scrubbing a trajectory
    /// keeps its hash markers comparable), unless the settings pin one.
    pub fn for_header(mut cfg: Redaction, header: &Header) -> Self {
        if cfg.salt.is_none() {
            cfg.salt = RecordedRedaction::from_header(header).map(|r| r.salt);
        }
        Self::new(cfg)
    }

    /// The settings in use.
    pub fn config(&self) -> &Redaction {
        &self.cfg
    }

    /// Whether a secure field is believed to have keyboard focus right now.
    pub fn secure_focus(&self) -> bool {
        self.secure_focus
    }

    /// Describe the settings in `header.meta["redaction"]` (policies and salt; never any text).
    pub fn describe(&self, header: &mut Header) {
        let mut m = Map::new();
        m.insert("typed_text".into(), json!(self.cfg.typed_text.name()));
        m.insert("set_values".into(), json!(self.cfg.set_values.name()));
        m.insert("element_values".into(), json!(self.cfg.element_values.name()));
        m.insert("secure_fields".into(), json!(self.cfg.secure_fields));
        m.insert("frames".into(), json!(self.cfg.frame_regions.is_some()));
        m.insert("salt".into(), json!(format!("{:016x}", self.salt)));
        // Scrubbing can only tighten: keep the stricter of the old and new text policies.
        if let Some(Value::Object(old)) = header.meta.get(META_KEY) {
            for key in ["typed_text", "set_values", "element_values"] {
                let rank = |v: Option<&Value>| {
                    v.and_then(Value::as_str).and_then(TextPolicy::from_name).map_or(0, |p| p as u8)
                };
                if rank(old.get(key)) > rank(m.get(key)) {
                    m.insert(key.into(), old[key].clone());
                }
            }
            for key in ["secure_fields", "frames"] {
                if old.get(key).and_then(Value::as_bool) == Some(true) {
                    m.insert(key.into(), json!(true));
                }
            }
        }
        header.meta.insert(META_KEY.into(), Value::Object(m));
    }

    /// Redact one piece of text under `policy`. Existing markers are left alone.
    pub fn text(&self, text: &str, policy: TextPolicy) -> String {
        if is_redacted(text) {
            return text.to_string();
        }
        match policy {
            TextPolicy::Keep => text.to_string(),
            TextPolicy::Hash => hash_marker(text, self.salt),
            TextPolicy::Elide => REDACTED.to_string(),
        }
    }

    fn apply(&self, slot: &mut String, policy: TextPolicy) {
        if policy != TextPolicy::Keep && !is_redacted(slot) {
            *slot = self.text(slot, policy);
        }
    }

    /// Redact a call's arguments and update the focus model from what the call does.
    pub fn call(&mut self, call: &mut Call) {
        let secure = self.cfg.secure_fields;
        // Focus follows explicit element actions and clicks.
        if let Some(id) = call.element_id() {
            if !matches!(call, Call::SetValue { .. } | Call::Perform { action: Action::SetValue { .. } }) {
                self.secure_focus = self.secure_ids.contains(id);
            }
        }
        let clicked: Option<Point> = match call {
            Call::Click { at, .. } | Call::MouseDown { at, .. } => Some(*at),
            Call::Perform { action: Action::Click { at, .. } | Action::MouseDown { at, .. } } => *at,
            _ => None,
        };
        if let Some(p) = clicked {
            self.secure_focus = self.secure_rects.iter().any(|r| r.contains(p));
        }
        let secure_target = secure && call.element_id().is_some_and(|id| self.secure_ids.contains(id));
        let in_secure = secure && self.secure_focus;
        let (typed, set) = (self.cfg.typed_text, self.cfg.set_values);
        match call {
            Call::TypeText { text } | Call::Perform { action: Action::TypeText { text } } => {
                self.apply(text, if in_secure { TextPolicy::Elide } else { typed });
            }
            Call::SetValue { value, .. } | Call::Perform { action: Action::SetValue { value, .. } } => {
                self.apply(value, if secure_target { TextPolicy::Elide } else { set });
            }
            _ => {}
        }
        if in_secure {
            if let Some((key, mods)) = key_slot(call) {
                // Shortcuts (cmd/ctrl) are not text; everything else typed into a password is.
                if matches!(key, Key::Char(_)) && !mods.cmd && !mods.ctrl {
                    *key = Key::Char(REDACTED_KEY);
                }
            }
        }
    }

    /// Redact an element returned by `element`, `element_at`, or `focused_element`.
    pub fn element(&mut self, e: &mut Element) {
        if e.focused {
            self.secure_focus = is_secure(e);
        }
        self.scrub_element(e);
    }

    fn scrub_element(&mut self, e: &mut Element) {
        let secure = is_secure(e);
        if secure {
            if let Some(id) = &e.id {
                self.secure_ids.insert(id.clone());
            }
            if let Some(f) = e.frame {
                if !self.secure_rects.contains(&f) {
                    self.secure_rects.push(f);
                }
            }
        }
        let policy =
            if secure && self.cfg.secure_fields { TextPolicy::Elide } else { self.cfg.element_values };
        if let Some(v) = &mut e.value {
            if !v.is_empty() {
                self.apply(v, policy);
            }
        }
    }

    /// Redact a tree and refresh the set of known secure fields from it.
    pub fn tree(&mut self, t: &mut Tree) {
        self.secure_rects.clear();
        let mut focused: Option<bool> = None;
        let mut stack: Vec<&mut Element> = vec![&mut t.root];
        while let Some(e) = stack.pop() {
            if e.focused {
                focused = Some(is_secure(e));
            }
            // `scrub_element` needs `&mut self` and `e` is not borrowed from it.
            self.scrub_element(e);
            stack.extend(e.children.iter_mut());
        }
        if let Some(f) = focused {
            self.secure_focus = f;
        }
    }

    /// The rectangles to paint over `frame`, in global points.
    fn regions(&self, frame: &Frame) -> Vec<Rect> {
        self.cfg.frame_regions.as_ref().map_or_else(Vec::new, |f| f(frame))
    }

    /// The frame to store in place of `frame`: a repainted copy, or `None` when nothing in it
    /// needs redacting. The same input buffer is only processed once.
    pub fn frame(&mut self, frame: &Frame) -> Option<Frame> {
        self.cfg.frame_regions.as_ref()?;
        let shape = (frame.width, frame.height, frame.stride);
        if let Some((data, s, out, _)) = &self.last_frame {
            if Arc::ptr_eq(data, &frame.data) && *s == shape {
                return out.as_ref().map(|f| Frame {
                    bounds: frame.bounds,
                    sequence: frame.sequence,
                    captured_at: frame.captured_at,
                    ..f.clone()
                });
            }
        }
        let rects = self.regions(frame);
        let out = paint(frame, &rects, self.cfg.fill);
        self.last_frame = Some((frame.data.clone(), shape, out.clone(), rects));
        out
    }

    /// Drop OCR regions that overlap a redacted rectangle of the frame they were read from.
    pub fn text_regions(&mut self, frame: &Frame, regions: &mut Vec<TextRegion>) {
        if self.cfg.frame_regions.is_none() {
            return;
        }
        let shape = (frame.width, frame.height, frame.stride);
        let rects = match &self.last_frame {
            Some((data, s, _, rects)) if Arc::ptr_eq(data, &frame.data) && *s == shape => rects.clone(),
            _ => self.regions(frame),
        };
        // `intersection`, not `intersects`: like `paint`, a non-finite rectangle covers
        // rather than misses, so text under it is dropped along with its pixels.
        regions.retain(|t| !rects.iter().any(|r| r.intersection(&t.bounds).is_some()));
    }
}

/// Paint `rects` (global points) over a copy of `frame`. `None` when no rectangle touches it.
pub fn paint(frame: &Frame, rects: &[Rect], rgba: [u8; 4]) -> Option<Frame> {
    let px = match frame.format {
        cu_core::PixelFormat::Rgba8 => rgba,
        cu_core::PixelFormat::Bgra8 => [rgba[2], rgba[1], rgba[0], rgba[3]],
    };
    let (w, h) = (frame.width as usize, frame.height as usize);
    // Pixel spans, grown outward so partially covered pixels are painted too. Clipping goes
    // through `Rect::intersection` exactly as cu-safety's redaction does, so the two agree on
    // every rectangle — including non-finite ones, which cover the frame on the side they
    // leave undefined (failing closed) instead of being skipped.
    let spans: Vec<(usize, usize, usize, usize)> = rects
        .iter()
        .filter_map(|r| {
            let r = r.intersection(&frame.bounds)?;
            let (x0, y0) = frame.point_to_pixel(r.origin());
            let (x1, y1) = frame.point_to_pixel(Point::new(r.right(), r.bottom()));
            let clamp = |v: f64, max: usize| if v.is_nan() { 0 } else { v.clamp(0.0, max as f64) as usize };
            let (x0, y0) = (clamp(x0.floor(), w), clamp(y0.floor(), h));
            let (x1, y1) = (clamp(x1.ceil(), w), clamp(y1.ceil(), h));
            (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
        })
        .collect();
    if spans.is_empty() {
        return None;
    }
    let row = w * 4;
    let mut data = Vec::with_capacity(row * h);
    for y in 0..frame.height {
        data.extend_from_slice(frame.row(y));
    }
    for (x0, y0, x1, y1) in spans {
        for y in y0..y1 {
            for p in data[y * row + x0 * 4..y * row + x1 * 4].as_chunks_mut::<4>().0.iter_mut() {
                p.copy_from_slice(&px);
            }
        }
    }
    let mut out = Frame::new(frame.width, frame.height, row, frame.format, frame.bounds, data);
    out.sequence = frame.sequence;
    out.captured_at = frame.captured_at;
    Some(out)
}

/// Whether a call carries redacted text or keys and so cannot be executed again.
pub fn call_is_redacted(call: &Call) -> bool {
    let mut c = call.clone();
    text_slots(&mut c).is_some_and(|t| is_redacted(t))
        || key_slot(&mut c).is_some_and(|(k, _)| *k == Key::Char(REDACTED_KEY))
}

/// Settings for [`Trajectory::scrub`](crate::Trajectory::scrub).
#[derive(Debug, Clone, Default)]
pub struct ScrubOptions {
    /// Policies to apply. Text that is already a redaction marker stays as it is; scrubbing can
    /// tighten a recording but never recover what was removed.
    pub redaction: Redaction,
    /// Literal strings (a name, an e-mail address, a token) to replace with `[redacted]`
    /// wherever they occur in any text of the trajectory: call arguments and results, trees,
    /// notes, reasoning, errors, the title and header metadata. Matching is exact and
    /// case-sensitive. Pixels are not searched; use [`Redaction::frame_regions`] or
    /// `drop_frames` for those.
    pub literals: Vec<String>,
    /// Remove all frame pixels (frame references stay, marked as not stored).
    pub drop_frames: bool,
    /// Remove all accessibility trees.
    pub drop_trees: bool,
    /// Replace the text of notes and reasoning with `[redacted]`.
    pub drop_annotations: bool,
}

impl crate::Trajectory {
    /// Rewrite this trajectory into `sink` with redactions applied, as if it had been recorded
    /// with `opts.redaction` (plus the extra removals in [`ScrubOptions`]). Returns the copy for
    /// [`Sink::Memory`](crate::Sink).
    ///
    /// Only the redacted forms are written: trees are re-serialized, repainted frames are
    /// re-encoded under their new content hash, and blobs no event references are left behind,
    /// so the output contains nothing of what was removed. The original is not modified —
    /// delete it yourself once the scrubbed copy is verified.
    pub fn scrub(&self, opts: &ScrubOptions, sink: &crate::Sink) -> crate::Result<Option<crate::Trajectory>> {
        use crate::event::{Event, EventKind, FrameRef, Outcome, Ret, TreeRef};

        let mut header = self.header.clone();
        let mut redactor = Redactor::for_header(opts.redaction.clone(), &header);
        redactor.describe(&mut header);
        header.meta.insert("scrubbed".into(), json!(true));
        if let Some(title) = &mut header.title {
            for lit in opts.literals.iter().filter(|l| !l.is_empty()) {
                *title = title.replace(lit.as_str(), REDACTED);
            }
        }
        for (key, v) in header.meta.iter_mut() {
            if key != META_KEY {
                scrub_literals(v, &opts.literals);
            }
        }
        let encoder =
            self.codecs().get(&self.header.encoder).cloned().unwrap_or_else(|_| Arc::new(crate::QoiEncoder));
        let mut w = crate::TrajectoryWriter::with_options(
            sink,
            header,
            crate::WriterOptions { encoder, ..crate::WriterOptions::default() },
        )?;
        let repaint = opts.redaction.frame_regions.is_some();

        // Returns the rewritten reference and, when it was decoded, the original frame.
        let frame = |r: &FrameRef,
                     redactor: &mut Redactor,
                     w: &mut crate::TrajectoryWriter|
         -> crate::Result<(FrameRef, Option<Frame>)> {
            let gone =
                |keep_hash: bool| FrameRef { hash: r.hash.filter(|_| keep_hash), stored: false, ..r.clone() };
            let Some(hash) = r.hash else { return Ok((gone(false), None)) };
            if opts.drop_frames {
                // The hash of the original pixels is a fingerprint of them; drop it too.
                return Ok((gone(false), None));
            }
            if !self.has_frame(&hash) {
                return Ok((gone(!repaint), None));
            }
            if !repaint {
                if !w.has_frame(&hash) {
                    for (h, codec, bytes) in self.frame_chain(hash) {
                        let ext = self
                            .codecs()
                            .get(&codec)
                            .map(|c| c.extension().to_string())
                            .unwrap_or(codec.clone());
                        w.copy_frame_blob(h, &codec, &ext, &bytes)?;
                    }
                }
                return Ok((r.clone(), None));
            }
            // Repainting changes the pixels, so the frame is stored again under its new hash.
            // A frame that cannot be decoded cannot be checked, so it is not carried over.
            let Ok(original) = self.frame(r) else { return Ok((gone(false), None)) };
            let painted = redactor.frame(&original);
            let stored = w.add_frame(painted.as_ref().unwrap_or(&original), true)?;
            Ok((stored, Some(original)))
        };
        let tree = |r: &TreeRef, redactor: &mut Redactor, w: &mut crate::TrajectoryWriter| {
            let gone = TreeRef { hash: None, stored: false, ..r.clone() };
            if opts.drop_trees {
                return Ok::<_, crate::RecordError>(gone);
            }
            let Ok(mut t) = self.tree(r) else { return Ok(gone) };
            redactor.tree(&mut t);
            if !opts.literals.is_empty() {
                let Ok(mut v) = serde_json::to_value(&t) else { return Ok(gone) };
                scrub_literals(&mut v, &opts.literals);
                match serde_json::from_value(v) {
                    Ok(scrubbed) => t = scrubbed,
                    Err(_) => return Ok(gone),
                }
            }
            w.add_tree(&t, true)
        };

        for ev in &self.events {
            let mut kind = ev.kind.clone();
            match &mut kind {
                EventKind::Call(c) => {
                    let mut recognized = None;
                    if let Call::Recognize { frame: r } = &mut c.call {
                        let (new, original) = frame(r, &mut redactor, &mut w)?;
                        *r = new;
                        recognized = original;
                    }
                    redactor.call(&mut c.call);
                    match &mut c.result {
                        Outcome::Ok(Ret::Frame(r)) => *r = frame(r, &mut redactor, &mut w)?.0,
                        Outcome::Ok(Ret::Tree(r)) => *r = tree(r, &mut redactor, &mut w)?,
                        Outcome::Ok(Ret::Element(e)) => redactor.element(e),
                        Outcome::Ok(Ret::Text(regions)) => {
                            if opts.drop_frames {
                                regions.clear();
                            } else if let Some(f) = &recognized {
                                redactor.text_regions(f, regions);
                            }
                        }
                        _ => {}
                    }
                }
                EventKind::Frame(obs) => obs.frame = frame(&obs.frame, &mut redactor, &mut w)?.0,
                EventKind::Note { text, .. } | EventKind::Reasoning { text } if opts.drop_annotations => {
                    *text = REDACTED.to_string();
                }
                _ => {}
            }
            let mut out = Event { seq: ev.seq, t_us: ev.t_us, kind };
            if !opts.literals.is_empty() {
                out = scrub_event_literals(out, &opts.literals);
            }
            w.write_event(&out)?;
        }
        let mut out = w.finish_raw()?;
        if let Some(t) = &mut out {
            t.set_codecs(self.codecs().clone());
        }
        Ok(out)
    }
}

/// Apply literal scrubbing to one event through its JSON form, which reaches every string in
/// it. If a literal collides with the event's structure (say, the literal is `click`), the
/// event cannot be kept without keeping the literal, so it is replaced by a note.
fn scrub_event_literals(ev: crate::Event, literals: &[String]) -> crate::Event {
    let removed = |ev: &crate::Event| crate::Event {
        seq: ev.seq,
        t_us: ev.t_us,
        kind: crate::EventKind::Note {
            text: format!("{} event removed by scrub", ev.kind.name()),
            tag: Some("scrub".into()),
        },
    };
    let Ok(Ok(mut v)) = ev.to_json().map(|s| serde_json::from_str::<Value>(&s)) else { return removed(&ev) };
    if !scrub_literals(&mut v, literals) {
        return ev;
    }
    match serde_json::to_string(&v).ok().and_then(|s| crate::Event::from_json(&s).ok()) {
        Some(scrubbed) if scrubbed.seq == ev.seq && scrubbed.kind.name() == ev.kind.name() => scrubbed,
        _ => removed(&ev),
    }
}

/// Replace every occurrence of each literal in every string inside `v` (keys excluded).
pub(crate) fn scrub_literals(v: &mut Value, literals: &[String]) -> bool {
    let mut changed = false;
    match v {
        Value::String(s) => {
            for lit in literals.iter().filter(|l| !l.is_empty()) {
                if s.contains(lit.as_str()) {
                    *s = s.replace(lit.as_str(), REDACTED);
                    changed = true;
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| changed |= scrub_literals(x, literals)),
        Value::Object(o) => o.values_mut().for_each(|x| changed |= scrub_literals(x, literals)),
        _ => {}
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::{mock::MockComputer, KeyChord, MouseButton};

    fn secure_tree() -> Tree {
        let mut pw = Element::new("AXTextField");
        pw.subrole = Some("AXSecureTextField".into());
        pw.id = Some(ElementId::new("pw"));
        pw.value = Some("hunter2".into());
        pw.frame = Some(Rect::new(100.0, 100.0, 200.0, 20.0));
        let mut name = Element::new("AXTextField");
        name.id = Some(ElementId::new("name"));
        name.value = Some("Sam".into());
        name.frame = Some(Rect::new(100.0, 60.0, 200.0, 20.0));
        let mut root = Element::new("AXWindow");
        root.children = vec![name, pw];
        Tree { pid: 1, app_name: "Login".into(), root, truncated: false }
    }

    fn typed(r: &mut Redactor, text: &str) -> String {
        let mut c = Call::TypeText { text: text.into() };
        r.call(&mut c);
        match c {
            Call::TypeText { text } => text,
            _ => unreachable!(),
        }
    }

    #[test]
    fn text_policies() {
        let mut r = Redactor::new(Redaction { salt: Some(7), ..Redaction::default() });
        let a = typed(&mut r, "hello");
        assert!(is_redacted(&a) && a != REDACTED && !a.contains("hello"), "{a}");
        assert_eq!(a, typed(&mut r, "hello"), "same text, same marker");
        assert_ne!(a, typed(&mut r, "hellp"));
        assert_eq!(typed(&mut r, &a), a, "markers are not re-hashed");
        let other = Redactor::new(Redaction { salt: Some(8), ..Redaction::default() });
        assert_ne!(other.text("hello", TextPolicy::Hash), a, "salted");
        assert_ne!(Redactor::new(Redaction::default()).salt, Redactor::new(Redaction::default()).salt);
        let mut keep = Redactor::new(Redaction::keep_text());
        assert_eq!(typed(&mut keep, "hello"), "hello");
        let mut strict = Redactor::new(Redaction::strict());
        assert_eq!(typed(&mut strict, "hello"), REDACTED);
        let mut set = Call::Perform {
            action: Action::SetValue { element: ElementId::new("name"), value: "Sam".into() },
        };
        strict.call(&mut set);
        assert!(serde_json::to_string(&set).unwrap().contains(REDACTED));
        assert!(!is_redacted("[redacted:xyz]") && !is_redacted("plain") && is_redacted(REDACTED));
    }

    #[test]
    fn secure_fields_are_never_stored() {
        // Even with every text policy set to keep.
        let mut r = Redactor::new(Redaction::keep_text());
        let mut tree = secure_tree();
        r.tree(&mut tree);
        let json = serde_json::to_string(&tree).unwrap();
        assert!(!json.contains("hunter2") && json.contains("Sam"), "{json}");
        // Not focused yet: typing is kept.
        assert_eq!(typed(&mut r, "visible"), "visible");
        // Click into the password field, then type: elided. Keys too, but not shortcuts.
        let mut click = Call::Click {
            at: Point::new(150.0, 110.0),
            button: MouseButton::Left,
            count: 1,
            modifiers: Modifiers::NONE,
        };
        r.call(&mut click);
        assert!(r.secure_focus());
        assert_eq!(typed(&mut r, "hunter2"), REDACTED);
        let mut key = Call::KeyChord { chord: KeyChord::new(Key::Char('h'), Modifiers::SHIFT) };
        r.call(&mut key);
        assert_eq!(key, Call::KeyChord { chord: KeyChord::new(Key::Char(REDACTED_KEY), Modifiers::SHIFT) });
        let mut paste = Call::KeyChord { chord: KeyChord::new(Key::Char('v'), Modifiers::CMD) };
        r.call(&mut paste);
        assert_eq!(paste, Call::KeyChord { chord: KeyChord::new(Key::Char('v'), Modifiers::CMD) });
        let mut ret = Call::KeyDown { key: Key::Return, modifiers: Modifiers::NONE };
        r.call(&mut ret);
        assert_eq!(ret, Call::KeyDown { key: Key::Return, modifiers: Modifiers::NONE });
        // set_value on the secure element is elided regardless of focus.
        let mut set = Call::SetValue { id: ElementId::new("pw"), value: "hunter2".into() };
        r.call(&mut set);
        assert_eq!(set, Call::SetValue { id: ElementId::new("pw"), value: REDACTED.into() });
        // Clicking elsewhere, or focusing another element, leaves the secure context.
        let mut away = Call::Focus { id: ElementId::new("name") };
        r.call(&mut away);
        assert_eq!(typed(&mut r, "visible"), "visible");
        let mut press = Call::PerformAction { id: ElementId::new("pw"), action: "AXPress".into() };
        r.call(&mut press);
        assert_eq!(typed(&mut r, "x"), REDACTED);
        // A focused secure element reported by the backend also switches it on.
        let mut r = Redactor::new(Redaction::keep_text());
        let mut el = secure_tree().root.children[1].clone();
        el.focused = true;
        r.element(&mut el);
        assert_eq!(el.value.as_deref(), Some(REDACTED));
        assert_eq!(typed(&mut r, "hunter2"), REDACTED);
        // Opting out stores everything.
        let mut off = Redactor::new(Redaction::none());
        let mut tree = secure_tree();
        off.tree(&mut tree);
        assert!(serde_json::to_string(&tree).unwrap().contains("hunter2"));
    }

    #[test]
    fn paints_frames_and_filters_ocr() {
        let frame = MockComputer::test_pattern(64, 40, Rect::new(100.0, 50.0, 32.0, 20.0));
        // 2 px per point: the rect covers pixels x 4..12, y 2..6.
        let secret = Rect::new(102.0, 51.0, 4.0, 2.0);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = calls.clone();
        let mut r = Redactor::new(Redaction::default().with_frame_regions(move |_| {
            n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            vec![secret, Rect::new(-500.0, -500.0, 10.0, 10.0)]
        }));
        let out = r.frame(&frame).unwrap();
        for y in 0..40 {
            for x in 0..64 {
                let inside = (4..12).contains(&x) && (2..6).contains(&y);
                let want = if inside { [0, 0, 0, 255] } else { frame.rgba(x, y) };
                assert_eq!(out.rgba(x, y), want, "({x}, {y})");
            }
        }
        // Same buffer again: cached, callback not re-run.
        assert_eq!(&r.frame(&frame).unwrap().data[..], &out.data[..]);
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        let mut regions = vec![
            TextRegion { text: "secret".into(), bounds: Rect::new(103.0, 51.5, 2.0, 1.0), confidence: 1.0 },
            TextRegion { text: "public".into(), bounds: Rect::new(120.0, 60.0, 5.0, 2.0), confidence: 1.0 },
        ];
        r.text_regions(&frame, &mut regions);
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].text, "public");
        // Nothing on screen to redact: no copy is made.
        let mut none = Redactor::new(Redaction::default().with_frame_regions(|_| Vec::new()));
        assert!(none.frame(&frame).is_none());
        // Hostile rectangles do not panic.
        let nasty = [
            Rect::new(f64::NAN, 0.0, 10.0, 10.0),
            Rect::new(0.0, 0.0, f64::INFINITY, f64::INFINITY),
            Rect::new(-1e300, -1e300, 2e300, 2e300),
            Rect::new(110.0, 55.0, -5.0, 5.0),
        ];
        let all = paint(&frame, &nasty, [1, 2, 3, 4]).unwrap();
        assert_eq!(all.rgba(63, 39), [1, 2, 3, 4]);
        // Text under a non-finite redaction rectangle goes with its pixels.
        let mut nan = Redactor::new(
            Redaction::default().with_frame_regions(|_| vec![Rect::new(f64::NAN, f64::NAN, 1.0, 1.0)]),
        );
        let mut regions = vec![TextRegion {
            text: "secret".into(),
            bounds: Rect::new(103.0, 51.5, 2.0, 1.0),
            confidence: 1.0,
        }];
        nan.text_regions(&frame, &mut regions);
        assert!(regions.is_empty());
    }

    #[test]
    fn aligns_incoming_calls_with_redacted_recordings() {
        let mut r = Redactor::new(Redaction { salt: Some(99), ..Redaction::default() });
        let mut header = Header::new("qoi");
        r.describe(&mut header);
        let red = RecordedRedaction::from_header(&header);
        assert_eq!(red, Some(RecordedRedaction { salt: 99 }));
        let recorded = Call::TypeText { text: typed(&mut r, "hello") };
        let mut same = Call::TypeText { text: "hello".into() };
        align_with_recorded(&recorded, &mut same, red);
        assert_eq!(same, recorded);
        let mut different = Call::TypeText { text: "goodbye".into() };
        align_with_recorded(&recorded, &mut different, red);
        assert_ne!(different, recorded);
        let elided = Call::TypeText { text: REDACTED.into() };
        let mut any = Call::TypeText { text: "anything".into() };
        align_with_recorded(&elided, &mut any, None);
        assert_eq!(any, elided);
        let rec_key = Call::KeyDown { key: Key::Char(REDACTED_KEY), modifiers: Modifiers::NONE };
        let mut got_key = Call::KeyDown { key: Key::Char('p'), modifiers: Modifiers::NONE };
        align_with_recorded(&rec_key, &mut got_key, None);
        assert_eq!(got_key, rec_key);
        // Describing again (a scrub) never loosens what the header claims.
        let loose = Redactor::for_header(Redaction::keep_text(), &header);
        assert_eq!(loose.salt, 99);
        loose.describe(&mut header);
        assert_eq!(header.meta["redaction"]["typed_text"], "hash");
    }

    #[test]
    fn literal_scrubbing_reaches_nested_strings() {
        let mut v = json!({"a": "my token is abc123", "b": [{"c": "abc123abc123"}], "abc123": 5});
        assert!(scrub_literals(&mut v, &["abc123".into(), String::new()]));
        assert_eq!(
            v,
            json!({"a": "my token is [redacted]", "b": [{"c": "[redacted][redacted]"}], "abc123": 5})
        );
        assert!(!scrub_literals(&mut v, &["zzz".into()]));
    }
}
