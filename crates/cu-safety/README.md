# cu-safety

Guardrails for handing a model control of a Mac: a declarative policy, a guarded `Backend`
that enforces it on every call, human confirmation, a kill switch, rate and session limits,
screenshot redaction, and an append-only audit log.

It is a seat belt, not a sandbox. Read [THREAT_MODEL.md](THREAT_MODEL.md) for what it defends
against, what it does not, and every bypass that was tried against it.

## Use

```rust
use cu_safety::{GuardedBackend, Policy};

let real = computer_use::system_backend()?;               // or any cu_core::Backend
let policy = Policy::load("policy.toml")?;                // or a preset, below
for lint in policy.lint() {
    eprintln!("{lint}");                                  // self-defeating or risky settings
}
let guard = GuardedBackend::builder(real, policy)
    .confirmer(|req: &cu_safety::ConfirmRequest<'_>| ask_the_human(req))
    .build()?;
let backend = guard.backend();      // hand ONLY this to the MCP server / agent loop
let kill = guard.abort_handle();    // and this to whatever lets the human stop it
```

Refusals come back as `Error::Blocked(reason)`; anything stopped by the kill switch as
`Error::Cancelled(reason)`. Without a confirmer, "needs confirmation" means "refused".

## Presets

| Preset | What it allows |
|---|---|
| `Policy::default()` | Everything except the denied chords and system shortcuts, risky URLs and files, and with confirmation in sensitive contexts and terminals. |
| `Policy::single_app("com.apple.TextEdit")` | One app. Everything else is unclickable, untypeable, unreadable and blacked out of screenshots; launchers, app switching and `open` are off. The most useful real-world policy. |
| `Policy::browser_only()` | The common browsers, `http(s)` URLs. |
| `Policy::read_only()` | Screenshots, OCR and accessibility reads; no input of any kind. |
| `Policy::supervised()` | The default rules, plus a human confirmation for every click, keystroke, element action, launch, activation and open. |
| `Policy::permissive()` | Nothing enforced. For tests and benchmarks only. |

Presets are plain `Policy` values: start from one and adjust fields.

## A policy file

Every section and key is optional; anything left out keeps the default shown here. Unknown
keys are rejected, so a typo cannot silently disable a rule. `0` means "unlimited" for limits.
JSON with the same shape works too (`Policy::load` picks the format by extension).

```toml
# Validate, rate-limit and log everything, perform nothing.
dry_run = false

[actions]                     # coarse switches per kind of action
keyboard = true
mouse = true
element = true                # accessibility press / set value / focus
launch = true
activate = true
quit = false                  # quitting apps loses unsaved work: off by default
open = true                   # URLs and files, further limited by [urls]
screenshot = true

[apps]                        # globs over bundle id AND app name, case-insensitive
allow = []                    # non-empty = only these apps (and no bare desktop)
deny = ["com.apple.keychainaccess", "Keychain Access"]

[windows]
deny_titles = ["Private*"]    # no wildcard = substring match

[[regions.deny]]              # global points; pointer actions may not touch these
x = 0.0
y = 0.0
width = 1728.0
height = 30.0                 # e.g. keep off the menu bar

[keys]
deny_chords = ["cmd+q", "cmd+alt+escape", "cmd+shift+delete"]
                              # Windows default: ["alt+f4", "cmd+q", "cmd+shift+delete"];
                              # there cmd is Ctrl and the rules treat the two as one
allow_raw_keycodes = false    # raw:NN reaches power / eject; the Windows key is refused even then
deny_system_shortcuts = true  # lock, log out, force quit, empty trash, screenshot shortcuts
                              # (Windows: ctrl+alt+delete, ctrl+shift+escape)
# deny_launchers = true       # Spotlight, cmd+tab, Mission Control, Dock focus ...
                              # (Windows: alt+tab, alt+escape, ctrl+escape)
                              # unset = on whenever apps.allow is non-empty
deny_non_ascii_shortcuts = true   # cmd+й is cmd+q on a Russian layout
allow_text_control_chars = false  # escape / backspace / bidi overrides in typed text

[limits]
max_text_len = 10000          # characters per type-text / set-value
actions_per_second = 30.0     # token bucket refill ...
burst = 60                    # ... and size
max_session_secs = 0
max_actions = 0
max_wait_ms = 60000
max_click_count = 3
max_path_points = 1000

[urls]                        # rules for AppControl::open
allow_schemes = ["http", "https"]   # empty = any scheme
deny_schemes = []
allow_domains = []            # "example.com" covers subdomains; globs allowed
deny_domains = []
deny_idn = true               # international / punycode hosts need allow_domains
deny_risky_schemes = true     # javascript:, file:, smb:, x-apple.systempreferences: ...
allow_executable_files = false
# deny_file_types = ["app", "command", "terminal", "workflow", "sh", "py", "pkg", ...,
#                    "exe", "bat", "cmd", "ps1", "vbs", "msi", "lnk", "reg", ...]

[sensitive]                   # password fields, password managers, privacy panes, banking
mode = "confirm"              # "allow" | "confirm" | "deny"
secure_text_fields = true
# apps / settings_apps / settings_panes / titles: see SensitiveRules for the defaults

[terminals]                   # typing into these is code execution
mode = "confirm"              # literal apps.allow entries are exempt
# apps = ["com.apple.Terminal", "com.googlecode.iterm2", ..., "Windows PowerShell*", "*\\cmd.exe", ...]

[elements]                    # AX presses and menu clicks on these labels are refused
deny_titles = ["Quit", "Quit *", "Force Quit*", "Log Out*", "Shut Down*", "Restart*",
               "Sleep", "Lock Screen", "Empty Trash*", "Erase*", "Sign out*", "Lock",
               "Switch user*"]

[reads]                       # accessibility tree, elements, window captures, OCR
sensitive = true              # sensitive-context rules apply to targeted reads
rate_limited = false          # reads spend rate-limit tokens
audited = false               # reads are written to the audit log
hide_denied_titles = true     # windows() blanks titles of denied windows

[confirm]                     # always ask the human for these (Policy::supervised turns them on)
keyboard = false
clicks = false
scroll = false
element = false
launch = false
activate = false
quit = false
open = false

[screenshots]
redact_denied_windows = true
redact_sensitive_windows = false
redact_secure_fields = false
redact_denied_regions = false
assume_opaque_windows = true

[resolution]
cache_ms = 100                # how long a window / app list is reused
invalidate_on_action = true
revalidate = true             # re-check the target right before delivery
verify_after = false          # note in the audit log if focus moved during delivery

[audit]
path = "/Users/me/Library/Logs/computer-use/audit.jsonl"
redact_text = true            # typed text logged as length + keyed hash
redact_urls = true
log_window_titles = true
max_bytes = 16777216
max_files = 5
required = true               # refuse actions when the log cannot be written
buffer_bytes = 0
detect_tampering = true       # notice the file being deleted or replaced
```

## The linter

`Policy::lint()` returns findings, most severe first, at three levels: `Danger` (a real path
to harm left open, e.g. `terminals.mode = "allow"`, `urls.allow_schemes` containing
`javascript`), `Warning` (probably a mistake: an app both allowed and denied, a domain written
as a URL, a chord that is only a modifier, `open` with an allow list), and `Info`. It never
changes what a policy means. The defaults and every preset lint free of dangers.

## Cost

Policy evaluation is tens to hundreds of nanoseconds; most of the guard's cost is the window
and app lists it needs to identify targets, which are cached for `resolution.cache_ms` and
re-read before consequential actions when the decision came from the cache. Run
`cargo bench -p cu-safety` for the numbers on your machine; see `benches/overhead.rs`.
