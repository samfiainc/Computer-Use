//! Reverse map of the *current* keyboard layout via Text Input Sources + `UCKeyTranslate`,
//! cached and rebuilt when the layout changes.
//!
//! Checking for a change costs one `TISCopyCurrentKeyboardLayoutInputSource` call (~1–2 µs);
//! a rebuild translates every main-block and keypad key in four modifier states (~50 µs).
//! These TIS calls were verified to work off the main thread on macOS 26.

use std::sync::{Mutex, MutexGuard};

use super::ffi;
use crate::keycode::{is_keypad, kvk, KeyStroke, ModMask, Modifier};
use crate::layout::CharMap;

/// An owned (+1) `TISInputSourceRef`, released on drop.
struct Source(ffi::CFTypeRef);

// SAFETY: CoreFoundation retain/release is thread-safe, and the source is only used for
// identity comparison and read-only property access while the cache lock is held.
unsafe impl Send for Source {}

impl Drop for Source {
    fn drop(&mut self) {
        // SAFETY: we own one reference, obtained from a TISCopy* function.
        unsafe { ffi::CFRelease(self.0) }
    }
}

impl Source {
    fn current() -> Option<Source> {
        // SAFETY: plain C call; returns +1 or null.
        let ptr = unsafe { ffi::TISCopyCurrentKeyboardLayoutInputSource() };
        (!ptr.is_null()).then_some(Source(ptr))
    }

    /// The `UCKeyboardLayout` bytes, borrowed from the source (valid while it lives).
    fn layout_data(&self) -> Option<&[u8]> {
        // SAFETY: `self.0` is a live input source; the property getter follows the Get rule
        // (borrowed), and the CFData stays alive as long as the source does.
        unsafe {
            let data = ffi::TISGetInputSourceProperty(self.0, ffi::kTISPropertyUnicodeKeyLayoutData);
            if data.is_null() {
                return None;
            }
            let ptr = ffi::CFDataGetBytePtr(data);
            let len = ffi::CFDataGetLength(data);
            (!ptr.is_null() && len > 0).then(|| std::slice::from_raw_parts(ptr, len as usize))
        }
    }
}

struct Cached {
    /// Kept alive so its address cannot be reused by a different source (no ABA).
    source: Source,
    data: usize,
    map: CharMap,
}

/// Thread-safe, self-invalidating reverse map of the current layout.
#[derive(Default)]
pub(crate) struct SystemLayout {
    cache: Mutex<Option<Cached>>,
}

impl SystemLayout {
    fn lock(&self) -> MutexGuard<'_, Option<Cached>> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The keystroke producing `c` on the current layout.
    pub(crate) fn lookup(&self, c: char) -> Option<KeyStroke> {
        let mut cache = self.lock();
        let current = Source::current()?;
        let data = current.layout_data().map_or(0, |d| d.as_ptr() as usize);
        let fresh = matches!(&*cache, Some(cached) if cached.source.0 == current.0 && cached.data == data);
        if !fresh {
            let map = current.layout_data().map(build_map).unwrap_or_default();
            *cache = Some(Cached { source: current, data, map });
        }
        cache.as_ref().and_then(|cached| cached.map.get(c))
    }

    /// Drop the cached map; the next lookup rebuilds it.
    pub(crate) fn invalidate(&self) {
        *self.lock() = None;
    }
}

/// Translate one key in one modifier state; `None` for dead keys, control characters, and
/// function-key private-use characters.
fn translate(layout: &[u8], code: u16, uc_mods: u32, kb_type: u32) -> Option<char> {
    let mut dead = 0u32;
    let mut buf = [0u16; 4];
    let mut len = 0usize;
    // SAFETY: `layout` is a complete UCKeyboardLayout from TIS; output pointers are valid for
    // the lengths passed.
    let status = unsafe {
        ffi::UCKeyTranslate(
            layout.as_ptr().cast(),
            code,
            ffi::UC_KEY_ACTION_DOWN,
            uc_mods,
            kb_type,
            0,
            &mut dead,
            buf.len(),
            &mut len,
            buf.as_mut_ptr(),
        )
    };
    if status != 0 || dead != 0 || len == 0 {
        return None;
    }
    let mut chars = char::decode_utf16(buf[..len.min(buf.len())].iter().copied());
    let c = chars.next()?.ok()?;
    if chars.next().is_some() || (c as u32) < 0x20 || c == '\u{7f}' || ('\u{F700}'..='\u{F8FF}').contains(&c) {
        return None;
    }
    Some(c)
}

/// Keys considered for the reverse map, main block first, keypad last.
fn candidate_keys() -> impl Iterator<Item = u16> {
    let usable = |code: &u16| Modifier::from_keycode(*code).is_none() && *code != kvk::CAPS_LOCK;
    let main = (0u16..0x80).filter(move |c| usable(c) && !is_keypad(*c));
    let keypad = (0u16..0x80).filter(|c| is_keypad(*c));
    main.chain(keypad)
}

fn build_map(layout: &[u8]) -> CharMap {
    // SAFETY: plain C getter.
    let kb_type = u32::from(unsafe { ffi::LMGetKbdType() });
    let levels = [
        (0, ModMask::NONE),
        (ffi::UC_SHIFT, ModMask::SHIFT),
        (ffi::UC_OPTION, ModMask::ALT),
        (ffi::UC_SHIFT | ffi::UC_OPTION, ModMask::SHIFT.union(ModMask::ALT)),
    ];
    let mut map = CharMap::default();
    // Main block in every modifier state before the keypad, and fewer modifiers first, so
    // each character maps to the key a person would press.
    let (main, keypad): (Vec<u16>, Vec<u16>) = candidate_keys().partition(|c| !is_keypad(*c));
    for group in [main, keypad] {
        for &(uc, mask) in &levels {
            for &code in &group {
                if let Some(c) = translate(layout, code, uc, kb_type) {
                    map.insert_if_absent(c, KeyStroke::new(code, mask));
                }
            }
        }
    }
    map
}
