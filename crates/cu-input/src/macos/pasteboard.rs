//! [`SystemPasteboard`]: an `NSPasteboard` behind the [`Pasteboard`] trait.

use std::sync::Mutex;

use cu_core::{Error, Result};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::sel;
use objc2_app_kit::{NSPasteboard, NSPasteboardAccessBehavior, NSPasteboardItem, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSData, NSObjectProtocol, NSString};

use crate::pasteboard::{Pasteboard, PasteboardContents, TYPE_CONCEALED, TYPE_TRANSIENT};

/// An `NSPasteboard`: the general (system clipboard) one, or a private uniquely named one.
pub struct SystemPasteboard {
    /// Serializes access; see the `Send`/`Sync` note below.
    pb: Mutex<Retained<NSPasteboard>>,
    general: bool,
    unique: bool,
}

// SAFETY: NSPasteboard is a client of the pasteboard server; its methods are plain IPC calls
// that AppKit does not restrict to the main thread. All access goes through the mutex, so the
// object is never used from two threads at once.
unsafe impl Send for SystemPasteboard {}
// SAFETY: as above.
unsafe impl Sync for SystemPasteboard {}

impl std::fmt::Debug for SystemPasteboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemPasteboard").field("general", &self.general).finish_non_exhaustive()
    }
}

impl SystemPasteboard {
    /// The general pasteboard — the clipboard the user and Cmd+V see.
    pub fn general() -> Self {
        Self { pb: Mutex::new(NSPasteboard::generalPasteboard()), general: true, unique: false }
    }

    /// A new private pasteboard with a unique name, released when this value drops. Nothing
    /// else reads it, so it is safe for tests: it never touches the user's clipboard.
    pub fn unique() -> Self {
        Self { pb: Mutex::new(NSPasteboard::pasteboardWithUniqueName()), general: false, unique: true }
    }

    /// The pasteboard's name (e.g. `Apple CFPasteboard general`).
    pub fn name(&self) -> String {
        self.lock().name().to_string()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Retained<NSPasteboard>> {
        self.pb.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn write_items(pb: &NSPasteboard, items: &[Vec<(String, Vec<u8>)>]) -> Result<i64> {
        pb.clearContents();
        if items.is_empty() {
            return Ok(pb.changeCount() as i64);
        }
        let objects: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = items
            .iter()
            .map(|item| {
                let it = NSPasteboardItem::new();
                for (ty, data) in item {
                    it.setData_forType(&NSData::with_bytes(data), &NSString::from_str(ty));
                }
                ProtocolObject::from_retained(it)
            })
            .collect();
        if !pb.writeObjects(&NSArray::from_retained_slice(&objects)) {
            return Err(Error::platform(0, "NSPasteboard writeObjects failed"));
        }
        Ok(pb.changeCount() as i64)
    }
}

impl Drop for SystemPasteboard {
    fn drop(&mut self) {
        if self.unique {
            let pb = self.lock();
            // SAFETY: `-[NSPasteboard releaseGlobally]` takes no arguments and returns void; it
            // frees the named pasteboard's server-side storage. objc2-app-kit does not bind it.
            unsafe {
                let _: () = objc2::msg_send![&**pb, releaseGlobally];
            }
        }
    }
}

impl Pasteboard for SystemPasteboard {
    fn save(&self) -> Result<PasteboardContents> {
        let pb = self.lock();
        let Some(items) = pb.pasteboardItems() else { return Ok(PasteboardContents::default()) };
        let items = items
            .iter()
            .map(|item| {
                item.types()
                    .iter()
                    .filter_map(|ty| item.dataForType(&ty).map(|d| (ty.to_string(), d.to_vec())))
                    .collect()
            })
            .collect();
        Ok(PasteboardContents { items })
    }

    fn write_text(&self, text: &str) -> Result<i64> {
        let pb = self.lock();
        pb.clearContents();
        // SAFETY: reading an AppKit-provided constant string.
        let string_type = unsafe { objc2_app_kit::NSPasteboardTypeString };
        if !pb.setString_forType(&NSString::from_str(text), string_type) {
            return Err(Error::platform(0, "NSPasteboard setString:forType: failed"));
        }
        let empty = NSData::new();
        for marker in [TYPE_TRANSIENT, TYPE_CONCEALED] {
            pb.setData_forType(Some(&empty), &NSString::from_str(marker));
        }
        Ok(pb.changeCount() as i64)
    }

    fn restore(&self, contents: &PasteboardContents) -> Result<i64> {
        Self::write_items(&self.lock(), &contents.items)
    }

    fn change_count(&self) -> i64 {
        self.lock().changeCount() as i64
    }

    /// Only the general pasteboard is subject to paste privacy alerts. Where the system has
    /// `accessBehavior` (macOS 15.4+), anything but "always allow" counts as "may prompt".
    fn read_may_prompt(&self) -> bool {
        if !self.general {
            return false;
        }
        let pb = self.lock();
        if !pb.respondsToSelector(sel!(accessBehavior)) {
            return false;
        }
        pb.accessBehavior() != NSPasteboardAccessBehavior::AlwaysAllow
    }
}
