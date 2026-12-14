//! Instant, network-free handling of common spoken commands.
//!
//! Requests such as "open chrome" or "go to youtube.com" do not need a model round trip. They are
//! resolved locally against the installed-application index in microseconds, so the action starts
//! as soon as speech recognition finalizes. Anything not matched confidently falls through to the
//! model.

use std::path::Path;

/// A command resolved without the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    /// Launch or focus an installed app (`name` is its display name, e.g. `Google Chrome`).
    OpenApp { name: String },
    /// Open a URL with the default browser.
    OpenUrl { url: String },
    /// Open a search results page directly (`site` is e.g. `Google`, `YouTube`).
    Search { site: String, query: String, url: String },
    /// Press a keyboard shortcut in the frontmost app (`chord` parses as `cu_core::KeyChord`).
    Key { chord: String, label: String },
    /// Scroll the frontmost window.
    Scroll { down: bool, label: String },
    /// Quit a running app by display name.
    Quit { name: String },
    /// Stop whatever is running (the new turn already interrupted it).
    Stop,
    /// Remove all on-screen drawings.
    ClearDrawings,
    /// Type text into whatever has keyboard focus.
    Type { text: String },
    /// Start (or stop) dictation mode: every following utterance is typed verbatim.
    /// `once` dictates only the next utterance ("type this").
    Dictate { on: bool, once: bool },
    /// Let the user draw with the mouse (or stop).
    Pen { on: bool },
    /// Music/volume control (`command` parses with `automation::Media::parse`).
    Media { command: String, label: String },
    /// Move the frontmost (or named) app's window.
    MoveWindow { app: Option<String>, display: String, placement: String },
}

impl Intent {
    /// Short acknowledgement shown to the user while the action runs.
    pub fn acknowledgement(&self) -> String {
        match self {
            Self::OpenApp { name } => format!("Opening {name}"),
            Self::OpenUrl { url } => {
                let host = url.trim_start_matches("https://").trim_start_matches("http://");
                format!("Opening {}", host.trim_end_matches('/'))
            }
            Self::Search { site, query, .. } if site == "Google" => format!("Searching for {query}"),
            Self::Search { site, query, .. } => format!("Searching {site} for {query}"),
            Self::Key { label, .. } | Self::Scroll { label, .. } => label.clone(),
            Self::Quit { name } => format!("Quitting {name}"),
            Self::Stop => "Okay, stopped.".into(),
            Self::ClearDrawings => "Cleared".into(),
            Self::Type { text } => format!("Typing: {text}"),
            Self::Dictate { on: true, once: true } => "Go ahead — I'll type your next sentence.".into(),
            Self::Dictate { on: true, once: false } => {
                "Dictation on — I'll type what you say. Say \"stop dictation\" to end.".into()
            }
            Self::Dictate { on: false, .. } => "Dictation off".into(),
            Self::Pen { on: true } => "Pen on — drag to draw. Say \"stop drawing\" when done.".into(),
            Self::Pen { on: false } => "Pen off".into(),
            Self::Media { label, .. } => label.clone(),
            Self::MoveWindow { app, display, placement } => {
                let what = app.as_deref().unwrap_or("window");
                match placement.as_str() {
                    "keep" => format!("Moving {what} to the {display} display"),
                    "fill" if display == "same" => format!("Maximizing {what}"),
                    other if display == "same" => format!("Snapping {what} {other}"),
                    other => format!("Moving {what} to the {display} display ({other})"),
                }
            }
        }
    }

    /// The URL this intent opens, if it opens one.
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::OpenUrl { url } | Self::Search { url, .. } => Some(url),
            _ => None,
        }
    }
}

/// Installed applications, indexed by normalized name for fuzzy spoken matching.
#[derive(Debug, Clone, Default)]
pub struct AppIndex {
    /// `(normalized key, display name)`, both unique per app.
    apps: Vec<(String, String)>,
}

/// Spoken nicknames for apps whose display name differs from what people say.
const ALIASES: &[(&str, &str)] = &[
    ("chrome", "Google Chrome"),
    ("google chrome", "Google Chrome"),
    ("vs code", "Visual Studio Code"),
    ("vscode", "Visual Studio Code"),
    ("code", "Visual Studio Code"),
    ("settings", "System Settings"),
    ("system preferences", "System Settings"),
    ("preferences", "System Settings"),
    ("word", "Microsoft Word"),
    ("excel", "Microsoft Excel"),
    ("powerpoint", "Microsoft PowerPoint"),
    ("outlook", "Microsoft Outlook"),
    ("teams", "Microsoft Teams"),
    ("edge", "Microsoft Edge"),
    ("terminal", "Terminal"),
    ("app store", "App Store"),
    ("facetime", "FaceTime"),
    ("face time", "FaceTime"),
    ("imessage", "Messages"),
    ("texts", "Messages"),
    ("itunes", "Music"),
    ("apple music", "Music"),
    ("firefox", "Firefox"),
    ("arc", "Arc"),
];

/// Well-known sites people ask for by name.
const SITES: &[(&str, &str)] = &[
    ("youtube", "https://www.youtube.com"),
    ("google", "https://www.google.com"),
    ("gmail", "https://mail.google.com"),
    ("github", "https://github.com"),
    ("twitter", "https://x.com"),
    ("x", "https://x.com"),
    ("reddit", "https://www.reddit.com"),
    ("amazon", "https://www.amazon.com"),
    ("netflix", "https://www.netflix.com"),
    ("wikipedia", "https://www.wikipedia.org"),
    ("linkedin", "https://www.linkedin.com"),
    ("facebook", "https://www.facebook.com"),
    ("instagram", "https://www.instagram.com"),
    ("chatgpt", "https://chatgpt.com"),
    ("google docs", "https://docs.google.com"),
    ("google drive", "https://drive.google.com"),
];

impl AppIndex {
    /// Scan the standard application folders. Costs a few directory reads; call once.
    pub fn scan() -> Self {
        let mut names = Vec::new();
        let mut roots = vec![
            "/Applications".to_owned(),
            "/Applications/Utilities".to_owned(),
            "/System/Applications".to_owned(),
            "/System/Applications/Utilities".to_owned(),
        ];
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(Path::new(&home).join("Applications").to_string_lossy().into_owned());
        }
        for root in roots {
            let Ok(entries) = std::fs::read_dir(&root) else { continue };
            for entry in entries.flatten() {
                let file_name = entry.file_name();
                let Some(name) = file_name.to_str().and_then(|name| name.strip_suffix(".app")) else {
                    continue;
                };
                names.push(name.to_owned());
            }
        }
        Self::from_names(names)
    }

    /// Build an index from display names (used by tests and non-macOS hosts).
    pub fn from_names(names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let mut apps: Vec<(String, String)> =
            names.into_iter().map(Into::into).map(|name: String| (normalize(&name), name)).collect();
        apps.sort();
        apps.dedup_by(|a, b| a.0 == b.0);
        Self { apps }
    }

    /// Number of indexed apps.
    pub fn len(&self) -> usize {
        self.apps.len()
    }

    /// Whether no apps were found.
    pub fn is_empty(&self) -> bool {
        self.apps.is_empty()
    }

    /// Display names, for speech-recognition hints and model context.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.apps.iter().map(|(_, name)| name.as_str())
    }

    /// Resolve a spoken app name to an installed app's display name.
    pub fn resolve(&self, spoken: &str) -> Option<&str> {
        let key = normalize(spoken);
        if key.is_empty() {
            return None;
        }
        let exact = |key: &str| self.apps.iter().find(|(k, _)| k == key).map(|(_, n)| n.as_str());
        if let Some(name) = exact(&key) {
            return Some(name);
        }
        if let Some((_, target)) = ALIASES.iter().find(|(alias, _)| *alias == key) {
            if let Some(name) = exact(&normalize(target)) {
                return Some(name);
            }
        }
        // "chrome" → "google chrome"; "studio code" → "visual studio code". Prefer the shortest
        // app whose name contains the spoken words on word boundaries.
        let padded = format!(" {key} ");
        self.apps
            .iter()
            .filter(|(k, _)| format!(" {k} ").contains(&padded))
            .min_by_key(|(k, _)| k.len())
            .map(|(_, n)| n.as_str())
    }

    /// Parse a final transcript into a locally executable command, or `None` to ask the model.
    pub fn parse(&self, transcript: &str) -> Option<Intent> {
        let words = normalize(transcript);
        let mut rest = words.as_str();
        // Strip leading politeness and wake words.
        loop {
            let before = rest;
            for filler in [
                "hey ",
                "hi ",
                "ok ",
                "okay ",
                "so ",
                "um ",
                "uh ",
                "please ",
                "can you ",
                "could you ",
                "would you ",
                "will you ",
                "i want you to ",
                "i want to ",
                "i d like to ",
                "let s ",
                "just ",
                "now ",
                "go ahead and ",
                "and ",
                "then ",
            ] {
                rest = rest.strip_prefix(filler).unwrap_or(rest);
            }
            if rest == before {
                break;
            }
        }
        if let Some(intent) = self.command_intent(rest) {
            // Typed text keeps the speaker's capitalization and punctuation.
            if let Intent::Type { text } = &intent {
                return Some(Intent::Type {
                    text: raw_phrase(transcript, text).unwrap_or_else(|| text.clone()),
                });
            }
            return Some(intent);
        }
        if let Some(intent) = search_intent(transcript, rest) {
            return Some(intent);
        }
        let mut target = None;
        let mut site_only = false;
        for verb in ["open up ", "open ", "launch ", "start ", "switch to ", "bring up ", "pull up "] {
            if let Some(after) = rest.strip_prefix(verb) {
                target = Some(after);
                break;
            }
        }
        if target.is_none() {
            for verb in ["go to ", "navigate to ", "visit ", "take me to "] {
                if let Some(after) = rest.strip_prefix(verb) {
                    target = Some(after);
                    site_only = true;
                    break;
                }
            }
        }
        let mut target = target?.trim();
        for suffix in [" please", " for me", " now", " app", " application", " website", " site"] {
            target = target.strip_suffix(suffix).unwrap_or(target);
        }
        target = target.strip_prefix("the ").unwrap_or(target).trim();
        if target.is_empty() || target.split(' ').count() > 4 {
            return None;
        }

        if let Some(url) = spoken_url(transcript, target) {
            return Some(Intent::OpenUrl { url });
        }
        if !site_only {
            if let Some(name) = self.resolve(target) {
                return Some(Intent::OpenApp { name: name.to_owned() });
            }
        }
        SITES
            .iter()
            .find(|(site, _)| *site == target)
            .map(|(_, url)| Intent::OpenUrl { url: (*url).to_owned() })
    }
}

impl AppIndex {
    /// Like [`parse`](Self::parse), but only for a partial transcript that is already
    /// unambiguous: the spoken target names exactly one app or site, and no longer name starts
    /// with it ("open google" could still become "open google docs").
    pub fn parse_partial(&self, transcript: &str) -> Option<Intent> {
        let intent = self.parse(transcript)?;
        if !matches!(intent, Intent::OpenApp { .. } | Intent::OpenUrl { .. }) {
            // Shortcuts are not idempotent and search queries may still be growing: wait for the
            // final transcript so "new tab and search cats" does not open two tabs.
            return None;
        }
        let words = normalize(transcript);
        let last = words.rsplit(' ').next().unwrap_or_default();
        let prefix = format!("{last} ");
        let continues = |name: &str| {
            let name = normalize(name);
            name.starts_with(&prefix) || name.contains(&format!(" {prefix}"))
        };
        let ambiguous = self.apps.iter().any(|(key, _)| continues(key))
            || SITES.iter().any(|(site, _)| continues(site))
            || ALIASES.iter().any(|(alias, _)| continues(alias));
        if ambiguous {
            return None;
        }
        if let Intent::OpenApp { name } = &intent {
            // Substring matches ("studio" → Visual Studio Code) wait for the final transcript.
            let spoken = normalize(name);
            let exact = words.ends_with(&spoken)
                || ALIASES
                    .iter()
                    .any(|(alias, target)| normalize(target) == spoken && words.ends_with(alias));
            if !exact {
                return None;
            }
        }
        Some(intent)
    }
}

/// Starts locally resolvable commands from partial transcripts, then suppresses the duplicate
/// final transcript. One instance per speech stream.
#[derive(Debug, Default)]
pub struct EarlyTrigger {
    fired: Option<Intent>,
}

impl EarlyTrigger {
    /// Returns the transcript to submit now, if this partial is already a confident command.
    pub fn on_partial(&mut self, apps: &AppIndex, partial: &str) -> Option<String> {
        if self.fired.is_some() {
            return None;
        }
        let intent = apps.parse_partial(partial)?;
        self.fired = Some(intent);
        Some(partial.to_owned())
    }

    /// Returns the final transcript to submit, or `None` when the early command already covered
    /// it. Resets for the next utterance.
    pub fn on_final(&mut self, apps: &AppIndex, text: &str) -> Option<String> {
        let fired = self.fired.take();
        match fired {
            Some(intent) if apps.parse(text).as_ref() == Some(&intent) => None,
            _ => Some(text.to_owned()),
        }
    }
}

/// Exact spoken phrases for keyboard shortcuts: `(phrases, chord, acknowledgement)`.
const SHORTCUTS: &[(&[&str], &str, &str)] = &[
    (&["new tab", "open a new tab", "open new tab", "open up a new tab"], "cmd+t", "New tab"),
    (&["close tab", "close this tab", "close the tab", "close that tab"], "cmd+w", "Closing tab"),
    (
        &["reopen tab", "reopen the tab", "reopen closed tab", "reopen that tab"],
        "cmd+shift+t",
        "Reopening tab",
    ),
    (&["new window", "open a new window", "open new window"], "cmd+n", "New window"),
    (&["go back", "back", "go back a page", "previous page"], "cmd+[", "Back"),
    (&["go forward", "forward", "next page"], "cmd+]", "Forward"),
    (
        &["refresh", "reload", "refresh the page", "reload the page", "refresh this page", "refresh page"],
        "cmd+r",
        "Refreshing",
    ),
    (&["next tab", "switch tabs", "go to the next tab"], "ctrl+tab", "Next tab"),
    (&["previous tab", "last tab", "go to the previous tab"], "ctrl+shift+tab", "Previous tab"),
    (&["copy", "copy that", "copy this", "copy it"], "cmd+c", "Copied"),
    (&["paste", "paste that", "paste it", "paste this"], "cmd+v", "Pasted"),
    (&["cut", "cut that", "cut this"], "cmd+x", "Cut"),
    (&["undo", "undo that", "undo it"], "cmd+z", "Undone"),
    (&["redo", "redo that"], "cmd+shift+z", "Redone"),
    (&["select all", "select everything", "highlight everything"], "cmd+a", "Selected all"),
    (&["save", "save it", "save this", "save that"], "cmd+s", "Saved"),
    (&["minimize", "minimize this", "minimize the window", "minimize window"], "cmd+m", "Minimized"),
    (&["full screen", "fullscreen", "go full screen", "make it full screen"], "ctrl+cmd+f", "Full screen"),
    (&["zoom in"], "cmd+=", "Zooming in"),
    (&["zoom out"], "cmd+-", "Zooming out"),
    (&["press enter", "hit enter", "enter", "press return", "hit return", "submit"], "return", "Enter"),
    (&["escape", "press escape", "hit escape"], "escape", "Escape"),
    (&["spotlight", "open spotlight"], "cmd+space", "Spotlight"),
];

impl AppIndex {
    /// Exact-match commands: shortcuts, scrolling, quitting, stop, clear drawings.
    fn command_intent(&self, rest: &str) -> Option<Intent> {
        let mut phrase = rest.trim();
        for suffix in [" please", " for me", " now", " right now"] {
            phrase = phrase.strip_suffix(suffix).unwrap_or(phrase);
        }
        if let Some((_, chord, label)) = SHORTCUTS.iter().find(|(phrases, _, _)| phrases.contains(&phrase)) {
            return Some(Intent::Key { chord: (*chord).into(), label: (*label).into() });
        }
        if let Some(intent) = self.extra_intent(phrase) {
            return Some(intent);
        }
        match phrase {
            "scroll down" | "page down" | "scroll down a bit" | "go down" => {
                return Some(Intent::Scroll { down: true, label: "Scrolling down".into() })
            }
            "scroll up" | "page up" | "scroll up a bit" | "go up" => {
                return Some(Intent::Scroll { down: false, label: "Scrolling up".into() })
            }
            "stop" | "stop it" | "stop that" | "cancel" | "cancel that" | "never mind" | "nevermind" => {
                return Some(Intent::Stop)
            }
            "clear" | "clear drawings" | "clear the drawings" | "clear the screen" | "erase"
            | "erase that" | "erase everything" | "clear everything" => return Some(Intent::ClearDrawings),
            _ => {}
        }
        for verb in ["quit ", "close ", "kill ", "exit "] {
            if let Some(target) = phrase.strip_prefix(verb) {
                let target = target.strip_prefix("the ").unwrap_or(target);
                let target = target.strip_suffix(" app").unwrap_or(target);
                if let Some(name) = self.resolve(target) {
                    return Some(Intent::Quit { name: name.to_owned() });
                }
            }
        }
        None
    }
}

impl AppIndex {
    /// Dictation, typing, pen, media, and window commands.
    fn extra_intent(&self, phrase: &str) -> Option<Intent> {
        let media =
            |command: &str, label: &str| Some(Intent::Media { command: command.into(), label: label.into() });
        match phrase {
            "start dictation" | "dictation mode" | "dictation" | "start typing" | "take dictation"
            | "type what i say" | "start dictating" | "dictation on" | "turn on dictation" => {
                return Some(Intent::Dictate { on: true, once: false })
            }
            "type this" | "type" | "dictate" | "type something" | "write this" | "write this down"
            | "type this out" | "type this in" | "type it" | "prompt it" | "type the prompt" => {
                return Some(Intent::Dictate { on: true, once: true })
            }
            "stop dictation" | "stop typing" | "stop dictating" | "end dictation" | "done dictating"
            | "dictation off" | "i m done" | "that s it" | "done typing" => {
                return Some(Intent::Dictate { on: false, once: false })
            }
            "let me draw" | "drawing mode" | "draw mode" | "pen mode" | "pen" | "start drawing"
            | "i want to draw" | "give me a pen" | "pen on" | "turn on the pen" => {
                return Some(Intent::Pen { on: true })
            }
            "stop drawing" | "done drawing" | "pen off" | "exit drawing mode" | "exit pen mode"
            | "turn off the pen" | "i m done drawing" => return Some(Intent::Pen { on: false }),
            "pause" | "pause the music" | "pause music" | "pause the song" | "pause spotify"
            | "stop the music" | "stop music" => return media("pause", "Paused"),
            "play" | "play music" | "resume" | "resume music" | "resume the music" | "play the music"
            | "unpause" => return media("play", "Playing"),
            "next song" | "next track" | "skip" | "skip this song" | "skip song" | "skip the song" => {
                return media("next", "Next song")
            }
            "previous song" | "previous track" | "last song" | "go back a song" => {
                return media("previous", "Previous song")
            }
            "volume up" | "turn it up" | "louder" | "turn the volume up" | "turn up the volume" => {
                return media("volume up", "Volume up")
            }
            "volume down" | "turn it down" | "quieter" | "turn the volume down" | "turn down the volume" => {
                return media("volume down", "Volume down")
            }
            "mute" | "mute it" | "mute the sound" => return media("mute", "Muted"),
            "unmute" | "unmute it" => return media("unmute", "Unmuted"),
            "maximize"
            | "maximize this"
            | "maximize it"
            | "maximize the window"
            | "make it bigger"
            | "fill the screen" => {
                return Some(Intent::MoveWindow {
                    app: None,
                    display: "same".into(),
                    placement: "fill".into(),
                })
            }
            "snap left" | "left half" | "snap it left" | "snap to the left" => {
                return Some(Intent::MoveWindow {
                    app: None,
                    display: "same".into(),
                    placement: "left".into(),
                })
            }
            "snap right" | "right half" | "snap it right" | "snap to the right" => {
                return Some(Intent::MoveWindow {
                    app: None,
                    display: "same".into(),
                    placement: "right".into(),
                })
            }
            "center it" | "center this" | "center the window" => {
                return Some(Intent::MoveWindow {
                    app: None,
                    display: "same".into(),
                    placement: "center".into(),
                })
            }
            _ => {}
        }
        // "type hello world" types literally; "type in the prompt …" / "type into X" describe
        // where to type, which needs the model.
        for prefix in ["type out ", "type "] {
            if let Some(text) = phrase.strip_prefix(prefix) {
                let text = text.strip_prefix("this ").unwrap_or(text);
                let targeted = ["in ", "into ", "on ", "the prompt", "a prompt", "something", "it "]
                    .iter()
                    .any(|start| text.starts_with(start));
                if !text.is_empty() && !targeted {
                    return Some(Intent::Type { text: text.to_owned() });
                }
            }
        }
        self.window_move(phrase)
    }

    /// "move this to my main monitor", "put chrome on the other screen", "send it to the left display".
    fn window_move(&self, phrase: &str) -> Option<Intent> {
        let verb = ["move ", "put ", "bring ", "send ", "throw ", "drag "]
            .into_iter()
            .find(|v| phrase.starts_with(v))?;
        if !["monitor", "screen", "display"].iter().any(|word| phrase.contains(word)) {
            return None;
        }
        let rest = &phrase[verb.len()..];
        let display = if rest.contains("main") || rest.contains("primary") || rest.contains("laptop") {
            "main"
        } else if rest.contains("left") {
            "left"
        } else if rest.contains("right") {
            "right"
        } else if rest.contains("other")
            || rest.contains("second")
            || rest.contains("external")
            || rest.contains("next")
        {
            "other"
        } else {
            return None;
        };
        let placement = if rest.contains("full") || rest.contains("maximiz") || rest.contains("fill") {
            "fill"
        } else {
            "keep"
        };
        let subject = rest
            .split([' '])
            .take_while(|w| !matches!(*w, "to" | "on" | "onto" | "over" | "into"))
            .collect::<Vec<_>>()
            .join(" ");
        let app = match subject.trim() {
            "" | "it" | "this" | "that" | "this window" | "the window" | "it over" | "this over" => None,
            name => Some(self.resolve(name)?.to_owned()),
        };
        Some(Intent::MoveWindow { app, display: display.into(), placement: placement.into() })
    }
}

/// Search engines reachable by URL: `(spoken name, display name, URL prefix)`.
const ENGINES: &[(&str, &str, &str)] = &[
    ("youtube", "YouTube", "https://www.youtube.com/results?search_query="),
    ("amazon", "Amazon", "https://www.amazon.com/s?k="),
    ("google maps", "Maps", "https://www.google.com/maps/search/"),
    ("maps", "Maps", "https://www.google.com/maps/search/"),
    ("reddit", "Reddit", "https://www.reddit.com/search/?q="),
    ("github", "GitHub", "https://github.com/search?q="),
    ("wikipedia", "Wikipedia", "https://en.wikipedia.org/w/index.php?search="),
    ("google", "Google", "https://www.google.com/search?q="),
];
const GOOGLE: (&str, &str, &str) = ("google", "Google", "https://www.google.com/search?q=");

/// "search for X", "google X", "look up X", "search youtube for X", "play X on youtube", ...
fn search_intent(raw: &str, rest: &str) -> Option<Intent> {
    let mut engine = None;
    let mut query = None;
    for entry @ (name, _, _) in ENGINES {
        for pattern in [
            format!("search {name} for "),
            format!("search on {name} for "),
            format!("search in {name} for "),
        ] {
            if let Some(after) = rest.strip_prefix(pattern.as_str()) {
                engine = Some(*entry);
                query = Some(after.to_owned());
            }
        }
        if engine.is_some() {
            break;
        }
    }
    if query.is_none() {
        for verb in [
            "search the web for ",
            "search google for ",
            "do a search for ",
            "search for ",
            "search up ",
            "search ",
            "google ",
            "look up ",
            "find me ",
            "play ",
        ] {
            if let Some(after) = rest.strip_prefix(verb) {
                query = Some(after.to_owned());
                break;
            }
        }
    }
    let mut query = query?;
    for entry @ (name, _, _) in ENGINES {
        for suffix in [format!(" on {name}"), format!(" in {name}")] {
            if let Some(stripped) = query.strip_suffix(suffix.as_str()) {
                query = stripped.to_owned();
                engine = Some(*entry);
            }
        }
    }
    for suffix in [" please", " for me"] {
        query = query.strip_suffix(suffix).unwrap_or(&query).to_owned();
    }
    let (_, site, prefix) = engine.unwrap_or(GOOGLE);
    if query.is_empty() || query.split(' ').count() > 24 {
        return None;
    }
    // "play" alone is too ambiguous without a YouTube target (play/pause media).
    if rest.starts_with("play ") && site != "YouTube" {
        return None;
    }
    let display = raw_phrase(raw, &query).unwrap_or_else(|| query.clone());
    Some(Intent::Search {
        site: site.to_owned(),
        url: format!("{prefix}{}", url_encode(&display)),
        query: display,
    })
}

/// Recover the original spelling (apostrophes, digits, case) of a normalized phrase.
fn raw_phrase(raw: &str, normalized: &str) -> Option<String> {
    let words: Vec<&str> = raw.split_whitespace().collect();
    for start in 0..words.len() {
        for end in (start + 1..=words.len()).rev() {
            let candidate = words[start..end].join(" ");
            if normalize(&candidate) == normalized {
                return Some(candidate.trim_end_matches(['.', '?', '!', ',']).to_owned());
            }
        }
    }
    None
}

fn url_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 3);
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// Detect an explicit domain such as "youtube.com" or "example dot org".
fn spoken_url(raw: &str, target: &str) -> Option<String> {
    let lowered = raw.to_lowercase();
    let candidate = lowered
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '/'))
        .find(|word| {
            word.contains('.')
                && [".com", ".org", ".net", ".io", ".dev", ".ai", ".co", ".app", ".edu", ".gov"]
                    .iter()
                    .any(|tld| word.ends_with(tld) || word.contains(&format!("{tld}/")))
        })
        .map(str::to_owned)
        .or_else(|| {
            // "example dot com"
            let parts: Vec<&str> = target.split(' ').collect();
            (parts.len() == 3 && parts[1] == "dot").then(|| format!("{}.{}", parts[0], parts[2]))
        })?;
    let candidate = candidate.trim_start_matches("http://").trim_start_matches("https://");
    Some(format!("https://{candidate}"))
}

/// Lowercase, map punctuation to spaces, and collapse whitespace.
fn normalize(text: &str) -> String {
    let mapped: String =
        text.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { ' ' }).collect();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> AppIndex {
        AppIndex::from_names([
            "Google Chrome",
            "Safari",
            "Visual Studio Code",
            "System Settings",
            "Notes",
            "Messages",
            "Spotify",
            "Calculator",
        ])
    }

    fn app(name: &str) -> Option<Intent> {
        Some(Intent::OpenApp { name: name.into() })
    }

    #[test]
    fn opens_apps_from_natural_phrasing() {
        let index = index();
        assert_eq!(index.parse("Hey can you open chrome please"), app("Google Chrome"));
        assert_eq!(index.parse("Open Chrome."), app("Google Chrome"));
        assert_eq!(index.parse("launch spotify"), app("Spotify"));
        assert_eq!(index.parse("Could you open up the notes app"), app("Notes"));
        assert_eq!(index.parse("switch to safari"), app("Safari"));
        assert_eq!(index.parse("open vs code"), app("Visual Studio Code"));
        assert_eq!(index.parse("open settings"), app("System Settings"));
    }

    #[test]
    fn opens_sites_and_domains() {
        let index = index();
        assert_eq!(
            index.parse("go to youtube"),
            Some(Intent::OpenUrl { url: "https://www.youtube.com".into() })
        );
        assert_eq!(
            index.parse("Open github.com/rust-lang"),
            Some(Intent::OpenUrl { url: "https://github.com/rust-lang".into() })
        );
        assert_eq!(
            index.parse("go to example dot org"),
            Some(Intent::OpenUrl { url: "https://example.org".into() })
        );
    }

    #[test]
    fn leaves_everything_else_to_the_model() {
        let index = index();
        assert_eq!(index.parse("hey how are you"), None);
        assert_eq!(index.parse("open the second email in my inbox and reply"), None);
        assert_eq!(index.parse("open photoshop"), None);
        assert_eq!(index.parse("click the blue button"), None);
        assert_eq!(index.parse("no"), None);
    }

    #[test]
    fn partials_fire_only_when_unambiguous() {
        let index =
            AppIndex::from_names(["Google Chrome", "Google Docs Helper", "Safari", "Visual Studio Code"]);
        assert_eq!(index.parse_partial("can you open chrome"), app("Google Chrome"));
        assert_eq!(index.parse_partial("open safari"), app("Safari"));
        assert_eq!(index.parse_partial("open google"), None);
        assert_eq!(index.parse_partial("go to google"), None);
        assert_eq!(index.parse_partial("open studio"), None);
        assert_eq!(index.parse_partial("can you open"), None);
    }

    #[test]
    fn early_trigger_suppresses_the_matching_final_only() {
        let index = index();
        let mut early = EarlyTrigger::default();
        assert_eq!(early.on_partial(&index, "open chrome").as_deref(), Some("open chrome"));
        assert_eq!(early.on_partial(&index, "open chrome please"), None);
        assert_eq!(early.on_final(&index, "open chrome please"), None);
        // Next utterance: the final extends the command, so the model gets it.
        assert!(early.on_partial(&index, "open safari").is_some());
        assert_eq!(
            early.on_final(&index, "open safari and search for cats").as_deref(),
            Some("open safari and search for cats")
        );
        assert_eq!(early.on_final(&index, "hello").as_deref(), Some("hello"));
    }

    fn search(site: &str, query: &str, url: &str) -> Option<Intent> {
        Some(Intent::Search { site: site.into(), query: query.into(), url: url.into() })
    }

    #[test]
    fn searches_open_results_directly() {
        let index = index();
        assert_eq!(
            index.parse("Search for sushi spots near me."),
            search("Google", "sushi spots near me", "https://www.google.com/search?q=sushi+spots+near+me")
        );
        assert_eq!(
            index.parse("can you google what's the weather"),
            search("Google", "what's the weather", "https://www.google.com/search?q=what%27s+the+weather")
        );
        assert_eq!(
            index.parse("search youtube for lofi beats"),
            search("YouTube", "lofi beats", "https://www.youtube.com/results?search_query=lofi+beats")
        );
        assert_eq!(
            index.parse("look up running shoes on Amazon"),
            search("Amazon", "running shoes", "https://www.amazon.com/s?k=running+shoes")
        );
        assert_eq!(
            index.parse("play Taylor Swift on YouTube"),
            search("YouTube", "Taylor Swift", "https://www.youtube.com/results?search_query=Taylor+Swift")
        );
        assert_eq!(index.parse("play the next song"), None);
        assert_eq!(index.parse_partial("search for sushi"), None);
        assert_eq!(search("YouTube", "cats", "u").unwrap().acknowledgement(), "Searching YouTube for cats");
    }

    #[test]
    fn shortcuts_and_commands_are_exact_matches() {
        let index = index();
        let key = |chord: &str| match index.parse(chord) {
            Some(Intent::Key { chord, .. }) => chord,
            other => panic!("{other:?}"),
        };
        assert_eq!(key("New tab."), "cmd+t");
        assert_eq!(key("can you open a new tab please"), "cmd+t");
        assert_eq!(key("go back"), "cmd+[");
        assert_eq!(key("Copy that"), "cmd+c");
        for (_, chord, _) in SHORTCUTS {
            assert!(chord.parse::<cu_core::KeyChord>().is_ok(), "{chord}");
        }
        assert_eq!(index.parse("new tab and search for cats"), None);
        assert!(matches!(index.parse("scroll down"), Some(Intent::Scroll { down: true, .. })));
        assert_eq!(index.parse("quit spotify"), Some(Intent::Quit { name: "Spotify".into() }));
        assert_eq!(index.parse("close chrome"), Some(Intent::Quit { name: "Google Chrome".into() }));
        assert_eq!(index.parse("Stop."), Some(Intent::Stop));
        assert_eq!(index.parse("never mind"), Some(Intent::Stop));
        assert_eq!(index.parse("clear the drawings"), Some(Intent::ClearDrawings));
        assert_eq!(index.parse_partial("new tab"), None);
        assert_eq!(index.parse("stop the music and play jazz"), None);
    }

    #[test]
    fn dictation_pen_media_and_windows() {
        let index = index();
        assert_eq!(index.parse("start dictation"), Some(Intent::Dictate { on: true, once: false }));
        assert_eq!(index.parse("Type this."), Some(Intent::Dictate { on: true, once: true }));
        assert_eq!(index.parse("stop typing"), Some(Intent::Dictate { on: false, once: false }));
        assert_eq!(index.parse("Type in the prompt can you prompt let's prompt it"), None);
        assert_eq!(index.parse("type into the search box cats"), None);
        assert_eq!(index.parse("type hello world"), Some(Intent::Type { text: "hello world".into() }));
        assert_eq!(index.parse("let me draw"), Some(Intent::Pen { on: true }));
        assert_eq!(index.parse("I'm done drawing"), Some(Intent::Pen { on: false }));
        assert!(matches!(index.parse("next song"), Some(Intent::Media { command, .. }) if command == "next"));
        assert!(
            matches!(index.parse("turn it up"), Some(Intent::Media { command, .. }) if command == "volume up")
        );
        assert_eq!(
            index.parse("can you bring it on my main monitor"),
            Some(Intent::MoveWindow { app: None, display: "main".into(), placement: "keep".into() })
        );
        assert_eq!(
            index.parse("move chrome to the other screen and make it full"),
            Some(Intent::MoveWindow {
                app: Some("Google Chrome".into()),
                display: "other".into(),
                placement: "fill".into()
            })
        );
        assert_eq!(
            index.parse("move chrome to the other screen"),
            Some(Intent::MoveWindow {
                app: Some("Google Chrome".into()),
                display: "other".into(),
                placement: "keep".into()
            })
        );
        assert_eq!(
            index.parse("maximize"),
            Some(Intent::MoveWindow { app: None, display: "same".into(), placement: "fill".into() })
        );
        assert_eq!(index.parse("put the cat on the screen"), None);
        assert_eq!(index.parse("type into the search box hello"), None);
    }

    #[test]
    fn acknowledgements_are_short() {
        assert_eq!(app("Google Chrome").unwrap().acknowledgement(), "Opening Google Chrome");
        assert_eq!(
            Intent::OpenUrl { url: "https://www.youtube.com".into() }.acknowledgement(),
            "Opening www.youtube.com"
        );
    }
}
