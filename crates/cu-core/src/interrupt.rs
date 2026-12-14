//! Cooperative interruption of long input operations, such as a timed drag.
//!
//! An [`InputDriver`](crate::InputDriver) call is synchronous and may sleep for a long time (a
//! drag paces its path over `duration`). A frontend that must be able to stop it part way (a
//! kill switch, a client's `cancel`) creates an [`Interrupt`], runs the call inside
//! [`Interrupt::run`] and trips it from another thread. Everything the call does on that thread
//! — through any number of wrapping backends — can see the interrupt via the associated
//! functions ([`Interrupt::interrupted`], [`Interrupt::sleep`]) without any trait signature
//! changing, so a wrapper that checks a drag's whole path still sees one `drag` call.
//!
//! Implementations of long operations should pause with [`Interrupt::sleep`] rather than
//! `std::thread::sleep`, refuse new presses and moves once [`Interrupt::interrupted`] is true,
//! and still release whatever they are holding before returning [`Error::Cancelled`].

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{Error, Result};

thread_local! {
    /// Interrupts installed on this thread by [`Interrupt::run`], innermost last.
    static INSTALLED: RefCell<Vec<Interrupt>> = const { RefCell::new(Vec::new()) };
}

/// A cloneable, sticky stop signal for input operations running on another thread.
///
/// Tripping it is one atomic store; checking it is one thread-local lookup plus an atomic load
/// per installed interrupt (normally zero or one).
#[derive(Clone, Default)]
pub struct Interrupt {
    tripped: Arc<AtomicBool>,
}

impl std::fmt::Debug for Interrupt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Interrupt").field("tripped", &self.is_tripped()).finish()
    }
}

/// Removes an interrupt from this thread's stack when [`Interrupt::run`] ends, even by panic.
struct Uninstall;

impl Drop for Uninstall {
    fn drop(&mut self) {
        INSTALLED.with(|stack| stack.borrow_mut().pop());
    }
}

impl Interrupt {
    /// The longest an [`Interrupt::sleep`] goes without looking at the interrupt, which bounds
    /// how long a tripped interrupt can go unnoticed by a pausing operation.
    pub const SLICE: Duration = Duration::from_millis(2);

    pub fn new() -> Self {
        Self::default()
    }

    /// Trip the interrupt. Returns `true` if this call tripped it, `false` if it already was.
    /// There is no way back: use a new `Interrupt` for the next operation.
    pub fn trip(&self) -> bool {
        !self.tripped.swap(true, Ordering::SeqCst)
    }

    #[inline]
    pub fn is_tripped(&self) -> bool {
        self.tripped.load(Ordering::SeqCst)
    }

    /// Run `f` on this thread with this interrupt installed, so that the long operations it
    /// performs stop once [`trip`](Self::trip) is called (from any thread). Calls nest: an
    /// operation stops when any interrupt installed around it trips.
    pub fn run<R>(&self, f: impl FnOnce() -> R) -> R {
        INSTALLED.with(|stack| stack.borrow_mut().push(self.clone()));
        let _uninstall = Uninstall;
        f()
    }

    /// Whether any interrupt is installed on the current thread (that is, the caller is inside
    /// [`Interrupt::run`]). Lets an implementation keep its exact uninterruptible behaviour
    /// when nobody can interrupt it.
    #[inline]
    pub fn active() -> bool {
        INSTALLED.with(|stack| !stack.borrow().is_empty())
    }

    /// Whether an interrupt installed on the current thread has been tripped.
    #[inline]
    pub fn interrupted() -> bool {
        INSTALLED.with(|stack| stack.borrow().iter().any(Interrupt::is_tripped))
    }

    /// `Err(Error::Cancelled)` once an interrupt installed on the current thread has tripped.
    #[inline]
    pub fn check() -> Result<()> {
        if Self::interrupted() {
            Err(Self::error())
        } else {
            Ok(())
        }
    }

    /// The error an interrupted operation returns.
    pub fn error() -> Error {
        Error::Cancelled("interrupted".into())
    }

    /// Sleep for `duration`, giving up early with `Err(Error::Cancelled)` as soon as (within
    /// [`SLICE`](Self::SLICE)) an interrupt installed on the current thread trips. Also fails
    /// at once, without sleeping, if one already has. With no interrupt installed this is a
    /// single plain sleep.
    pub fn sleep(duration: Duration) -> Result<()> {
        if !Self::active() {
            if !duration.is_zero() {
                std::thread::sleep(duration);
            }
            return Ok(());
        }
        let deadline = Instant::now() + duration;
        loop {
            Self::check()?;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(Self::SLICE));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_installs_nests_and_uninstalls() {
        assert!(!Interrupt::active() && !Interrupt::interrupted());
        let outer = Interrupt::new();
        let inner = Interrupt::new();
        outer.run(|| {
            assert!(Interrupt::active() && !Interrupt::interrupted());
            inner.run(|| {
                assert!(outer.trip());
                assert!(!outer.trip(), "already tripped");
                assert!(Interrupt::interrupted(), "an outer interrupt reaches nested calls");
                assert!(matches!(Interrupt::check(), Err(Error::Cancelled(_))));
            });
            assert!(Interrupt::interrupted());
        });
        assert!(!Interrupt::active() && !Interrupt::interrupted());
        assert!(!inner.is_tripped());
        // Other threads never see this thread's interrupts.
        assert!(!outer.run(|| std::thread::spawn(Interrupt::interrupted).join().unwrap()));
        assert!(!outer.run(|| std::thread::spawn(Interrupt::active).join().unwrap()));
    }

    #[test]
    fn a_panic_uninstalls() {
        let interrupt = Interrupt::new();
        interrupt.trip();
        let caught = std::panic::catch_unwind(|| interrupt.run(|| panic!("boom")));
        assert!(caught.is_err());
        assert!(!Interrupt::active());
    }

    #[test]
    fn sleep_gives_up_soon_after_a_trip() {
        assert!(Interrupt::sleep(Duration::ZERO).is_ok());
        let interrupt = Interrupt::new();
        let remote = interrupt.clone();
        let tripper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            remote.trip();
        });
        let started = Instant::now();
        let slept = interrupt.run(|| Interrupt::sleep(Duration::from_secs(30)));
        tripper.join().unwrap();
        assert!(matches!(slept, Err(Error::Cancelled(_))), "{slept:?}");
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        // Already tripped: no sleep at all; untripped and short: the full time.
        assert!(interrupt.run(|| Interrupt::sleep(Duration::ZERO)).is_err());
        let fresh = Interrupt::new();
        let started = Instant::now();
        fresh.run(|| Interrupt::sleep(Duration::from_millis(5))).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(5));
    }
}
