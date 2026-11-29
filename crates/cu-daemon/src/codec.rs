//! The two payload encodings.
//!
//! * [`Encoding::Json`] — the serde shape of the [`crate::proto`] types.
//! * [`Encoding::Binary`] — a hand-rolled, schema-driven format: LEB128 varints, raw
//!   little-endian floats, length-prefixed UTF-8, one-byte tags. It is specified field by field
//!   in `PROTOCOL.md`; this module is the reference implementation.
//!
//! Decoding never panics and never allocates more than the input could justify, whatever the
//! bytes are.

use cu_core::{
    Action, AppInfo, CaptureOptions, CaptureTarget, DisplayId, DisplayInfo, Element, ElementId, Key,
    KeyChord, Modifiers, MouseButton, Permission, PixelFormat, Point, Rect, TextRegion, Tree, TreeOptions,
    TreeTarget, WindowId, WindowInfo,
};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::proto::{
    ActAndObserve, BatchReport, Call, ClientMessage, Condition, Event, FrameData, FrameInfo, Hello, HelloOk,
    Observation, OcrSource, Permissions, Reply, ServerMessage, ShmRef, Stats, StepResult, StepStatus,
    Subscribe, Topic, Transport, VersionInfo, WaitOutcome, WireError,
};

/// Payload encoding, as carried in the frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Encoding {
    Json = 1,
    Binary = 2,
}

impl Encoding {
    pub fn from_u8(b: u8) -> Option<Encoding> {
        match b {
            1 => Some(Encoding::Json),
            2 => Some(Encoding::Binary),
            _ => None,
        }
    }
}

/// A payload that could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError(pub String);

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DecodeError {}

fn err<T>(msg: impl Into<String>) -> Result<T, DecodeError> {
    Err(DecodeError(msg.into()))
}

/// Deepest element nesting the binary decoder accepts.
pub const MAX_ELEMENT_DEPTH: u32 = 512;

/// Deepest JSON nesting [`decode`] accepts: an element tree [`MAX_ELEMENT_DEPTH`] levels deep
/// (two JSON levels per element) plus the message around it. serde_json's own limit of 128
/// levels would refuse any tree deeper than about 60 elements, which real web content exceeds.
pub const MAX_JSON_NESTING: usize = 2 * MAX_ELEMENT_DEPTH as usize + 64;

/// Stack for decoding JSON nested deeper than serde_json's default limit. Its derived
/// deserializers take several KiB of stack per element level in unoptimised builds.
const DEEP_JSON_STACK: usize = 32 << 20;

/// A message that exists in both encodings.
pub trait Message: Serialize + DeserializeOwned + Bin {
    /// Decode JSON nested deeper than serde_json's default recursion limit (but within
    /// [`MAX_JSON_NESTING`]). The default refuses; [`ServerMessage`] overrides it.
    #[doc(hidden)]
    fn decode_deep_json(_bytes: &[u8]) -> Result<Self, DecodeError> {
        err("JSON nested too deeply")
    }
}
// Client messages never carry trees, so deep JSON from a client is refused outright.
impl Message for ClientMessage {}
// Server messages carry accessibility trees.
impl Message for ServerMessage {
    fn decode_deep_json(bytes: &[u8]) -> Result<Self, DecodeError> {
        deep_json(bytes)
    }
}

/// Maximum nesting of `[`/`{` in a JSON text, ignoring brackets inside strings. Linear, no
/// allocation.
pub fn json_nesting(bytes: &[u8]) -> usize {
    let (mut depth, mut max, mut in_string, mut escaped) = (0usize, 0usize, false, false);
    for &b in bytes {
        if in_string {
            match (escaped, b) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'[' | b'{' => {
                depth += 1;
                max = max.max(depth);
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    max
}

/// The slow path for deep JSON: check the nesting first, then decode without serde_json's
/// recursion limit on a thread with a stack large enough for [`MAX_JSON_NESTING`].
fn deep_json<T: DeserializeOwned + Send>(bytes: &[u8]) -> Result<T, DecodeError> {
    let nesting = json_nesting(bytes);
    if nesting > MAX_JSON_NESTING {
        return err(format!("JSON nested {nesting} levels deep (limit {MAX_JSON_NESTING})"));
    }
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .name("cu-daemon-deep-json".into())
            .stack_size(DEEP_JSON_STACK)
            .spawn_scoped(scope, || {
                let mut de = serde_json::Deserializer::from_slice(bytes);
                de.disable_recursion_limit();
                let value = T::deserialize(&mut de).map_err(|e| DecodeError(e.to_string()))?;
                de.end().map_err(|e| DecodeError(e.to_string()))?;
                Ok(value)
            })
            .map_err(|e| DecodeError(format!("cannot start the deep JSON decoder: {e}")))?;
        worker.join().unwrap_or_else(|_| err("deep JSON decoder failed"))
    })
}

fn is_recursion_limit(e: &serde_json::Error) -> bool {
    e.to_string().starts_with("recursion limit exceeded")
}

/// Append the encoded payload of `msg` to `out`.
pub fn encode<M: Message>(encoding: Encoding, msg: &M, out: &mut Vec<u8>) {
    match encoding {
        Encoding::Binary => msg.put(out),
        Encoding::Json => {
            // Serializing these types into a Vec cannot fail: no maps with non-string keys, no
            // fallible Serialize impls.
            if serde_json::to_writer(&mut *out, msg).is_err() {
                debug_assert!(false, "protocol types always serialize");
            }
        }
    }
}

/// Decode one payload. Trailing bytes are an error.
pub fn decode<M: Message>(encoding: Encoding, bytes: &[u8]) -> Result<M, DecodeError> {
    match encoding {
        Encoding::Json => match serde_json::from_slice(bytes) {
            Ok(msg) => Ok(msg),
            Err(e) if is_recursion_limit(&e) => M::decode_deep_json(bytes),
            Err(e) => Err(DecodeError(e.to_string())),
        },
        Encoding::Binary => {
            let mut r = Reader::new(bytes);
            let msg = M::get(&mut r)?;
            if r.remaining() != 0 {
                return err(format!("{} trailing bytes", r.remaining()));
            }
            Ok(msg)
        }
    }
}

/// Decode a client message the way the server does: like [`decode`], but forgiving about the
/// two things hand-written JSON gets "wrong" — leaving `params` out of a request whose
/// parameters all have defaults, and sending `"params": {}` to a method that takes none.
///
/// The binary decoder runs with an allocation budget ([`client_budget`]): a hostile client
/// cannot turn a payload of tiny elements (a 2-byte `wait` action becomes a 56-byte `Action`)
/// into a gigabyte of heap. JSON payloads have no such amplification worth the name, and the
/// lenient retry only runs on small payloads.
pub fn decode_client(encoding: Encoding, bytes: &[u8]) -> Result<ClientMessage, DecodeError> {
    let strict = match encoding {
        Encoding::Binary => {
            let mut r = Reader::with_budget(bytes, client_budget(bytes.len()));
            let msg = ClientMessage::get(&mut r);
            match msg {
                Ok(_) if r.remaining() != 0 => err(format!("{} trailing bytes", r.remaining())),
                other => other,
            }
        }
        Encoding::Json => decode::<ClientMessage>(encoding, bytes),
    };
    if encoding != Encoding::Json || strict.is_ok() || bytes.len() > LENIENT_RETRY_MAX {
        return strict;
    }
    // Slow path, only after a failure: adjust `params` and try once more.
    let Ok(serde_json::Value::Object(mut object)) = serde_json::from_slice(bytes) else { return strict };
    if object.get("type").and_then(|t| t.as_str()) != Some("request") {
        return strict;
    }
    match object.get("params") {
        None | Some(serde_json::Value::Null) => {
            object.insert("params".into(), serde_json::Value::Object(Default::default()));
        }
        Some(serde_json::Value::Object(params)) if params.is_empty() => {
            object.remove("params");
        }
        Some(_) => return strict,
    }
    serde_json::from_value(serde_json::Value::Object(object)).or(strict)
}

/// Requests big enough to need the lenient retry's second parse are never the hand-written
/// ones it exists for.
const LENIENT_RETRY_MAX: usize = 64 * 1024;

/// Heap a decoded client message may claim, for a payload of `len` bytes: generous for real
/// requests (a 10 000-step batch fits many times over), bounded for hostile ones.
pub fn client_budget(len: usize) -> usize {
    len.saturating_mul(16).saturating_add(1 << 20)
}

/// Best-effort extraction of the request id from a payload that failed to decode, so the
/// server can answer `invalid_request` instead of dropping the connection.
pub fn request_id_hint(encoding: Encoding, bytes: &[u8]) -> Option<u64> {
    id_hint(encoding, bytes, "request", CLIENT_REQUEST)
}

/// The id named by a `cancel` message, without decoding anything else. `None` for every
/// other message.
pub fn cancel_id_hint(encoding: Encoding, bytes: &[u8]) -> Option<u64> {
    id_hint(encoding, bytes, "cancel", CLIENT_CANCEL)
}

fn id_hint(encoding: Encoding, bytes: &[u8], kind: &str, tag: u8) -> Option<u64> {
    match encoding {
        Encoding::Json => {
            #[derive(serde::Deserialize)]
            struct Hint<'a> {
                #[serde(rename = "type", borrow)]
                kind: std::borrow::Cow<'a, str>,
                id: u64,
            }
            let hint: Hint<'_> = serde_json::from_slice(bytes).ok()?;
            (hint.kind == kind).then_some(hint.id)
        }
        Encoding::Binary => {
            let mut r = Reader::new(bytes);
            (r.u8().ok()? == tag).then(|| r.varint().ok()).flatten()
        }
    }
}

/// Cursor over a binary payload.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    /// Heap bytes decoding may still allocate for collections and strings.
    budget: usize,
}

impl<'a> Reader<'a> {
    /// A reader without an allocation budget, for payloads from a trusted peer.
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0, budget: usize::MAX }
    }

    /// A reader that fails once the decoded value would own more than `budget` heap bytes.
    pub fn with_budget(buf: &'a [u8], budget: usize) -> Self {
        Reader { buf, pos: 0, budget }
    }

    /// Account for `n` items of `size` bytes about to be allocated.
    fn charge(&mut self, n: usize, size: usize) -> Result<(), DecodeError> {
        match n.checked_mul(size).and_then(|bytes| self.budget.checked_sub(bytes)) {
            Some(left) => {
                self.budget = left;
                Ok(())
            }
            None => err("message would decode to more memory than its size justifies"),
        }
    }

    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        let b = *self.buf.get(self.pos).ok_or_else(|| DecodeError("unexpected end of payload".into()))?;
        self.pos += 1;
        Ok(b)
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if n > self.remaining() {
            return err("unexpected end of payload");
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn varint(&mut self) -> Result<u64, DecodeError> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.u8()?;
            if shift == 63 && b > 1 {
                return err("varint overflows 64 bits");
            }
            value |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(value);
            }
        }
        err("varint longer than 10 bytes")
    }

    /// A collection length; bounded by the bytes left, since every element takes at least one.
    fn len(&mut self) -> Result<usize, DecodeError> {
        let n = self.varint()?;
        if n > self.remaining() as u64 {
            return err("length exceeds payload");
        }
        Ok(n as usize)
    }
}

fn put_varint(w: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        w.push(v as u8 | 0x80);
        v >>= 7;
    }
    w.push(v as u8);
}

/// Binary encode / decode. Implemented for every protocol type and the `cu-core` types they
/// contain.
pub trait Bin: Sized {
    fn put(&self, w: &mut Vec<u8>);
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError>;
}

impl Bin for u8 {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(*self);
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        r.u8()
    }
}

impl Bin for bool {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(u8::from(*self));
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match r.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            b => err(format!("invalid bool {b}")),
        }
    }
}

macro_rules! bin_unsigned {
    ($($t:ty),*) => {$(
        impl Bin for $t {
            fn put(&self, w: &mut Vec<u8>) {
                put_varint(w, u64::from(*self));
            }
            fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
                <$t>::try_from(r.varint()?).map_err(|_| DecodeError(concat!(stringify!($t), " out of range").into()))
            }
        }
    )*};
}
bin_unsigned!(u16, u32, u64);

macro_rules! bin_signed {
    ($($t:ty),*) => {$(
        impl Bin for $t {
            fn put(&self, w: &mut Vec<u8>) {
                let v = i64::from(*self);
                put_varint(w, ((v << 1) ^ (v >> 63)) as u64);
            }
            fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
                let z = r.varint()?;
                let v = ((z >> 1) as i64) ^ -((z & 1) as i64);
                <$t>::try_from(v).map_err(|_| DecodeError(concat!(stringify!($t), " out of range").into()))
            }
        }
    )*};
}
bin_signed!(i32, i64);

impl Bin for f64 {
    fn put(&self, w: &mut Vec<u8>) {
        w.extend_from_slice(&self.to_le_bytes());
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let mut b = [0u8; 8];
        b.copy_from_slice(r.bytes(8)?);
        Ok(f64::from_le_bytes(b))
    }
}

impl Bin for f32 {
    fn put(&self, w: &mut Vec<u8>) {
        w.extend_from_slice(&self.to_le_bytes());
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let mut b = [0u8; 4];
        b.copy_from_slice(r.bytes(4)?);
        Ok(f32::from_le_bytes(b))
    }
}

fn put_str(w: &mut Vec<u8>, s: &str) {
    put_varint(w, s.len() as u64);
    w.extend_from_slice(s.as_bytes());
}

fn get_str<'a>(r: &mut Reader<'a>) -> Result<&'a str, DecodeError> {
    let n = r.len()?;
    std::str::from_utf8(r.bytes(n)?).map_err(|_| DecodeError("string is not UTF-8".into()))
}

impl Bin for String {
    fn put(&self, w: &mut Vec<u8>) {
        put_str(w, self);
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let s = get_str(r)?;
        r.charge(s.len(), 1)?;
        Ok(s.to_owned())
    }
}

impl<T: Bin> Bin for Option<T> {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            None => w.push(0),
            Some(v) => {
                w.push(1);
                v.put(w);
            }
        }
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match r.u8()? {
            0 => Ok(None),
            1 => Ok(Some(T::get(r)?)),
            b => err(format!("invalid option tag {b}")),
        }
    }
}

impl<T: Bin> Bin for Vec<T> {
    fn put(&self, w: &mut Vec<u8>) {
        put_varint(w, self.len() as u64);
        for v in self {
            v.put(w);
        }
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let n = r.len()?;
        r.charge(n, std::mem::size_of::<T>())?;
        let mut out = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            out.push(T::get(r)?);
        }
        Ok(out)
    }
}

/// Field-by-field codec for a struct whose fields are all [`Bin`].
macro_rules! bin_struct {
    ($t:ident { $($f:ident),* $(,)? }) => {
        impl Bin for $t {
            fn put(&self, w: &mut Vec<u8>) {
                $(self.$f.put(w);)*
            }
            fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
                Ok($t { $($f: Bin::get(r)?),* })
            }
        }
    };
}

/// Tag-byte codec for an enum made of unit, newtype and struct variants.
macro_rules! bin_enum {
    ($t:ident {
        unit { $($uc:literal => $uv:ident),* $(,)? }
        newtype { $($nc:literal => $nv:ident),* $(,)? }
        fields { $($sc:literal => $sv:ident { $($f:ident),* }),* $(,)? }
    }) => {
        impl Bin for $t {
            fn put(&self, w: &mut Vec<u8>) {
                match self {
                    $($t::$uv => w.push($uc),)*
                    $($t::$nv(inner) => { w.push($nc); inner.put(w); })*
                    $($t::$sv { $($f),* } => { w.push($sc); $($f.put(w);)* })*
                }
            }
            fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
                Ok(match r.u8()? {
                    $($uc => $t::$uv,)*
                    $($nc => $t::$nv(Bin::get(r)?),)*
                    $($sc => $t::$sv { $($f: Bin::get(r)?),* },)*
                    other => return err(format!(concat!("unknown ", stringify!($t), " tag {}"), other)),
                })
            }
        }
    };
}

// ---- cu-core types -------------------------------------------------------------------------

bin_struct!(Point { x, y });
bin_struct!(Rect { x, y, width, height });

impl Bin for Modifiers {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(
            u8::from(self.cmd)
                | u8::from(self.shift) << 1
                | u8::from(self.alt) << 2
                | u8::from(self.ctrl) << 3
                | u8::from(self.function) << 4,
        );
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let b = r.u8()?;
        if b & !0x1f != 0 {
            return err("unknown modifier bits");
        }
        Ok(Modifiers {
            cmd: b & 1 != 0,
            shift: b & 2 != 0,
            alt: b & 4 != 0,
            ctrl: b & 8 != 0,
            function: b & 16 != 0,
        })
    }
}

impl Bin for MouseButton {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            MouseButton::Left => w.push(0),
            MouseButton::Right => w.push(1),
            MouseButton::Middle => w.push(2),
            MouseButton::Other(n) => w.extend_from_slice(&[3, *n]),
        }
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match r.u8()? {
            0 => MouseButton::Left,
            1 => MouseButton::Right,
            2 => MouseButton::Middle,
            3 => MouseButton::Other(r.u8()?),
            b => return err(format!("unknown mouse button tag {b}")),
        })
    }
}

impl Bin for Key {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            Key::Char(c) => {
                w.push(0);
                put_varint(w, u64::from(u32::from(*c)));
            }
            Key::F(n) => w.extend_from_slice(&[1, *n]),
            Key::Raw(code) => {
                w.push(2);
                code.put(w);
            }
            // Named keys travel by canonical name, so keys added to cu-core later need no
            // protocol change.
            named => {
                w.push(3);
                put_str(w, &named.name());
            }
        }
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match r.u8()? {
            0 => {
                let c = u32::get(r)?;
                Key::Char(char::from_u32(c).ok_or_else(|| DecodeError("invalid char".into()))?)
            }
            1 => Key::F(r.u8()?),
            2 => Key::Raw(u16::get(r)?),
            3 => get_str(r)?.parse().map_err(|e: cu_core::Error| DecodeError(e.to_string()))?,
            b => return err(format!("unknown key tag {b}")),
        })
    }
}

bin_struct!(KeyChord { key, modifiers });

impl Bin for PixelFormat {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(match self {
            PixelFormat::Bgra8 => 0,
            PixelFormat::Rgba8 => 1,
        });
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match r.u8()? {
            0 => Ok(PixelFormat::Bgra8),
            1 => Ok(PixelFormat::Rgba8),
            b => err(format!("unknown pixel format {b}")),
        }
    }
}

impl Bin for Permission {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(match self {
            Permission::ScreenRecording => 0,
            Permission::Accessibility => 1,
            Permission::InputMonitoring => 2,
            Permission::Automation => 3,
        });
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match r.u8()? {
            0 => Permission::ScreenRecording,
            1 => Permission::Accessibility,
            2 => Permission::InputMonitoring,
            3 => Permission::Automation,
            b => return err(format!("unknown permission {b}")),
        })
    }
}

macro_rules! bin_newtype {
    ($($t:ident),*) => {$(
        impl Bin for $t {
            fn put(&self, w: &mut Vec<u8>) {
                self.0.put(w);
            }
            fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
                Ok($t(Bin::get(r)?))
            }
        }
    )*};
}
bin_newtype!(DisplayId, WindowId, ElementId);

bin_enum!(CaptureTarget {
    unit { 0 => MainDisplay }
    newtype { 1 => Display, 2 => Window, 3 => Region }
    fields {}
});
bin_struct!(CaptureOptions { target, max_dimension, show_cursor, max_age_ms });

bin_enum!(TreeTarget {
    unit { 0 => FocusedApp }
    newtype { 1 => App, 2 => Window }
    fields {}
});
bin_struct!(TreeOptions { target, max_depth, max_nodes, visible_only, timeout_ms });

const EL_ID: u16 = 1 << 0;
const EL_SUBROLE: u16 = 1 << 1;
const EL_TITLE: u16 = 1 << 2;
const EL_VALUE: u16 = 1 << 3;
const EL_DESCRIPTION: u16 = 1 << 4;
const EL_IDENTIFIER: u16 = 1 << 5;
const EL_FRAME: u16 = 1 << 6;
const EL_ENABLED: u16 = 1 << 7;
const EL_FOCUSED: u16 = 1 << 8;
const EL_SELECTED: u16 = 1 << 9;
const EL_ACTIONS: u16 = 1 << 10;
const EL_CHILDREN: u16 = 1 << 11;

impl Bin for Element {
    fn put(&self, w: &mut Vec<u8>) {
        let bit = |on: bool, bit: u16| if on { bit } else { 0 };
        let flags = bit(self.id.is_some(), EL_ID)
            | bit(self.subrole.is_some(), EL_SUBROLE)
            | bit(self.title.is_some(), EL_TITLE)
            | bit(self.value.is_some(), EL_VALUE)
            | bit(self.description.is_some(), EL_DESCRIPTION)
            | bit(self.identifier.is_some(), EL_IDENTIFIER)
            | bit(self.frame.is_some(), EL_FRAME)
            | bit(self.enabled, EL_ENABLED)
            | bit(self.focused, EL_FOCUSED)
            | bit(self.selected, EL_SELECTED)
            | bit(!self.actions.is_empty(), EL_ACTIONS)
            | bit(!self.children.is_empty(), EL_CHILDREN);
        flags.put(w);
        put_str(w, &self.role);
        if let Some(id) = &self.id {
            id.put(w);
        }
        for s in [&self.subrole, &self.title, &self.value, &self.description, &self.identifier]
            .into_iter()
            .flatten()
        {
            put_str(w, s);
        }
        if let Some(frame) = &self.frame {
            frame.put(w);
        }
        if !self.actions.is_empty() {
            self.actions.put(w);
        }
        if !self.children.is_empty() {
            self.children.put(w);
        }
    }

    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        // Iterative, with an explicit stack: a hostile or merely very deep tree must not be
        // able to overflow the thread's stack.
        let mut stack: Vec<(Element, usize)> = Vec::new();
        let (mut current, mut pending) = get_element_node(r)?;
        loop {
            if pending > 0 {
                if stack.len() as u32 >= MAX_ELEMENT_DEPTH {
                    return err("element tree too deep");
                }
                stack.push((current, pending));
                (current, pending) = get_element_node(r)?;
                continue;
            }
            // `current` is complete: attach it, and keep closing parents that are now full.
            loop {
                let Some((parent, remaining)) = stack.last_mut() else { return Ok(current) };
                parent.children.push(current);
                *remaining -= 1;
                if *remaining > 0 {
                    (current, pending) = get_element_node(r)?;
                    break;
                }
                current = stack.pop().map(|(parent, _)| parent).unwrap_or_default();
            }
        }
    }
}

/// One element without its children, plus how many children follow.
fn get_element_node(r: &mut Reader<'_>) -> Result<(Element, usize), DecodeError> {
    let flags = u16::get(r)?;
    if flags >= EL_CHILDREN << 1 {
        return err("unknown element flags");
    }
    let has = |bit: u16| flags & bit != 0;
    let role = String::get(r)?;
    let id = if has(EL_ID) { Some(ElementId::get(r)?) } else { None };
    let mut text = |bit: u16| if has(bit) { String::get(r).map(Some) } else { Ok(None) };
    let subrole = text(EL_SUBROLE)?;
    let title = text(EL_TITLE)?;
    let value = text(EL_VALUE)?;
    let description = text(EL_DESCRIPTION)?;
    let identifier = text(EL_IDENTIFIER)?;
    let frame = if has(EL_FRAME) { Some(Rect::get(r)?) } else { None };
    let actions = if has(EL_ACTIONS) { Vec::get(r)? } else { Vec::new() };
    let child_count = if has(EL_CHILDREN) { r.len()? } else { 0 };
    r.charge(child_count, std::mem::size_of::<Element>())?;
    if has(EL_CHILDREN) && child_count == 0 {
        return err("element flags promise children but the count is zero");
    }
    let element = Element {
        id,
        role,
        subrole,
        title,
        value,
        description,
        identifier,
        frame,
        enabled: has(EL_ENABLED),
        focused: has(EL_FOCUSED),
        selected: has(EL_SELECTED),
        actions,
        children: Vec::with_capacity(child_count.min(64)),
    };
    Ok((element, child_count))
}

bin_struct!(Tree { pid, app_name, root, truncated });
bin_struct!(DisplayInfo { id, bounds, scale, is_main, name });
bin_struct!(WindowInfo { id, pid, app_name, title, bounds, layer, on_screen });
bin_struct!(AppInfo { pid, name, bundle_id, path, active, hidden });
bin_struct!(TextRegion { text, bounds, confidence });

/// Tag for an [`Action`] this build has no binary layout for; the body is its JSON form.
const ACTION_JSON: u8 = 255;

impl Bin for Action {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            Action::MouseMove { to } => {
                w.push(0);
                to.put(w);
            }
            Action::Click { at, button, count, modifiers } => {
                w.push(1);
                at.put(w);
                button.put(w);
                count.put(w);
                modifiers.put(w);
            }
            Action::MouseDown { at, button } => {
                w.push(2);
                at.put(w);
                button.put(w);
            }
            Action::MouseUp { at, button } => {
                w.push(3);
                at.put(w);
                button.put(w);
            }
            Action::Drag { path, button, duration_ms } => {
                w.push(4);
                path.put(w);
                button.put(w);
                duration_ms.put(w);
            }
            Action::Scroll { at, dx, dy } => {
                w.push(5);
                at.put(w);
                dx.put(w);
                dy.put(w);
            }
            Action::TypeText { text } => {
                w.push(6);
                put_str(w, text);
            }
            Action::Key { chord } => {
                w.push(7);
                chord.put(w);
            }
            Action::KeyDown { key } => {
                w.push(8);
                key.put(w);
            }
            Action::KeyUp { key } => {
                w.push(9);
                key.put(w);
            }
            Action::Wait { ms } => {
                w.push(10);
                ms.put(w);
            }
            Action::Press { element, action } => {
                w.push(11);
                element.put(w);
                action.put(w);
            }
            Action::SetValue { element, value } => {
                w.push(12);
                element.put(w);
                put_str(w, value);
            }
            Action::Focus { element } => {
                w.push(13);
                element.put(w);
            }
            // `Action` is non-exhaustive: variants added to cu-core later ride as JSON until
            // they get a tag of their own.
            other => {
                w.push(ACTION_JSON);
                put_str(w, &serde_json::to_string(other).unwrap_or_default());
            }
        }
    }

    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match r.u8()? {
            0 => Action::MouseMove { to: Bin::get(r)? },
            1 => Action::Click {
                at: Bin::get(r)?,
                button: Bin::get(r)?,
                count: Bin::get(r)?,
                modifiers: Bin::get(r)?,
            },
            2 => Action::MouseDown { at: Bin::get(r)?, button: Bin::get(r)? },
            3 => Action::MouseUp { at: Bin::get(r)?, button: Bin::get(r)? },
            4 => Action::Drag { path: Bin::get(r)?, button: Bin::get(r)?, duration_ms: Bin::get(r)? },
            5 => Action::Scroll { at: Bin::get(r)?, dx: Bin::get(r)?, dy: Bin::get(r)? },
            6 => Action::TypeText { text: Bin::get(r)? },
            7 => Action::Key { chord: Bin::get(r)? },
            8 => Action::KeyDown { key: Bin::get(r)? },
            9 => Action::KeyUp { key: Bin::get(r)? },
            10 => Action::Wait { ms: Bin::get(r)? },
            11 => Action::Press { element: Bin::get(r)?, action: Bin::get(r)? },
            12 => Action::SetValue { element: Bin::get(r)?, value: Bin::get(r)? },
            13 => Action::Focus { element: Bin::get(r)? },
            ACTION_JSON => {
                serde_json::from_str(get_str(r)?).map_err(|e| DecodeError(format!("action: {e}")))?
            }
            b => return err(format!("unknown action tag {b}")),
        })
    }
}

// ---- protocol types ------------------------------------------------------------------------

bin_enum!(Transport {
    unit { 0 => Auto, 1 => Inline, 2 => Shm, 3 => None }
    newtype {}
    fields {}
});
bin_enum!(Topic {
    unit { 0 => Frames, 1 => Focus, 2 => Apps, 3 => KillSwitch }
    newtype {}
    fields {}
});
bin_enum!(StepStatus {
    unit { 0 => Ok, 1 => Error, 2 => Skipped }
    newtype {}
    fields {}
});
bin_struct!(Hello { protocol_min, protocol_max, client, capabilities, token });
bin_struct!(HelloOk { protocol, server, capabilities, session, pid, max_payload_len, max_blob_len });
bin_struct!(Subscribe { topics, interval_ms, capture, transport });
bin_struct!(ShmRef { name, slot, seq, offset, len });
bin_enum!(FrameData {
    unit { 0 => None }
    newtype { 2 => Shm }
    fields { 1 => Inline { len } }
});
bin_struct!(FrameInfo { frame_id, width, height, stride, format, bounds, captured_at_us, sequence, data });
bin_enum!(OcrSource {
    unit {}
    newtype { 0 => Capture, 1 => FrameId, 2 => Inline }
    fields {}
});
bin_struct!(WireError { code, message, detail, permission, timeout_ms, platform_code });
bin_enum!(Condition {
    unit { 3 => FocusChanged }
    newtype {}
    fields { 0 => Delay { ms }, 1 => FrameChanged { capture }, 2 => FrameStable { quiet_ms, capture } }
});
bin_struct!(ActAndObserve { actions, stop_on_error, until, timeout_ms, poll_ms, capture, transport });
bin_struct!(WaitOutcome { met, waited_us, checks });
bin_struct!(Permissions { screen_recording, accessibility });
bin_struct!(Observation { batch, wait, frame });
bin_struct!(StepResult { status, error, elapsed_us });
bin_struct!(BatchReport { steps, completed, aborted });
bin_struct!(VersionInfo { server, version, protocol, capabilities, methods, pid });
impl Bin for Stats {
    fn put(&self, w: &mut Vec<u8>) {
        let Stats {
            uptime_ms,
            connections,
            connections_total,
            requests,
            errors,
            events_sent,
            busy_us,
            frames_shm,
            frames_shm_reused,
            frames_inline,
            subscriptions,
            kill_switch,
            events_dropped,
        } = self;
        uptime_ms.put(w);
        connections.put(w);
        connections_total.put(w);
        requests.put(w);
        errors.put(w);
        events_sent.put(w);
        busy_us.put(w);
        frames_shm.put(w);
        frames_shm_reused.put(w);
        frames_inline.put(w);
        subscriptions.put(w);
        kill_switch.put(w);
        // Capability `event_drops` only: a trailing field, last in its message.
        if let Some(n) = events_dropped {
            n.put(w);
        }
    }

    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Stats {
            uptime_ms: Bin::get(r)?,
            connections: Bin::get(r)?,
            connections_total: Bin::get(r)?,
            requests: Bin::get(r)?,
            errors: Bin::get(r)?,
            events_sent: Bin::get(r)?,
            busy_us: Bin::get(r)?,
            frames_shm: Bin::get(r)?,
            frames_shm_reused: Bin::get(r)?,
            frames_inline: Bin::get(r)?,
            subscriptions: Bin::get(r)?,
            kill_switch: Bin::get(r)?,
            // `stats` is always the last thing in its message, so anything left is the field.
            events_dropped: if r.remaining() > 0 { Some(Bin::get(r)?) } else { None },
        })
    }
}

bin_enum!(Call {
    unit {
        0 => Ping, 1 => Version, 2 => Stats, 6 => Shutdown,
        10 => Displays, 12 => ScreenPermission, 13 => Permissions,
        20 => CursorPosition,
        40 => IsTrusted, 43 => FocusedElement,
        50 => RunningApps, 51 => FrontmostApp, 52 => Windows,
        34 => ReleaseAll,
    }
    newtype { 3 => Subscribe, 35 => ActAndObserve }
    fields {
        4 => Unsubscribe { subscription },
        5 => SetKillSwitch { engaged, reason },
        11 => Capture { options, transport },
        21 => MouseMove { to },
        22 => MouseDown { at, button, click_count, modifiers },
        23 => MouseUp { at, button, click_count, modifiers },
        24 => MouseDragTo { to, button },
        25 => Scroll { at, dx, dy },
        26 => KeyDown { key, modifiers },
        27 => KeyUp { key, modifiers },
        28 => TypeText { text },
        29 => Click { at, button, count, modifiers },
        30 => KeyChord { chord },
        31 => Drag { path, button, duration_ms },
        32 => Perform { action },
        33 => Batch { actions, stop_on_error },
        41 => Tree { options },
        42 => ElementAt { point },
        44 => Element { id },
        45 => PerformAction { id, action },
        46 => SetValue { id, value },
        47 => Focus { id },
        53 => Launch { app },
        54 => Activate { pid },
        55 => Quit { pid },
        56 => FocusWindow { id },
        57 => Open { target },
        60 => Recognize { source },
        48 => ElementPid { id },
        58 => Hide { pid },
        59 => Unhide { pid },
    }
});

bin_enum!(Reply {
    unit { 0 => Unit }
    newtype {
        2 => Version, 3 => Stats, 5 => Displays, 6 => Frame, 7 => Point, 8 => Bool, 9 => Tree,
        10 => Element, 11 => Apps, 12 => App, 13 => Windows, 14 => Pid, 15 => Text, 16 => Batch,
        17 => MaybePid, 18 => Observation, 19 => MaybeBool, 20 => Permissions,
    }
    fields { 1 => Pong { time_us }, 4 => Subscribed { subscription } }
});

bin_enum!(Event {
    unit {}
    newtype { 0 => Frame }
    fields {
        1 => FocusChanged { app },
        2 => AppLaunched { app },
        3 => AppTerminated { app },
        4 => KillSwitch { engaged, reason },
        5 => Shutdown { reason },
    }
});

const CLIENT_REQUEST: u8 = 2;
const CLIENT_CANCEL: u8 = 3;

bin_enum!(ClientMessage {
    unit {}
    newtype { 1 => Hello }
    fields { 2 => Request { id, call }, 3 => Cancel { id } }
});

bin_enum!(ServerMessage {
    unit {}
    newtype { 1 => HelloOk }
    fields {
        2 => Response { id, reply },
        3 => Error { id, error },
        4 => Event { subscription, seq, event },
        5 => Fatal { error },
    }
});
