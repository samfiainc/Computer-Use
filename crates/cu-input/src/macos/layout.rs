//! Reverse map of the *current* keyboard layout via Text Input Sources + `UCKeyTranslate`,
//! cached and rebuilt when the layout changes.
//!
//! Checking for a change costs one `TISCopyCurrentKeyboardLayoutInputSource` call (~1–2 µs);
//! a rebuild translates every main-block and keypad key in four modifier states.
//!
//! # Threading
//!
//! HIToolbox **aborts the process** if TIS/TSM functions run on two threads at once, and in
//! apps with an `NSApplication` it requires the main thread (AppKit itself calls TSM there).
//! So every TIS call in this crate holds one process-wide lock, and when the host is a UI app
//! and we are off the main thread, the refresh is hopped to the main queue (bounded wait, then
//! fall back to the last known map — or, with none, to Unicode events for characters).

use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::ffi;
use crate::keycode::{is_keypad, kvk, KeyStroke, ModMask, Modifier};
use crate::layout::CharMap;

/// Serializes every TIS/TSM call made by this crate, across all sinks.
static TIS_LOCK: Mutex<()> = Mutex::new(());

/// How long a background thread in a UI app trusts the cached map before asking the main
/// thread to re-check the layout.
const UI_RECHECK: Duration = Duration::from_millis(250);

/// How long a background thread in a UI app waits for the main thread to refresh.
const UI_WAIT: Duration = Duration::from_millis(50);

fn tis_lock() -> MutexGuard<'static, ()> {
    TIS_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// An owned (+1) `TISInputSourceRef`, released on drop.
struct Source(ffi::CFTypeRef);

// SAFETY: CoreFoundation retain/release is thread-safe, and the source is only used for
// identity comparison and property reads, always under `TIS_LOCK`.
unsafe impl Send for Source {}

impl Drop for Source {
    fn drop(&mut self) {
        // SAFETY: we own one reference, obtained from a TISCopy* function.
        unsafe { ffi::CFRelease(self.0) }
    }
}

impl Source {
    /// Caller must hold `TIS_LOCK`.
    fn current() -> Option<Source> {
        // SAFETY: plain C call; returns +1 or null.
        let ptr = unsafe { ffi::TISCopyCurrentKeyboardLayoutInputSource() };
        (!ptr.is_null()).then_some(Source(ptr))
    }

    /// The `UCKeyboardLayout` bytes, borrowed from the source (valid while it lives). Caller
    /// must hold `TIS_LOCK`.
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

#[derive(Default)]
struct CacheState {
    cached: Option<Cached>,
    checked_at: Option<Instant>,
    generation: u64,
    refresh_pending: bool,
}

impl CacheState {
    /// Re-check the current layout and rebuild the map if it changed. Caller must hold
    /// `TIS_LOCK` and be allowed to call TIS on this thread.
    fn refresh(&mut self) {
        self.checked_at = Some(Instant::now());
        // TIS autoreleases a few objects per check; drain them here instead of in the calling
        // thread's implicit pool, which on a worker thread is only emptied when it exits.
        objc2::rc::autoreleasepool(|_| {
            let Some(current) = Source::current() else {
                self.cached = None;
                return;
            };
            let data = current.layout_data().map_or(0, |d| d.as_ptr() as usize);
            let fresh = matches!(&self.cached, Some(c) if c.source.0 == current.0 && c.data == data);
            if !fresh {
                let map = current.layout_data().map(build_map).unwrap_or_default();
                self.cached = Some(Cached { source: current, data, map });
            }
        })
    }

    fn get(&self, c: char) -> Option<KeyStroke> {
        self.cached.as_ref().and_then(|cached| cached.map.get(c))
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<CacheState>,
    refreshed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for Shared {
    /// Every other release of a cached input source happens under `TIS_LOCK` (in `refresh` or
    /// `invalidate`); the last one, when the layout is dropped, must too, since a final
    /// `CFRelease` runs HIToolbox's finalizer. No caller holds `TIS_LOCK` here: the last
    /// reference goes away in `SystemLayout`'s drop or at the end of `refresh_on_main`, after
    /// its lock scope.
    fn drop(&mut self) {
        let _tis = tis_lock();
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        state.cached = None;
    }
}

fn on_main_thread() -> bool {
    // SAFETY: plain C call.
    unsafe { ffi::pthread_main_np() != 0 }
}

/// True when this process has an `NSApplication` (AppKit then owns TSM on the main thread).
fn is_ui_app() -> bool {
    // SAFETY: `NSApp` is a pointer-sized global AppKit writes once at startup, declared as an
    // `AtomicPtr` (same layout as the C pointer). A read can at worst see null just before the
    // app object is created.
    unsafe { !ffi::NSApp.load(Ordering::Acquire).is_null() }
}

extern "C" fn refresh_on_main(ctx: *mut c_void) {
    // SAFETY: `ctx` came from `Arc::into_raw` in `lookup_via_main`; we take that reference back.
    let shared = unsafe { Arc::from_raw(ctx as *const Shared) };
    {
        let _tis = tis_lock();
        let mut st = shared.lock();
        st.refresh();
        st.generation = st.generation.wrapping_add(1);
        st.refresh_pending = false;
    }
    shared.refreshed.notify_all();
}

/// Thread-safe, self-invalidating reverse map of the current layout.
#[derive(Default)]
pub(crate) struct SystemLayout {
    shared: Arc<Shared>,
}

impl SystemLayout {
    /// The keystroke producing `c` on the current layout.
    pub(crate) fn lookup(&self, c: char) -> Option<KeyStroke> {
        if is_ui_app() && !on_main_thread() {
            return self.lookup_via_main(c);
        }
        let _tis = tis_lock();
        let mut st = self.shared.lock();
        st.refresh();
        st.get(c)
    }

    fn lookup_via_main(&self, c: char) -> Option<KeyStroke> {
        let mut st = self.shared.lock();
        if st.cached.is_some() && st.checked_at.is_some_and(|t| t.elapsed() < UI_RECHECK) {
            return st.get(c);
        }
        if st.refresh_pending {
            // The main thread has not serviced the last request yet; don't queue another or
            // block again.
            return st.get(c);
        }
        st.refresh_pending = true;
        let generation = st.generation;
        let ctx = Arc::into_raw(self.shared.clone()) as *mut c_void;
        // SAFETY: `_dispatch_main_q` is the main queue object; `refresh_on_main` takes
        // ownership of `ctx` exactly once.
        unsafe {
            ffi::dispatch_async_f(std::ptr::addr_of!(ffi::_dispatch_main_q).cast(), ctx, refresh_on_main)
        };
        let (st, _) = self
            .shared
            .refreshed
            .wait_timeout_while(st, UI_WAIT, |s| s.generation == generation)
            .unwrap_or_else(|e| e.into_inner());
        st.get(c)
    }

    /// Drop the cached map; the next lookup rebuilds it.
    pub(crate) fn invalidate(&self) {
        let _tis = tis_lock();
        let mut st = self.shared.lock();
        st.cached = None;
        st.checked_at = None;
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
    if chars.next().is_some() || (c as u32) < 0x20 || c == '\u{7f}' || ('\u{F700}'..='\u{F8FF}').contains(&c)
    {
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
