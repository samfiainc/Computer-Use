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

    #[test]
    fn acknowledgements_are_short() {
        assert_eq!(app("Google Chrome").unwrap().acknowledgement(), "Opening Google Chrome");
        assert_eq!(
            Intent::OpenUrl { url: "https://www.youtube.com".into() }.acknowledgement(),
            "Opening www.youtube.com"
        );
    }
}
