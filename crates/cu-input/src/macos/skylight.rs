//! The private SkyLight per-process route (cargo feature `skylight`).
//!
//! # Read this first
//!
//! * **Private API.** Everything here calls undocumented functions in
//!   `/System/Library/PrivateFrameworks/SkyLight.framework`. Apple can rename, remove or change
//!   them in any macOS release, including point releases. Apps using them are **not App Store
//!   compatible**.
//! * **Resolved at runtime.** Symbols are looked up once with `dlopen`/`dlsym`. When
//!   `SLEventPostToPid` is missing, `post_to_pid` returns `false` and the sink falls back to
//!   the public `CGEventPostToPid` — the route actually used is reported by
//!   [`CgSink::last_route`](crate::CgSink::last_route).
//! * **Unverified here.** This crate's tests never post events, so delivery through this route
//!   has not been observed working on this machine. Symbol resolution and event stamping are
//!   tested; the recipe follows open-source implementations (cua-driver's
//!   `platform-macos/src/input/skylight.rs` and `mouse.rs`, MIT, which port a Swift reference;
//!   yabai for the focus records described below).
//!
//! # What the route does
//!
//! `SLEventPostToPid(pid, event)` goes `SLEventPostToPSN` → `CGSTickleActivityMonitor` →
//! `SLSUpdateSystemActivityWithLocation` → `IOHIDPostEvent`. The public `CGEventPostToPid`
//! skips the activity-monitor step, and Chromium and Mac Catalyst windows reportedly ignore
//! events that did not go through it. Before posting, `post_to_pid`:
//!
//! 1. stamps the window-routing fields through `SLEventSetIntegerValueField` when present
//!    (field 40 target pid; 51, 91, 92 the window id) — the public setter has already written
//!    them, this mirrors the reference recipe;
//! 2. calls `CGEventSetWindowLocation` with the window-local point on macOS 27+ or the global
//!    point before (see [`background::window_location_stamp`]);
//! 3. for keyboard events, attaches an `SLSEventAuthenticationMessage` built with
//!    `+[SLSEventAuthenticationMessage messageWithEventRecord:pid:version:]` (macOS 15+; on
//!    14 the class exists without that selector and the step is skipped). WindowServer gates
//!    synthetic keys to Chromium-like targets on it. Building it needs the event's internal
//!    `SLSEventRecord *`, read from the `CGEvent` object at a fixed offset — the most fragile
//!    step here; [`set_keyboard_authentication`] turns it off. Mouse events never get one (it
//!    reroutes them past the annotated-session tap Chromium listens on).
//!
//! # Researched, not implemented
//!
//! * **Focus without raise** — `SLPSPostEventRecordTo(psn, bytes)` with 248-byte records:
//!   `bytes[0x04] = 0xF8`, `bytes[0x08] = 0x0D`, window id little-endian at `0x3C..0x40`,
//!   `bytes[0x8A] = 0x02` (defocus, sent to the current front process from
//!   `_SLPSGetFrontProcess`) or `0x01` (focus, sent to the target's PSN from
//!   `SLSGetWindowOwner` + `SLSGetConnectionPSN`). It makes a background window key without
//!   bringing it forward, but leaves the user's front app without keyboard focus until undone
//!   — window control rather than input, and a focus change on a real person's machine.
//! * **Chromium user-activation primer** — an off-screen click at (-1, -1) before the real
//!   one, with fields 0 (gesture phase), 7 (subtype 3) and 58 (click group id) stamped.
//! * `SLPSSetFrontProcessWithOptions` (activation) and key-focus theft
//!   (`SLPSStealKeyFocusReturningID`).

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use objc2_core_foundation::CGPoint;
use objc2_core_graphics::CGEvent;

use crate::background::{self, PidDelivery};

extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

const RTLD_LAZY: c_int = 0x1;
const RTLD_LOCAL: c_int = 0x4;
/// `RTLD_DEFAULT` on Darwin.
const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
const SKYLIGHT: &CStr = c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight";

// All `C-unwind`: these are private functions and Objective-C methods that may raise an
// exception, and unwinding out of a plain `"C"` function pointer is undefined behaviour.

/// `void SLEventPostToPid(pid_t, CGEventRef)`
type PostToPidFn = unsafe extern "C-unwind" fn(i32, *const c_void);
/// `void CGEventSetWindowLocation(CGEventRef, CGPoint)`
type SetWindowLocationFn = unsafe extern "C-unwind" fn(*const c_void, CGPoint);
/// `void SLEventSetIntegerValueField(CGEventRef, uint32_t, int64_t)`
type SetIntFieldFn = unsafe extern "C-unwind" fn(*const c_void, u32, i64);
/// `void SLEventSetAuthenticationMessage(CGEventRef, id)`
type SetAuthMessageFn = unsafe extern "C-unwind" fn(*const c_void, *mut c_void);
/// `id objc_msgSend(Class, SEL, SLSEventRecord *, pid_t, uint32_t)` for
/// `messageWithEventRecord:pid:version:`.
type AuthFactoryFn =
    unsafe extern "C-unwind" fn(*mut c_void, *mut c_void, *mut c_void, i32, u32) -> *mut c_void;
type GetClassFn = unsafe extern "C-unwind" fn(*const c_char) -> *mut c_void;
type RegisterSelFn = unsafe extern "C-unwind" fn(*const c_char) -> *mut c_void;
/// Returns `BOOL`: C `bool` on arm64 but `signed char` on x86_64, so read a byte and compare
/// with 0 instead of declaring a Rust `bool` (which must be exactly 0 or 1).
type RespondsFn = unsafe extern "C-unwind" fn(*mut c_void, *mut c_void) -> u8;
type ObjectGetClassFn = unsafe extern "C-unwind" fn(*mut c_void) -> *mut c_void;

struct Symbols {
    post_to_pid: Option<PostToPidFn>,
    set_window_location: Option<SetWindowLocationFn>,
    set_int_field: Option<SetIntFieldFn>,
    set_auth_message: Option<SetAuthMessageFn>,
    /// `(class, selector, objc_msgSend)` when the factory selector exists.
    auth_factory: Option<(usize, usize, AuthFactoryFn)>,
}

fn find(handle: *mut c_void, name: &CStr) -> Option<*mut c_void> {
    // SAFETY: `name` is NUL-terminated; dlsym only reads it. A null handle is not passed.
    let p = unsafe { dlsym(handle, name.as_ptr()) };
    if !p.is_null() {
        return Some(p);
    }
    // SAFETY: as above; RTLD_DEFAULT searches every loaded image.
    let p = unsafe { dlsym(RTLD_DEFAULT, name.as_ptr()) };
    (!p.is_null()).then_some(p)
}

fn symbols() -> &'static Symbols {
    static SYMBOLS: OnceLock<Symbols> = OnceLock::new();
    SYMBOLS.get_or_init(|| {
        // SAFETY: loading a system framework that CoreGraphics already links; the handle is
        // intentionally never closed.
        let handle = unsafe { dlopen(SKYLIGHT.as_ptr(), RTLD_LAZY | RTLD_LOCAL) };
        if handle.is_null() {
            return Symbols {
                post_to_pid: None,
                set_window_location: None,
                set_int_field: None,
                set_auth_message: None,
                auth_factory: None,
            };
        }
        // SAFETY (all transmutes below): each pointer came from dlsym for the named C function,
        // and the function-pointer type matches its C prototype as documented above.
        let typed = |name: &CStr| find(handle, name);
        let post_to_pid =
            typed(c"SLEventPostToPid").map(|p| unsafe { std::mem::transmute::<*mut c_void, PostToPidFn>(p) });
        let set_window_location = typed(c"CGEventSetWindowLocation")
            .map(|p| unsafe { std::mem::transmute::<*mut c_void, SetWindowLocationFn>(p) });
        let set_int_field = typed(c"SLEventSetIntegerValueField")
            .map(|p| unsafe { std::mem::transmute::<*mut c_void, SetIntFieldFn>(p) });
        let set_auth_message = typed(c"SLEventSetAuthenticationMessage")
            .map(|p| unsafe { std::mem::transmute::<*mut c_void, SetAuthMessageFn>(p) });
        let auth_factory = (|| {
            let get_class: GetClassFn = unsafe { std::mem::transmute(typed(c"objc_getClass")?) };
            let register: RegisterSelFn = unsafe { std::mem::transmute(typed(c"sel_registerName")?) };
            let responds: RespondsFn = unsafe { std::mem::transmute(typed(c"class_respondsToSelector")?) };
            let msg_send: AuthFactoryFn = unsafe { std::mem::transmute(typed(c"objc_msgSend")?) };
            // SAFETY: plain runtime lookups with NUL-terminated names.
            let cls = unsafe { get_class(c"SLSEventAuthenticationMessage".as_ptr()) };
            if cls.is_null() {
                return None;
            }
            // SAFETY: as above.
            let sel = unsafe { register(c"messageWithEventRecord:pid:version:".as_ptr()) };
            // A *class* method is found by asking the metaclass (`class_respondsToSelector` on
            // the class itself only sees instance methods).
            let object_get_class: ObjectGetClassFn =
                unsafe { std::mem::transmute(typed(c"object_getClass")?) };
            // SAFETY: `cls` is a live class object.
            let meta = unsafe { object_get_class(cls) };
            // SAFETY: `meta` is the metaclass of a live class; `sel` is a registered selector.
            if meta.is_null() || unsafe { responds(meta, sel) } == 0 {
                return None;
            }
            Some((cls as usize, sel as usize, msg_send))
        })();
        Symbols { post_to_pid, set_window_location, set_int_field, set_auth_message, auth_factory }
    })
}

/// Which private symbols resolved on this system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Availability {
    /// `SLEventPostToPid` — without it the SkyLight route always falls back.
    pub post_to_pid: bool,
    pub set_window_location: bool,
    pub set_integer_field: bool,
    /// `SLEventSetAuthenticationMessage` plus the message factory (macOS 15+).
    pub keyboard_authentication: bool,
}

/// Resolve (once) and report the private symbols. Never posts anything.
pub fn availability() -> Availability {
    let s = symbols();
    Availability {
        post_to_pid: s.post_to_pid.is_some(),
        set_window_location: s.set_window_location.is_some(),
        set_integer_field: s.set_int_field.is_some(),
        keyboard_authentication: s.set_auth_message.is_some() && s.auth_factory.is_some(),
    }
}

/// True when `SLEventPostToPid` resolved.
pub fn is_available() -> bool {
    symbols().post_to_pid.is_some()
}

static AUTHENTICATE_KEYS: AtomicBool = AtomicBool::new(true);

/// Turn the keyboard authentication envelope on (default) or off, process-wide. Turn it off
/// if a macOS update changes the `CGEvent` layout it depends on (symptom: crashes or rejected
/// events right after an OS update); Chromium-like apps may then ignore background keys.
pub fn set_keyboard_authentication(enabled: bool) {
    AUTHENTICATE_KEYS.store(enabled, Ordering::Relaxed);
}

extern "C" {
    /// `size_t malloc_size(const void *)`: the size of the malloc block at `ptr`, or 0 when
    /// `ptr` is not the start of a live malloc block. Accepts any pointer.
    fn malloc_size(ptr: *const c_void) -> usize;
}

/// Offset of the `SLSEventRecord *` in a `CGEvent`. Layout per SkyLight's type encoding:
/// `{CFRuntimeBase (16 bytes), uint32_t, SLSEventRecord *}`.
const RECORD_OFFSET: usize = 24;

/// Whether a `CGEvent` block of `event_size` bytes contains the record pointer. On macOS 26
/// the whole object is exactly 32 bytes, so nothing past offset 24 may be read.
fn record_slot_in_bounds(event_size: usize) -> bool {
    event_size >= RECORD_OFFSET + std::mem::size_of::<usize>()
}

/// Whether `p` is the start of a live malloc block (what a real `SLSEventRecord *` is).
fn is_heap_block(p: *const c_void) -> bool {
    // SAFETY: `malloc_size` accepts arbitrary pointers and only looks them up in the zones.
    !p.is_null() && p.cast::<usize>().is_aligned() && unsafe { malloc_size(p) } > 0
}

/// The `SLSEventRecord *` inside a `CGEvent`, or null when the object does not look like the
/// expected layout (it is then never dereferenced or handed to SkyLight).
///
/// # Safety
/// `event` must point to a live `CGEvent`.
unsafe fn event_record(event: *const c_void) -> *mut c_void {
    // SAFETY: `event` is a live CF object, allocated with malloc.
    if !record_slot_in_bounds(unsafe { malloc_size(event) }) {
        return std::ptr::null_mut();
    }
    // SAFETY: the block is at least `RECORD_OFFSET + 8` bytes long (checked above).
    let p = unsafe { std::ptr::read_unaligned(event.cast::<u8>().add(RECORD_OFFSET).cast::<*mut c_void>()) };
    if is_heap_block(p) {
        p
    } else {
        std::ptr::null_mut()
    }
}

/// Stamp the routing fields and window location the SkyLight route expects. Separate from
/// posting so it can be tested; safe to call on any event.
pub(crate) fn stamp(event: &CGEvent, plan: &PidDelivery) {
    let s = symbols();
    let ptr = (event as *const CGEvent).cast::<c_void>();
    if let Some(set) = s.set_int_field {
        // SAFETY: `ptr` is a live CGEvent; field indices are plain integers.
        unsafe {
            set(ptr, 40, i64::from(plan.pid));
            if let Some(w) = plan.window {
                for field in [51, 91, 92] {
                    set(ptr, field, i64::from(w));
                }
            }
        }
    }
    if let (Some(set_loc), Some(p)) =
        (s.set_window_location, background::window_location_stamp(plan, super::macos_major_version()))
    {
        // SAFETY: `ptr` is a live CGEvent; CGPoint is passed by value as in the C prototype.
        unsafe { set_loc(ptr, CGPoint { x: p.x, y: p.y }) };
    }
}

/// Attach the keyboard authentication envelope if everything it needs resolved.
fn authenticate(event: &CGEvent, pid: i32) {
    let s = symbols();
    let (Some(set_auth), Some((cls, sel, msg_send))) = (s.set_auth_message, s.auth_factory) else { return };
    let ptr = (event as *const CGEvent).cast::<c_void>();
    // SAFETY: `ptr` is a live CGEvent (see `event_record`).
    let record = unsafe { event_record(ptr) };
    if record.is_null() {
        return;
    }
    // The factory's result is autoreleased; drain it here. `SLEventSetAuthenticationMessage`
    // retains the message (retain count 1 -> 2, observed on macOS 26 without posting), so the
    // event keeps it alive past this pool.
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: `cls`/`sel` were checked to be the class and a class method it responds to;
        // `msg_send` is objc_msgSend cast to that method's prototype, whose type encoding is
        // `@32@0:8^{SLSEventRecord=...}16i24I28` (record pointer, int pid, unsigned version).
        let msg = unsafe { msg_send(cls as *mut c_void, sel as *mut c_void, record, pid, 0) };
        if !msg.is_null() {
            // SAFETY: live event and message object.
            unsafe { set_auth(ptr, msg) };
        }
    })
}

/// Post `event` to `plan.pid` through `SLEventPostToPid`. Returns `false` (having posted
/// nothing) when the symbol is missing, so the caller can fall back to the public route.
///
/// This delivers real input and is therefore never exercised by tests.
pub(crate) fn post_to_pid(event: &CGEvent, plan: &PidDelivery, keyboard: bool) -> bool {
    let Some(post) = symbols().post_to_pid else { return false };
    stamp(event, plan);
    if keyboard && AUTHENTICATE_KEYS.load(Ordering::Relaxed) {
        authenticate(event, plan.pid);
    }
    // SAFETY: live CGEvent and a pid; SLEventPostToPid does not retain beyond the call.
    unsafe { post(plan.pid, (event as *const CGEvent).cast()) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::WindowTarget;
    use crate::config::PostOptions;
    use crate::event::{EventType, Flags, MouseEvent, SynthEvent};
    use cu_core::{Point, Rect, WindowId};
    use objc2_core_graphics::CGEventField;

    #[test]
    fn symbol_resolution_is_clean_and_cached() {
        let a = availability();
        // Whatever this macOS has, asking twice gives the same answer and nothing crashes.
        assert_eq!(a, availability());
        assert_eq!(a.post_to_pid, is_available());
        eprintln!("SkyLight availability on macOS {}: {a:?}", super::super::macos_major_version());
    }

    #[test]
    fn stamping_sets_routing_fields_without_posting() {
        let sink = crate::CgSink::new(PostOptions::default()).unwrap();
        let target = WindowTarget::window(4242, WindowId(99), Rect::new(10.0, 10.0, 200.0, 200.0));
        let ev = SynthEvent::Mouse(MouseEvent {
            kind: EventType::LeftMouseDown,
            at: Point::new(50.0, 60.0),
            button: 0,
            click_state: 1,
            flags: Flags::NONE,
            delta: (0.0, 0.0),
        });
        let plan = background::plan(&ev, &target, None).unwrap();
        let cg = sink.construct_for_window(&ev, &target).unwrap();
        stamp(&cg, &plan);
        let get = |f: u32| CGEvent::integer_value_field(Some(&cg), CGEventField(f));
        assert_eq!(get(91), 99);
        assert_eq!(get(92), 99);
        assert_eq!(get(40), 4242);
        // The event's own (global) location is unchanged by the window-location stamp.
        let loc = CGEvent::location(Some(&cg));
        assert_eq!((loc.x, loc.y), (50.0, 60.0));
    }

    #[test]
    fn event_record_is_found_in_a_fresh_event() {
        let sink = crate::CgSink::new(PostOptions::default()).unwrap();
        let cg = sink
            .construct(&SynthEvent::Key(crate::event::KeyEvent {
                kind: EventType::KeyDown,
                keycode: 0,
                down: true,
                flags: Flags::NONE,
                unicode: None,
            }))
            .unwrap();
        let ptr = (&*cg as *const CGEvent).cast::<c_void>();
        // SAFETY: live CGEvent.
        let rec = unsafe { event_record(ptr) };
        assert!(!rec.is_null(), "layout assumption still holds on this macOS");
        // SAFETY: the record slot is in bounds (event_record checked the block size).
        let slot =
            unsafe { std::ptr::read_unaligned(ptr.cast::<u8>().add(RECORD_OFFSET).cast::<*mut c_void>()) };
        assert_eq!(rec, slot, "only the documented offset is used");
    }

    #[test]
    fn record_slot_must_fit_inside_the_event_block() {
        // macOS 26 allocates exactly 32 bytes per CGEvent: offset 24 fits, nothing beyond.
        assert!(record_slot_in_bounds(32));
        assert!(!record_slot_in_bounds(31));
        assert!(!record_slot_in_bounds(24));
        assert!(!record_slot_in_bounds(0), "not a malloc block");
    }

    #[test]
    fn only_live_heap_blocks_count_as_records() {
        static NOT_HEAP: u64 = 0;
        let boxed = Box::new([0u64; 32]);
        assert!(is_heap_block(boxed.as_ptr().cast()));
        assert!(!is_heap_block(std::ptr::null()));
        assert!(!is_heap_block(std::ptr::addr_of!(NOT_HEAP).cast()));
        assert!(!is_heap_block(8 as *const c_void));
        assert!(!is_heap_block(boxed.as_ptr().cast::<u8>().wrapping_add(3).cast()), "misaligned");
    }
}
