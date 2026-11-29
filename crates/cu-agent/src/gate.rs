//! The safety seam: a host-supplied [`ActionGate`] sees every model-chosen action before it
//! reaches the backend, can let it through, refuse it or ask a person, and is told afterwards
//! what happened.
//!
//! The trait is deliberately dependency-free so a policy engine (`cu-safety`) can be plugged
//! in by the facade or the CLI without this crate depending on it. The [`Executor`] consults
//! the gate once per tool call, before running any of it, with everything the call will do
//! ([`GateRequest::intents`]); reads (screenshots, zoom, cursor position, waits) are never
//! gated. Calls the gate refuses — or that need confirmation nobody gave — become error
//! results the model can read, and no input is sent.
//!
//! [`Executor`]: crate::Executor

use cu_core::{Action, Error};

/// One thing a tool call is about to do to the machine.
#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    /// Synthetic input or an accessibility action, exactly as it will be performed (global
    /// points). Keys held around other input appear as `KeyDown` before and `KeyUp` after it.
    Input(Action),
    /// Open a URL or file with its default handler.
    Open(String),
    /// Launch or activate an application by name, bundle id or path.
    Launch(String),
}

/// What the gate is asked about: one tool call.
#[derive(Debug, Clone, Copy)]
pub struct GateRequest<'a> {
    /// The call's name as the model spelled it (`left_click`, `click+type`, `act`, ...).
    pub tool: &'a str,
    /// Everything the call will do, in order.
    pub intents: &'a [Intent],
}

/// The gate's decision on a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Run it.
    Allow,
    /// Run it only if [`ActionGate::confirm`] approves; carries why confirmation is needed.
    Confirm(String),
    /// Refuse it; carries the reason shown to the model.
    Deny(String),
}

/// What happened to a gated call, for [`ActionGate::audit`].
#[derive(Debug, Clone, Copy)]
pub enum GateOutcome<'a> {
    /// Allowed (or confirmed) and run to completion.
    Performed,
    /// Allowed but failed part-way; earlier intents may have been performed.
    Failed(&'a Error),
    /// Refused by [`ActionGate::check`]; nothing was performed.
    Denied(&'a str),
    /// Needed confirmation that was not given; nothing was performed.
    NotConfirmed(&'a str),
}

/// Vetoes, confirms and audits model-chosen actions. All methods are called synchronously on
/// the thread executing the call.
pub trait ActionGate: Send + Sync {
    /// Decide on a call before any of it runs.
    fn check(&self, request: &GateRequest<'_>) -> Verdict;

    /// Ask a person about a call [`check`](Self::check) wanted confirmed; `true` lets it run.
    /// The default refuses, so "needs confirmation" means "blocked" until a host plugs in a
    /// real prompt.
    fn confirm(&self, _request: &GateRequest<'_>, _reason: &str) -> bool {
        false
    }

    /// Told what happened to every gated call, including refused ones.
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

/// The message a refused call reports.
pub(crate) fn refusal(reason: &str) -> Error {
    Error::Blocked(format!("not executed: {reason}"))
}

/// The message a call that needed unconfirmed approval reports.
pub(crate) fn unconfirmed(reason: &str) -> Error {
    Error::Blocked(format!("not executed: needs confirmation ({reason}), which was not given"))
}
