//! Pasteboard access for paste-based typing ([`TextStrategy::Paste`](crate::TextStrategy)).
//!
//! Typing long text as key events costs one event pair per 20 UTF-16 units plus the configured
//! gap; pasting costs one pasteboard write and one Cmd+V regardless of length, and inserts the
//! text exactly (no input method, no layout, no dropped bursts). The price is touching the
//! user's clipboard, so the driver snapshots it first and puts it back afterwards:
//!
//! 1. [`Pasteboard::save`] every item and type (skipped with [`PasteRestore::Never`]);
//! 2. [`Pasteboard::write_text`] — marked `org.nspasteboard.TransientType` and
//!    `org.nspasteboard.ConcealedType` so clipboard managers that honour the
//!    [nspasteboard.org](http://nspasteboard.org) convention do not record it;
//! 3. press Cmd+V;
//! 4. wait [`PasteOptions::restore_delay`] (the target reads the pasteboard asynchronously);
//! 5. [`Pasteboard::restore`] — but only if the change count is still ours, so a copy the user
//!    or another app made in the meantime is never overwritten.
//!
//! On macOS 15.4 and later, *reading* the general pasteboard can show a privacy alert. With the
//! default [`PasteRestore::IfSilent`], step 1 is attempted only when
//! [`Pasteboard::read_may_prompt`] says it cannot prompt; otherwise the driver types with keys
//! instead. Reading every type also resolves lazily promised data (e.g. a large image a source
//! app has not rendered yet).
//!
//! [`PasteRestore::Never`]: crate::config::PasteRestore::Never
//! [`PasteRestore::IfSilent`]: crate::config::PasteRestore::IfSilent
//! [`PasteOptions::restore_delay`]: crate::config::PasteOptions::restore_delay

use std::sync::Mutex;

use cu_core::Result;

/// The pasteboard type for plain UTF-8 text (`NSPasteboardTypeString`).
pub const TYPE_STRING: &str = "public.utf8-plain-text";
/// nspasteboard.org marker: the content is short-lived and should not be recorded.
pub const TYPE_TRANSIENT: &str = "org.nspasteboard.TransientType";
/// nspasteboard.org marker: the content is sensitive and should not be shown or recorded.
pub const TYPE_CONCEALED: &str = "org.nspasteboard.ConcealedType";

/// A full snapshot of a pasteboard: every item, every type's raw bytes, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PasteboardContents {
    /// One entry per pasteboard item: `(type identifier, data)` pairs.
    pub items: Vec<Vec<(String, Vec<u8>)>>,
}

impl PasteboardContents {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The first item's plain-text representation, if any.
    pub fn text(&self) -> Option<&str> {
        self.items
            .first()?
            .iter()
            .find(|(t, _)| t == TYPE_STRING)
            .and_then(|(_, d)| std::str::from_utf8(d).ok())
    }
}

/// A pasteboard the driver can paste through. Implementations must be callable from any
/// thread.
pub trait Pasteboard: Send + Sync {
    /// Snapshot every item and type.
    fn save(&self) -> Result<PasteboardContents>;

    /// Replace the contents with `text` (plus the transient/concealed markers). Returns the
    /// change count after the write.
    fn write_text(&self, text: &str) -> Result<i64>;

    /// Replace the contents with a snapshot. Returns the change count after the write.
    fn restore(&self, contents: &PasteboardContents) -> Result<i64>;

    /// The pasteboard's change count; it increases on every write by anyone.
    fn change_count(&self) -> i64;

    /// Whether [`Pasteboard::save`] could show a system privacy prompt.
    fn read_may_prompt(&self) -> bool {
        false
    }
}

/// An in-memory pasteboard for tests, dry runs and non-macOS hosts.
#[derive(Debug, Default)]
pub struct MemoryPasteboard {
    inner: Mutex<(PasteboardContents, i64)>,
    may_prompt: bool,
}

impl MemoryPasteboard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start with some plain text on it.
    pub fn with_text(text: &str) -> Self {
        let pb = Self::new();
        pb.inner.lock().unwrap_or_else(|e| e.into_inner()).0 = text_contents(text, false);
        pb
    }

    /// Pretend reads could prompt (to exercise [`PasteRestore::IfSilent`](crate::config::PasteRestore)).
    pub fn set_read_may_prompt(&mut self, may_prompt: bool) {
        self.may_prompt = may_prompt;
    }

    /// Current contents.
    pub fn contents(&self) -> PasteboardContents {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).0.clone()
    }

    /// Simulate another app copying something (bumps the change count).
    pub fn external_write(&self, text: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.0 = text_contents(text, false);
        g.1 += 1;
    }
}

fn text_contents(text: &str, marked: bool) -> PasteboardContents {
    let mut item = vec![(TYPE_STRING.to_string(), text.as_bytes().to_vec())];
    if marked {
        item.push((TYPE_TRANSIENT.to_string(), Vec::new()));
        item.push((TYPE_CONCEALED.to_string(), Vec::new()));
    }
    PasteboardContents { items: vec![item] }
}

impl Pasteboard for MemoryPasteboard {
    fn save(&self) -> Result<PasteboardContents> {
        Ok(self.contents())
    }

    fn write_text(&self, text: &str) -> Result<i64> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.0 = text_contents(text, true);
        g.1 += 1;
        Ok(g.1)
    }

    fn restore(&self, contents: &PasteboardContents) -> Result<i64> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.0 = contents.clone();
        g.1 += 1;
        Ok(g.1)
    }

    fn change_count(&self) -> i64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).1
    }

    fn read_may_prompt(&self) -> bool {
        self.may_prompt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_pasteboard_round_trip() {
        let pb = MemoryPasteboard::with_text("user's clip");
        let saved = pb.save().unwrap();
        assert_eq!(saved.text(), Some("user's clip"));
        let c0 = pb.change_count();
        let c1 = pb.write_text("pasted").unwrap();
        assert!(c1 > c0);
        let now = pb.contents();
        assert_eq!(now.text(), Some("pasted"));
        assert!(now.items[0].iter().any(|(t, _)| t == TYPE_TRANSIENT));
        assert!(now.items[0].iter().any(|(t, _)| t == TYPE_CONCEALED));
        pb.restore(&saved).unwrap();
        assert_eq!(pb.contents(), saved);
        assert!(PasteboardContents::default().text().is_none());
    }
}
