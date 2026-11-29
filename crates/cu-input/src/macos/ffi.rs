//! Raw bindings for the few C APIs the objc2 crates do not cover (Carbon text input sources,
//! `UCKeyTranslate`, `AXIsProcessTrusted`, libdispatch, `NSApp`). Everything here is `unsafe`; the safe wrappers live
//! in the sibling modules.

use std::ffi::c_void;
use std::sync::atomic::AtomicPtr;

pub type CFTypeRef = *const c_void;

/// `kUCKeyActionDown`.
pub const UC_KEY_ACTION_DOWN: u16 = 0;
/// `UCKeyTranslate` modifier state for Shift (`shiftKey >> 8`).
pub const UC_SHIFT: u32 = 0x02;
/// `UCKeyTranslate` modifier state for Option (`optionKey >> 8`).
pub const UC_OPTION: u32 = 0x08;

// `C-unwind` throughout, as in the objc2 crates: unwinding (an Objective-C exception) out of a
// function declared plain `"C"` is undefined behaviour; through `"C-unwind"` it is well defined.

#[link(name = "ApplicationServices", kind = "framework")]
extern "C-unwind" {
    /// Returns a `Boolean` (`unsigned char`), not a C `bool`: read it as `u8` and compare with 0
    /// rather than trusting it to be exactly 0 or 1.
    pub fn AXIsProcessTrusted() -> u8;
}

#[link(name = "Carbon", kind = "framework")]
extern "C-unwind" {
    /// Returns a +1 retained `TISInputSourceRef` (may be null).
    pub fn TISCopyCurrentKeyboardLayoutInputSource() -> CFTypeRef;
    /// Returns a borrowed property value (may be null).
    pub fn TISGetInputSourceProperty(source: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    pub static kTISPropertyUnicodeKeyLayoutData: CFTypeRef;
    pub fn LMGetKbdType() -> u8;
    #[allow(clippy::too_many_arguments)]
    pub fn UCKeyTranslate(
        layout: *const c_void,
        virtual_key_code: u16,
        key_action: u16,
        modifier_key_state: u32,
        keyboard_type: u32,
        key_translate_options: u32,
        dead_key_state: *mut u32,
        max_string_length: usize,
        actual_string_length: *mut usize,
        unicode_string: *mut u16,
    ) -> i32;
}

#[link(name = "AppKit", kind = "framework")]
extern "C-unwind" {
    /// The shared `NSApplication`, or nil if this process never created one. AppKit writes it
    /// (once) while other threads may read it, so it is declared atomic: a plain non-`mut`
    /// extern static would let Rust assume it never changes.
    pub static NSApp: AtomicPtr<c_void>;
}

/// `CLOCK_UPTIME_RAW`: the clock `CGEventTimestamp` and `mach_absolute_time` use.
pub const CLOCK_UPTIME_RAW: u32 = 8;

extern "C-unwind" {
    pub fn clock_gettime_nsec_np(clock_id: u32) -> u64;
    pub fn sysctlbyname(
        name: *const std::ffi::c_char,
        oldp: *mut c_void,
        oldlenp: *mut usize,
        newp: *mut c_void,
        newlen: usize,
    ) -> i32;
    /// `dispatch_get_main_queue()` is `&_dispatch_main_q`.
    pub static _dispatch_main_q: c_void;
    pub fn dispatch_async_f(queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    pub fn pthread_main_np() -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C-unwind" {
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFDataGetBytePtr(data: CFTypeRef) -> *const u8;
    pub fn CFDataGetLength(data: CFTypeRef) -> isize;
}
