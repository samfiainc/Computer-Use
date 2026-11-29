//! Replay checks: assertions about what a trajectory observed at a given point.
//!
//! A recording (or a re-recording of a replay) is a regression test waiting for assertions:
//! "after step 12 there is an OK button", "after the third action the toolbar looks like the
//! baseline". [`Assertions`] holds a list of them, built in code or parsed from a small
//! line-oriented language, and evaluates it against a [`Trajectory`]:
//!
//! ```
//! use cu_record::check::{Assertions, ElementMatcher};
//!
//! let parsed = Assertions::parse(
//!     r#"
//!     after step 0: exists AXButton[title="OK"]
//!     after action 3: absent AXSheet
//!     after step 1: region 200,200,600,400 matches baseline within 0.02
//!     at end: no errors
//!     "#,
//! )
//! .unwrap();
//! let built = Assertions::new()
//!     .after_step(0)
//!     .exists(ElementMatcher::role("AXButton").title("OK"))
//!     .after_action(3)
//!     .absent(ElementMatcher::role("AXSheet"))
//!     .after_step(1)
//!     .region_matches_baseline(cu_core::Rect::new(200.0, 200.0, 600.0, 400.0), 0.02)
//!     .at_end()
//!     .no_errors();
//! assert_eq!(parsed, built);
//! ```
//!
//! # Positions
//!
//! * `after step N` — after the recorder step numbered `N` ended (or, if it never ended, at
//!   the next step's start or the end of the recording);
//! * `after action N` — after the `N`-th action call, counting from 0 (the same index as
//!   [`ReplayStep::index`](crate::ReplayStep));
//! * `at end` — after the last action.
//!
//! The state "after" a position is what the recording observed between that position and the
//! next action: the first accessibility tree for element checks, the first stored frame for
//! screen checks. If nothing was observed there, the check is **inconclusive** and counts as
//! a failure: an assertion that could not look never passes.
//!
//! # Checks
//!
//! | syntax | meaning |
//! |---|---|
//! | `exists M` / `absent M` | some / no element matches `M` |
//! | `count M == N` | exactly `N` elements match |
//! | `region X,Y,W,H matches baseline within T` | that rectangle (global points) differs from the baseline trajectory's frame at the same position by at most `T` (mean absolute RGB difference, 0..1) |
//! | `screen matches baseline within T` | the same for the whole frame |
//! | `text "S"` | recorded text recognition at that position found `S` |
//! | `no errors` | no call failed and no error was logged up to that position |
//!
//! An element matcher `M` is a role, a bracketed attribute list, or both:
//! `AXButton`, `[identifier="save"]`, `AXTextField[title="Name", value~="Sam"]`. Attributes are
//! `role`, `subrole`, `title`, `description`, `identifier`, `value`, and `label` (title, then
//! description, then value); `=` is equality and `~=` is "contains".
//!
//! This is not cu-query's selector language, though it looks like a subset of it: here `~=` is
//! a *case-sensitive* "contains" (cu-query's `~=` ignores case; its case-sensitive contains is
//! `*=`), roles are compared exactly (`AXButton`, no aliases), and several attributes share one
//! bracket. The meaning is part of the stored assertion format and does not change.

use std::fmt;

use cu_core::{Backend, Element, Frame, Rect, TreeOptions};

use crate::event::{Call, Event, EventKind, FrameRef, Outcome, Ret, TreeRef};
use crate::trajectory::Trajectory;

/// Where in a trajectory an assertion looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum At {
    /// After the recorder step with this number.
    Step(u64),
    /// After the action call with this index (0-based).
    Action(usize),
    /// After the last action.
    End,
}

impl fmt::Display for At {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            At::Step(n) => write!(f, "after step {n}"),
            At::Action(n) => write!(f, "after action {n}"),
            At::End => f.write_str("at end"),
        }
    }
}

/// How one text attribute must compare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextMatch {
    Is(String),
    Contains(String),
}

impl TextMatch {
    fn matches(&self, actual: Option<&str>) -> bool {
        match (self, actual) {
            (TextMatch::Is(want), Some(got)) => want == got,
            (TextMatch::Contains(want), Some(got)) => got.contains(want.as_str()),
            (_, None) => false,
        }
    }
}

/// A predicate over accessibility elements. Every constraint that is set must hold.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ElementMatcher {
    pub role: Option<TextMatch>,
    pub subrole: Option<TextMatch>,
    pub title: Option<TextMatch>,
    pub description: Option<TextMatch>,
    pub identifier: Option<TextMatch>,
    pub value: Option<TextMatch>,
    /// Matches [`Element::label`]: title, then description, then value.
    pub label: Option<TextMatch>,
}

macro_rules! matcher_setters {
    ($($name:ident, $contains:ident;)*) => {$(
        #[doc = concat!("Require `", stringify!($name), "` to equal `s`.")]
        pub fn $name(mut self, s: impl Into<String>) -> Self {
            self.$name = Some(TextMatch::Is(s.into()));
            self
        }

        #[doc = concat!("Require `", stringify!($name), "` to contain `s`.")]
        pub fn $contains(mut self, s: impl Into<String>) -> Self {
            self.$name = Some(TextMatch::Contains(s.into()));
            self
        }
    )*};
}

impl ElementMatcher {
    /// Matches every element.
    pub fn any() -> Self {
        Self::default()
    }

    /// Matches elements with this role.
    pub fn role(role: impl Into<String>) -> Self {
        ElementMatcher { role: Some(TextMatch::Is(role.into())), ..Self::default() }
    }

    matcher_setters! {
        subrole, subrole_contains;
        title, title_contains;
        description, description_contains;
        identifier, identifier_contains;
        value, value_contains;
        label, label_contains;
    }

    /// Whether `e` satisfies every constraint.
    pub fn matches(&self, e: &Element) -> bool {
        let ok = |m: &Option<TextMatch>, actual: Option<&str>| m.as_ref().map_or(true, |m| m.matches(actual));
        ok(&self.role, Some(&e.role))
            && ok(&self.subrole, e.subrole.as_deref())
            && ok(&self.title, e.title.as_deref())
            && ok(&self.description, e.description.as_deref())
            && ok(&self.identifier, e.identifier.as_deref())
            && ok(&self.value, e.value.as_deref())
            && ok(&self.label, e.label())
    }

    /// How many elements in `root`'s subtree match.
    pub fn count_in(&self, root: &Element) -> usize {
        root.iter().filter(|(e, _)| self.matches(e)).count()
    }

    /// Parse the textual form, e.g. `AXButton[title="OK"]`.
    pub fn parse(s: &str) -> Result<Self, String> {
        let mut p = Parser::new(s);
        let m = p.matcher()?;
        p.end()?;
        Ok(m)
    }
}

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl fmt::Display for ElementMatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A plain role is written bare when it is a simple word.
        let bare = match &self.role {
            Some(TextMatch::Is(r))
                if !r.is_empty() && r.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
            {
                Some(r)
            }
            _ => None,
        };
        if let Some(role) = bare {
            f.write_str(role)?;
        }
        let fields = [
            ("role", self.role.as_ref().filter(|_| bare.is_none())),
            ("subrole", self.subrole.as_ref()),
            ("title", self.title.as_ref()),
            ("description", self.description.as_ref()),
            ("identifier", self.identifier.as_ref()),
            ("value", self.value.as_ref()),
            ("label", self.label.as_ref()),
        ];
        let attrs: Vec<String> = fields
            .iter()
            .filter_map(|(name, m)| match m {
                Some(TextMatch::Is(s)) => Some(format!("{name}={}", quote(s))),
                Some(TextMatch::Contains(s)) => Some(format!("{name}~={}", quote(s))),
                None => None,
            })
            .collect();
        if !attrs.is_empty() || bare.is_none() {
            write!(f, "[{}]", attrs.join(", "))?;
        }
        Ok(())
    }
}

/// What a screen check compares against.
#[derive(Debug, Clone)]
pub enum Reference {
    /// The frame at the same position in the baseline trajectory passed to
    /// [`Assertions::evaluate`].
    Baseline,
    /// An explicit frame.
    Frame(Frame),
}

impl PartialEq for Reference {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Reference::Baseline, Reference::Baseline) => true,
            (Reference::Frame(a), Reference::Frame(b)) => {
                (a.width, a.height, a.format, a.bounds) == (b.width, b.height, b.format, b.bounds)
                    && (0..a.height).all(|y| a.row(y) == b.row(y))
            }
            _ => false,
        }
    }
}

/// One thing to verify.
#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    /// At least one element matches.
    Exists(ElementMatcher),
    /// No element matches.
    Absent(ElementMatcher),
    /// Exactly `n` elements match.
    Count(ElementMatcher, usize),
    /// The screen (or `region` of it, in global points) differs from `reference` by at most
    /// `tolerance`: the mean absolute RGB difference as a fraction of full scale.
    Screen { region: Option<Rect>, reference: Reference, tolerance: f64 },
    /// Recorded text recognition found a region containing this string.
    Text(String),
    /// No failed call and no error event up to this position.
    NoErrors,
}

impl fmt::Display for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Check::Exists(m) => write!(f, "exists {m}"),
            Check::Absent(m) => write!(f, "absent {m}"),
            Check::Count(m, n) => write!(f, "count {m} == {n}"),
            Check::Screen { region, reference, tolerance } => {
                match region {
                    Some(r) => write!(f, "region {},{},{},{}", r.x, r.y, r.width, r.height)?,
                    None => f.write_str("screen")?,
                }
                let reference = match reference {
                    Reference::Baseline => "baseline",
                    Reference::Frame(_) => "<frame>",
                };
                write!(f, " matches {reference} within {tolerance}")
            }
            Check::Text(s) => write!(f, "text {}", quote(s)),
            Check::NoErrors => f.write_str("no errors"),
        }
    }
}

/// A [`Check`] at a position.
#[derive(Debug, Clone, PartialEq)]
pub struct Assertion {
    pub at: At,
    pub check: Check,
}

impl fmt::Display for Assertion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.at, self.check)
    }
}

/// How an assertion came out.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Pass,
    /// The check looked and the answer was no.
    Fail(String),
    /// The check could not look: no such step, nothing observed there, a frame that did not
    /// decode. Counts as a failure.
    Inconclusive(String),
}

impl Verdict {
    /// Whether the assertion held.
    pub fn is_pass(&self) -> bool {
        matches!(self, Verdict::Pass)
    }
}

/// One assertion and its outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckResult {
    pub assertion: Assertion,
    pub verdict: Verdict,
}

/// The outcome of [`Assertions::evaluate`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CheckReport {
    pub results: Vec<CheckResult>,
}

impl CheckReport {
    /// Every assertion passed.
    pub fn is_ok(&self) -> bool {
        self.results.iter().all(|r| r.verdict.is_pass())
    }

    /// The assertions that did not pass.
    pub fn failures(&self) -> impl Iterator<Item = &CheckResult> {
        self.results.iter().filter(|r| !r.verdict.is_pass())
    }

    /// Panic with the readable report unless every assertion passed.
    #[track_caller]
    pub fn assert_ok(&self) {
        assert!(self.is_ok(), "trajectory checks failed:\n{self}");
    }
}

impl fmt::Display for CheckReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for r in &self.results {
            match &r.verdict {
                Verdict::Pass => writeln!(f, "ok    {}", r.assertion)?,
                Verdict::Fail(why) => writeln!(f, "FAIL  {} — {why}", r.assertion)?,
                Verdict::Inconclusive(why) => writeln!(f, "????  {} — {why}", r.assertion)?,
            }
        }
        let failed = self.failures().count();
        write!(f, "{} of {} checks passed", self.results.len() - failed, self.results.len())
    }
}

/// A parse error with its 1-based line number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

/// A list of assertions, with a builder: position methods (`after_step`, `after_action`,
/// `at_end`) set where the following checks look.
#[derive(Debug, Clone, PartialEq)]
pub struct Assertions {
    pub items: Vec<Assertion>,
    at: At,
}

impl Default for Assertions {
    fn default() -> Self {
        Assertions { items: Vec::new(), at: At::End }
    }
}

impl Assertions {
    /// An empty list; checks added before any position method look at the end.
    pub fn new() -> Self {
        Self::default()
    }

    /// Following checks look after recorder step `step`.
    pub fn after_step(mut self, step: u64) -> Self {
        self.at = At::Step(step);
        self
    }

    /// Following checks look after action `index` (0-based).
    pub fn after_action(mut self, index: usize) -> Self {
        self.at = At::Action(index);
        self
    }

    /// Following checks look after the last action.
    pub fn at_end(mut self) -> Self {
        self.at = At::End;
        self
    }

    /// Add any check at the current position.
    pub fn check(mut self, check: Check) -> Self {
        self.items.push(Assertion { at: self.at, check });
        self
    }

    /// An element matching `m` exists.
    pub fn exists(self, m: ElementMatcher) -> Self {
        self.check(Check::Exists(m))
    }

    /// No element matches `m`.
    pub fn absent(self, m: ElementMatcher) -> Self {
        self.check(Check::Absent(m))
    }

    /// Exactly `n` elements match `m`.
    pub fn count(self, m: ElementMatcher, n: usize) -> Self {
        self.check(Check::Count(m, n))
    }

    /// `region` (global points) matches the baseline trajectory within `tolerance`.
    pub fn region_matches_baseline(self, region: Rect, tolerance: f64) -> Self {
        self.check(Check::Screen { region: Some(region), reference: Reference::Baseline, tolerance })
    }

    /// The whole screen matches the baseline trajectory within `tolerance`.
    pub fn screen_matches_baseline(self, tolerance: f64) -> Self {
        self.check(Check::Screen { region: None, reference: Reference::Baseline, tolerance })
    }

    /// `region` (or the whole screen) matches an explicit frame within `tolerance`.
    pub fn screen_matches(self, region: Option<Rect>, frame: Frame, tolerance: f64) -> Self {
        self.check(Check::Screen { region, reference: Reference::Frame(frame), tolerance })
    }

    /// Recorded text recognition found `text`.
    pub fn text(self, text: impl Into<String>) -> Self {
        self.check(Check::Text(text.into()))
    }

    /// Nothing failed up to the current position.
    pub fn no_errors(self) -> Self {
        self.check(Check::NoErrors)
    }

    /// Parse the line-oriented form described in the [module docs](self). Blank lines and
    /// lines starting with `#` are skipped.
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        let mut out = Assertions::new();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let a = Parser::new(line).assertion().map_err(|message| ParseError { line: i + 1, message })?;
            out.at = a.at;
            out.items.push(a);
        }
        Ok(out)
    }

    /// Evaluate every assertion against `traj`. `baseline` is the reference recording for
    /// `matches baseline` checks (they are inconclusive without one).
    pub fn evaluate(&self, traj: &Trajectory, baseline: Option<&Trajectory>) -> CheckReport {
        let results = self
            .items
            .iter()
            .map(|a| CheckResult { assertion: a.clone(), verdict: evaluate(a, traj, baseline) })
            .collect();
        CheckReport { results }
    }
}

impl fmt::Display for Assertions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.items.iter().try_for_each(|a| writeln!(f, "{a}"))
    }
}

// ---------------------------------------------------------------- evaluation

fn is_action(e: &Event) -> bool {
    e.as_call().is_some_and(|c| c.call.is_action())
}

/// The events that describe the state after `at`: `(first, end)` indices into `events`, where
/// `first..end` runs up to (not including) the next action. `Err` when the position does not
/// exist in the recording.
fn window(t: &Trajectory, at: At) -> Result<(usize, usize), String> {
    let ev = &t.events;
    let first = match at {
        At::End => ev.iter().rposition(is_action).map_or(0, |i| i + 1),
        At::Action(n) => {
            let i = ev
                .iter()
                .enumerate()
                .filter(|(_, e)| is_action(e))
                .nth(n)
                .map(|(i, _)| i)
                .ok_or_else(|| format!("the recording has no action {n}"))?;
            i + 1
        }
        At::Step(n) => {
            let begin = ev
                .iter()
                .position(|e| matches!(e.kind, EventKind::StepBegin { step, .. } if step == n))
                .ok_or_else(|| format!("the recording has no step {n}"))?;
            let ended = ev[begin..]
                .iter()
                .position(|e| matches!(e.kind, EventKind::StepEnd { step, .. } if step == n));
            match ended {
                Some(k) => begin + k + 1,
                // Never ended: it ran until the next step began, or to the end.
                None => ev[begin + 1..]
                    .iter()
                    .position(|e| matches!(e.kind, EventKind::StepBegin { .. }))
                    .map_or(ev.len(), |k| begin + 1 + k),
            }
        }
    };
    let end = ev[first..].iter().position(is_action).map_or(ev.len(), |k| first + k);
    Ok((first, end))
}

fn tree_at(t: &Trajectory, w: (usize, usize)) -> Option<&TreeRef> {
    t.events[w.0..w.1].iter().find_map(|e| match e.as_call().map(|c| &c.result) {
        Some(Outcome::Ok(Ret::Tree(r))) if r.stored => Some(r),
        _ => None,
    })
}

fn frame_at(t: &Trajectory, w: (usize, usize)) -> Option<&FrameRef> {
    t.events[w.0..w.1].iter().find_map(|e| match &e.kind {
        EventKind::Frame(f) if f.frame.stored => Some(&f.frame),
        EventKind::Call(c) => match &c.result {
            Outcome::Ok(Ret::Frame(f)) if f.stored => Some(f),
            _ => None,
        },
        _ => None,
    })
}

fn element_verdict(check: &Check, root: &Element) -> Verdict {
    match check {
        Check::Exists(m) if m.count_in(root) == 0 => Verdict::Fail("no element matches".into()),
        Check::Absent(m) => match m.count_in(root) {
            0 => Verdict::Pass,
            n => Verdict::Fail(format!("{n} matching element(s) present")),
        },
        Check::Count(m, want) => match m.count_in(root) {
            n if n == *want => Verdict::Pass,
            n => Verdict::Fail(format!("found {n}")),
        },
        _ => Verdict::Pass,
    }
}

fn screen_verdict(actual: &Frame, reference: &Frame, region: Option<Rect>, tolerance: f64) -> Verdict {
    match region_difference(actual, reference, region) {
        Ok(d) if d <= tolerance => Verdict::Pass,
        Ok(d) => Verdict::Fail(format!("difference {d:.4} exceeds {tolerance}")),
        Err(why) => Verdict::Inconclusive(why),
    }
}

/// Mean absolute RGB difference (0..1) between the same rectangle of two frames, sampled on a
/// grid of at most 128x128 points so frames of different scale compare sensibly. `region` is in
/// global points; `None` compares each frame's full bounds.
pub fn region_difference(a: &Frame, b: &Frame, region: Option<Rect>) -> Result<f64, String> {
    // The pixel rectangle `region` covers in a frame, clipped; None when it misses the frame.
    let span = |f: &Frame| -> Option<(f64, f64, f64, f64)> {
        if f.width == 0 || f.height == 0 {
            return None;
        }
        let r = match region {
            Some(r) => r.intersection(&f.bounds)?,
            None => f.bounds,
        };
        let (x0, y0) = f.point_to_pixel(r.origin());
        let (x1, y1) = f.point_to_pixel(cu_core::Point::new(r.right(), r.bottom()));
        let (x0, y0) = (x0.clamp(0.0, f64::from(f.width)), y0.clamp(0.0, f64::from(f.height)));
        let (x1, y1) = (x1.clamp(0.0, f64::from(f.width)), y1.clamp(0.0, f64::from(f.height)));
        (x1 - x0 >= 1.0 && y1 - y0 >= 1.0).then_some((x0, y0, x1 - x0, y1 - y0))
    };
    if let Some(r) = region {
        if ![r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()) {
            return Err("the region is not finite".into());
        }
        if !(r.width > 0.0 && r.height > 0.0) {
            return Err("the region is empty".into());
        }
    }
    let (Some(sa), Some(sb)) = (span(a), span(b)) else {
        return Err("the region does not overlap the frame".into());
    };
    let nx = (sa.2.min(sb.2) as u32).clamp(1, 128);
    let ny = (sa.3.min(sb.3) as u32).clamp(1, 128);
    let sample = |f: &Frame, s: (f64, f64, f64, f64), i: u32, j: u32| {
        let x = s.0 + (f64::from(i) + 0.5) / f64::from(nx) * s.2;
        let y = s.1 + (f64::from(j) + 0.5) / f64::from(ny) * s.3;
        f.rgba((x as u32).min(f.width - 1), (y as u32).min(f.height - 1))
    };
    let mut total = 0u64;
    for j in 0..ny {
        for i in 0..nx {
            let (pa, pb) = (sample(a, sa, i, j), sample(b, sb, i, j));
            total += (0..3).map(|k| u64::from(pa[k].abs_diff(pb[k]))).sum::<u64>();
        }
    }
    Ok(total as f64 / (f64::from(nx) * f64::from(ny) * 3.0 * 255.0))
}

fn evaluate(a: &Assertion, t: &Trajectory, baseline: Option<&Trajectory>) -> Verdict {
    let w = match window(t, a.at) {
        Ok(w) => w,
        Err(why) => return Verdict::Inconclusive(why),
    };
    match &a.check {
        Check::Exists(_) | Check::Absent(_) | Check::Count(..) => {
            let Some(r) = tree_at(t, w) else {
                return Verdict::Inconclusive("no accessibility tree was recorded there".into());
            };
            match t.tree(r) {
                Ok(tree) => element_verdict(&a.check, &tree.root),
                Err(e) => Verdict::Inconclusive(format!("the recorded tree could not be loaded: {e}")),
            }
        }
        Check::Screen { region, reference, tolerance } => {
            let load = |t: &Trajectory, w: (usize, usize), what: &str| -> Result<Frame, Verdict> {
                let r = frame_at(t, w)
                    .ok_or_else(|| Verdict::Inconclusive(format!("no frame was recorded there in {what}")))?;
                t.frame(r)
                    .map_err(|e| Verdict::Inconclusive(format!("{what} frame could not be decoded: {e}")))
            };
            let actual = match load(t, w, "the recording") {
                Ok(f) => f,
                Err(v) => return v,
            };
            let reference = match reference {
                Reference::Frame(f) => f.clone(),
                Reference::Baseline => {
                    let Some(base) = baseline else {
                        return Verdict::Inconclusive("no baseline trajectory was given".into());
                    };
                    let bw = match window(base, a.at) {
                        Ok(w) => w,
                        Err(why) => return Verdict::Inconclusive(format!("baseline: {why}")),
                    };
                    match load(base, bw, "the baseline") {
                        Ok(f) => f,
                        Err(v) => return v,
                    }
                }
            };
            screen_verdict(&actual, &reference, *region, *tolerance)
        }
        Check::Text(want) => {
            let mut looked = false;
            for e in &t.events[w.0..w.1] {
                if let Some(Outcome::Ok(Ret::Text(regions))) = e.as_call().map(|c| &c.result) {
                    looked = true;
                    if regions.iter().any(|r| r.text.contains(want.as_str())) {
                        return Verdict::Pass;
                    }
                }
            }
            if looked {
                Verdict::Fail("no recognized text contains it".into())
            } else {
                Verdict::Inconclusive("no text recognition was recorded there".into())
            }
        }
        Check::NoErrors => {
            for e in &t.events[..w.1] {
                match &e.kind {
                    EventKind::Call(c) => {
                        if let Outcome::Err(err) = &c.result {
                            return Verdict::Fail(format!(
                                "{} failed at seq {}: {} {}",
                                c.call.op(),
                                e.seq,
                                err.code,
                                err.message
                            ));
                        }
                    }
                    EventKind::Error { source, error } => {
                        return Verdict::Fail(format!(
                            "{source} at seq {}: {} {}",
                            e.seq, error.code, error.message
                        ));
                    }
                    _ => {}
                }
            }
            Verdict::Pass
        }
    }
}

impl Check {
    /// Evaluate against a live backend right now (for use between the steps of a live replay).
    /// `baseline` is the frame `matches baseline` compares with. `Text` runs text recognition
    /// on a fresh screenshot; `NoErrors` has no live meaning and is inconclusive.
    pub fn eval_live(&self, backend: &Backend, baseline: Option<&Frame>) -> Verdict {
        match self {
            Check::Exists(_) | Check::Absent(_) | Check::Count(..) => {
                match backend.accessibility.tree(&TreeOptions::default()) {
                    Ok(tree) => element_verdict(self, &tree.root),
                    Err(e) => Verdict::Inconclusive(format!("could not read the accessibility tree: {e}")),
                }
            }
            Check::Screen { region, reference, tolerance } => {
                let reference = match (reference, baseline) {
                    (Reference::Frame(f), _) => f,
                    (Reference::Baseline, Some(f)) => f,
                    (Reference::Baseline, None) => {
                        return Verdict::Inconclusive("no baseline frame was given".into())
                    }
                };
                match backend.screenshot() {
                    Ok(actual) => screen_verdict(&actual, reference, *region, *tolerance),
                    Err(e) => Verdict::Inconclusive(format!("could not capture the screen: {e}")),
                }
            }
            Check::Text(want) => match backend.screenshot().and_then(|f| backend.recognize_text(&f)) {
                Ok(regions) if regions.iter().any(|r| r.text.contains(want.as_str())) => Verdict::Pass,
                Ok(_) => Verdict::Fail("no recognized text contains it".into()),
                Err(e) => Verdict::Inconclusive(format!("could not recognize text: {e}")),
            },
            Check::NoErrors => Verdict::Inconclusive("`no errors` applies to recordings".into()),
        }
    }
}

/// Whether a recorded call is one a [`Check`] can look through (trees, frames, recognized text).
pub fn is_checkable_observation(call: &Call) -> bool {
    matches!(call, Call::Tree { .. } | Call::Capture { .. } | Call::Recognize { .. })
}

// ---------------------------------------------------------------- parsing

struct Parser<'a> {
    rest: &'a str,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Parser { rest: s }
    }

    fn ws(&mut self) {
        self.rest = self.rest.trim_start();
    }

    /// Consume `word` if it is next (as a whole word when it ends in a letter).
    fn eat(&mut self, word: &str) -> bool {
        self.ws();
        let Some(after) = self.rest.strip_prefix(word) else { return false };
        let wordy = word.chars().last().is_some_and(char::is_alphanumeric);
        if wordy && after.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_') {
            return false;
        }
        self.rest = after;
        true
    }

    fn expect(&mut self, word: &str) -> Result<(), String> {
        if self.eat(word) {
            Ok(())
        } else {
            Err(format!("expected `{word}` before {}", self.near()))
        }
    }

    fn near(&self) -> String {
        let s: String = self.rest.trim_start().chars().take(24).collect();
        if s.is_empty() {
            "the end of the line".into()
        } else {
            format!("`{s}`")
        }
    }

    fn end(&mut self) -> Result<(), String> {
        self.ws();
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(format!("unexpected {}", self.near()))
        }
    }

    /// A run of characters accepted by `ok`.
    fn take(&mut self, ok: impl Fn(char) -> bool) -> &'a str {
        self.ws();
        let n = self.rest.find(|c| !ok(c)).unwrap_or(self.rest.len());
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        head
    }

    fn integer<T: std::str::FromStr>(&mut self) -> Result<T, String> {
        let digits = self.take(|c| c.is_ascii_digit());
        digits.parse().map_err(|_| format!("expected a whole number before {}", self.near()))
    }

    fn number(&mut self) -> Result<f64, String> {
        let s = self.take(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'));
        match s.parse::<f64>() {
            Ok(v) if v.is_finite() => Ok(v),
            _ => Err(format!("expected a number before {}", self.near())),
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.ws();
        let mut chars = self.rest.char_indices();
        if chars.next().map(|(_, c)| c) != Some('"') {
            return Err(format!("expected a quoted string before {}", self.near()));
        }
        let mut out = String::new();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    self.rest = &self.rest[i + 1..];
                    return Ok(out);
                }
                '\\' => match chars.next() {
                    Some((_, 'n')) => out.push('\n'),
                    Some((_, 't')) => out.push('\t'),
                    Some((_, c @ ('"' | '\\'))) => out.push(c),
                    _ => return Err("unknown escape in string (use \\\", \\\\, \\n, \\t)".into()),
                },
                c => out.push(c),
            }
        }
        Err("unterminated string".into())
    }

    fn matcher(&mut self) -> Result<ElementMatcher, String> {
        let mut m = ElementMatcher::default();
        let role = self.take(|c| c.is_ascii_alphanumeric() || c == '_');
        if !role.is_empty() {
            m.role = Some(TextMatch::Is(role.to_string()));
        }
        // The bracket must follow the role directly or after spaces.
        if self.eat("[") {
            loop {
                if self.eat("]") {
                    break;
                }
                let key = self.take(|c| c.is_ascii_alphanumeric() || c == '_');
                let contains = if self.eat("~=") {
                    true
                } else if self.eat("=") {
                    false
                } else {
                    return Err(format!("expected `=` or `~=` after attribute `{key}`"));
                };
                let text = self.string()?;
                let value = Some(if contains { TextMatch::Contains(text) } else { TextMatch::Is(text) });
                match key {
                    "role" => m.role = value,
                    "subrole" => m.subrole = value,
                    "title" => m.title = value,
                    "description" | "desc" => m.description = value,
                    "identifier" | "id" => m.identifier = value,
                    "value" => m.value = value,
                    "label" => m.label = value,
                    "" => return Err("expected an attribute name".into()),
                    other => {
                        return Err(format!(
                        "unknown attribute `{other}` (role, subrole, title, description, identifier, value, label)"
                    ))
                    }
                }
                if !self.eat(",") && !self.rest.trim_start().starts_with(']') {
                    return Err(format!("expected `,` or `]` before {}", self.near()));
                }
            }
        } else if role.is_empty() {
            return Err(format!("expected an element matcher before {}", self.near()));
        }
        Ok(m)
    }

    fn at(&mut self) -> Result<At, String> {
        if self.eat("at") {
            self.expect("end")?;
            Ok(At::End)
        } else if self.eat("after") {
            if self.eat("step") {
                Ok(At::Step(self.integer()?))
            } else if self.eat("action") {
                Ok(At::Action(self.integer()?))
            } else {
                Err(format!("expected `step` or `action` before {}", self.near()))
            }
        } else {
            Err("expected `after step N`, `after action N`, or `at end`".into())
        }
    }

    fn check(&mut self) -> Result<Check, String> {
        if self.eat("exists") {
            Ok(Check::Exists(self.matcher()?))
        } else if self.eat("absent") {
            Ok(Check::Absent(self.matcher()?))
        } else if self.eat("count") {
            let m = self.matcher()?;
            if !self.eat("==") {
                self.expect("=")?;
            }
            Ok(Check::Count(m, self.integer()?))
        } else if self.eat("no") {
            self.expect("errors")?;
            Ok(Check::NoErrors)
        } else if self.eat("text") {
            Ok(Check::Text(self.string()?))
        } else if self.eat("region") || self.rest.trim_start().starts_with("screen") {
            let region = if self.eat("screen") {
                None
            } else {
                let x = self.number()?;
                self.expect(",")?;
                let y = self.number()?;
                self.expect(",")?;
                let w = self.number()?;
                self.expect(",")?;
                let h = self.number()?;
                if !(w > 0.0 && h > 0.0) {
                    return Err("the region's width and height must be positive".into());
                }
                Some(Rect::new(x, y, w, h))
            };
            self.expect("matches")?;
            self.expect("baseline")?;
            self.expect("within")?;
            let tolerance = self.number()?;
            if !(0.0..=1.0).contains(&tolerance) {
                return Err("the tolerance must be between 0 and 1".into());
            }
            Ok(Check::Screen { region, reference: Reference::Baseline, tolerance })
        } else {
            Err(format!(
                "unknown check before {} (exists, absent, count, region, screen, text, no errors)",
                self.near()
            ))
        }
    }

    fn assertion(&mut self) -> Result<Assertion, String> {
        let at = self.at()?;
        self.expect(":")?;
        let check = self.check()?;
        self.end()?;
        Ok(Assertion { at, check })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(title: &str) -> Element {
        let mut e = Element::new("AXButton");
        e.title = Some(title.into());
        e
    }

    #[test]
    fn matchers_match() {
        let mut root = Element::new("AXWindow");
        let mut field = Element::new("AXTextField");
        field.identifier = Some("name".into());
        field.value = Some("Sam Smith".into());
        field.description = Some("Full name".into());
        root.children = vec![button("OK"), button("Cancel"), field];
        let count = |m: &str| ElementMatcher::parse(m).unwrap().count_in(&root);
        assert_eq!(count("AXButton"), 2);
        assert_eq!(count(r#"AXButton[title="OK"]"#), 1);
        assert_eq!(count(r#"[title~="a"]"#), 1);
        assert_eq!(count(r#"AXTextField[id="name", value~="Smith"]"#), 1);
        assert_eq!(count(r#"AXTextField [ identifier = "name" , value ~= "Jones" ]"#), 0);
        assert_eq!(count(r#"[label="Full name"]"#), 1);
        assert_eq!(count(r#"[label~="C"]"#), 1);
        assert_eq!(count(r#"[role~="AX"]"#), 4);
        assert_eq!(count("[]"), 4);
        assert_eq!(count(r#"[subrole="x"]"#), 0, "a missing attribute never matches");
        assert_eq!(
            ElementMatcher::parse(r#"AXButton[title="say \"hi\"\\\n"]"#).unwrap(),
            ElementMatcher::role("AXButton").title("say \"hi\"\\\n")
        );
    }

    #[test]
    fn display_round_trips_through_parse() {
        let text = "after step 12: exists AXButton[title=\"OK\"]\n\
                    after action 3: absent AXSheet\n\
                    after action 0: count AXRow[value~=\"a \\\"b\\\"\"] == 3\n\
                    after step 2: region 10,20.5,300,200 matches baseline within 0.02\n\
                    at end: screen matches baseline within 0\n\
                    at end: text \"Saved\"\n\
                    at end: no errors\n\
                    at end: exists [role~=\"Button\", identifier=\"x\"]\n";
        let a = Assertions::parse(text).unwrap();
        assert_eq!(a.items.len(), 8);
        assert_eq!(a.to_string(), text);
        assert_eq!(Assertions::parse(&a.to_string()).unwrap(), a);
        assert_eq!(a.items[0].at, At::Step(12));
        assert_eq!(
            a.items[2].check,
            Check::Count(ElementMatcher::role("AXRow").value_contains("a \"b\""), 3)
        );
    }

    #[test]
    fn parse_errors_name_the_line_and_the_problem() {
        let err = |s: &str| Assertions::parse(s).unwrap_err();
        let e = err("# fine\n\nat end: no errors\nafter step x: exists AXButton");
        assert_eq!(e.line, 4);
        assert!(e.message.contains("whole number"), "{e}");
        for (bad, hint) in [
            ("exists AXButton", "after step N"),
            ("after step 1 exists AXButton", "`:`"),
            ("after step 1: explode", "unknown check"),
            ("after step 1: exists", "element matcher"),
            ("after step 1: exists AXButton[title]", "`=` or `~=`"),
            ("after step 1: exists AXButton[colour=\"red\"]", "unknown attribute"),
            ("after step 1: exists AXButton[title=\"x]", "unterminated"),
            ("after step 1: exists AXButton[title=\"x\"", "`,` or `]`"),
            ("after step 1: exists AXButton extra", "unexpected"),
            ("after step 1: count AXButton 3", "`=`"),
            ("after step 1: region 1,2,3 matches baseline within 0.1", "`,`"),
            ("after step 1: region 1,2,0,4 matches baseline within 0.1", "positive"),
            ("after step 1: region 1,2,3,4 matches baseline within 7", "between 0 and 1"),
            ("after step 1: region 1,2,3,4 matches golden within 0.1", "`baseline`"),
            ("after step 1: text Saved", "quoted string"),
            ("after step 99999999999999999999999: no errors", "whole number"),
            ("at end: no", "`errors`"),
            ("after action -1: no errors", "whole number"),
        ] {
            let e = err(bad);
            assert!(e.message.contains(hint), "{bad:?} gave {e}");
        }
    }

    #[test]
    fn garbage_never_panics_the_parser() {
        // Deterministic mutations of valid lines plus raw noise.
        let seeds = [
            "after step 12: exists AXButton[title=\"OK\", value~=\"é\\\"\"]",
            "after action 3: count AXRow == 3",
            "at end: region 10,20,300,200 matches baseline within 0.02",
            "at end: text \"Saved ✓\"",
        ];
        let mut s = 0x1234_5678_9abc_def0u64;
        let mut next = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let alphabet: Vec<char> = "\"\\[]=~,:#é✓ \n\t0123456789.-eaAX".chars().collect();
        for round in 0..4000 {
            let mut chars: Vec<char> = seeds[round % seeds.len()].chars().collect();
            for _ in 0..1 + next() % 4 {
                let i = (next() as usize) % (chars.len() + 1);
                match next() % 4 {
                    0 if i < chars.len() => {
                        chars.remove(i);
                    }
                    1 => chars.insert(i, alphabet[(next() as usize) % alphabet.len()]),
                    2 => chars.truncate(i),
                    _ => {
                        let j = (next() as usize) % (chars.len() + 1);
                        let (a, b) = (i.min(j), i.max(j));
                        let piece: Vec<char> = chars[a..b].to_vec();
                        chars.splice(a..a, piece);
                    }
                }
            }
            let line: String = chars.into_iter().collect();
            if let Ok(a) = Assertions::parse(&line) {
                // Whatever parses also prints and parses back to itself.
                assert_eq!(Assertions::parse(&a.to_string()).unwrap().items, a.items, "{line:?}");
            }
        }
    }

    #[test]
    fn region_difference_handles_scale_and_bounds() {
        use cu_core::{mock::MockComputer, PixelFormat};
        let bounds = Rect::new(0.0, 0.0, 100.0, 50.0);
        let a = MockComputer::test_pattern(200, 100, bounds);
        assert_eq!(region_difference(&a, &a, None), Ok(0.0));
        // Same content with one corner painted: only regions covering it differ.
        let mut data = a.data.to_vec();
        for y in 0..20 {
            for x in 0..20 {
                let at = (y * 200 + x) * 4;
                data[at..at + 3].copy_from_slice(&[255, 255, 255]);
            }
        }
        let b = Frame::new(200, 100, 800, PixelFormat::Bgra8, bounds, data);
        assert_eq!(region_difference(&a, &b, Some(Rect::new(50.0, 25.0, 40.0, 20.0))), Ok(0.0));
        assert!(region_difference(&a, &b, Some(Rect::new(0.0, 0.0, 10.0, 10.0))).unwrap() > 0.3);
        assert!(region_difference(&a, &b, None).unwrap() > 0.0);
        // Half-resolution copy of the same screen compares as (nearly) equal.
        let half = MockComputer::test_pattern(100, 50, bounds);
        assert!(region_difference(&a, &half, Some(Rect::new(10.0, 10.0, 60.0, 30.0))).is_ok());
        // Off-screen, empty, and degenerate inputs are errors, not panics.
        assert!(region_difference(&a, &b, Some(Rect::new(500.0, 500.0, 10.0, 10.0))).is_err());
        assert!(region_difference(&a, &b, Some(Rect::new(0.0, 0.0, 0.0, 10.0))).is_err());
        assert!(region_difference(&a, &b, Some(Rect::new(f64::NAN, 0.0, 5.0, 5.0))).is_err());
        let empty = Frame::new(0, 0, 0, PixelFormat::Bgra8, bounds, Vec::new());
        assert!(region_difference(&a, &empty, None).is_err());
        let tiny = region_difference(&a, &b, Some(Rect::new(99.9, 49.9, 5.0, 5.0)));
        assert!(tiny.is_err() || tiny.unwrap() >= 0.0);
    }
}
