//! The declarative safety policy: plain data, loadable from TOML or JSON.
//!
//! Every section and field is optional in a policy file; anything left out takes the default
//! documented here. Unknown keys are rejected, so a typo cannot silently disable a rule.
//! Numeric limits use `0` for "unlimited".

use std::path::{Path, PathBuf};

use cu_core::{Error, KeyChord, Rect, Result};
use serde::{Deserialize, Serialize};

/// What the guard is allowed to do. Compile it with [`CompiledPolicy::new`](crate::CompiledPolicy::new)
/// (done for you by [`GuardedBackend`](crate::GuardedBackend)).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    /// Validate, rate-limit and log every action but perform none of them.
    pub dry_run: bool,
    pub actions: ActionToggles,
    pub apps: AppRules,
    pub windows: WindowRules,
    pub regions: RegionRules,
    pub keys: KeyRules,
    pub limits: Limits,
    pub urls: UrlRules,
    pub sensitive: SensitiveRules,
    pub screenshots: ScreenshotRules,
    pub resolution: Resolution,
    pub audit: AuditOptions,
    /// Apps where typing is code execution (terminals, script editors).
    pub terminals: TerminalRules,
    /// Rules on the UI elements that accessibility actions and menu clicks land on.
    pub elements: ElementRules,
    /// How reads of UI content (accessibility tree, elements, OCR) are treated.
    pub reads: ReadRules,
    /// Classes of action that always need the [`Confirmer`](crate::Confirmer)'s approval.
    pub confirm: ConfirmRules,
}

/// Coarse on/off switches per kind of action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ActionToggles {
    /// Typing text and pressing keys.
    pub keyboard: bool,
    /// Moving, clicking, dragging and scrolling.
    pub mouse: bool,
    /// Accessibility actions on elements (press, set value, focus).
    pub element: bool,
    /// Launching applications.
    pub launch: bool,
    /// Bringing an application or window to the front.
    pub activate: bool,
    /// Quitting applications. Off by default.
    pub quit: bool,
    /// Opening URLs and files with their default handler (further restricted by [`UrlRules`]).
    pub open: bool,
    /// Capturing the screen.
    pub screenshot: bool,
}

impl Default for ActionToggles {
    fn default() -> Self {
        Self {
            keyboard: true,
            mouse: true,
            element: true,
            launch: true,
            activate: true,
            quit: false,
            open: true,
            screenshot: true,
        }
    }
}

/// Which applications may be targeted. Patterns are case-insensitive globs matched against
/// both the bundle id and the app name, e.g. `com.apple.Terminal`, `com.apple.*`, `Safari`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppRules {
    /// When non-empty, only matching apps may be targeted and everything else — including
    /// points that are over no window at all — is denied.
    pub allow: Vec<String>,
    /// Matching apps are always denied; wins over `allow`.
    pub deny: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WindowRules {
    /// Windows whose title matches are off-limits. A pattern without wildcards matches as a
    /// case-insensitive substring; with `*` or `?` it must match the whole title.
    pub deny_titles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RegionRules {
    /// Rectangles in global points that pointer actions may not touch. A drag may not start,
    /// end, or pass through one.
    pub deny: Vec<Rect>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct KeyRules {
    /// Chords that are never sent. A chord is refused when its key matches and it holds *at
    /// least* the listed modifiers, so `cmd+q` also covers `cmd+shift+q` (log out) and
    /// `ctrl+cmd+q` (lock screen). Modifiers held through separate key-down actions count.
    /// On Windows `cmd` is Ctrl, and the rules treat the two as one modifier; the default
    /// there adds `alt+f4` (close the app, or the shut-down dialog on the desktop).
    pub deny_chords: Vec<KeyChord>,
    /// Raw virtual keycodes (`raw:NN`) can reach keys with no name (power, eject), so they are
    /// refused unless this is set. Even when allowed, raw codes of US-ANSI keys are matched
    /// against the denied chords as the keys they are (`cmd+raw:12` is `cmd+q`), as are native
    /// Windows virtual keys (`raw:0x8051` is Q) on Windows; the Windows key itself is always
    /// refused there.
    pub allow_raw_keycodes: bool,
    /// Also refuse the built-in list of system shortcuts no agent needs and that bypass other
    /// rules: lock screen, log out, the force-quit dialog, emptying the trash, and the
    /// screenshot shortcuts (which copy unredacted pixels to a file or the clipboard). See
    /// [`KeyRules::SYSTEM_SHORTCUTS`] (on Windows [`KeyRules::WINDOWS_SYSTEM_SHORTCUTS`]:
    /// the security screen and Task Manager).
    pub deny_system_shortcuts: bool,
    /// Refuse shortcuts that open system-wide launchers and switchers, which reach any app
    /// regardless of the app rules: Spotlight, the app switcher, Mission Control and Spaces,
    /// keyboard focus on the Dock / menu bar, and the Globe-key shortcuts. See
    /// [`KeyRules::LAUNCHERS`] (on Windows [`KeyRules::WINDOWS_LAUNCHERS`]: Alt+Tab, the
    /// Start menu). Unset (the default) means "on when `apps.allow` is non-empty".
    pub deny_launchers: Option<bool>,
    /// Refuse `cmd` / `ctrl` chords whose key is a non-ASCII character. macOS matches
    /// shortcuts by key position on non-Latin layouts, so `cmd+й` is `cmd+q` on a Russian
    /// layout; no real shortcut needs this. Control characters that are not a named key
    /// (`\u{1}`, `\u{11}`, ...) are refused the same way: no layout has them, and the driver
    /// sends them on another key's keycode.
    pub deny_non_ascii_shortcuts: bool,
    /// Let typed text contain control characters other than newline, carriage return and
    /// tab: escape, backspace, delete, the other C0 controls, and Unicode bidirectional
    /// overrides. Off by default: each of these is a key press in disguise (escape dismisses
    /// dialogs and hides the user's stop key) or a way to make text read differently than it
    /// runs.
    pub allow_text_control_chars: bool,
}

impl KeyRules {
    /// Refused when [`deny_system_shortcuts`](Self::deny_system_shortcuts) is on, each with
    /// what it does. A chord is refused if it holds *at least* these modifiers.
    pub const SYSTEM_SHORTCUTS: &'static [(&'static str, &'static str)] = &[
        ("ctrl+cmd+q", "lock screen"),
        ("cmd+shift+q", "log out"),
        ("cmd+alt+escape", "force quit dialog"),
        ("cmd+shift+delete", "empty trash"),
        ("cmd+shift+3", "screenshot"),
        ("cmd+shift+4", "screenshot"),
        ("cmd+shift+5", "screenshot"),
        ("cmd+shift+6", "screenshot"),
    ];

    /// [`SYSTEM_SHORTCUTS`](Self::SYSTEM_SHORTCUTS) on Windows. The Windows-key shortcuts
    /// (`Win+L`, `Win+R`, ...) are not listed: the Windows key is only reachable as a raw
    /// keycode, which [`allow_raw_keycodes`](Self::allow_raw_keycodes) refuses by default.
    /// Allowing raw keycodes on Windows allows the Windows key and everything it opens.
    pub const WINDOWS_SYSTEM_SHORTCUTS: &'static [(&'static str, &'static str)] =
        &[("ctrl+alt+delete", "security screen"), ("ctrl+shift+escape", "Task Manager")];

    /// [`LAUNCHERS`](Self::LAUNCHERS) on Windows.
    pub const WINDOWS_LAUNCHERS: &'static [(&'static str, &'static str)] = &[
        ("alt+tab", "app switcher"),
        ("ctrl+alt+tab", "app switcher"),
        ("alt+escape", "cycle windows across apps"),
        ("ctrl+escape", "Start menu"),
    ];

    /// The system shortcuts of the platform this is built for: [`WINDOWS_SYSTEM_SHORTCUTS`]
    /// on Windows, [`SYSTEM_SHORTCUTS`] elsewhere.
    ///
    /// [`WINDOWS_SYSTEM_SHORTCUTS`]: Self::WINDOWS_SYSTEM_SHORTCUTS
    /// [`SYSTEM_SHORTCUTS`]: Self::SYSTEM_SHORTCUTS
    pub fn system_shortcuts() -> &'static [(&'static str, &'static str)] {
        if cfg!(windows) {
            Self::WINDOWS_SYSTEM_SHORTCUTS
        } else {
            Self::SYSTEM_SHORTCUTS
        }
    }

    /// The launchers of the platform this is built for: [`WINDOWS_LAUNCHERS`] on Windows,
    /// [`LAUNCHERS`] elsewhere.
    ///
    /// [`WINDOWS_LAUNCHERS`]: Self::WINDOWS_LAUNCHERS
    /// [`LAUNCHERS`]: Self::LAUNCHERS
    pub fn launchers() -> &'static [(&'static str, &'static str)] {
        if cfg!(windows) {
            Self::WINDOWS_LAUNCHERS
        } else {
            Self::LAUNCHERS
        }
    }

    /// Refused when [`deny_launchers`](Self::deny_launchers) is in effect.
    pub const LAUNCHERS: &'static [(&'static str, &'static str)] = &[
        ("cmd+space", "Spotlight"),
        ("cmd+alt+space", "Finder search"),
        ("cmd+tab", "app switcher"),
        ("ctrl+up", "Mission Control"),
        ("ctrl+down", "application windows"),
        ("ctrl+left", "switch Space"),
        ("ctrl+right", "switch Space"),
        ("ctrl+f2", "keyboard focus on the menu bar"),
        ("ctrl+f3", "keyboard focus on the Dock"),
        ("ctrl+f4", "cycle windows across apps"),
        ("ctrl+f8", "keyboard focus on status menus"),
        ("fn+a", "keyboard focus on the Dock"),
        ("fn+c", "Control Center"),
        ("fn+n", "Notification Center"),
        ("fn+q", "Quick Note"),
    ];
}

impl Default for KeyRules {
    fn default() -> Self {
        // Quit / log out / lock, force quit, and empty trash.
        let mac: &[&str] = &["cmd+q", "cmd+alt+escape", "cmd+shift+delete"];
        // Ctrl+Q quits many apps there too; Alt+F4 closes the app or opens the shut-down dialog.
        let windows: &[&str] = &["alt+f4", "cmd+q", "cmd+shift+delete"];
        let deny_chords = if cfg!(windows) { windows } else { mac };
        let deny_chords = deny_chords.iter().filter_map(|s| s.parse().ok()).collect();
        Self {
            deny_chords,
            allow_raw_keycodes: false,
            deny_system_shortcuts: true,
            deny_launchers: None,
            deny_non_ascii_shortcuts: true,
            allow_text_control_chars: false,
        }
    }
}

/// Size, rate and session limits. `0` disables a limit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Longest text (in characters) a single type-text or set-value action may carry.
    pub max_text_len: usize,
    /// Sustained action rate (token bucket refill).
    pub actions_per_second: f64,
    /// Bucket size: how many actions may be issued back to back.
    pub burst: u32,
    /// The session ends this many seconds after the guard is created.
    pub max_session_secs: u64,
    /// The session ends after this many actions.
    pub max_actions: u64,
    /// Longest single wait action, in milliseconds.
    pub max_wait_ms: u32,
    /// Highest click count (1 = single, 2 = double, ...) one click action may carry. Without
    /// it one rate-limit token buys up to 255 clicks.
    pub max_click_count: u8,
    /// Most points one drag path may have.
    pub max_path_points: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_text_len: 10_000,
            actions_per_second: 30.0,
            burst: 60,
            max_session_secs: 0,
            max_actions: 0,
            max_wait_ms: 60_000,
            max_click_count: 3,
            max_path_points: 1_000,
        }
    }
}

/// Restrictions on [`AppControl::open`](cu_core::AppControl::open) targets.
///
/// A target with no scheme is a file path and is treated as scheme `file`. Domain rules apply
/// to targets that have a host; a literal domain also covers its subdomains (`example.com`
/// matches `www.example.com`), and globs such as `*.corp.example` are accepted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UrlRules {
    /// When non-empty, only these schemes may be opened. Default: `http`, `https`.
    pub allow_schemes: Vec<String>,
    pub deny_schemes: Vec<String>,
    /// When non-empty, a URL with a host must match one of these.
    pub allow_domains: Vec<String>,
    pub deny_domains: Vec<String>,
    /// Refuse hosts with non-ASCII characters or punycode (`xn--`) labels unless an
    /// `allow_domains` entry matches them: look-alike domains (`pаypal.com` with a Cyrillic
    /// `а`) would otherwise slip past a deny list.
    pub deny_idn: bool,
    /// Refuse schemes that run code, mount shares or change settings (`javascript:`, `data:`,
    /// `file:`, `x-apple.systempreferences:`, `smb:`, `ssh:`, `x-man-page:`, ...; see
    /// [`UrlRules::RISKY_SCHEMES`]) unless `allow_schemes` names them explicitly. Matters when
    /// `allow_schemes` is empty (any scheme).
    pub deny_risky_schemes: bool,
    /// File extensions (case-insensitive, without the dot) that are never opened, because
    /// opening them runs code, installs something or opens another target: app bundles,
    /// scripts, `.command` / `.terminal` / `.workflow` files, installers, configuration
    /// profiles, `.webloc` / `.fileloc` shortcuts. Checked on the path as given and, when it
    /// exists, on the file it resolves to through symlinks.
    pub deny_file_types: Vec<String>,
    /// Allow opening files that have an execute permission bit set. Off by default: macOS
    /// runs an extensionless executable in Terminal when it is opened.
    pub allow_executable_files: bool,
}

impl UrlRules {
    /// Refused by [`deny_risky_schemes`](Self::deny_risky_schemes).
    pub const RISKY_SCHEMES: &'static [&'static str] = &[
        "javascript",
        "vbscript",
        "data",
        "file",
        "applescript",
        "x-apple.systempreferences",
        "x-apple-helpviewer",
        "help",
        "x-man-page",
        "shortcuts",
        "workflow",
        "itms-services",
        "ssh",
        "telnet",
        "vnc",
        "smb",
        "afp",
        "nfs",
        "cifs",
        "ftp",
        "sftp",
        "vscode",
        "vscode-insiders",
        // Windows protocol handlers that run tools, install packages or change settings.
        "ms-settings",
        "ms-msdt",
        "ms-officecmd",
        "ms-appinstaller",
        "ms-cxh",
        "ms-cxh-full",
        "search-ms",
        "search",
        "shell",
        "mk",
        "its",
        "ms-its",
        "res",
    ];

    /// The default [`deny_file_types`](Self::deny_file_types).
    pub const RISKY_FILE_TYPES: &'static [&'static str] = &[
        "app",
        "command",
        "tool",
        "terminal",
        "workflow",
        "action",
        "scpt",
        "scptd",
        "applescript",
        "sh",
        "bash",
        "zsh",
        "csh",
        "tcsh",
        "ksh",
        "fish",
        "py",
        "pyw",
        "pl",
        "rb",
        "jar",
        "pkg",
        "mpkg",
        "dmg",
        "mobileconfig",
        "configprofile",
        "prefpane",
        "saver",
        "kext",
        "plugin",
        "service",
        "osax",
        "xpc",
        "systemextension",
        "dylib",
        "fileloc",
        "webloc",
        "inetloc",
        "url",
        "shortcut",
        // Windows: executables, scripts, installers, shortcuts and other files the shell runs.
        "exe",
        "com",
        "scr",
        "pif",
        "cpl",
        "msc",
        "bat",
        "cmd",
        "ps1",
        "psm1",
        "psd1",
        "vbs",
        "vbe",
        "js",
        "jse",
        "wsf",
        "wsh",
        "hta",
        "msi",
        "msp",
        "mst",
        "msix",
        "msixbundle",
        "appx",
        "appxbundle",
        "appinstaller",
        "application",
        "appref-ms",
        "lnk",
        "reg",
        "inf",
        "gadget",
        "jnlp",
        "diagcab",
        "settingcontent-ms",
        "library-ms",
        "search-ms",
        "searchconnector-ms",
        "chm",
        "dll",
        "sys",
        "ocx",
        "xll",
        "iso",
        "img",
        "vhd",
        "vhdx",
    ];
}

impl Default for UrlRules {
    fn default() -> Self {
        Self {
            allow_schemes: vec!["http".into(), "https".into()],
            deny_schemes: Vec::new(),
            allow_domains: Vec::new(),
            deny_domains: Vec::new(),
            deny_idn: true,
            deny_risky_schemes: true,
            deny_file_types: Self::RISKY_FILE_TYPES.iter().map(|s| s.to_string()).collect(),
            allow_executable_files: false,
        }
    }
}

/// What to do when an action lands in a sensitive context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensitiveMode {
    /// Detection off.
    Allow,
    /// Ask the [`Confirmer`](crate::Confirmer); the default confirmer refuses.
    #[default]
    Confirm,
    /// Always refuse.
    Deny,
}

/// The sensitive-context detector: password fields, password managers, privacy settings and
/// windows whose title looks like banking or authentication.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SensitiveRules {
    pub mode: SensitiveMode,
    /// Treat keyboard input while a secure text field has focus, and element actions on one, as
    /// sensitive. Costs one focused-element query per keyboard action.
    pub secure_text_fields: bool,
    /// Apps that are sensitive as a whole (bundle id / name globs).
    pub apps: Vec<String>,
    /// The system settings app(s); only the panes below are sensitive.
    pub settings_apps: Vec<String>,
    /// Settings window titles (pane names) that are sensitive. Substring match unless the
    /// pattern has wildcards.
    pub settings_panes: Vec<String>,
    /// Window-title keywords that are sensitive in any app. Substring match unless the pattern
    /// has wildcards.
    pub titles: Vec<String>,
}

impl Default for SensitiveRules {
    fn default() -> Self {
        let list = |items: &[&str]| items.iter().map(|s| s.to_string()).collect();
        Self {
            mode: SensitiveMode::Confirm,
            secure_text_fields: true,
            apps: list(&[
                "com.apple.keychainaccess",
                "Keychain Access",
                "com.apple.Passwords",
                "com.apple.SecurityAgent",
                "SecurityAgent",
                "com.apple.LocalAuthentication.UIAgent",
                "coreautha",
                "com.1password.*",
                "com.agilebits.onepassword*",
                "com.bitwarden.desktop",
                "com.lastpass.*",
                "com.dashlane.*",
                // Windows: credential prompts and password managers, by listed name or image path.
                "Credential Manager",
                "*\\CredentialUIBroker.exe",
                "1Password*",
                "Bitwarden*",
                "KeePass*",
                "LastPass*",
                "Dashlane*",
            ]),
            settings_apps: list(&[
                "com.apple.systempreferences",
                "System Settings",
                "System Preferences",
                // Windows Settings and Control Panel.
                "Settings",
                "*\\SystemSettings.exe",
                "Control Panel",
                "Windows Security",
            ]),
            settings_panes: list(&[
                "Privacy",
                "Security",
                "Passwords",
                "Touch ID",
                "Login Password",
                "Users & Groups",
                "Sharing",
                "Apple Account",
                "Apple ID",
                "Wallet",
                "Internet Accounts",
                "Profiles",
                // Windows Settings pages.
                "Accounts",
                "Sign-in options",
                "Windows Security",
                "Family",
            ]),
            titles: list(&[
                "bank",
                "paypal",
                "venmo",
                "brokerage",
                "wire transfer",
                "payment",
                "checkout",
                "credit card",
                "password",
                "passkey",
                "sign in",
                "log in",
                "login",
                "two-factor",
                "verification code",
                "keychain",
                "private key",
                "recovery phrase",
                "seed phrase",
            ]),
        }
    }
}

/// What the guarded [`ScreenCapture`](cu_core::ScreenCapture) blacks out before a frame
/// reaches the frontend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScreenshotRules {
    /// Black out windows the app / title rules deny (and, with an allow list, every window
    /// that is not allowed).
    pub redact_denied_windows: bool,
    /// Also black out windows the sensitive-context detector flags.
    pub redact_sensitive_windows: bool,
    /// Black out secure text fields of the frontmost app (walks its accessibility tree on
    /// every capture).
    pub redact_secure_fields: bool,
    /// Black out the off-limits regions of [`RegionRules`].
    pub redact_denied_regions: bool,
    /// Assume normal-layer windows are opaque, so a denied window is only blacked out where no
    /// permitted window covers it. Turn off to black out the full bounds of denied windows
    /// regardless of stacking (safer when translucent windows are in use).
    pub assume_opaque_windows: bool,
}

impl Default for ScreenshotRules {
    fn default() -> Self {
        Self {
            redact_denied_windows: true,
            redact_sensitive_windows: false,
            redact_secure_fields: false,
            redact_denied_regions: false,
            assume_opaque_windows: true,
        }
    }
}

/// How action targets are resolved.
///
/// Deciding which app a click or keystroke lands in needs the window and app lists, which on a
/// real Mac cost on the order of a millisecond to fetch. They are cached briefly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Resolution {
    /// How long a window / app list may be reused, in milliseconds. `0` re-queries for every
    /// action.
    pub cache_ms: u32,
    /// Also drop the cache after every action that can change focus or window stacking
    /// (clicks, key presses, element actions, app control), so the next action sees the
    /// result. Turning this off trades accuracy within `cache_ms` for speed.
    pub invalidate_on_action: bool,
    /// Narrow the check-then-act race: when a decision was made from a cached window / app
    /// list, re-read what it depended on immediately before delivery — the frontmost app for
    /// keyboard input, the window under the pointer for clicks, button presses and drags —
    /// and refuse if the target changed to one that is not plainly allowed. Long typed text is
    /// delivered in chunks with the frontmost app re-checked between them.
    pub revalidate: bool,
    /// After delivering keyboard input, check the frontmost app again; if it changed while
    /// the input was in flight, drop the target cache and say so in the audit record.
    pub verify_after: bool,
}

impl Default for Resolution {
    fn default() -> Self {
        Self { cache_ms: 100, invalidate_on_action: true, revalidate: true, verify_after: false }
    }
}

/// Audit log settings. See [`AuditLog`](crate::AuditLog).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuditOptions {
    /// Where to append the JSONL log. `None` disables logging unless a log is attached in code.
    pub path: Option<PathBuf>,
    /// Record only the length and a keyed hash of typed text and set values.
    pub redact_text: bool,
    /// Strip the query string and fragment from logged URLs.
    pub redact_urls: bool,
    /// Record window titles. Turn off if document names are confidential.
    pub log_window_titles: bool,
    /// Rotate once the file would exceed this many bytes (`0` = never).
    pub max_bytes: u64,
    /// How many rotated files (`log.1`, `log.2`, ...) to keep.
    pub max_files: u32,
    /// Refuse further actions if a record cannot be written.
    pub required: bool,
    /// `0` (the default) writes every record to the file immediately, one `write` call each.
    /// A positive value batches records of *performed* actions in memory until this many
    /// bytes are pending, trading durability on a crash for speed; refusals and aborts are
    /// always written at once, together with everything pending.
    pub buffer_bytes: usize,
    /// Before each write, check that the log path still names the file being written (one
    /// `stat`). If it was deleted, renamed or replaced, reopen the path and record an
    /// `audit_gap` so the tampering is visible instead of records vanishing into an unlinked
    /// file.
    pub detect_tampering: bool,
}

impl Default for AuditOptions {
    fn default() -> Self {
        Self {
            path: None,
            redact_text: true,
            redact_urls: true,
            log_window_titles: true,
            max_bytes: 16 * 1024 * 1024,
            max_files: 5,
            required: true,
            buffer_bytes: 0,
            detect_tampering: true,
        }
    }
}

/// Apps where typing is code execution: every keystroke into a terminal, script editor or
/// automation tool may run a command as the user. Keyboard input, pasting, element value /
/// press actions and drops into these apps follow [`mode`](Self::mode).
///
/// An app named by a literal (wildcard-free) entry of `apps.allow` is exempt: allow-listing
/// a terminal by name says the agent is meant to drive it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TerminalRules {
    /// Bundle id / name globs.
    pub apps: Vec<String>,
    /// `allow` turns the rule off; `confirm` (the default) asks the confirmer; `deny` refuses.
    pub mode: SensitiveMode,
}

impl Default for TerminalRules {
    fn default() -> Self {
        let apps = [
            "com.apple.Terminal",
            "com.googlecode.iterm2",
            "dev.warp.Warp*",
            "net.kovidgoyal.kitty",
            "org.alacritty",
            "io.alacritty",
            "com.github.wez.wezterm",
            "co.zeit.hyper",
            "com.mitchellh.ghostty",
            "com.apple.ScriptEditor2",
            "com.apple.Automator",
            "com.apple.shortcuts",
            "Terminal",
            "iTerm*",
            "Script Editor",
            // Windows: names as listed (FileDescription or package name) and image paths.
            "Windows Command Processor",
            "Command Prompt",
            "Windows PowerShell*",
            "PowerShell*",
            "Windows Terminal",
            "Microsoft.WindowsTerminal*",
            "*\\cmd.exe",
            "*\\powershell.exe",
            "*\\powershell_ise.exe",
            "*\\pwsh.exe",
            "*\\WindowsTerminal.exe",
            "*\\wt.exe",
            "*\\wsl.exe",
            "*\\bash.exe",
            "*\\mintty.exe",
            "cmd.exe",
            "powershell.exe",
            "pwsh.exe",
        ];
        Self { apps: apps.iter().map(|s| s.to_string()).collect(), mode: SensitiveMode::Confirm }
    }
}

/// Rules on the element an accessibility press or a menu click lands on. These close the
/// route around denied chords through menus: pressing *Quit*, *Log Out* or *Shut Down* in a
/// menu does what `cmd+q` or the power button would.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ElementRules {
    /// Case-insensitive whole-label globs (title, else description). Matching elements may not
    /// be pressed through accessibility, and clicks on matching menu items are refused.
    /// English defaults; add your system language's spellings.
    pub deny_titles: Vec<String>,
}

impl Default for ElementRules {
    fn default() -> Self {
        let titles = [
            "Quit",
            "Quit *",
            "Force Quit*",
            "Log Out*",
            "Shut Down*",
            "Restart*",
            "Sleep",
            "Lock Screen",
            "Empty Trash*",
            "Erase*",
            // Windows Start-menu power and account items.
            "Sign out*",
            "Lock",
            "Switch user*",
        ];
        Self { deny_titles: titles.iter().map(|s| s.to_string()).collect() }
    }
}

/// How reads of UI content are treated: [`Accessibility::tree`](cu_core::Accessibility::tree),
/// `element`, `element_at`, `focused_element`, window captures and OCR. App and window deny
/// rules always apply to reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReadRules {
    /// Apply the sensitive-context detector to targeted reads: reading the tree of a password
    /// manager, a privacy pane or a banking window follows `sensitive.mode` like an action
    /// would. Full-screen captures are governed by `screenshots.redact_sensitive_windows`.
    pub sensitive: bool,
    /// Reads spend rate-limit tokens (they never count toward `limits.max_actions`).
    pub rate_limited: bool,
    /// Write reads to the audit log (captures are always logged).
    pub audited: bool,
    /// Blank the titles of denied windows in [`AppControl::windows`](cu_core::AppControl::windows),
    /// so window titles (mail subjects, document names) of off-limits apps are not read either.
    pub hide_denied_titles: bool,
}

impl Default for ReadRules {
    fn default() -> Self {
        Self { sensitive: true, rate_limited: false, audited: false, hide_denied_titles: true }
    }
}

/// Classes of action that need the [`Confirmer`](crate::Confirmer)'s approval every time,
/// on top of whatever the other rules say. All off by default; [`Policy::supervised`] turns on
/// everything consequential.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConfirmRules {
    /// Typing and key presses.
    pub keyboard: bool,
    /// Clicks, button presses and drags (not hovering or scrolling).
    pub clicks: bool,
    pub scroll: bool,
    /// Accessibility press / set-value / focus.
    pub element: bool,
    pub launch: bool,
    /// Bringing an app or window to the front.
    pub activate: bool,
    pub quit: bool,
    pub open: bool,
}

impl Policy {
    /// A policy with every rule, limit and detector switched off. Useful as a base for tests
    /// and for measuring overhead; not a sensible production default.
    pub fn permissive() -> Self {
        Self {
            dry_run: false,
            actions: ActionToggles { quit: true, ..ActionToggles::default() },
            apps: AppRules::default(),
            windows: WindowRules::default(),
            regions: RegionRules::default(),
            keys: KeyRules {
                deny_chords: Vec::new(),
                allow_raw_keycodes: true,
                deny_system_shortcuts: false,
                deny_launchers: Some(false),
                deny_non_ascii_shortcuts: false,
                allow_text_control_chars: true,
            },
            limits: Limits {
                max_text_len: 0,
                actions_per_second: 0.0,
                burst: 0,
                max_session_secs: 0,
                max_actions: 0,
                max_wait_ms: 0,
                max_click_count: 0,
                max_path_points: 0,
            },
            urls: UrlRules {
                allow_schemes: Vec::new(),
                deny_idn: false,
                deny_risky_schemes: false,
                deny_file_types: Vec::new(),
                allow_executable_files: true,
                ..UrlRules::default()
            },
            sensitive: SensitiveRules { mode: SensitiveMode::Allow, ..SensitiveRules::default() },
            screenshots: ScreenshotRules { redact_denied_windows: false, ..ScreenshotRules::default() },
            resolution: Resolution { revalidate: false, ..Resolution::default() },
            audit: AuditOptions::default(),
            terminals: TerminalRules { mode: SensitiveMode::Allow, ..TerminalRules::default() },
            elements: ElementRules { deny_titles: Vec::new() },
            reads: ReadRules { sensitive: false, hide_denied_titles: false, ..ReadRules::default() },
            confirm: ConfirmRules::default(),
        }
    }

    /// Observe but never act: screenshots, OCR and accessibility reads work (subject to the
    /// default deny and sensitive rules); every input, element action, launch, activation,
    /// quit and open is refused. Releasing held input stays possible.
    pub fn read_only() -> Self {
        Self {
            actions: ActionToggles {
                keyboard: false,
                mouse: false,
                element: false,
                launch: false,
                activate: false,
                quit: false,
                open: false,
                screenshot: true,
            },
            ..Self::default()
        }
    }

    /// Confine the agent to one app, the most useful real-world policy. Only windows of the
    /// app matching `app` (bundle id or name glob) can be clicked, typed into, read or seen —
    /// every other window is blacked out of screenshots. Launchers and app switchers are off,
    /// as is `open` (its URL would land in another app). Sensitive contexts inside the app
    /// still need confirmation. Allow-listing the app by a literal bundle id or name exempts it
    /// from the terminal rule, so `single_app("com.apple.Terminal")` really drives Terminal.
    pub fn single_app(app: impl Into<String>) -> Self {
        let mut policy = Self::default();
        policy.apps.allow = vec![app.into()];
        policy.actions.open = false;
        policy.keys.deny_launchers = Some(true);
        policy
    }

    /// Confine the agent to the common web browsers, opening only `http(s)` URLs.
    pub fn browser_only() -> Self {
        let mut policy = Self::default();
        let browsers = [
            "com.apple.Safari",
            "com.google.Chrome",
            "com.google.Chrome.canary",
            "org.chromium.Chromium",
            "org.mozilla.firefox",
            "company.thebrowser.Browser",
            "com.microsoft.edgemac",
            "com.brave.Browser",
            "com.operasoftware.Opera",
            "com.vivaldi.Vivaldi",
        ];
        policy.apps.allow = browsers.iter().map(|s| s.to_string()).collect();
        policy.keys.deny_launchers = Some(true);
        policy.actions.quit = false;
        policy
    }

    /// The default rules, plus a human confirmation for everything consequential: typing,
    /// clicks, drags, element actions, launching, activating and opening. Hovering, scrolling,
    /// waiting and reading pass without asking. Needs a real [`Confirmer`](crate::Confirmer);
    /// with the default one everything consequential is refused.
    pub fn supervised() -> Self {
        Self {
            confirm: ConfirmRules {
                keyboard: true,
                clicks: true,
                scroll: false,
                element: true,
                launch: true,
                activate: true,
                quit: true,
                open: true,
            },
            ..Self::default()
        }
    }

    pub fn from_json_str(json: &str) -> Result<Self> {
        serde_json::from_str(json).map_err(|e| Error::InvalidArgument(format!("invalid policy JSON: {e}")))
    }

    #[cfg(feature = "toml")]
    pub fn from_toml_str(text: &str) -> Result<Self> {
        toml::from_str(text).map_err(|e| Error::InvalidArgument(format!("invalid policy TOML: {e}")))
    }

    /// Load a policy file, choosing the format by extension (`.json`, otherwise TOML).
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path)?;
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) {
            return Self::from_json_str(&text);
        }
        #[cfg(feature = "toml")]
        {
            Self::from_toml_str(&text)
        }
        #[cfg(not(feature = "toml"))]
        {
            Err(Error::Unsupported(format!(
                "{}: TOML policies need the `toml` feature of cu-safety",
                path.display()
            )))
        }
    }

    pub fn to_json_string(&self) -> Result<String> {
        serde_json::to_string_pretty(self).map_err(|e| Error::other(format!("cannot serialize policy: {e}")))
    }

    #[cfg(feature = "toml")]
    pub fn to_toml_string(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(|e| Error::other(format!("cannot serialize policy: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_conservative() {
        let p = Policy::default();
        assert!(!p.actions.quit);
        assert!(!p.keys.allow_raw_keycodes);
        assert_eq!(p.keys.deny_chords.len(), 3);
        assert_eq!(p.sensitive.mode, SensitiveMode::Confirm);
        assert_eq!(p.urls.allow_schemes, ["http", "https"]);
        assert!(p.audit.redact_text);
        assert!(!p.dry_run);
    }

    #[test]
    fn json_round_trip_and_partial() {
        let p = Policy::default();
        let json = p.to_json_string().unwrap();
        assert_eq!(Policy::from_json_str(&json).unwrap(), p);

        let p = Policy::from_json_str(
            r#"{"apps": {"deny": ["com.apple.Terminal"]}, "keys": {"deny_chords": ["cmd+w"]},
                "regions": {"deny": [{"x": 0, "y": 0, "width": 1280, "height": 24}]}}"#,
        )
        .unwrap();
        assert_eq!(p.apps.deny, ["com.apple.Terminal"]);
        assert_eq!(p.keys.deny_chords, ["cmd+w".parse::<KeyChord>().unwrap()]);
        assert_eq!(p.regions.deny[0].height, 24.0);
        // Untouched sections keep their defaults.
        assert_eq!(p.limits, Limits::default());
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let err = Policy::from_json_str(r#"{"apps": {"denny": ["x"]}}"#).unwrap_err();
        assert!(matches!(err, Error::InvalidArgument(_)), "{err}");
        assert!(Policy::from_json_str(r#"{"dryrun": true}"#).is_err());
        assert!(Policy::from_json_str(r#"{"keys": {"deny_chords": ["hyper+x"]}}"#).is_err());
    }

    /// The example in the crate documentation must stay a valid policy.
    #[cfg(feature = "toml")]
    #[test]
    fn documented_example_parses() {
        let docs = include_str!("lib.rs");
        let start = docs.find("//! ```toml").expect("toml example in crate docs");
        let example: String = docs[start..]
            .lines()
            .skip(1)
            .take_while(|line| !line.starts_with("//! ```"))
            .map(|line| line.trim_start_matches("//!").strip_prefix(' ').unwrap_or("").to_string() + "\n")
            .collect();
        let p = Policy::from_toml_str(&example).unwrap();
        assert_eq!(p.apps.deny.len(), 3);
        assert_eq!(p.keys.deny_chords.len(), 4);
        assert_eq!(p.regions.deny[0].height, 30.0);
        assert_eq!(p.limits.max_session_secs, 1800);
        assert_eq!(p.sensitive.mode, SensitiveMode::Confirm);
        assert!(p.audit.path.is_some());
        crate::CompiledPolicy::new(p).unwrap();
    }

    /// The commented policy in the README must parse, and every value it shows for a key the
    /// example does not customise must be the real default.
    #[cfg(feature = "toml")]
    #[test]
    fn readme_example_documents_the_defaults() {
        let readme = include_str!("../README.md");
        let start = readme.find("```toml\n").expect("toml example in README") + "```toml\n".len();
        let end = start + readme[start..].find("```").unwrap();
        let p = Policy::from_toml_str(&readme[start..end]).unwrap();
        let d = Policy::default();
        assert_eq!(p.actions, d.actions);
        // The README shows the macOS chord defaults (the Windows ones are in a comment).
        if !cfg!(windows) {
            assert_eq!(p.keys, d.keys);
        }
        assert_eq!(p.limits, d.limits);
        assert_eq!(p.urls, d.urls);
        assert_eq!(p.sensitive, d.sensitive);
        assert_eq!(p.terminals, d.terminals);
        assert_eq!(p.elements, d.elements);
        assert_eq!(p.reads, d.reads);
        assert_eq!(p.confirm, d.confirm);
        assert_eq!(p.screenshots, d.screenshots);
        assert_eq!(p.resolution, d.resolution);
        assert_eq!(AuditOptions { path: None, ..p.audit.clone() }, d.audit);
        assert_eq!(p.apps.deny.len(), 2);
        assert_eq!(p.regions.deny.len(), 1);
        crate::CompiledPolicy::new(p).unwrap();
    }

    #[test]
    fn new_keys_have_safe_defaults_and_old_files_parse() {
        // A policy file written before these keys existed still loads, and gets the new
        // protections.
        let p = Policy::from_json_str(r#"{"keys": {"deny_chords": ["cmd+w"], "allow_raw_keycodes": false}}"#)
            .unwrap();
        assert!(p.keys.deny_system_shortcuts && p.keys.deny_non_ascii_shortcuts);
        assert!(!p.keys.allow_text_control_chars);
        assert_eq!(p.keys.deny_launchers, None);
        assert!(p.urls.deny_idn && p.urls.deny_risky_schemes && !p.urls.allow_executable_files);
        assert_eq!(p.terminals.mode, SensitiveMode::Confirm);
        assert!(p.reads.sensitive && p.resolution.revalidate && p.audit.detect_tampering);
        assert_eq!(p.limits.max_click_count, 3);
        // Presets round-trip like any policy.
        for preset in [
            Policy::read_only(),
            Policy::single_app("com.apple.Notes"),
            Policy::browser_only(),
            Policy::supervised(),
        ] {
            assert_eq!(Policy::from_json_str(&preset.to_json_string().unwrap()).unwrap(), preset);
            crate::CompiledPolicy::new(preset).unwrap();
        }
    }

    #[cfg(feature = "toml")]
    #[test]
    fn toml_round_trip_and_load() {
        let text = r#"
            dry_run = true

            [actions]
            quit = true
            open = false

            [apps]
            allow = ["com.apple.Safari", "com.apple.TextEdit"]
            deny = ["com.apple.Terminal"]

            [windows]
            deny_titles = ["Private"]

            [[regions.deny]]
            x = 0.0
            y = 0.0
            width = 100.0
            height = 50.0

            [keys]
            deny_chords = ["cmd+q", "cmd+w"]

            [limits]
            actions_per_second = 5.0
            burst = 10
            max_actions = 500

            [urls]
            allow_schemes = ["https"]
            deny_domains = ["evil.example"]

            [sensitive]
            mode = "deny"

            [audit]
            path = "/tmp/cu-audit.jsonl"
            max_bytes = 4096
        "#;
        let p = Policy::from_toml_str(text).unwrap();
        assert!(p.dry_run && p.actions.quit && !p.actions.open && p.actions.mouse);
        assert_eq!(p.apps.allow.len(), 2);
        assert_eq!(p.regions.deny, [Rect::new(0.0, 0.0, 100.0, 50.0)]);
        assert_eq!(p.limits.burst, 10);
        assert_eq!(p.limits.max_text_len, 10_000);
        assert_eq!(p.sensitive.mode, SensitiveMode::Deny);
        assert_eq!(p.audit.path.as_deref(), Some(Path::new("/tmp/cu-audit.jsonl")));
        assert_eq!(Policy::from_toml_str(&p.to_toml_string().unwrap()).unwrap(), p);
        assert!(Policy::from_toml_str("[apps]\nallows = []").is_err());

        let dir = crate::test_util::temp_dir("policy-load");
        let toml_path = dir.join("policy.toml");
        std::fs::write(&toml_path, text).unwrap();
        assert_eq!(Policy::load(&toml_path).unwrap(), p);
        let json_path = dir.join("policy.json");
        std::fs::write(&json_path, p.to_json_string().unwrap()).unwrap();
        assert_eq!(Policy::load(&json_path).unwrap(), p);
        assert!(matches!(Policy::load(dir.join("missing.toml")), Err(Error::Io(_))));
    }
}
