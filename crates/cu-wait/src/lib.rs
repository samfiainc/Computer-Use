//! Event-driven settle and wait primitives: act, then return the moment the UI is stable.
//!
//! Computer-use stacks lose most of their time to fixed sleeps after each action, and simply
//! sleeping less returns stale observations. This crate waits for exactly as long as the UI
//! takes:
//!
//! * [`settle`] / [`Waiter::settle`] — return as soon as the screen has been quiet for a
//!   short period, telling real change from carets, clocks and spinners, and report what
//!   changed and where. The report carries the settled frame.
//! * [`act_and_settle`] / [`Waiter::act_and_settle`] — perform actions, then settle, and say
//!   whether the UI changed and settled, is still changing, or did not react at all.
//! * [`Waiter::wait_for`] and friends — wait for an element, window, application, on-screen
//!   text, screen change or focus change, with a deadline and cancellation.
//!
//! Everything works by polling a [`cu_core::Backend`] with adaptive back-off. Platform crates
//! make waits event-driven by implementing [`ChangeSource`] and attaching it to the
//! [`ChangeHub`] a [`Waiter`] watches. Time comes from an injectable [`Clock`]
//! ([`ManualClock`] makes every wait deterministic in tests) and every operation honours an
//! [`AbortSignal`].
//!
//! ```
//! use std::time::Duration;
//! use cu_core::mock::MockComputer;
//! use cu_core::{Action, Point};
//! use cu_wait::{ActEffect, ElementMatcher, ElementState, SettleOptions, WaitOptions, Waiter};
//!
//! let backend = MockComputer::new().backend();
//! let waiter = Waiter::new(backend);
//!
//! // Click, then return when the screen stops changing — or as soon as it is clear that
//! // nothing is going to happen.
//! let options = SettleOptions { reaction_window: Duration::from_millis(30), ..SettleOptions::after_action() };
//! let report = waiter.act_and_settle(&[Action::click(Point::new(340.0, 415.0))], &options)?;
//! assert_eq!(report.effect, ActEffect::NoChange); // the mock screen never changes
//!
//! // Wait for a button to be enabled.
//! let ok = waiter.wait_for_element(
//!     ElementMatcher::role_title("AXButton", "OK"),
//!     ElementState::Enabled,
//!     &WaitOptions::timeout(Duration::from_secs(2)),
//! )?;
//! assert_eq!(ok.polls, 1);
//! # Ok::<(), cu_core::Error>(())
//! ```
//!
//! Features: `image` adds [`ImageDiffer`] (cu-image's parallel tile differ), `query` adds
//! `ElementMatcher::Selector` (cu-query selectors), and `safety` adds
//! `AbortSignal::from_abort_handle` (cu-safety's kill switch cancels waits). None is needed
//! for anything above.

mod clock;
mod diff;
mod settle;
mod source;
pub mod testing;
mod tracker;
mod wait;
#[cfg(test)]
mod wait_tests;
mod waiter;

use cu_core::{Action, Backend, Result};

pub use clock::{AbortSignal, Clock, ManualClock, Notify, SystemClock};
#[cfg(feature = "image")]
pub use diff::ImageDiffer;
pub use diff::{DiffScope, FrameDelta, FrameDiffer, SampledDiffer};
pub use settle::{ActEffect, ActReport, SettleOptions, SettleOutcome, SettleReport};
pub use source::{
    ChangeEvent, ChangeHub, ChangeKind, ChangeKinds, ChangeSender, ChangeSource, Cursor, PollingSource,
    Subscription,
};
pub use tracker::{NoiseOptions, SettleTracker, Tolerance, TrackerTiming};
pub use wait::{
    AppMatch, AppProbe, AppState, ElementMatcher, ElementProbe, ElementState, FnProbe, FocusChangeProbe,
    Probe, ScreenChangeProbe, TextMatch, TextProbe, WaitOptions, Waited, WindowMatch, WindowProbe,
    WindowState,
};
pub use waiter::{PollPolicy, Waiter};

/// Wait until the screen is stable, on the real clock with no cancellation or event sources.
/// See [`Waiter::settle`].
pub fn settle(backend: &Backend, options: &SettleOptions) -> Result<SettleReport> {
    Waiter::new(backend.clone()).settle(options)
}

/// Perform `actions`, then settle, on the real clock with no cancellation or event sources.
/// See [`Waiter::act_and_settle`].
pub fn act_and_settle(backend: &Backend, actions: &[Action], options: &SettleOptions) -> Result<ActReport> {
    Waiter::new(backend.clone()).act_and_settle(actions, options)
}
