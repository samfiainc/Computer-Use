//! Platform-free parsing of "which app?" and "what to open?" strings, and fuzzy ranking of app
//! names.

use std::borrow::Cow;

/// How a user-supplied app reference should be interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppSpec<'a> {
    /// A filesystem path to an `.app` bundle (absolute, `~`-relative, or containing `/`).
    Path(&'a str),
    /// Looks like a bundle identifier (`com.apple.Safari`). Callers should fall back to treating
    /// it as a name if no app has that identifier (e.g. an app called `Node.js`).
    BundleId(&'a str),
    /// A display name such as `Safari` or `Visual Studio Code` (a trailing `.app` is stripped).
    Name(&'a str),
}

/// Classify an app reference. Never fails; empty input becomes an empty name.
pub fn classify_app(spec: &str) -> AppSpec<'_> {
    let s = spec.trim();
    if s.starts_with('/') || s.starts_with('~') || s.contains('/') {
        return AppSpec::Path(s);
    }
    if let Some(stem) = strip_suffix_ci(s, ".app") {
        return AppSpec::Name(stem);
    }
    if looks_like_bundle_id(s) {
        return AppSpec::BundleId(s);
    }
    AppSpec::Name(s)
}

fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let n = s.len().checked_sub(suffix.len())?;
    (s.is_char_boundary(n) && s[n..].eq_ignore_ascii_case(suffix)).then(|| &s[..n])
}

/// Reverse-DNS shaped: at least two non-empty dot-separated segments of `[A-Za-z0-9_-]`, no
/// spaces, and the first segment is not purely numeric.
pub fn looks_like_bundle_id(s: &str) -> bool {
    let mut segments = 0;
    for seg in s.split('.') {
        if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return false;
        }
        if segments == 0 && seg.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        segments += 1;
    }
    segments >= 2
}

/// What [`open`](crate::Apps::open_with) should do with a target string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenTarget<'a> {
    /// Has a URL scheme (`https:`, `mailto:`, `file:`, `x-apple.systempreferences:`, ...).
    Url(&'a str),
    /// A filesystem path, with a leading `~` expanded.
    Path(Cow<'a, str>),
}

/// Classify an open target. A string is a URL when it starts with an RFC 3986 scheme followed by
/// `:` (and is not a bare Windows-style drive letter); everything else is a path.
pub fn classify_open_target<'a>(target: &'a str, home: Option<&str>) -> OpenTarget<'a> {
    let t = target.trim();
    if let Some(colon) = t.find(':') {
        let scheme = &t[..colon];
        let valid = scheme.len() >= 2
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        if valid {
            return OpenTarget::Url(t);
        }
    }
    OpenTarget::Path(expand_tilde(t, home))
}

/// Expand a leading `~` or `~/` using `home`. `~user` forms are left unchanged.
pub fn expand_tilde<'a>(path: &'a str, home: Option<&str>) -> Cow<'a, str> {
    match (path.strip_prefix('~'), home) {
        (Some(""), Some(h)) => Cow::Owned(h.to_owned()),
        (Some(rest), Some(h)) if rest.starts_with('/') => {
            Cow::Owned(format!("{}{rest}", h.trim_end_matches('/')))
        }
        _ => Cow::Borrowed(path),
    }
}

/// Lowercase alphanumerics only: `"Visual Studio Code"` -> `"visualstudiocode"`.
pub fn normalize_name(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// How well `candidate` matches `query`, or `None` for no match. Higher is better:
///
/// * 1000 exact, 950 case-insensitive exact, 900 equal ignoring case/spaces/punctuation;
/// * 700 candidate starts with the query, 600 a word of the candidate starts with it, 500 the
///   query appears anywhere — each minus a small penalty for extra length, so `Code` prefers
///   `Code` over `Code Helper`.
pub fn name_score(query: &str, candidate: &str) -> Option<u32> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    if candidate == q {
        return Some(1000);
    }
    if candidate.eq_ignore_ascii_case(q) || candidate.to_lowercase() == q.to_lowercase() {
        return Some(950);
    }
    let nq = normalize_name(q);
    let nc = normalize_name(candidate);
    if nq.is_empty() {
        return None;
    }
    if nc == nq {
        return Some(900);
    }
    let penalty = (nc.len().saturating_sub(nq.len())).min(99) as u32;
    if nc.starts_with(&nq) {
        return Some(700 - penalty);
    }
    let ql = q.to_lowercase();
    let word_prefix = candidate
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .any(|w| w.to_lowercase().starts_with(&ql));
    if word_prefix {
        return Some(600 - penalty);
    }
    if nc.contains(&nq) {
        return Some(500 - penalty);
    }
    None
}

/// Where an app candidate was found; lower ranks win ties.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CandidateSource {
    /// Currently running.
    Running = 0,
    /// `/Applications`, `/System/Applications` and their `Utilities`.
    Applications = 1,
    /// `~/Applications`.
    UserApplications = 2,
    /// Anywhere else (CoreServices, LaunchServices lookups).
    Other = 3,
}

/// An app that might be what the user meant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppCandidate {
    /// Display name (localized name, or bundle file name without `.app`).
    pub name: String,
    /// Bundle path.
    pub path: String,
    pub source: CandidateSource,
}

/// The best candidate for `query`: highest [`name_score`], then running before installed, then
/// by source, then the shorter name. `None` if nothing matches at all.
pub fn best_candidate<'c>(query: &str, candidates: &'c [AppCandidate]) -> Option<&'c AppCandidate> {
    candidates
        .iter()
        .filter_map(|c| name_score(query, &c.name).map(|s| (s, c)))
        .max_by(|(sa, a), (sb, b)| {
            sa.cmp(sb)
                .then_with(|| b.source.cmp(&a.source))
                .then_with(|| b.name.len().cmp(&a.name.len()))
                .then_with(|| b.path.cmp(&a.path))
        })
        .map(|(_, c)| c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_app_specs() {
        assert_eq!(classify_app("/Applications/Safari.app"), AppSpec::Path("/Applications/Safari.app"));
        assert_eq!(classify_app("~/Applications/Foo.app"), AppSpec::Path("~/Applications/Foo.app"));
        assert_eq!(classify_app("com.apple.Safari"), AppSpec::BundleId("com.apple.Safari"));
        assert_eq!(classify_app("org.mozilla.firefox"), AppSpec::BundleId("org.mozilla.firefox"));
        assert_eq!(classify_app("Safari"), AppSpec::Name("Safari"));
        assert_eq!(classify_app("Safari.app"), AppSpec::Name("Safari"));
        assert_eq!(classify_app("Visual Studio Code"), AppSpec::Name("Visual Studio Code"));
        assert_eq!(classify_app("  Notes "), AppSpec::Name("Notes"));
        // Ambiguous: shaped like a bundle id; callers fall back to name lookup.
        assert_eq!(classify_app("Node.js"), AppSpec::BundleId("Node.js"));
        assert_eq!(classify_app("1.2"), AppSpec::Name("1.2"));
        assert_eq!(classify_app("a..b"), AppSpec::Name("a..b"));
    }

    #[test]
    fn classifies_open_targets() {
        let home = Some("/Users/me");
        assert_eq!(classify_open_target("https://example.com", home), OpenTarget::Url("https://example.com"));
        assert_eq!(classify_open_target("mailto:a@b.c", home), OpenTarget::Url("mailto:a@b.c"));
        assert_eq!(
            classify_open_target("x-apple.systempreferences:com.apple.preference.security", home),
            OpenTarget::Url("x-apple.systempreferences:com.apple.preference.security")
        );
        assert_eq!(classify_open_target("/tmp/a b.txt", home), OpenTarget::Path("/tmp/a b.txt".into()));
        assert_eq!(
            classify_open_target("~/Desktop/x.png", home),
            OpenTarget::Path("/Users/me/Desktop/x.png".into())
        );
        assert_eq!(classify_open_target("~", home), OpenTarget::Path("/Users/me".into()));
        assert_eq!(classify_open_target("~bob/x", home), OpenTarget::Path("~bob/x".into()));
        assert_eq!(classify_open_target("C:/x", home), OpenTarget::Path("C:/x".into()));
        assert_eq!(classify_open_target("notes.txt", None), OpenTarget::Path("notes.txt".into()));
    }

    #[test]
    fn scores_names() {
        assert_eq!(name_score("Safari", "Safari"), Some(1000));
        assert_eq!(name_score("safari", "Safari"), Some(950));
        assert_eq!(name_score("visualstudiocode", "Visual Studio Code"), Some(900));
        assert_eq!(name_score("vs code", "VS Code"), Some(950));
        let prefix = name_score("Visual", "Visual Studio Code").unwrap();
        let word = name_score("Studio", "Visual Studio Code").unwrap();
        let inner = name_score("isual", "Visual Studio Code").unwrap();
        assert!(prefix > word && word > inner, "{prefix} {word} {inner}");
        assert!(name_score("Code", "Code").unwrap() > name_score("Code", "Code Helper").unwrap());
        assert_eq!(name_score("xyz", "Safari"), None);
        assert_eq!(name_score("", "Safari"), None);
        assert_eq!(name_score("---", "Safari"), None);
    }

    fn cand(name: &str, path: &str, source: CandidateSource) -> AppCandidate {
        AppCandidate { name: name.into(), path: path.into(), source }
    }

    #[test]
    fn ranks_candidates() {
        use CandidateSource::*;
        let cs = vec![
            cand("Code Helper", "/x/Code Helper.app", Running),
            cand("Visual Studio Code", "/Applications/Visual Studio Code.app", Applications),
            cand("Calendar", "/System/Applications/Calendar.app", Applications),
            cand("Calculator", "/System/Applications/Calculator.app", Applications),
            cand("Calculator", "/Users/me/Applications/Calculator.app", UserApplications),
            cand("Notes", "/System/Applications/Notes.app", Applications),
            cand("Notes", "/opt/Notes.app", Running),
        ];
        // Exact beats running prefix match.
        assert_eq!(best_candidate("Calculator", &cs).unwrap().path, "/System/Applications/Calculator.app");
        // Same score: running wins.
        assert_eq!(best_candidate("notes", &cs).unwrap().path, "/opt/Notes.app");
        // Prefix: the shorter "Calendar" and "Calculator" both start with "Cal"; shorter penalty wins.
        assert_eq!(best_candidate("Cal", &cs).unwrap().name, "Calendar");
        // Word-prefix "Code" in "Code Helper" (prefix, 700-7) beats "Visual Studio Code" (word, 600-...).
        assert_eq!(best_candidate("code", &cs).unwrap().name, "Code Helper");
        assert_eq!(best_candidate("vscode", &cs), None);
        assert_eq!(best_candidate("studio", &cs).unwrap().name, "Visual Studio Code");
    }
}
