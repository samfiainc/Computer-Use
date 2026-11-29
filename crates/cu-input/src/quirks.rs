//! Per-app input quirks, as data, with an override hook.
//!
//! Some apps do not behave like Cocoa text views. Remote-desktop clients, virtual machines and
//! VNC viewers forward *keycodes* to another machine and ignore the Unicode payload a synthetic
//! key event carries, so text typed the default way arrives as a string of `a`s (the payload's
//! carrier key). Chromium/Electron renderers can drop or reorder bursts of events with no gap.
//!
//! [`QuirkTable`] maps bundle identifiers to [`AppQuirks`]; [`KNOWN_QUIRKS`] is the built-in
//! data. The driver does not know which app is frontmost (that is `cu-apps`' job), so callers
//! look up the target's bundle id and pass the result to
//! [`Driver::type_text_for_app`](crate::Driver::type_text_for_app), or apply it to a config
//! with [`AppQuirks::apply`].
//!
//! The built-in entries are collected from reports by users of other synthetic-input tools and
//! from how these apps are documented to work (keycode forwarding); they have not been verified
//! on this machine. Override anything with [`QuirkTable::set`] or a resolver.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use crate::config::{InputConfig, TextOptions};

/// How one app deviates from normal text input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AppQuirks {
    /// The app ignores Unicode payloads and translates keycodes itself: type each character
    /// with the key that produces it on the current layout ([`TextOptions::layout_keycodes`]).
    /// Characters the layout cannot produce still go out as Unicode and may be lost.
    pub ignores_unicode: bool,
    /// Never send text events closer together than this.
    pub min_type_delay: Option<Duration>,
}

impl AppQuirks {
    /// No quirks.
    pub const NONE: AppQuirks = AppQuirks { ignores_unicode: false, min_type_delay: None };

    /// Adjust a driver configuration for this app.
    pub fn apply(&self, cfg: &mut InputConfig) {
        self.apply_text(&mut cfg.text);
        if let Some(min) = self.min_type_delay {
            cfg.timing.type_delay = cfg.timing.type_delay.max(min);
        }
    }

    /// Adjust only text options for this app.
    pub fn apply_text(&self, text: &mut TextOptions) {
        if self.ignores_unicode {
            text.layout_keycodes = true;
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == AppQuirks::NONE
    }
}

/// One built-in quirk entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownQuirk {
    pub bundle_id: &'static str,
    pub quirks: AppQuirks,
    /// Why the entry exists.
    pub reason: &'static str,
}

const KEYCODES: AppQuirks =
    AppQuirks { ignores_unicode: true, min_type_delay: Some(Duration::from_millis(8)) };
const BURSTY: AppQuirks =
    AppQuirks { ignores_unicode: false, min_type_delay: Some(Duration::from_millis(2)) };

/// Built-in quirks by bundle identifier.
pub const KNOWN_QUIRKS: &[KnownQuirk] = &[
    KnownQuirk {
        bundle_id: "com.microsoft.rdc.macos",
        quirks: KEYCODES,
        reason: "Microsoft Remote Desktop / Windows App forwards scancodes to the remote machine",
    },
    KnownQuirk {
        bundle_id: "com.citrix.receiver.icaviewer.mac",
        quirks: KEYCODES,
        reason: "Citrix Viewer forwards keycodes to the remote session",
    },
    KnownQuirk {
        bundle_id: "com.apple.ScreenSharing",
        quirks: KEYCODES,
        reason: "Screen Sharing (VNC) forwards keys, not text",
    },
    KnownQuirk {
        bundle_id: "com.realvnc.vncviewer",
        quirks: KEYCODES,
        reason: "VNC viewer forwards keys, not text",
    },
    KnownQuirk {
        bundle_id: "com.teamviewer.TeamViewer",
        quirks: KEYCODES,
        reason: "remote-control client forwards keycodes",
    },
    KnownQuirk {
        bundle_id: "com.vmware.fusion",
        quirks: KEYCODES,
        reason: "virtual machine console forwards keycodes to the guest",
    },
    KnownQuirk {
        bundle_id: "com.parallels.desktop.console",
        quirks: KEYCODES,
        reason: "virtual machine console forwards keycodes to the guest",
    },
    KnownQuirk {
        bundle_id: "com.utmapp.UTM",
        quirks: KEYCODES,
        reason: "virtual machine console forwards keycodes to the guest",
    },
    KnownQuirk {
        bundle_id: "org.virtualbox.app.VirtualBoxVM",
        quirks: KEYCODES,
        reason: "virtual machine console forwards keycodes to the guest",
    },
    KnownQuirk {
        bundle_id: "com.google.Chrome",
        quirks: BURSTY,
        reason: "Chromium renderers can drop back-to-back synthetic text events",
    },
    KnownQuirk { bundle_id: "com.microsoft.VSCode", quirks: BURSTY, reason: "Electron (Chromium) renderer" },
    KnownQuirk {
        bundle_id: "com.tinyspeck.slackmacgap",
        quirks: BURSTY,
        reason: "Electron (Chromium) renderer",
    },
];

/// Resolver consulted before the table: return `Some` to decide for a bundle id.
pub type QuirkResolver = Box<dyn Fn(&str) -> Option<AppQuirks> + Send + Sync>;

/// Bundle id → [`AppQuirks`], built-ins plus overrides plus an optional resolver.
///
/// Lookup order: resolver, then overrides set with [`QuirkTable::set`], then the built-in
/// [`KNOWN_QUIRKS`], else [`AppQuirks::NONE`]. Bundle ids compare case-insensitively (as
/// Launch Services does).
#[derive(Default)]
pub struct QuirkTable {
    overrides: HashMap<String, AppQuirks>,
    resolver: Option<QuirkResolver>,
    builtins: bool,
}

impl fmt::Debug for QuirkTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuirkTable")
            .field("overrides", &self.overrides)
            .field("resolver", &self.resolver.is_some())
            .field("builtins", &self.builtins)
            .finish()
    }
}

impl QuirkTable {
    /// The built-in table.
    pub fn new() -> Self {
        Self { builtins: true, ..Self::default() }
    }

    /// A table with no built-ins (only what you add).
    pub fn empty() -> Self {
        Self::default()
    }

    /// Set (or replace) the quirks for one app. Setting [`AppQuirks::NONE`] disables a
    /// built-in entry.
    pub fn set(&mut self, bundle_id: &str, quirks: AppQuirks) -> &mut Self {
        self.overrides.insert(bundle_id.to_ascii_lowercase(), quirks);
        self
    }

    /// Remove an override, falling back to the built-in entry (if any).
    pub fn unset(&mut self, bundle_id: &str) -> &mut Self {
        self.overrides.remove(&bundle_id.to_ascii_lowercase());
        self
    }

    /// Install a resolver that is asked first for every lookup.
    pub fn set_resolver(&mut self, resolver: impl Fn(&str) -> Option<AppQuirks> + Send + Sync + 'static) {
        self.resolver = Some(Box::new(resolver));
    }

    /// The quirks for `bundle_id`.
    pub fn get(&self, bundle_id: &str) -> AppQuirks {
        if let Some(q) = self.resolver.as_ref().and_then(|r| r(bundle_id)) {
            return q;
        }
        if let Some(q) = self.overrides.get(&bundle_id.to_ascii_lowercase()) {
            return *q;
        }
        if self.builtins {
            if let Some(k) = KNOWN_QUIRKS.iter().find(|k| k.bundle_id.eq_ignore_ascii_case(bundle_id)) {
                return k.quirks;
            }
        }
        AppQuirks::NONE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_overrides_and_resolver() {
        let mut t = QuirkTable::new();
        assert!(t.get("com.microsoft.rdc.macos").ignores_unicode);
        assert!(t.get("COM.VMWARE.FUSION").ignores_unicode, "case-insensitive");
        assert!(t.get("com.apple.TextEdit").is_empty());
        t.set("com.apple.TextEdit", AppQuirks { ignores_unicode: true, min_type_delay: None });
        assert!(t.get("com.apple.textedit").ignores_unicode);
        t.set("com.vmware.fusion", AppQuirks::NONE);
        assert!(t.get("com.vmware.fusion").is_empty(), "override disables a built-in");
        t.unset("com.vmware.fusion");
        assert!(t.get("com.vmware.fusion").ignores_unicode);
        t.set_resolver(|id| id.starts_with("com.example.").then_some(AppQuirks::NONE));
        assert!(t.get("com.example.x").is_empty());
        assert!(QuirkTable::empty().get("com.microsoft.rdc.macos").is_empty());
    }

    #[test]
    fn apply_adjusts_config() {
        let mut cfg = InputConfig::default();
        QuirkTable::new().get("com.utmapp.UTM").apply(&mut cfg);
        assert!(cfg.text.layout_keycodes);
        assert_eq!(cfg.timing.type_delay, Duration::from_millis(8));
        let mut cfg = InputConfig::default();
        cfg.timing.type_delay = Duration::from_millis(20);
        AppQuirks { ignores_unicode: false, min_type_delay: Some(Duration::from_millis(2)) }.apply(&mut cfg);
        assert_eq!(cfg.timing.type_delay, Duration::from_millis(20), "only ever raises the delay");
        assert!(!cfg.text.layout_keycodes);
    }

    #[test]
    fn known_table_is_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for k in KNOWN_QUIRKS {
            assert!(seen.insert(k.bundle_id.to_ascii_lowercase()), "duplicate {}", k.bundle_id);
            assert!(!k.quirks.is_empty() && !k.reason.is_empty());
        }
    }
}
