//! [`SystemPasteboard`] on Windows: the clipboard behind the [`Pasteboard`] trait.
//!
//! * `save` copies every memory-backed format (`HGLOBAL` data) on the clipboard. GDI-handle
//!   formats (`CF_BITMAP`, `CF_ENHMETAFILE`, `CF_PALETTE`, `CF_METAFILEPICT`), owner-display
//!   and private formats cannot be copied as bytes and are skipped; Windows re-synthesises
//!   `CF_BITMAP` from the saved `CF_DIB`, so images survive. Formats are stored as
//!   `win:cf:<n>` (standard) or `win:name:<registered name>` (registered formats keep their
//!   names because their numbers differ between sessions).
//! * `write_text` puts `CF_UNICODETEXT` plus Windows' clipboard-privacy markers
//!   (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory = 0`,
//!   `CanUploadToCloudClipboard = 0`), the equivalent of the macOS transient/concealed types:
//!   clipboard history (Win+V), cloud sync and well-behaved clipboard managers skip it.
//! * The change count is `GetClipboardSequenceNumber`.
//!
//! The clipboard is a single system-wide lock; another process can hold it briefly, so opening
//! it is retried for up to ~100 ms before giving up with [`Error::Platform`].

use std::sync::Mutex;
use std::time::Duration;

use cu_core::{Error, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardFormatNameW,
    GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};

use crate::pasteboard::{Pasteboard, PasteboardContents};

/// `CF_UNICODETEXT`.
pub const CF_UNICODETEXT: u32 = 13;

/// Formats whose data is a GDI or other non-memory handle.
fn is_handle_format(f: u32) -> bool {
    matches!(f, 2 /* BITMAP */ | 3 /* METAFILEPICT */ | 9 /* PALETTE */ | 14 /* ENHMETAFILE */)
        || (0x0080..=0x008E).contains(&f) // OWNERDISPLAY, DSP*
        || (0x0200..=0x03FF).contains(&f) // PRIVATEFIRST..GDIOBJLAST
}

/// The clipboard (system-wide) or, for tests, a private in-memory stand-in.
#[derive(Debug)]
pub struct SystemPasteboard {
    /// `None` = the real clipboard.
    private: Option<Mutex<(PasteboardContents, i64)>>,
}

impl SystemPasteboard {
    /// The system clipboard — what the user and Ctrl+V see.
    pub fn general() -> Self {
        Self { private: None }
    }

    /// A private in-memory pasteboard that never touches the user's clipboard. Windows has no
    /// private clipboards, so pasting through it does not reach other apps: use it for tests.
    pub fn unique() -> Self {
        Self { private: Some(Mutex::new((PasteboardContents::default(), 0))) }
    }

    /// Whether this is the real clipboard.
    pub fn is_general(&self) -> bool {
        self.private.is_none()
    }
}

/// An open clipboard, closed on drop.
struct Open;

impl Open {
    fn new() -> Result<Self> {
        let mut last = None;
        for attempt in 0..20 {
            // SAFETY: plain call; a null owner is allowed (EmptyClipboard then leaves no owner,
            // which is fine for data we do not render lazily).
            match unsafe { OpenClipboard(None) } {
                Ok(()) => return Ok(Open),
                Err(e) => last = Some(e),
            }
            std::thread::sleep(Duration::from_millis(if attempt < 5 { 1 } else { 5 }));
        }
        let e = last.expect("at least one attempt");
        Err(Error::platform(
            e.code().0,
            format!("OpenClipboard: another process holds the clipboard ({})", e.message()),
        ))
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: we opened the clipboard on this thread.
        let _ = unsafe { CloseClipboard() };
    }
}

fn format_name(f: u32) -> String {
    if f >= 0xC000 {
        let mut buf = [0u16; 256];
        // SAFETY: valid buffer; returns the number of characters written.
        let n = unsafe { GetClipboardFormatNameW(f, &mut buf) };
        if n > 0 {
            return format!("win:name:{}", String::from_utf16_lossy(&buf[..n as usize]));
        }
    }
    format!("win:cf:{f}")
}

fn format_id(name: &str) -> Option<u32> {
    if let Some(n) = name.strip_prefix("win:cf:") {
        return n.parse().ok();
    }
    let registered = name.strip_prefix("win:name:")?;
    let wide: Vec<u16> = registered.encode_utf16().chain([0]).collect();
    // SAFETY: NUL-terminated wide string.
    let id = unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) };
    (id != 0).then_some(id)
}

fn register(name: &str) -> u32 {
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: NUL-terminated wide string.
    unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) }
}

/// Copy `bytes` into a new movable global block and hand it to the clipboard (which then owns
/// it). The clipboard must be open and emptied by us.
fn set_bytes(format: u32, bytes: &[u8]) -> Result<()> {
    // SAFETY: the block is allocated with at least `bytes.len()` bytes (one more so empty data
    // is still a valid allocation), filled while locked, and either given to the clipboard
    // (which takes ownership on success) or freed on failure.
    unsafe {
        let mem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))
            .map_err(|e| Error::platform(e.code().0, format!("GlobalAlloc: {}", e.message())))?;
        let ptr = GlobalLock(mem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err(Error::platform(0, "GlobalLock returned NULL"));
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(mem);
        if let Err(e) = SetClipboardData(format, Some(HANDLE(mem.0))) {
            let _ = GlobalFree(Some(mem));
            return Err(Error::platform(e.code().0, format!("SetClipboardData({format}): {}", e.message())));
        }
    }
    Ok(())
}

fn read_bytes(format: u32) -> Option<Vec<u8>> {
    // SAFETY: the clipboard is open; the handle stays owned by the clipboard and is only read
    // while locked, within its reported size.
    unsafe {
        let h = GetClipboardData(format).ok()?;
        let mem = HGLOBAL(h.0);
        let size = GlobalSize(mem);
        let ptr = GlobalLock(mem) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let data = std::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(mem);
        Some(data)
    }
}

fn sequence() -> i64 {
    // SAFETY: plain call.
    i64::from(unsafe { GetClipboardSequenceNumber() })
}

/// UTF-16 with a terminating NUL, as `CF_UNICODETEXT` bytes.
pub fn unicode_text_bytes(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

impl Pasteboard for SystemPasteboard {
    fn save(&self) -> Result<PasteboardContents> {
        if let Some(p) = &self.private {
            return Ok(p.lock().unwrap_or_else(|e| e.into_inner()).0.clone());
        }
        let _open = Open::new()?;
        let mut item = Vec::new();
        let mut f = 0;
        loop {
            // SAFETY: the clipboard is open; returns 0 at the end.
            f = unsafe { EnumClipboardFormats(f) };
            if f == 0 {
                break;
            }
            if is_handle_format(f) {
                continue;
            }
            if let Some(data) = read_bytes(f) {
                item.push((format_name(f), data));
            }
        }
        Ok(PasteboardContents { items: if item.is_empty() { Vec::new() } else { vec![item] } })
    }

    fn write_text(&self, text: &str) -> Result<i64> {
        if let Some(p) = &self.private {
            let mut g = p.lock().unwrap_or_else(|e| e.into_inner());
            g.0 = PasteboardContents {
                items: vec![vec![(format_name(CF_UNICODETEXT), unicode_text_bytes(text))]],
            };
            g.1 += 1;
            return Ok(g.1);
        }
        {
            let _open = Open::new()?;
            // SAFETY: the clipboard is open.
            unsafe { EmptyClipboard() }
                .map_err(|e| Error::platform(e.code().0, format!("EmptyClipboard: {}", e.message())))?;
            set_bytes(CF_UNICODETEXT, &unicode_text_bytes(text))?;
            // Privacy markers: best effort, the text is what matters.
            let _ = set_bytes(register("ExcludeClipboardContentFromMonitorProcessing"), &[0]);
            let _ = set_bytes(register("CanIncludeInClipboardHistory"), &0u32.to_le_bytes());
            let _ = set_bytes(register("CanUploadToCloudClipboard"), &0u32.to_le_bytes());
        }
        Ok(sequence())
    }

    fn restore(&self, contents: &PasteboardContents) -> Result<i64> {
        if let Some(p) = &self.private {
            let mut g = p.lock().unwrap_or_else(|e| e.into_inner());
            g.0 = contents.clone();
            g.1 += 1;
            return Ok(g.1);
        }
        {
            let _open = Open::new()?;
            // SAFETY: the clipboard is open.
            unsafe { EmptyClipboard() }
                .map_err(|e| Error::platform(e.code().0, format!("EmptyClipboard: {}", e.message())))?;
            let mut first_err = None;
            for (name, data) in contents.items.iter().flatten() {
                let Some(id) = format_id(name) else { continue };
                if let Err(e) = set_bytes(id, data) {
                    first_err.get_or_insert(e);
                }
            }
            if let Some(e) = first_err {
                return Err(e);
            }
        }
        Ok(sequence())
    }

    fn change_count(&self) -> i64 {
        match &self.private {
            Some(p) => p.lock().unwrap_or_else(|e| e.into_inner()).1,
            None => sequence(),
        }
    }
}
