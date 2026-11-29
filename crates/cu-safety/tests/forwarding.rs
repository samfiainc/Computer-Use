//! Every defaulted backend-trait method must reach the wrapped backend through the guard,
//! rather than being answered by the trait's default (`None`, a no-op, `Unsupported`).

use cu_safety::{GuardedBackend, Policy};
use cu_wait::testing::forwarding::{unforwarded, ForwardingProbe};

#[test]
fn the_guard_forwards_every_defaulted_method() {
    let probe = ForwardingProbe::new();
    let guard = GuardedBackend::new(probe.backend(), Policy::default()).unwrap();
    assert_eq!(unforwarded(&probe, &guard.backend()), Vec::<&str>::new());
}

#[test]
fn release_all_reaches_the_backend_even_after_the_kill_switch() {
    let probe = ForwardingProbe::new();
    let guard = GuardedBackend::new(probe.backend(), Policy::default()).unwrap();
    guard.abort_handle().abort("test");
    let before = probe.mock().release_all_count();
    guard.backend().input.release_all().unwrap();
    assert!(probe.mock().release_all_count() > before);
}
