//! Test helpers: run code against a [`ReplayBackend`] built from a fixture file.
//!
//! A checked-in trajectory turns any code written against [`cu_core::Backend`] into an offline,
//! deterministic test — no screen, no permissions, no input injected:
//!
//! ```no_run
//! let (windows, report) =
//!     cu_record::testing::replay_fixture("tests/fixtures/login.cutraj", |b| b.apps.windows());
//! assert!(windows.is_ok() && report.divergences.is_empty());
//! ```
//!
//! [`assert_replays_exactly`] goes further and fails unless the closure performs exactly the
//! recorded actions, in order. Record fixtures with [`RecordingBackend`](crate::RecordingBackend)
//! (keep them small: tiny frames, [`Redaction`](crate::Redaction) left at its default unless
//! the test needs to re-type text).

use std::path::Path;
use std::sync::Arc;

use cu_core::Backend;

use crate::replay::{ReplayBackend, ReplayHandle, ReplayOptions, ReplayReport};
use crate::trajectory::Trajectory;

/// Open a fixture trajectory, panicking with the path and reason if it cannot be read or was
/// damaged (a fixture that needed recovery is not a trustworthy fixture).
#[track_caller]
pub fn open_fixture(path: impl AsRef<Path>) -> Arc<Trajectory> {
    let path = path.as_ref();
    let t = Trajectory::open(path).unwrap_or_else(|e| panic!("cannot open fixture {}: {e}", path.display()));
    assert!(t.recovery.is_clean(), "fixture {} is damaged: {:?}", path.display(), t.recovery);
    Arc::new(t)
}

/// Run `f` against a strict replay of the fixture at `path`. Returns `f`'s result and what the
/// replay saw: actions matched, queries served, and every divergence.
#[track_caller]
pub fn replay_fixture<R>(path: impl AsRef<Path>, f: impl FnOnce(&Backend) -> R) -> (R, ReplayReport) {
    replay_fixture_with(path, ReplayOptions::strict(), |b, _| f(b))
}

/// [`replay_fixture`] with explicit options (e.g. [`ReplayOptions::lenient`]) and access to the
/// [`ReplayHandle`] for inspecting or rewinding the replay mid-test.
#[track_caller]
pub fn replay_fixture_with<R>(
    path: impl AsRef<Path>,
    opts: ReplayOptions,
    f: impl FnOnce(&Backend, &ReplayHandle) -> R,
) -> (R, ReplayReport) {
    let (backend, handle) = ReplayBackend::serve(open_fixture(path), opts);
    let out = f(&backend, &handle);
    (out, handle.report())
}

/// Run `f` against a strict replay and panic unless it performed exactly the recorded actions:
/// no mismatch, nothing extra, nothing left over, no unanswered query.
#[track_caller]
pub fn assert_replays_exactly<R>(path: impl AsRef<Path>, f: impl FnOnce(&Backend) -> R) -> R {
    let path = path.as_ref();
    let (out, report) = replay_fixture(path, f);
    if !report.is_exact() {
        let mut msg = format!(
            "replay of {} diverged: {} of {} recorded actions matched",
            path.display(),
            report.matched,
            report.total_actions
        );
        for d in &report.divergences {
            msg.push_str(&format!("\n  {d}"));
        }
        panic!("{msg}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RecordOptions, RecordingBackend, Sink};
    use cu_core::{mock::MockComputer, Action, Point};

    fn fixture(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("cu-record-testing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let mock = MockComputer::new();
        mock.set_frame(MockComputer::test_pattern(16, 10, MockComputer::DISPLAY));
        let (b, rec) =
            RecordingBackend::wrap(mock.backend(), Sink::Packed(path.clone()), RecordOptions::default())
                .unwrap();
        b.screenshot().unwrap();
        b.perform(&Action::click(Point::new(340.0, 415.0))).unwrap();
        b.perform(&Action::type_text("hello")).unwrap();
        rec.finish().unwrap();
        path
    }

    #[test]
    fn helpers_replay_a_fixture() {
        let path = fixture("ok.cutraj");
        let session = |b: &Backend| {
            let frame = b.screenshot().unwrap();
            b.perform(&Action::click(Point::new(340.0, 415.0))).unwrap();
            b.perform(&Action::type_text("hello")).unwrap();
            frame.width
        };
        assert_eq!(assert_replays_exactly(&path, session), 16);
        let (width, report) = replay_fixture(&path, session);
        assert_eq!((width, report.matched), (16, 2));
        // Stopping early is not exact, and is reported rather than panicking here.
        let (_, report) = replay_fixture(&path, |b| b.perform(&Action::click(Point::new(340.0, 415.0))));
        assert_eq!((report.remaining(), report.is_exact()), (1, false));
        // Lenient options tolerate a click a few points off.
        let ((), report) = replay_fixture_with(&path, ReplayOptions::lenient(), |b, handle| {
            b.perform(&Action::click(Point::new(342.0, 414.0))).unwrap();
            assert!(handle.next_expected().is_some());
        });
        assert!(report.divergences.is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn divergence_and_bad_fixtures_panic_with_context() {
        let path = fixture("diverge.cutraj");
        let p = path.clone();
        let err = std::panic::catch_unwind(move || {
            assert_replays_exactly(&p, |b| {
                let _ = b.perform(&Action::click(Point::new(1.0, 1.0)));
            })
        })
        .unwrap_err();
        let msg = err.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(msg.contains("diverged") && msg.contains("Mismatch"), "{msg}");
        let err = std::panic::catch_unwind(|| open_fixture("/nonexistent/fixture.cutraj")).unwrap_err();
        let msg = err.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(msg.contains("/nonexistent/fixture.cutraj"), "{msg}");
        // A truncated fixture is refused.
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 7]).unwrap();
        let p = path.clone();
        let err = std::panic::catch_unwind(move || open_fixture(&p)).unwrap_err();
        assert!(err.downcast_ref::<String>().is_some_and(|m| m.contains("damaged")));
        let _ = std::fs::remove_file(path);
    }
}
