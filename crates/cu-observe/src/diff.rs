//! Differences between two observations, so follow-up turns can send only what changed.
//!
//! Elements are matched across snapshots by, in order: element id (same kind), developer
//! identifier (same kind), kind + label + approximate position, kind + approximate frame (label
//! changed), and finally kind + label anywhere (moved) when that is unambiguous. The result is a
//! [`Delta`] — appeared, disappeared, changed (label / value / state / moved), focus movement and
//! text that appeared or vanished — which renders as a few short lines:
//!
//! ```text
//! focus: [3] textfield "Name" → [7] button "OK"
//! + [12] button "Delete"
//! - [5] button "Cancel"
//! ~ [4] textfield "Name": value "" → "Sam"
//! + text "Saved"
//! ```
//!
//! [`stabilize`] goes further and keeps each surviving element's index from the previous
//! snapshot, so an agent's references stay valid across turns.

use std::fmt::Write as _;

use cu_core::{Element, Rect};
use serde::{Deserialize, Serialize};

use crate::hash::FxMap as HashMap;
use crate::marks::{Mark, States};
use crate::prune::truncate_in_place;
use crate::role::Kind;

/// Matching tolerances.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MatchOptions {
    /// Centres within this distance (points) count as the same place.
    pub position_tolerance: f64,
    /// Moves smaller than this are not reported.
    pub move_threshold: f64,
}

impl Default for MatchOptions {
    fn default() -> Self {
        Self { position_tolerance: 24.0, move_threshold: 8.0 }
    }
}

/// Pairs `(prev_position, next_position)` of marks that are the same element.
pub fn match_marks(prev: &[Mark], next: &[Mark], options: &MatchOptions) -> Vec<(usize, usize)> {
    let mut prev_used = vec![false; prev.len()];
    let mut next_used = vec![false; next.len()];
    let mut pairs = Vec::new();
    fn link(p: usize, n: usize, pu: &mut [bool], nu: &mut [bool], pairs: &mut Vec<(usize, usize)>) {
        pu[p] = true;
        nu[n] = true;
        pairs.push((p, n));
    }

    // 1. Element id; 2. developer identifier.
    for key in [0u8, 1] {
        let mut index: HashMap<(&str, Kind), usize> = HashMap::default();
        for (i, m) in prev.iter().enumerate() {
            let k = if key == 0 { m.id.as_ref().map(|id| id.as_str()) } else { m.identifier.as_deref() };
            if let (Some(k), false) = (k.filter(|k| !k.is_empty()), prev_used[i]) {
                index.entry((k, m.kind)).or_insert(i);
            }
        }
        for (j, m) in next.iter().enumerate() {
            if next_used[j] {
                continue;
            }
            let k = if key == 0 { m.id.as_ref().map(|id| id.as_str()) } else { m.identifier.as_deref() };
            if let Some(&i) = k.and_then(|k| index.get(&(k, m.kind))) {
                if !prev_used[i] {
                    link(i, j, &mut prev_used, &mut next_used, &mut pairs);
                }
            }
        }
    }

    let center = |m: &Mark| m.frame.map(|f| f.center());
    let near = |a: &Mark, b: &Mark| match (center(a), center(b)) {
        (Some(x), Some(y)) => x.distance(y) <= options.position_tolerance,
        (None, None) => true,
        _ => false,
    };
    let same_size = |a: &Mark, b: &Mark| match (a.frame, b.frame) {
        (Some(x), Some(y)) => {
            (x.width - y.width).abs() <= options.position_tolerance
                && (x.height - y.height).abs() <= options.position_tolerance
        }
        _ => false,
    };

    // 3. Kind + label + nearby; 4. kind + same place and size (label changed).
    for pass in 0..2 {
        let mut by_key: HashMap<(Kind, Option<&str>), Vec<usize>> = HashMap::default();
        for (i, m) in prev.iter().enumerate().filter(|(i, _)| !prev_used[*i]) {
            let label = if pass == 0 { m.label.as_deref() } else { None };
            by_key.entry((m.kind, label)).or_default().push(i);
        }
        for (j, m) in next.iter().enumerate() {
            if next_used[j] {
                continue;
            }
            let label = if pass == 0 { m.label.as_deref() } else { None };
            let Some(cands) = by_key.get(&(m.kind, label)) else { continue };
            let best = cands
                .iter()
                .copied()
                .filter(|&i| !prev_used[i] && near(&prev[i], m) && (pass == 0 || same_size(&prev[i], m)))
                .min_by(|&a, &b| {
                    let d = |i: usize| match (center(&prev[i]), center(m)) {
                        (Some(x), Some(y)) => x.distance(y),
                        _ => 0.0,
                    };
                    d(a).total_cmp(&d(b))
                });
            if let Some(i) = best {
                link(i, j, &mut prev_used, &mut next_used, &mut pairs);
            }
        }
    }

    // 5. Kind + label anywhere, when unique on both sides.
    let mut prev_by: HashMap<(Kind, &str), Vec<usize>> = HashMap::default();
    for (i, m) in prev.iter().enumerate().filter(|(i, _)| !prev_used[*i]) {
        if let Some(l) = m.label.as_deref() {
            prev_by.entry((m.kind, l)).or_default().push(i);
        }
    }
    let mut next_by: HashMap<(Kind, &str), Vec<usize>> = HashMap::default();
    for (j, m) in next.iter().enumerate().filter(|(j, _)| !next_used[*j]) {
        if let Some(l) = m.label.as_deref() {
            next_by.entry((m.kind, l)).or_default().push(j);
        }
    }
    for (key, ns) in &next_by {
        if let (Some(ps), [j]) = (prev_by.get(key), ns.as_slice()) {
            if let [i] = ps.as_slice() {
                link(*i, *j, &mut prev_used, &mut next_used, &mut pairs);
            }
        }
    }
    pairs.sort_by_key(|&(_, n)| n);
    pairs
}

/// A mark whose content changed between snapshots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub before: Mark,
    pub after: Mark,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub label: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub value: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub states: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub moved: bool,
}

/// What changed between two observations.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Delta {
    /// Context lines (app or window switches), filled in by [`crate::Observation::diff`].
    pub context: Vec<String>,
    /// Focus moved: (previous, current) descriptions.
    pub focus: Option<(Option<String>, Option<String>)>,
    /// New marks, with their new indices.
    pub appeared: Vec<Mark>,
    /// Marks that are gone, with their old indices.
    pub disappeared: Vec<Mark>,
    pub changed: Vec<Change>,
    /// Surviving elements whose index changed: (old, new).
    pub renumbered: Vec<(u32, u32)>,
    pub text_appeared: Vec<String>,
    pub text_disappeared: Vec<String>,
    /// Marks present and identical in both.
    pub unchanged: usize,
}

/// Delta rendering limits.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DeltaRenderOptions {
    /// Cap per section (appeared / disappeared / changed / text).
    pub max_per_section: usize,
    pub max_label: usize,
    pub max_value: usize,
    /// Include the `renumbered:` line.
    pub show_renumbering: bool,
}

impl Default for DeltaRenderOptions {
    fn default() -> Self {
        Self { max_per_section: 20, max_label: 60, max_value: 40, show_renumbering: true }
    }
}

/// Compare two mark lists (and optionally the text of the pruned trees they came from).
pub fn diff_marks(
    prev: &[Mark],
    next: &[Mark],
    prev_tree: Option<&Element>,
    next_tree: Option<&Element>,
    options: &MatchOptions,
) -> Delta {
    let pairs = match_marks(prev, next, options);
    let mut prev_matched = vec![false; prev.len()];
    let mut next_matched = vec![false; next.len()];
    let mut delta = Delta::default();
    for &(p, n) in &pairs {
        prev_matched[p] = true;
        next_matched[n] = true;
        let (a, b) = (&prev[p], &next[n]);
        let moved = match (a.frame, b.frame) {
            (Some(x), Some(y)) => x.center().distance(y.center()) > options.move_threshold,
            _ => false,
        };
        // Focus is reported once, on its own line.
        let unfocused = |s: States| States { focused: false, ..s };
        let change = Change {
            label: a.label != b.label,
            value: a.value != b.value,
            states: unfocused(a.states) != unfocused(b.states),
            moved,
            before: a.clone(),
            after: b.clone(),
        };
        if change.label || change.value || change.states || change.moved {
            delta.changed.push(change);
        } else {
            delta.unchanged += 1;
        }
        if a.index != b.index {
            delta.renumbered.push((a.index, b.index));
        }
    }
    delta.appeared = next.iter().zip(&next_matched).filter(|(_, m)| !**m).map(|(m, _)| m.clone()).collect();
    delta.disappeared =
        prev.iter().zip(&prev_matched).filter(|(_, m)| !**m).map(|(m, _)| m.clone()).collect();

    let focused = |marks: &[Mark]| {
        marks.iter().find(|m| m.states.focused).map(|m| format!("[{}] {}", m.index, m.describe()))
    };
    let (fa, fb) = (focused(prev), focused(next));
    let same_focus =
        match (prev.iter().position(|m| m.states.focused), next.iter().position(|m| m.states.focused)) {
            (Some(p), Some(n)) => pairs.contains(&(p, n)),
            (None, None) => true,
            _ => false,
        };
    if !same_focus {
        delta.focus = Some((fa, fb));
    }

    if let (Some(a), Some(b)) = (prev_tree, next_tree) {
        let (ta, tb) = (texts(a), texts(b));
        // The usual case — the same text in the same order — needs no bookkeeping.
        if ta != tb {
            let mut count: HashMap<&str, isize> = HashMap::default();
            for t in &ta {
                *count.entry(t).or_default() -= 1;
            }
            for t in &tb {
                *count.entry(t).or_default() += 1;
            }
            let mut seen: HashMap<&str, isize> = HashMap::default();
            for t in &tb {
                let s = seen.entry(t).or_default();
                if count[t] > *s {
                    *s += 1;
                    delta.text_appeared.push((*t).to_owned());
                }
            }
            let mut seen: HashMap<&str, isize> = HashMap::default();
            for t in &ta {
                let s = seen.entry(t).or_default();
                if -count[t] > *s {
                    *s += 1;
                    delta.text_disappeared.push((*t).to_owned());
                }
            }
        }
    }
    delta
}

/// Non-interactive text in a pruned tree, in order.
fn texts(root: &Element) -> Vec<&str> {
    root.iter()
        // Leaf text, and passages whose only children are their inline links.
        .filter(|(e, _)| Kind::of(e).is_text() && e.children.iter().all(|c| Kind::of(c) == Kind::Link))
        .filter_map(|(e, _)| e.label())
        .collect()
}

impl Delta {
    /// True when nothing an agent would care about changed.
    pub fn is_empty(&self) -> bool {
        self.context.is_empty()
            && self.focus.is_none()
            && self.appeared.is_empty()
            && self.disappeared.is_empty()
            && self.changed.is_empty()
            && self.text_appeared.is_empty()
            && self.text_disappeared.is_empty()
    }

    /// Number of changed items (excluding renumbering).
    pub fn len(&self) -> usize {
        self.context.len()
            + usize::from(self.focus.is_some())
            + self.appeared.len()
            + self.disappeared.len()
            + self.changed.len()
            + self.text_appeared.len()
            + self.text_disappeared.len()
    }

    /// Whether sending a full observation is the better deal: the delta is large relative to
    /// the full render, or so much was renumbered that old indices are mostly invalid.
    pub fn prefer_full(&self, delta_tokens: usize, full_tokens: usize, total_marks: usize) -> bool {
        delta_tokens * 2 > full_tokens || (total_marks > 0 && self.renumbered.len() * 2 > total_marks)
    }

    /// Short textual form. `"no changes"` when empty.
    pub fn render(&self, options: &DeltaRenderOptions) -> String {
        let mut out = String::new();
        let clip = |s: &str, n: usize| {
            let mut s = s.replace(['\n', '\r', '\t'], " ");
            truncate_in_place(&mut s, n);
            s
        };
        let desc = |m: &Mark| {
            let mut s = format!("[{}] {}", m.index, m.role);
            if let Some(l) = &m.label {
                let _ = write!(s, " {:?}", clip(l, options.max_label));
            }
            s
        };
        for c in &self.context {
            let _ = writeln!(out, "{c}");
        }
        if let Some((a, b)) = &self.focus {
            let _ = writeln!(
                out,
                "focus: {} → {}",
                a.as_deref().unwrap_or("none"),
                b.as_deref().unwrap_or("none")
            );
        }
        let cap = options.max_per_section;
        let more = |out: &mut String, n: usize, what: &str| {
            if n > cap {
                let _ = writeln!(out, "  … {} more {what}", n - cap);
            }
        };
        for m in self.appeared.iter().take(cap) {
            let _ = write!(out, "+ {}", desc(m));
            if let Some(v) = &m.value {
                let _ = write!(out, " = {:?}", clip(v, options.max_value));
            }
            let states: Vec<_> = m.states.words().collect();
            if !states.is_empty() {
                let _ = write!(out, " ({})", states.join(", "));
            }
            out.push('\n');
        }
        more(&mut out, self.appeared.len(), "appeared");
        for m in self.disappeared.iter().take(cap) {
            let _ = writeln!(out, "- {}", desc(m));
        }
        more(&mut out, self.disappeared.len(), "disappeared");
        for c in self.changed.iter().take(cap) {
            let mut parts = Vec::new();
            if c.label {
                parts.push(format!(
                    "label {:?} → {:?}",
                    clip(c.before.label.as_deref().unwrap_or(""), options.max_label),
                    clip(c.after.label.as_deref().unwrap_or(""), options.max_label)
                ));
            }
            if c.value {
                parts.push(format!(
                    "value {:?} → {:?}",
                    clip(c.before.value.as_deref().unwrap_or(""), options.max_value),
                    clip(c.after.value.as_deref().unwrap_or(""), options.max_value)
                ));
            }
            if c.states {
                let words = |s: &States| {
                    let w: Vec<_> = States { focused: false, ..*s }.words().collect();
                    if w.is_empty() {
                        "normal".to_string()
                    } else {
                        w.join(",")
                    }
                };
                parts.push(format!("{} → {}", words(&c.before.states), words(&c.after.states)));
            }
            if c.moved {
                parts.push("moved".into());
            }
            // Describe by the old label when the label itself changed.
            let shown = if c.label { &c.before } else { &c.after };
            let mut d = desc(shown);
            if c.label {
                d = d.replacen(&format!("[{}]", shown.index), &format!("[{}]", c.after.index), 1);
            }
            let _ = writeln!(out, "~ {d}: {}", parts.join("; "));
        }
        more(&mut out, self.changed.len(), "changed");
        for t in self.text_appeared.iter().take(cap) {
            let _ = writeln!(out, "+ text {:?}", clip(t, options.max_label));
        }
        more(&mut out, self.text_appeared.len(), "texts appeared");
        for t in self.text_disappeared.iter().take(cap) {
            let _ = writeln!(out, "- text {:?}", clip(t, options.max_label));
        }
        more(&mut out, self.text_disappeared.len(), "texts disappeared");
        if options.show_renumbering && !self.renumbered.is_empty() {
            let runs = renumber_runs(&self.renumbered);
            let shown: Vec<String> = runs
                .iter()
                .take(cap)
                .map(|&(a, b, len)| {
                    if len == 1 {
                        format!("{a}→{b}")
                    } else {
                        format!("{a}-{}→{b}-{}", a + len - 1, b + len - 1)
                    }
                })
                .collect();
            let _ = write!(out, "renumbered: {}", shown.join(", "));
            if runs.len() > cap {
                let _ = write!(out, " (+{} more)", runs.len() - cap);
            }
            out.push('\n');
        }
        if out.is_empty() {
            out.push_str("no changes\n");
        }
        out
    }
}

/// Compress `(old, new)` pairs into runs `(old_start, new_start, len)` of consecutive shifts.
fn renumber_runs(pairs: &[(u32, u32)]) -> Vec<(u32, u32, u32)> {
    let mut sorted = pairs.to_vec();
    sorted.sort_unstable();
    let mut runs: Vec<(u32, u32, u32)> = Vec::new();
    for (a, b) in sorted {
        match runs.last_mut() {
            Some((ra, rb, len)) if ra.checked_add(*len) == Some(a) && rb.checked_add(*len) == Some(b) => {
                *len += 1
            }
            _ => runs.push((a, b, 1)),
        }
    }
    runs
}

/// Give every element of `next` that also appears in `prev` its previous index; new elements
/// get fresh numbers above every index used in either list. Order of `next` is unchanged, so
/// indices may no longer be ascending. Returns the number of marks that kept an index.
pub fn stabilize(prev: &[Mark], next: &mut [Mark], options: &MatchOptions) -> usize {
    let pairs = match_marks(prev, next, options);
    // Saturating: indices may come from a deserialized observation, up to `u32::MAX`.
    let mut fresh = prev.iter().map(|m| m.index).max().map_or(1, |m| m.saturating_add(1));
    let mut kept = vec![None; next.len()];
    for &(p, n) in &pairs {
        kept[n] = Some(prev[p].index);
    }
    for (m, k) in next.iter_mut().zip(&kept) {
        match k {
            Some(i) => m.index = *i,
            None => {
                m.index = fresh;
                fresh = fresh.saturating_add(1);
            }
        }
    }
    pairs.len()
}

/// Approximate frame equality helper for callers building their own matching.
pub fn roughly_same_frame(a: &Rect, b: &Rect, tolerance: f64) -> bool {
    (a.x - b.x).abs() <= tolerance
        && (a.y - b.y).abs() <= tolerance
        && (a.width - b.width).abs() <= tolerance
        && (a.height - b.height).abs() <= tolerance
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::marks::{extract, MarkOptions};
    use cu_core::{Element, ElementId};

    fn el(role: &str, title: &str, frame: (f64, f64, f64, f64)) -> Element {
        let mut e = Element::new(role);
        e.title = Some(title.into());
        e.frame = Some(Rect::new(frame.0, frame.1, frame.2, frame.3));
        e
    }

    fn window(kids: Vec<Element>) -> Element {
        let mut w = el("AXWindow", "W", (0.0, 0.0, 800.0, 600.0));
        w.children = kids;
        w
    }

    fn marks(root: &Element) -> Vec<Mark> {
        extract(root, &MarkOptions::default())
    }

    #[test]
    fn identical_snapshots_have_no_changes() {
        let w = window(vec![el("AXButton", "OK", (10.0, 10.0, 50.0, 20.0))]);
        let m = marks(&w);
        let d = diff_marks(&m, &m, Some(&w), Some(&w), &MatchOptions::default());
        assert!(d.is_empty());
        assert_eq!(d.unchanged, 1);
        assert_eq!(d.render(&DeltaRenderOptions::default()), "no changes\n");
    }

    #[test]
    fn reports_appear_disappear_change_focus_and_text() {
        let mut field = el("AXTextField", "Name", (10.0, 10.0, 200.0, 24.0));
        field.id = Some(ElementId::new("f"));
        let mut bold = el("AXCheckBox", "Bold", (10.0, 50.0, 20.0, 20.0));
        bold.value = Some("1".into());
        let cancel = el("AXButton", "Cancel", (10.0, 100.0, 80.0, 24.0));
        let mut ok = el("AXButton", "OK", (100.0, 100.0, 80.0, 24.0));
        ok.focused = true;
        let status = {
            let mut t = Element::new("AXStaticText");
            t.title = Some("Unsaved".into());
            t.frame = Some(Rect::new(10.0, 200.0, 100.0, 20.0));
            t
        };
        let before = window(vec![field.clone(), bold.clone(), cancel, ok.clone(), status]);

        let mut field2 = field.clone();
        field2.value = Some("Sam".into());
        field2.focused = true;
        field2.frame = Some(Rect::new(10.0, 12.0, 200.0, 24.0)); // tiny shift: not a move
        let mut bold2 = bold;
        bold2.value = Some("0".into());
        let mut ok2 = ok;
        ok2.focused = false;
        let delete = el("AXButton", "Delete", (200.0, 100.0, 80.0, 24.0));
        let saved = {
            let mut t = Element::new("AXStaticText");
            t.title = Some("Saved".into());
            t.frame = Some(Rect::new(10.0, 200.0, 100.0, 20.0));
            t
        };
        let after = window(vec![field2, bold2, ok2, delete, saved]);

        let (ma, mb) = (marks(&before), marks(&after));
        let d = diff_marks(&ma, &mb, Some(&before), Some(&after), &MatchOptions::default());
        assert_eq!(d.appeared.len(), 1);
        assert_eq!(d.disappeared.len(), 1);
        assert_eq!(d.changed.len(), 2);
        assert_eq!(d.unchanged, 1);
        assert_eq!(d.renumbered, [(4, 3)]);
        assert_eq!(
            d.render(&DeltaRenderOptions::default()),
            "focus: [4] button \"OK\" → [1] textfield \"Name\"\n\
             + [4] button \"Delete\"\n\
             - [3] button \"Cancel\"\n\
             ~ [1] textfield \"Name\": value \"\" → \"Sam\"\n\
             ~ [2] checkbox \"Bold\": checked → unchecked\n\
             + text \"Saved\"\n\
             - text \"Unsaved\"\n\
             renumbered: 4→3\n"
        );
    }

    #[test]
    fn matching_falls_back_from_id_to_identifier_to_geometry() {
        let mut a = el("AXButton", "Send", (10.0, 10.0, 50.0, 20.0));
        a.identifier = Some("send".into());
        a.id = Some(ElementId::new("old-handle"));
        let mut b = a.clone();
        b.id = Some(ElementId::new("new-handle"));
        b.frame = Some(Rect::new(300.0, 300.0, 50.0, 20.0));
        b.title = Some("Send now".into());
        let (pa, pb) = (marks(&window(vec![a])), marks(&window(vec![b])));
        assert_eq!(match_marks(&pa, &pb, &MatchOptions::default()), [(0, 0)]);

        // No ids: label changed in place.
        let c = el("AXButton", "Play", (10.0, 10.0, 50.0, 20.0));
        let d = el("AXButton", "Pause", (10.0, 10.0, 50.0, 20.0));
        let (pc, pd) = (marks(&window(vec![c])), marks(&window(vec![d])));
        let delta = diff_marks(&pc, &pd, None, None, &MatchOptions::default());
        assert_eq!(
            delta.render(&DeltaRenderOptions::default()),
            "~ [1] button \"Play\": label \"Play\" → \"Pause\"\n"
        );

        // Moved far, same label, unique: matched as moved.
        let e = el("AXButton", "Unique", (10.0, 10.0, 50.0, 20.0));
        let f = el("AXButton", "Unique", (500.0, 400.0, 50.0, 20.0));
        let delta = diff_marks(
            &marks(&window(vec![e])),
            &marks(&window(vec![f])),
            None,
            None,
            &MatchOptions::default(),
        );
        assert!(delta.changed[0].moved);

        // Different kinds never match.
        let g = el("AXButton", "X", (10.0, 10.0, 50.0, 20.0));
        let h = el("AXLink", "X", (10.0, 10.0, 50.0, 20.0));
        assert!(match_marks(&marks(&window(vec![g])), &marks(&window(vec![h])), &MatchOptions::default())
            .is_empty());
    }

    #[test]
    fn stabilize_keeps_indices() {
        let a = window(vec![
            el("AXButton", "A", (10.0, 10.0, 50.0, 20.0)),
            el("AXButton", "B", (10.0, 40.0, 50.0, 20.0)),
        ]);
        let b = window(vec![
            el("AXButton", "New", (10.0, 0.0, 50.0, 8.0)),
            el("AXButton", "A", (10.0, 10.0, 50.0, 20.0)),
            el("AXButton", "B", (10.0, 40.0, 50.0, 20.0)),
        ]);
        let pa = marks(&a);
        let mut pb = marks(&b);
        assert_eq!(pb.iter().map(|m| m.index).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(stabilize(&pa, &mut pb, &MatchOptions::default()), 2);
        assert_eq!(
            pb.iter().map(|m| (m.index, m.label.as_deref().unwrap())).collect::<Vec<_>>(),
            [(3, "New"), (1, "A"), (2, "B")]
        );
        assert_eq!(crate::marks::get(&pb, 3).unwrap().label.as_deref(), Some("New"));
    }

    #[test]
    fn prefer_full_and_caps() {
        let w = window(
            (0..30).map(|i| el("AXButton", &format!("B{i}"), (10.0, 30.0 * i as f64, 50.0, 20.0))).collect(),
        );
        let d = diff_marks(&[], &marks(&w), None, None, &MatchOptions::default());
        let text = d.render(&DeltaRenderOptions { max_per_section: 5, ..Default::default() });
        assert!(text.ends_with("  … 25 more appeared\n"), "{text}");
        assert!(d.prefer_full(600, 1000, 30));
        assert!(!d.prefer_full(100, 1000, 30));
        assert_eq!(renumber_runs(&[(7, 6), (5, 4), (6, 5), (9, 12)]), [(5, 4, 3), (9, 12, 1)]);
        assert!(roughly_same_frame(&Rect::new(0.0, 0.0, 10.0, 10.0), &Rect::new(1.0, 0.0, 10.0, 11.0), 2.0));
    }
}
