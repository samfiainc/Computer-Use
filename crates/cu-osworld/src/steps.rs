//! Counting and capping the actions an agent performs, for benchmark step budgets.
//!
//! OSWorld scores an agent within a budget of steps. [`StepGate`] is a
//! [`cu_mcp::ActionGate`]: it sees every action a tool call performs (each step of a `batch`
//! separately), counts it, appends it to a JSON-lines log, and refuses further actions once
//! the budget is spent, with a message telling the model to stop.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use cu_core::Action;
use cu_mcp::{ActionGate, GateOutcome, GateRequest, Intent, Verdict};
use serde_json::json;

/// Counts executed actions and enforces an optional budget.
#[derive(Debug, Default)]
pub struct StepGate {
    max_steps: Option<u64>,
    count: AtomicU64,
    log: Option<Mutex<File>>,
    /// The last counted key press of a `press_key` call and when it happened, to fold repeats.
    last_key: Mutex<Option<(String, f64)>>,
}

/// Presses of the same key by `press_key` closer together than this belong to one call's
/// `repeat` and count as one step. Separate calls are a model round trip (over a second) apart.
const REPEAT_WINDOW_SECONDS: f64 = 1.0;

/// Whether an intent is a step. Pure waits are not actions on the machine.
pub fn counts(intent: &Intent) -> bool {
    !matches!(intent, Intent::Input(Action::Wait { .. }))
}

impl StepGate {
    /// `max_steps: None` counts without a limit.
    pub fn new(max_steps: Option<u64>) -> Self {
        Self { max_steps, count: AtomicU64::new(0), log: None, last_key: Mutex::new(None) }
    }

    /// Append one JSON line per action to `path`:
    /// `{"n": 3, "t": 1790000000.123, "tool": "click", "action": "click at (10, 20)", "ok": true}`.
    pub fn with_log(mut self, path: &Path) -> std::io::Result<Self> {
        self.log = Some(Mutex::new(OpenOptions::new().create(true).append(true).open(path)?));
        Ok(self)
    }

    /// Actions performed so far.
    pub fn steps(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    /// Whether this performed intent is a further press of a `press_key` call's `repeat`.
    fn is_repeat(&self, tool: &str, intent: &Intent, at: f64) -> bool {
        let mut last = self.last_key.lock().unwrap_or_else(|e| e.into_inner());
        if tool != "press_key" || !matches!(intent, Intent::Input(Action::Key { .. })) {
            *last = None;
            return false;
        }
        let what = intent.describe();
        let repeat = matches!(&*last, Some((key, t)) if *key == what && at - t < REPEAT_WINDOW_SECONDS);
        *last = Some((what, at));
        repeat
    }

    fn write(&self, line: serde_json::Value) {
        if let Some(log) = &self.log {
            let mut file = log.lock().unwrap_or_else(|e| e.into_inner());
            // The log is diagnostics: a full disk must not fail the action.
            let _ = writeln!(file, "{line}");
        }
    }
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

impl ActionGate for StepGate {
    fn check(&self, request: &GateRequest<'_>) -> Verdict {
        let wanted = request.intents.iter().filter(|i| counts(i)).count() as u64;
        match self.max_steps {
            Some(max) if wanted > 0 && self.steps() + wanted > max => Verdict::Deny(format!(
                "the step budget of {max} actions is used up; no further action will be performed. \
                 Stop now and give your final answer."
            )),
            _ => Verdict::Allow,
        }
    }

    fn audit(&self, request: &GateRequest<'_>, outcome: &GateOutcome<'_>) {
        for intent in request.intents {
            let (performed, ok) = match outcome {
                GateOutcome::Performed => (true, true),
                GateOutcome::Failed(_) => (true, false),
                GateOutcome::Denied(_) | GateOutcome::NotConfirmed(_) => (false, false),
            };
            let at = now();
            let counted = performed && counts(intent) && !self.is_repeat(request.tool, intent, at);
            let n = if counted { self.count.fetch_add(1, Ordering::Relaxed) + 1 } else { self.steps() };
            self.write(json!({
                "n": n,
                "t": at,
                "tool": request.tool,
                "action": intent.describe(),
                "counted": counted,
                "ok": ok,
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::Point;

    fn click() -> Intent {
        Intent::Input(Action::click(Point::new(1.0, 2.0)))
    }

    fn run(gate: &StepGate, intent: Intent) -> bool {
        let intents = [intent];
        let request = GateRequest { tool: "click", intents: &intents };
        match gate.check(&request) {
            Verdict::Allow => {
                gate.audit(&request, &GateOutcome::Performed);
                true
            }
            Verdict::Deny(reason) => {
                gate.audit(&request, &GateOutcome::Denied(&reason));
                false
            }
            Verdict::Confirm(_) => unreachable!(),
        }
    }

    #[test]
    fn counts_and_caps() {
        let dir = std::env::temp_dir().join(format!("cu-osworld-steps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("steps.jsonl");
        let _ = std::fs::remove_file(&path);
        let gate = StepGate::new(Some(2)).with_log(&path).unwrap();

        assert!(run(&gate, click()));
        // Waiting is free.
        assert!(run(&gate, Intent::Input(Action::Wait { ms: 5 })));
        assert_eq!(gate.steps(), 1);
        assert!(run(&gate, Intent::Launch("calc".into())));
        assert_eq!(gate.steps(), 2);
        // The budget is spent: refused, not counted; waiting is still allowed.
        assert!(!run(&gate, click()));
        assert!(run(&gate, Intent::Input(Action::Wait { ms: 5 })));
        assert_eq!(gate.steps(), 2);

        let log = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<serde_json::Value> = log.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0]["n"], 1);
        assert_eq!(lines[0]["action"], "click at (1, 2)");
        assert_eq!(lines[2]["action"], "launch calc");
        assert_eq!((lines[3]["counted"].as_bool(), lines[3]["ok"].as_bool()), (Some(false), Some(false)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_repeated_key_counts_once() {
        let gate = StepGate::new(None);
        let key = || [Intent::Input(Action::key(cu_core::Key::Down))];
        for _ in 0..5 {
            let intents = key();
            gate.audit(&GateRequest { tool: "press_key", intents: &intents }, &GateOutcome::Performed);
        }
        assert_eq!(gate.steps(), 1);
        // The same key from another tool (a batch step) is its own step each time.
        for _ in 0..2 {
            let intents = key();
            gate.audit(&GateRequest { tool: "batch", intents: &intents }, &GateOutcome::Performed);
        }
        assert_eq!(gate.steps(), 3);
    }

    #[test]
    fn failed_actions_still_count() {
        let gate = StepGate::new(None);
        let intents = [click()];
        let request = GateRequest { tool: "click", intents: &intents };
        let error = cu_core::Error::other("boom");
        gate.audit(&request, &GateOutcome::Failed(&error));
        assert_eq!(gate.steps(), 1);
        // No limit: always allowed.
        assert_eq!(gate.check(&request), Verdict::Allow);
    }
}
