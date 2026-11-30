//! The stateful observer: stable mark numbers across turns, and deltas.

use std::sync::{Mutex, MutexGuard, PoisonError};

use cu_core::{Backend, Frame, Result};
use cu_observe::{Format, Observation, ObserveOptions, RenderOptions};
use serde_json::{json, Value};

use crate::options::merge_options;
use crate::{invalid, to_value};

/// Render options from JSON: the defaults of the chosen `format` with the given fields
/// replaced, e.g. `{"format":"compact","coords":"point","token_budget":800}`. `null` is the
/// outline defaults.
pub fn render_options(value: &Value) -> Result<RenderOptions> {
    // The per-format defaults depend on the format, so pick that up before merging.
    let format = match value.get("format") {
        Some(f) if !f.is_null() => serde_json::from_value::<Format>(f.clone())
            .map_err(|e| invalid(format!("`render.format`: {e}")))?,
        _ => Format::default(),
    };
    let mut options = merge_options(RenderOptions::new(format), value, "render")?;
    // cu-observe multiplies the budget by 100 internally; keep that far from overflow.
    options.token_budget = options.token_budget.map(|b| b.min(u32::MAX as usize));
    Ok(options)
}

/// One observed turn.
#[derive(Debug, Clone)]
pub struct Turn {
    /// The full observation on the first turn (or when a delta would not be smaller),
    /// otherwise only what changed since the previous turn.
    pub text: String,
    /// Estimated tokens of `text`.
    pub tokens: usize,
    /// Whether `text` is a full observation rather than a delta.
    pub full: bool,
    /// 1 for the first turn since creation or `reset`.
    pub turn: u64,
    /// The observation itself, with stable mark numbers.
    pub observation: Observation,
    /// What changed since the previous turn (`None` on the first turn), as JSON:
    /// `{"appeared":[marks],"disappeared":[marks],"changed":[..],"renumbered":[..],
    /// "focus":..,"text_appeared":[..],"text_disappeared":[..],"unchanged":n,"context":[..]}`.
    pub delta: Option<Value>,
    /// The frame captured while observing, when the observe options asked for a screenshot.
    pub frame: Option<Frame>,
}

impl Turn {
    /// `{"text":..,"tokens":n,"full":bool,"turn":n,"marks":[indices],"delta":..}` — what the
    /// bindings report and the conformance vectors compare.
    pub fn summary(&self) -> Value {
        let marks: Vec<u32> = self.observation.marks.iter().map(|m| m.index).collect();
        json!({
            "text": self.text, "tokens": self.tokens, "full": self.full, "turn": self.turn,
            "marks": marks, "delta": self.delta,
        })
    }
}

/// Observes repeatedly, keeping mark numbers stable for as long as an element stays on screen
/// (retired numbers are never reused) and rendering each turn after the first as a delta when
/// that is the smaller message. Thread-safe: turns from several threads are serialized.
#[derive(Debug)]
pub struct Observer {
    inner: Mutex<cu_observe::Observer>,
}

impl Observer {
    /// `options` patches [`ObserveOptions`]' defaults, e.g. `{"ocr":"off"}`,
    /// `{"screenshot":true}`; `null` keeps them.
    pub fn new(options: &Value) -> Result<Self> {
        let options = merge_options(ObserveOptions::default(), options, "observe")?;
        Ok(Observer { inner: Mutex::new(cu_observe::Observer::new(options)) })
    }

    // A panic mid-turn leaves at worst a stale previous turn; keep serving.
    fn lock(&self) -> MutexGuard<'_, cu_observe::Observer> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Observe through `backend` and render the turn. Missing permissions do not fail the
    /// call; the observation then carries less and says why in its notes.
    pub fn observe(&self, backend: &Backend, render: &Value) -> Result<Turn> {
        let render = render_options(render)?;
        let mut observer = self.lock();
        let (_, frame) = observer.observe_with_frame(backend);
        let text = observer.render_last(&render);
        let delta = observer.delta().map(to_value).transpose()?;
        let observation = observer.last().cloned().unwrap_or_default();
        Ok(Turn {
            text: text.text,
            tokens: text.tokens,
            full: text.full,
            turn: observer.turns(),
            observation,
            delta,
            frame,
        })
    }

    /// Replace the observe options for later turns; numbering continues.
    pub fn set_options(&self, options: &Value) -> Result<()> {
        let mut observer = self.lock();
        let merged = merge_options(observer.options().clone(), options, "observe")?;
        observer.set_options(merged);
        Ok(())
    }

    /// Number of turns since creation or the last [`Observer::reset`].
    pub fn turns(&self) -> u64 {
        self.lock().turns()
    }

    /// The latest observation, if any turn has been observed.
    pub fn last(&self) -> Option<Observation> {
        self.lock().last().cloned()
    }

    /// Forget everything: the next turn is a first turn and numbering starts over. Call this
    /// when the agent's context is cleared, since old numbers then mean nothing to it.
    pub fn reset(&self) {
        self.lock().reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::mock::MockComputer;

    #[test]
    fn first_turn_is_full_and_numbers_survive_a_second_turn() {
        let mock = MockComputer::new();
        let backend = mock.backend();
        let observer = Observer::new(&json!({"ocr": "off"})).unwrap();
        let first = observer.observe(&backend, &Value::Null).unwrap();
        assert!(first.full && first.turn == 1 && first.delta.is_none());
        assert!(first.text.contains("button \"OK\""), "{}", first.text);
        let marks: Vec<u32> = first.observation.marks.iter().map(|m| m.index).collect();

        let second = observer.observe(&backend, &Value::Null).unwrap();
        assert_eq!(second.turn, 2);
        let again: Vec<u32> = second.observation.marks.iter().map(|m| m.index).collect();
        assert_eq!(marks, again);
        let delta = second.delta.clone().unwrap();
        assert_eq!(delta["appeared"].as_array().unwrap().len(), 0);
        assert_eq!(delta["unchanged"], marks.len());
        assert_eq!(second.summary()["marks"].as_array().unwrap().len(), marks.len());

        observer.reset();
        assert_eq!(observer.turns(), 0);
        assert!(observer.observe(&backend, &Value::Null).unwrap().full);
    }

    #[test]
    fn options_are_validated() {
        assert!(Observer::new(&json!({"ocr": "sometimes"})).is_err());
        assert!(Observer::new(&json!([])).is_err());
        assert!(render_options(&json!({"format": "pdf"})).is_err());
        assert!(render_options(&json!({"formatt": "compact"})).is_err());
        assert!(Observer::new(&json!({"ocrr": "off"})).is_err());
        assert!(Observer::new(&json!({"tree": {"max_depth": 4}, "capture": {"max_dimension": 640}})).is_ok());
        assert!(
            render_options(&json!({"token_budget": usize::MAX})).unwrap().token_budget.unwrap()
                <= u32::MAX as usize
        );
        assert_eq!(render_options(&json!({"format": "compact"})).unwrap().format, Format::Compact);
    }
}
