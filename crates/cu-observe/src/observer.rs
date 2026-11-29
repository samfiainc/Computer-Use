//! [`Observer`]: observation with memory.
//!
//! An agent loop observes, acts, and observes again. Two things should carry over between those
//! turns and a stateless [`observe`](crate::observe()) cannot provide either:
//!
//! * **Stable numbers.** An element keeps the number it was first given for as long as it stays
//!   on screen, so "click 12" means the same button on turn 7 as on turn 3. Numbers of elements
//!   that disappear are retired, never handed to something else, so a stale reference fails
//!   (`mark(12)` is `None`) instead of clicking the wrong thing. When another application comes
//!   to the front, everything is numbered afresh.
//! * **Deltas.** Each turn is compared with the one before, and [`Observer::render`] sends the
//!   few changed lines instead of the whole screen whenever that is the smaller message.
//!
//! ```
//! use cu_core::mock::MockComputer;
//! use cu_observe::{Format, ObserveOptions, Observer, RenderOptions};
//!
//! let mock = MockComputer::new();
//! let backend = mock.backend();
//! let mut observer = Observer::new(ObserveOptions::default());
//! let first = observer.render(&backend, &RenderOptions::new(Format::Outline));
//! assert!(first.full && first.text.contains(r#"[2] button "OK""#));
//! // Nothing happened: the second turn is one line.
//! let second = observer.render(&backend, &RenderOptions::new(Format::Outline));
//! assert_eq!((second.full, second.text.as_str()), (false, "no changes\n"));
//! ```

use std::time::Instant;

use cu_core::{Backend, Frame};
use serde::{Deserialize, Serialize};

use crate::diff::{match_marks, Delta, DeltaRenderOptions, MatchOptions};
use crate::observe::{complete, gather, Observation, ObserveOptions, Parts, Timings};
use crate::render::RenderOptions;

/// What [`Observer::render`] produced for one turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnText {
    /// A full observation, or the changes since the previous turn.
    pub text: String,
    /// Estimated tokens of `text`.
    pub tokens: usize,
    /// `true` when `text` is a full observation (first turn, a different app, or a delta that
    /// would not have been smaller); `false` when it is a delta.
    pub full: bool,
}

/// Observes repeatedly, keeping mark numbers stable and computing what changed between turns.
/// See the [module docs](self).
#[derive(Debug, Clone)]
pub struct Observer {
    options: ObserveOptions,
    matching: MatchOptions,
    current: Option<Observation>,
    delta: Option<Delta>,
    /// The next number to give a new element; only ever grows until [`Observer::reset`].
    next_index: u32,
    turns: u64,
}

impl Observer {
    pub fn new(options: ObserveOptions) -> Self {
        let next_index = options.marks.first_index;
        Self { options, matching: MatchOptions::default(), current: None, delta: None, next_index, turns: 0 }
    }

    /// The options every turn is observed with.
    pub fn options(&self) -> &ObserveOptions {
        &self.options
    }

    /// Change the options for subsequent turns (numbering continues).
    pub fn set_options(&mut self, options: ObserveOptions) {
        self.options = options;
    }

    /// Change how elements are matched between turns.
    pub fn set_match_options(&mut self, matching: MatchOptions) {
        self.matching = matching;
    }

    /// Observe through `backend`. Marks carry stable numbers; [`Observer::delta`] then says what
    /// changed since the previous turn.
    pub fn observe(&mut self, backend: &Backend) -> &Observation {
        self.observe_with_frame(backend).0
    }

    /// [`Observer::observe`], also returning the captured frame (if one was taken).
    pub fn observe_with_frame(&mut self, backend: &Backend) -> (&Observation, Option<Frame>) {
        let start = Instant::now();
        let mut timings = Timings::default();
        let mut notes = Vec::new();
        let parts = gather(backend, &self.options, &mut timings, &mut notes);
        let (obs, frame) = complete(backend, parts, &self.options, timings, notes, start);
        (self.advance(obs), frame)
    }

    /// Feed a turn from raw parts (no backend calls), as [`Observation::from_parts_ref`] does.
    pub fn observe_parts(&mut self, parts: &Parts) -> &Observation {
        let obs = Observation::from_parts_ref(parts, &self.options);
        self.advance(obs)
    }

    /// Adopt an observation made elsewhere as this turn: renumber it against the previous turn
    /// and compute the delta.
    pub fn advance(&mut self, mut obs: Observation) -> &Observation {
        self.turns += 1;
        match &self.current {
            Some(prev) => {
                self.next_index = self.renumber(prev, &mut obs);
                self.delta = Some(obs.diff_with(prev, &self.matching));
            }
            None => {
                self.delta = None;
                let top = obs.marks.iter().map(|m| m.index.saturating_add(1)).max();
                self.next_index = self.next_index.max(top.unwrap_or(0));
            }
        }
        self.current.insert(obs)
    }

    /// Give every element that was in `prev` its old number and every new one a fresh number.
    /// Returns the next unused number.
    fn renumber(&self, prev: &Observation, obs: &mut Observation) -> u32 {
        // Another application is another screen: nothing on it is "the same element", however
        // alike two rows in the same place may look.
        let same_app = prev.app.as_ref().map(|a| a.pid) == obs.app.as_ref().map(|a| a.pid);
        let pairs = if same_app { match_marks(&prev.marks, &obs.marks, &self.matching) } else { Vec::new() };
        // `match_marks` returns pairs sorted by position in `obs.marks`.
        let mut pairs = pairs.into_iter().peekable();
        let mut next = self.next_index;
        for (n, m) in obs.marks.iter_mut().enumerate() {
            match pairs.next_if(|&(_, pn)| pn == n) {
                Some((p, _)) => m.index = prev.marks[p].index,
                None => {
                    m.index = next;
                    next = next.saturating_add(1);
                }
            }
        }
        if let Some(f) = &mut obs.focused {
            if f.mark.is_some() {
                f.mark = obs.marks.iter().find(|m| m.states.focused).map(|m| m.index);
            }
        }
        next
    }

    /// The latest observation.
    pub fn last(&self) -> Option<&Observation> {
        self.current.as_ref()
    }

    /// What changed between the previous turn and the latest (`None` on the first turn).
    pub fn delta(&self) -> Option<&Delta> {
        self.delta.as_ref()
    }

    /// Number of turns observed since creation or the last [`Observer::reset`].
    pub fn turns(&self) -> u64 {
        self.turns
    }

    /// Forget everything: the next turn is a first turn and numbering starts over. Call this
    /// when the agent's context is cleared, since old numbers then mean nothing to it.
    pub fn reset(&mut self) {
        self.current = None;
        self.delta = None;
        self.next_index = self.options.marks.first_index;
        self.turns = 0;
    }

    /// Observe and render the turn: the full observation on the first turn or when a delta
    /// would not be smaller (see [`Delta::prefer_full`]), otherwise just the delta.
    pub fn render(&mut self, backend: &Backend, options: &RenderOptions) -> TurnText {
        self.observe(backend);
        self.render_last(options)
    }

    /// Render the latest turn as [`Observer::render`] would, without observing again. Empty
    /// before the first turn.
    pub fn render_last(&self, options: &RenderOptions) -> TurnText {
        let Some(obs) = &self.current else {
            return TurnText { text: String::new(), tokens: 0, full: true };
        };
        let full = obs.render(options);
        if let Some(delta) = &self.delta {
            let text = delta.render(&DeltaRenderOptions::default());
            let tokens = options.estimator.estimate(&text);
            // An app switch changes everything the agent thought it knew.
            let switched = delta.context.iter().any(|c| c.starts_with("app:"));
            if !switched && !delta.prefer_full(tokens, full.tokens, obs.marks.len()) {
                return TurnText { text, tokens, full: false };
            }
        }
        TurnText { text: full.text, tokens: full.tokens, full: true }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use crate::render::Format;
    use cu_core::mock::MockComputer;
    use cu_core::{Element, Rect};

    fn button(title: &str, y: f64) -> Element {
        let mut e = Element::new("AXButton");
        e.title = Some(title.into());
        e.frame = Some(Rect::new(20.0, y, 80.0, 24.0));
        e.actions = vec!["AXPress".into()];
        e
    }

    fn tree(titles: &[&str]) -> cu_core::Tree {
        let mut window = Element::new("AXWindow");
        window.title = Some("W".into());
        window.frame = Some(Rect::new(0.0, 0.0, 400.0, 400.0));
        window.children =
            titles.iter().enumerate().map(|(i, t)| button(t, 20.0 + 100.0 * i as f64)).collect();
        cu_core::Tree { pid: 1, app_name: "App".into(), root: window, truncated: false }
    }

    fn numbers(obs: &Observation) -> Vec<(u32, String)> {
        obs.marks.iter().map(|m| (m.index, m.label.clone().unwrap_or_default())).collect()
    }

    fn pair(i: u32, s: &str) -> (u32, String) {
        (i, s.to_owned())
    }

    #[test]
    fn numbers_are_stable_and_never_reused() {
        let mock = MockComputer::new();
        let backend = mock.backend();
        let mut observer = Observer::new(ObserveOptions { ocr: crate::OcrMode::Off, ..Default::default() });
        mock.set_tree(tree(&["Alpha", "Beta", "Gamma"]));
        assert_eq!(
            numbers(observer.observe(&backend)),
            [pair(1, "Alpha"), pair(2, "Beta"), pair(3, "Gamma")]
        );
        assert!(observer.delta().is_none());

        // A new element appears first in reading order; the others keep their numbers.
        let mut t = tree(&["Alpha", "Beta", "Gamma"]);
        t.root.children.insert(0, button("New", 0.0));
        t.root.children[1].frame = Some(Rect::new(20.0, 30.0, 80.0, 24.0));
        mock.set_tree(t);
        assert_eq!(
            numbers(observer.observe(&backend)),
            [pair(4, "New"), pair(1, "Alpha"), pair(2, "Beta"), pair(3, "Gamma")]
        );
        let delta = observer.delta().unwrap();
        assert_eq!(delta.appeared.len(), 1);
        assert!(delta.renumbered.is_empty());
        assert_eq!(observer.last().unwrap().mark(4).unwrap().label.as_deref(), Some("New"));

        // "Beta" goes away and something else arrives: 2 is retired, not recycled.
        let mut t = tree(&["Alpha", "Gamma"]);
        t.root.children[1].frame = Some(Rect::new(20.0, 220.0, 80.0, 24.0));
        t.root.children.push(button("Delta", 320.0));
        mock.set_tree(t);
        assert_eq!(
            numbers(observer.observe(&backend)),
            [pair(1, "Alpha"), pair(3, "Gamma"), pair(5, "Delta")]
        );
        assert!(observer.last().unwrap().mark(2).is_none());
        // Even after the highest number has gone, new elements do not take it.
        mock.set_tree(tree(&["Alpha"]));
        observer.observe(&backend);
        mock.set_tree(tree(&["Alpha", "Omega"]));
        assert_eq!(numbers(observer.observe(&backend)), [pair(1, "Alpha"), pair(6, "Omega")]);
        assert_eq!(observer.turns(), 5);

        observer.reset();
        assert_eq!(numbers(observer.observe(&backend)), [pair(1, "Alpha"), pair(2, "Omega")]);
    }

    #[test]
    fn renders_deltas_when_they_are_smaller() {
        let s = fixtures::settings();
        let mock = s.mock();
        let backend = mock.backend();
        let mut observer = Observer::new(s.options(crate::Profile::Balanced));
        let options = RenderOptions::new(Format::Outline);
        let first = observer.render(&backend, &options);
        assert!(first.full);
        let again = observer.render(&backend, &options);
        assert_eq!((again.full, again.text.as_str()), (false, "no changes\n"));

        // Flip the switch: one changed line, numbers untouched.
        let mut tree = s.tree.clone();
        fn flip(e: &mut Element) {
            if e.subrole.as_deref() == Some("AXSwitch") {
                e.value = Some("0".into());
            }
            e.children.iter_mut().for_each(flip);
        }
        flip(&mut tree.root);
        mock.set_tree(tree);
        let turn = observer.render(&backend, &options);
        assert!(!turn.full);
        assert_eq!(turn.text, "~ [46] switch \"Allow wallpaper tinting in windows\": checked → unchecked\n");
        assert!(turn.tokens * 20 < first.tokens);

        // A different app: a delta would be noise, so the turn is a full observation.
        fixtures::finder().install(&mock);
        let turn = observer.render(&backend, &options);
        assert!(turn.full && turn.text.starts_with("app: Finder\n"), "{}", turn.text);
        // Its marks are all new, numbered after everything seen so far.
        assert!(observer.last().unwrap().marks.iter().all(|m| m.index > 52));
    }

    #[test]
    fn focus_summary_follows_the_stable_number() {
        let mock = MockComputer::new();
        let backend = mock.backend();
        let mut observer = Observer::new(ObserveOptions { ocr: crate::OcrMode::Off, ..Default::default() });
        let mut t = tree(&["Alpha", "Beta"]);
        t.root.children[1].focused = true;
        mock.set_tree(t.clone());
        observer.observe(&backend);
        t.root.children.insert(0, button("New", 0.0));
        t.root.children[1].frame = Some(Rect::new(20.0, 30.0, 80.0, 24.0));
        mock.set_tree(t);
        let obs = observer.observe(&backend);
        assert_eq!(obs.focused.as_ref().unwrap().mark, Some(2));
        assert_eq!(obs.mark(2).unwrap().label.as_deref(), Some("Beta"));
    }
}
