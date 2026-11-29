//! Catching the characteristic bug of backend wrappers: a wrapper that does not override a
//! *defaulted* trait method silently answers with the default (`None`, "do nothing",
//! `Unsupported`) instead of forwarding to the backend it wraps.
//!
//! [`ForwardingProbe`] is a backend whose every defaulted method gives a distinctive,
//! non-default answer and records that it was reached. Wrap it, then ask
//! [`unforwarded`] which of those methods did not make it through:
//!
//! ```
//! use cu_wait::testing::forwarding::{unforwarded, ForwardingProbe};
//!
//! let probe = ForwardingProbe::new();
//! let wrapped = probe.backend(); // a real test wraps this in the wrapper under test
//! assert!(unforwarded(&probe, &wrapped).is_empty());
//! ```
//!
//! [`DEFAULTED_METHODS`] lists every defaulted method of the five `cu-core` traits; a test in
//! this crate compares it with `cu-core`'s source, so adding a defaulted method there fails
//! until the probe (and so every wrapper's forwarding test) covers it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_core::{
    Accessibility, Action, AppControl, AppInfo, Backend, CaptureOptions, DisplayInfo, Element, ElementId,
    Frame, InputDriver, Key, KeyChord, Modifiers, MouseButton, Pid, Point, Result, ScreenCapture,
    TextRecognizer, TextRegion, Tree, TreeOptions, WindowId, WindowInfo,
};

/// Every defaulted method of the `cu-core` backend traits, as `Trait::method`.
pub const DEFAULTED_METHODS: &[&str] = &[
    "ScreenCapture::has_permission",
    "InputDriver::release_all",
    "InputDriver::click",
    "InputDriver::key_chord",
    "InputDriver::drag",
    "InputDriver::perform",
    "Accessibility::element_pid",
    "AppControl::hide",
    "AppControl::unhide",
];

/// The defaulted methods whose default answer differs from forwarding (the rest are
/// composites — `click`, `key_chord`, `drag`, `perform` — whose defaults decompose into
/// required methods, so a wrapper that relies on them still reaches the backend).
pub const LOSSY_DEFAULTS: &[&str] = &[
    "ScreenCapture::has_permission",
    "InputDriver::release_all",
    "Accessibility::element_pid",
    "AppControl::hide",
    "AppControl::unhide",
];

/// A [`MockComputer`] whose defaulted trait methods answer distinctively and record each
/// call: `has_permission` is `Some(true)`, `element_pid` is `Some(MockComputer::PID)`,
/// `hide` / `unhide` succeed, and `release_all` also reaches the mock (so
/// [`MockComputer::release_all_count`] counts it).
#[derive(Debug, Default)]
pub struct ForwardingProbe {
    mock: MockComputer,
    hits: Mutex<Vec<&'static str>>,
}

impl ForwardingProbe {
    /// A probe over a fresh [`MockComputer`].
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The probe as a [`Backend`], OCR included.
    pub fn backend(self: &Arc<Self>) -> Backend {
        Backend {
            screen: self.clone(),
            input: self.clone(),
            accessibility: self.clone(),
            apps: self.clone(),
            ocr: Some(self.clone()),
        }
    }

    /// The mock underneath, for setting state and reading recorded events.
    pub fn mock(&self) -> &MockComputer {
        &self.mock
    }

    /// Defaulted methods reached so far, as `Trait::method`, in call order.
    pub fn hits(&self) -> Vec<&'static str> {
        self.hits.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Forget recorded hits.
    pub fn clear(&self) {
        self.hits.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn hit(&self, name: &'static str) {
        self.hits.lock().unwrap_or_else(|e| e.into_inner()).push(name);
    }

    fn reached(&self, name: &str) -> bool {
        self.hits.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|h| *h == name)
    }
}

/// Call each of [`LOSSY_DEFAULTS`] on `wrapped` (a wrapper stack built over `probe`) and
/// return the ones whose answer did not come from the probe. Empty means everything was
/// forwarded. A method a wrapper refuses outright (an error that is not the default
/// `Unsupported`) counts as forwarded: refusing is a decision, not a silent default.
pub fn unforwarded(probe: &ForwardingProbe, wrapped: &Backend) -> Vec<&'static str> {
    probe.clear();
    let mut missing = Vec::new();
    let mut check = |name: &'static str, answered: bool| {
        if !answered || !probe.reached(name) {
            missing.push(name);
        }
    };
    check("ScreenCapture::has_permission", wrapped.screen.has_permission() == Some(true));
    let released = wrapped.input.release_all().is_ok();
    check("InputDriver::release_all", released);
    let pid = wrapped.accessibility.element_pid(&ElementId::new("mock:ok"));
    check("Accessibility::element_pid", matches!(pid, Ok(Some(MockComputer::PID))));
    let not_default = |r: Result<()>| !matches!(r, Err(cu_core::Error::Unsupported(_)));
    check("AppControl::hide", not_default(wrapped.apps.hide(MockComputer::PID)));
    check("AppControl::unhide", not_default(wrapped.apps.unhide(MockComputer::PID)));
    missing
}

impl ScreenCapture for ForwardingProbe {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        self.mock.displays()
    }

    fn capture(&self, options: &CaptureOptions) -> Result<Frame> {
        self.mock.capture(options)
    }

    fn has_permission(&self) -> Option<bool> {
        self.hit("ScreenCapture::has_permission");
        Some(true)
    }
}

impl InputDriver for ForwardingProbe {
    fn cursor_position(&self) -> Result<Point> {
        self.mock.cursor_position()
    }

    fn mouse_move(&self, to: Point) -> Result<()> {
        self.mock.mouse_move(to)
    }

    fn mouse_down(
        &self,
        at: Point,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    ) -> Result<()> {
        self.mock.mouse_down(at, button, click_count, modifiers)
    }

    fn mouse_up(&self, at: Point, button: MouseButton, click_count: u8, modifiers: Modifiers) -> Result<()> {
        self.mock.mouse_up(at, button, click_count, modifiers)
    }

    fn mouse_drag_to(&self, to: Point, button: MouseButton) -> Result<()> {
        self.mock.mouse_drag_to(to, button)
    }

    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        self.mock.scroll(at, dx, dy)
    }

    fn key_down(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.mock.key_down(key, modifiers)
    }

    fn key_up(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.mock.key_up(key, modifiers)
    }

    fn type_text(&self, text: &str) -> Result<()> {
        self.mock.type_text(text)
    }

    fn release_all(&self) -> Result<()> {
        self.hit("InputDriver::release_all");
        self.mock.release_all()
    }

    fn click(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Result<()> {
        self.hit("InputDriver::click");
        self.mock.click(at, button, count, modifiers)
    }

    fn key_chord(&self, chord: KeyChord) -> Result<()> {
        self.hit("InputDriver::key_chord");
        self.mock.key_chord(chord)
    }

    fn drag(&self, path: &[Point], button: MouseButton, duration: Duration) -> Result<()> {
        self.hit("InputDriver::drag");
        self.mock.drag(path, button, duration)
    }

    fn perform(&self, action: &Action) -> Result<()> {
        self.hit("InputDriver::perform");
        InputDriver::perform(&self.mock, action)
    }
}

impl Accessibility for ForwardingProbe {
    fn is_trusted(&self) -> bool {
        self.mock.is_trusted()
    }

    fn tree(&self, options: &TreeOptions) -> Result<Tree> {
        self.mock.tree(options)
    }

    fn element_at(&self, point: Point) -> Result<Element> {
        self.mock.element_at(point)
    }

    fn focused_element(&self) -> Result<Element> {
        self.mock.focused_element()
    }

    fn element(&self, id: &ElementId) -> Result<Element> {
        self.mock.element(id)
    }

    fn perform_action(&self, id: &ElementId, action: &str) -> Result<()> {
        self.mock.perform_action(id, action)
    }

    fn set_value(&self, id: &ElementId, value: &str) -> Result<()> {
        self.mock.set_value(id, value)
    }

    fn focus(&self, id: &ElementId) -> Result<()> {
        self.mock.focus(id)
    }

    fn element_pid(&self, _id: &ElementId) -> Result<Option<Pid>> {
        self.hit("Accessibility::element_pid");
        Ok(Some(MockComputer::PID))
    }
}

impl AppControl for ForwardingProbe {
    fn running_apps(&self) -> Result<Vec<AppInfo>> {
        self.mock.running_apps()
    }

    fn frontmost_app(&self) -> Result<AppInfo> {
        self.mock.frontmost_app()
    }

    fn windows(&self) -> Result<Vec<WindowInfo>> {
        self.mock.windows()
    }

    fn launch(&self, app: &str) -> Result<Pid> {
        self.mock.launch(app)
    }

    fn activate(&self, pid: Pid) -> Result<()> {
        self.mock.activate(pid)
    }

    fn quit(&self, pid: Pid) -> Result<()> {
        self.mock.quit(pid)
    }

    fn focus_window(&self, id: WindowId) -> Result<()> {
        self.mock.focus_window(id)
    }

    fn open(&self, target: &str) -> Result<()> {
        self.mock.open(target)
    }

    fn hide(&self, _pid: Pid) -> Result<()> {
        self.hit("AppControl::hide");
        Ok(())
    }

    fn unhide(&self, _pid: Pid) -> Result<()> {
        self.hit("AppControl::unhide");
        Ok(())
    }
}

impl TextRecognizer for ForwardingProbe {
    fn recognize(&self, frame: &Frame) -> Result<Vec<TextRegion>> {
        self.mock.recognize(frame)
    }
}

/// Scan Rust source for `impl <Trait> for <Type>` blocks of the five backend traits and
/// return, for each, the defaulted methods (from `defaulted`, as `Trait::method`) the block
/// does not define. The scan is lexical (comments, strings and char literals are skipped),
/// which is enough for rustfmt-formatted code. Each finding is `"<Type>: Trait::method"`.
pub fn missing_overrides(source: &str, defaulted: &[&str]) -> Vec<String> {
    const TRAITS: [&str; 5] =
        ["ScreenCapture", "InputDriver", "Accessibility", "AppControl", "TextRecognizer"];
    let code = strip_comments_and_literals(source);
    let mut findings = Vec::new();
    let mut search = 0;
    while let Some(off) = code[search..].find("impl") {
        let at = search + off;
        search = at + 4;
        let boundary =
            |i: usize| code[..i].chars().next_back().map_or(true, |c| !c.is_alphanumeric() && c != '_');
        if !boundary(at) {
            continue;
        }
        let Some(open) = code[at..].find('{').map(|i| at + i) else { break };
        let header = &code[at..open];
        let words: Vec<&str> =
            header.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).collect();
        let Some(for_pos) = words.iter().position(|w| *w == "for") else { continue };
        let Some(trait_name) = words[..for_pos].iter().rev().find(|w| TRAITS.contains(w)) else { continue };
        let ty = words.get(for_pos + 1).copied().unwrap_or("?");
        // Find the matching close brace.
        let mut depth = 0usize;
        let mut close = None;
        for (i, c) in code[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else { break };
        let body = &code[open + 1..close];
        // Methods defined at the top level of the block.
        let mut defined = Vec::new();
        let mut d = 0usize;
        let bytes = body.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'{' => d += 1,
                b'}' => d = d.saturating_sub(1),
                b'f' if d == 0
                    && body[i..].starts_with("fn ")
                    && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) =>
                {
                    let name: String =
                        body[i + 3..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                    defined.push(name);
                }
                _ => {}
            }
            i += 1;
        }
        for method in defaulted {
            let Some((t, m)) = method.split_once("::") else { continue };
            if t == *trait_name && !defined.iter().any(|d| d == m) {
                findings.push(format!("{ty}: {method}"));
            }
        }
        search = close;
    }
    findings
}

/// The defaulted methods declared in `cu-core`'s `traits.rs` source, as `Trait::method`.
pub fn defaulted_methods_in(traits_source: &str) -> Vec<String> {
    let code = strip_comments_and_literals(traits_source);
    let mut out = Vec::new();
    let mut search = 0;
    while let Some(off) = code[search..].find("pub trait ") {
        let at = search + off + "pub trait ".len();
        let name: String = code[at..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        let Some(open) = code[at..].find('{').map(|i| at + i) else { break };
        let mut depth = 0usize;
        let mut i = open;
        let bytes = code.as_bytes();
        let mut close = code.len();
        while i < bytes.len() {
            match bytes[i] {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = i;
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let body = &code[open + 1..close];
        let mut j = 0;
        let mut d = 0usize;
        let b = body.as_bytes();
        while j < b.len() {
            match b[j] {
                b'{' => d += 1,
                b'}' => d = d.saturating_sub(1),
                b'f' if d == 0
                    && body[j..].starts_with("fn ")
                    && (j == 0 || !b[j - 1].is_ascii_alphanumeric()) =>
                {
                    let method: String =
                        body[j + 3..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                    // A defaulted method's signature ends in `{`, a required one's in `;`.
                    let rest = &body[j..];
                    let end = rest.find([';', '{']).unwrap_or(rest.len());
                    if rest[end..].starts_with('{') {
                        out.push(format!("{name}::{method}"));
                    }
                }
                _ => {}
            }
            j += 1;
        }
        search = close;
    }
    out
}

/// Blank out comments, string literals and char literals, keeping byte offsets.
fn strip_comments_and_literals(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
        } else if b[i..].starts_with(b"/*") {
            let mut depth = 0;
            while i < b.len() {
                if b[i..].starts_with(b"/*") {
                    depth += 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                } else if b[i..].starts_with(b"*/") {
                    depth -= 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    out.push(if b[i] == b'\n' { b'\n' } else { b' ' });
                    i += 1;
                }
            }
        } else if b[i] == b'"' || (b[i] == b'r' && matches!(b.get(i + 1), Some(b'"' | b'#'))) {
            // Raw strings: r"..." / r#"..."#.
            let mut hashes = 0;
            let raw = b[i] == b'r';
            if raw {
                out.push(b' ');
                i += 1;
                while b.get(i) == Some(&b'#') {
                    hashes += 1;
                    out.push(b' ');
                    i += 1;
                }
                if b.get(i) != Some(&b'"') {
                    continue;
                }
            }
            out.push(b' ');
            i += 1;
            while i < b.len() {
                if !raw && b[i] == b'\\' {
                    out.extend_from_slice(b"  ");
                    i += 2;
                    continue;
                }
                if b[i] == b'"' && b[i + 1..].iter().take(hashes).filter(|&&c| c == b'#').count() == hashes {
                    out.push(b' ');
                    i += 1;
                    for _ in 0..hashes {
                        out.push(b' ');
                        i += 1;
                    }
                    break;
                }
                out.push(if b[i] == b'\n' { b'\n' } else { b' ' });
                i += 1;
            }
        } else if b[i] == b'\'' {
            // A char literal ('x', '\n', '\u{..}') — or a lifetime, which is left alone.
            let close = if b.get(i + 1) == Some(&b'\\') {
                b[i + 2..].iter().position(|&c| c == b'\'').map(|p| i + 2 + p)
            } else {
                let len = src[i + 1..].chars().next().map_or(1, char::len_utf8);
                (b.get(i + 1 + len) == Some(&b'\'')).then_some(i + 1 + len)
            };
            match close {
                Some(end) => {
                    out.extend(std::iter::repeat(b' ').take(end + 1 - i));
                    i = end + 1;
                }
                None => {
                    out.push(b'\'');
                    i += 1;
                }
            }
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    // Only ASCII was replaced, and only by ASCII, at char boundaries.
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_probe_itself_forwards_everything() {
        let probe = ForwardingProbe::new();
        assert!(unforwarded(&probe, &probe.backend()).is_empty());
        assert_eq!(probe.mock().release_all_count(), 1);
    }

    #[test]
    fn a_plain_mock_is_reported_for_every_lossy_default() {
        let probe = ForwardingProbe::new();
        let plain = probe.mock().backend();
        assert_eq!(unforwarded(&probe, &plain), LOSSY_DEFAULTS);
    }

    #[test]
    fn source_scan_finds_missing_overrides() {
        let src = r#"
            // impl ScreenCapture for Commented { }
            impl ScreenCapture for Wrapper {
                fn displays(&self) -> R { let s = "fn has_permission"; let c = '{'; x }
                fn capture<'a>(&'a self) -> R { if a { b } else { c } }
            }
            impl<T: Send> cu_core::AppControl for Gen<T> { fn hide(&self) {} fn unhide(&self) {} }
        "#;
        let defaulted = ["ScreenCapture::has_permission", "AppControl::hide", "AppControl::unhide"];
        assert_eq!(missing_overrides(src, &defaulted), ["Wrapper: ScreenCapture::has_permission"]);
    }

    #[test]
    fn defaulted_methods_are_read_from_trait_source() {
        let src = "pub trait A: Send { fn req(&self) -> u8; fn opt(&self) -> u8 { 1 } }\n\
                   pub trait B { fn x(&self, f: impl Fn() -> ()) -> Result<()>\n where Self: Sized { Ok(()) } }";
        assert_eq!(defaulted_methods_in(src), ["A::opt", "B::x"]);
    }
}
