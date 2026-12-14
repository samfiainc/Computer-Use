use std::time::Duration;

use cu_core::{Action, Backend};

use crate::{CancellationToken, Error, Result};

/// Execute one action while keeping ordinary waits interruptible.
pub(crate) fn perform(
    backend: &Backend,
    action: &Action,
    cancellation: &CancellationToken,
    generation: u64,
) -> Result<()> {
    cancellation.checkpoint(generation)?;
    if let Action::Wait { ms } = action {
        let deadline = std::time::Instant::now() + Duration::from_millis(u64::from(*ms));
        loop {
            cancellation.checkpoint(generation)?;
            let now = std::time::Instant::now();
            if now >= deadline {
                return Ok(());
            }
            cancellation.wait_cancelled(generation, deadline - now);
        }
    }
    backend.perform(action)?;
    cancellation.checkpoint(generation)?;
    Ok(())
}

/// Convert an execution failure to a stable, concise tool response.
pub(crate) fn failure_message(error: &Error) -> String {
    match error {
        Error::Interrupted => "cancelled by user".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use cu_core::mock::{InputEvent, MockComputer};
    use cu_core::Point;

    use super::*;

    #[test]
    fn executes_against_mock_without_os_input() {
        let mock = MockComputer::new();
        let token = CancellationToken::new();
        perform(&mock.backend(), &Action::click(Point::new(10.0, 20.0)), &token, token.generation()).unwrap();
        assert!(matches!(mock.events().first(), Some(InputEvent::MouseMove(_))));
    }

    #[test]
    fn rejects_stale_action_before_execution() {
        let mock = MockComputer::new();
        let token = CancellationToken::new();
        let generation = token.generation();
        token.cancel();
        assert!(perform(&mock.backend(), &Action::type_text("no"), &token, generation).is_err());
        assert!(mock.events().is_empty());
    }

    #[test]
    fn cancellation_prevents_a_long_wait_from_blocking() {
        let mock = MockComputer::new();
        let token = CancellationToken::new();
        let generation = token.generation();
        let backend = mock.backend();
        let worker_token = token.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (finished_tx, finished_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let result = perform(&backend, &Action::Wait { ms: 60_000 }, &worker_token, generation);
            finished_tx.send(result).unwrap();
        });
        started_rx.recv().unwrap();
        // Cancellation may land immediately before or during the wait; both paths return promptly.
        token.cancel();
        assert!(finished_rx.recv_timeout(Duration::from_secs(1)).unwrap().is_err());
        worker.join().unwrap();
    }
}
