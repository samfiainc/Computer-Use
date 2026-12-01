//! The safety seam: a host-supplied [`ActionGate`] sees every action a tool call is about to
//! perform — synthetic input, accessibility actions, opening URLs, launching or activating
//! apps, focusing windows — can let it through, refuse it or ask for confirmation, and is
//! told afterwards what happened.
//!
//! The trait is deliberately dependency-free, so a policy engine (`cu-safety`) can be plugged
//! in by the facade or the CLI without this crate depending on it. Install one with
//! [`Server::with_gate`](crate::Server::with_gate).
//!
//! Each action is put to the gate right before it would run, with the tool that asked for it
//! ([`GateRequest::tool`]). Read-only tools are never gated. A refused action fails the tool
//! call with a message the model can read, and nothing is sent to the backend.
//!
//! **Confirmation** ([`Verdict::Confirm`]) is asked of a person through the client when the
//! protocol allows it:
//!
//! * **2026-07-28** clients that declare the `elicitation` capability get an
//!   `input_required` result carrying an `elicitation/create` form (multi round-trip
//!   requests); when they retry the call with an accepting `inputResponses` and the issued
//!   `requestState`, the call runs with its confirmations granted. This is only possible
//!   while the call has not performed anything yet, so a retry cannot repeat input.
//! * **2025-06-18 / 2025-11-25** clients on stdio that declared `elicitation` in `initialize`
//!   are sent an `elicitation/create` request mid-call, and the call waits for the answer.
//! * Everywhere else (older revisions, legacy HTTP, a confirmation needed after the call has
//!   already acted) [`ActionGate::confirm`] decides; its default refuses.
//!
//! A person's answer covers the actions of the tool call it was asked for. Inside a `batch` it
//! covers only the step it was asked for: a later step that needs confirmation is asked about
//! again (or, when the protocol cannot ask mid-call, decided by [`ActionGate::confirm`]), so
//! approving one described action never approves a different one further down the script.

use cu_core::{Action, Error, Pid, WindowId};

/// One thing a tool call is about to do to the machine.
#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    /// Synthetic input or an accessibility action, exactly as it will be performed (global
    /// points).
    Input(Action),
    /// Open a URL or file with its default handler.
    Open(String),
    /// Launch (or bring forward) an application by name, bundle id or path.
    Launch(String),
    /// Bring a running application to the front.
    Activate(Pid),
    /// Raise a window and make it key.
    FocusWindow(WindowId),
}

impl Intent {
    /// A short human-readable description, used in confirmation prompts.
    pub fn describe(&self) -> String {
        match self {
            Intent::Input(Action::TypeText { text }) => {
                let shown: String = text.chars().take(80).collect();
                let more = if text.chars().count() > 80 { "…" } else { "" };
                format!("type {shown:?}{more}")
            }
            Intent::Input(Action::Key { chord }) => format!("press {chord}"),
            Intent::Input(Action::Click { at: Some(p), count, .. }) => {
                format!("{} at ({:.0}, {:.0})", if *count > 1 { "multi-click" } else { "click" }, p.x, p.y)
            }
            Intent::Input(Action::SetValue { element, .. }) => format!("set the value of {element}"),
            Intent::Input(Action::Press { element, action }) => {
                format!("{} {element}", action.as_deref().unwrap_or("press"))
            }
            Intent::Input(action) => action.kind().replace('_', " "),
            Intent::Open(target) => format!("open {target}"),
            Intent::Launch(app) => format!("launch {app}"),
            Intent::Activate(pid) => format!("activate pid {pid}"),
            Intent::FocusWindow(id) => format!("focus window {}", id.0),
        }
    }
}

/// What the gate is asked about.
#[derive(Debug, Clone, Copy)]
pub struct GateRequest<'a> {
    /// The tool that wants to act (`click`, `batch` steps report their own tool, `computer`).
    pub tool: &'a str,
    /// What it is about to do. Currently always a single intent, put to the gate right before
    /// it runs.
    pub intents: &'a [Intent],
}

/// The gate's decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Run it.
    Allow,
    /// Run it only if a person confirms; carries why confirmation is needed.
    Confirm(String),
    /// Refuse it; carries the reason shown to the model.
    Deny(String),
}

/// What happened to a gated action, for [`ActionGate::audit`].
#[derive(Debug, Clone, Copy)]
pub enum GateOutcome<'a> {
    /// Allowed (or confirmed) and performed.
    Performed,
    /// Allowed, but the backend failed.
    Failed(&'a Error),
    /// Refused by [`ActionGate::check`]; nothing was performed.
    Denied(&'a str),
    /// Needed confirmation that was refused or could not be obtained; nothing was performed.
    NotConfirmed(&'a str),
}

/// Vetoes, confirms and audits the actions model-chosen tool calls perform. Called
/// synchronously on the thread serving the call, with input serialized across calls.
pub trait ActionGate: Send + Sync {
    /// Decide on an action before it runs.
    fn check(&self, request: &GateRequest<'_>) -> Verdict;

    /// Ask a person about an action [`check`](Self::check) wanted confirmed, when the client
    /// cannot be asked through the protocol. `true` lets it run. The default refuses, so
    /// "needs confirmation" means "blocked" unless the client or the host can ask.
    fn confirm(&self, _request: &GateRequest<'_>, _reason: &str) -> bool {
        false
    }

    /// Told what happened to every gated action, including refused ones.
    fn audit(&self, _request: &GateRequest<'_>, _outcome: &GateOutcome<'_>) {}
}

impl<F> ActionGate for F
where
    F: Fn(&GateRequest<'_>) -> Verdict + Send + Sync,
{
    fn check(&self, request: &GateRequest<'_>) -> Verdict {
        self(request)
    }
}
