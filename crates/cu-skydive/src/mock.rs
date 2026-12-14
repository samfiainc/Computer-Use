//! Deterministic realtime provider for offline development and tests.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::provider::ProviderCallback;
use crate::{
    Error, ProviderCommand, ProviderEvent, RealtimeConfig, RealtimeConnection, RealtimeProvider, Result,
};

const COMMAND_CAPACITY: usize = 256;

/// A controllable provider that records commands and emits events only when asked.
///
/// It performs no network, audio-device, capture, or OS-input operations. Command history is
/// bounded to 256 entries; additional commands return [`Error::QueueFull`].
#[derive(Clone, Default)]
pub struct MockProvider {
    inner: Arc<Mutex<MockState>>,
}

#[derive(Default)]
struct MockState {
    callback: Option<ProviderCallback>,
    commands: Vec<ProviderCommand>,
    closed: bool,
    close_count: usize,
}

impl std::fmt::Debug for MockProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = lock(&self.inner);
        formatter
            .debug_struct("MockProvider")
            .field("connected", &state.callback.is_some())
            .field("closed", &state.closed)
            .field("commands", &state.commands.len())
            .finish()
    }
}

impl MockProvider {
    /// Create a disconnected mock. The next [`RealtimeProvider::connect`] installs its callback.
    pub fn new() -> Self {
        Self::default()
    }

    /// Emit one provider event into the connected session.
    pub fn emit(&self, event: ProviderEvent) -> Result<()> {
        let callback = {
            let state = lock(&self.inner);
            if state.closed {
                return Err(Error::Disconnected);
            }
            state.callback.clone().ok_or(Error::Disconnected)?
        };
        callback(event);
        Ok(())
    }

    /// Return a snapshot of commands received so far, oldest first.
    pub fn commands(&self) -> Vec<ProviderCommand> {
        lock(&self.inner).commands.clone()
    }

    /// Number of close commands received.
    pub fn close_count(&self) -> usize {
        lock(&self.inner).close_count
    }

    /// Remove all recorded commands without changing connection state.
    pub fn clear_commands(&self) {
        lock(&self.inner).commands.clear();
    }
}

impl RealtimeProvider for MockProvider {
    fn connect(
        &self,
        _config: &RealtimeConfig,
        callback: ProviderCallback,
    ) -> Result<Arc<dyn RealtimeConnection>> {
        let mut state = lock(&self.inner);
        if state.callback.is_some() && !state.closed {
            return Err(Error::Provider("mock provider is already connected".into()));
        }
        state.callback = Some(callback);
        state.closed = false;
        state.commands.clear();
        state.close_count = 0;
        Ok(Arc::new(MockConnection { inner: Arc::clone(&self.inner), closed: AtomicBool::new(false) }))
    }
}

struct MockConnection {
    inner: Arc<Mutex<MockState>>,
    closed: AtomicBool,
}

impl RealtimeConnection for MockConnection {
    fn send(&self, command: ProviderCommand) -> Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::Disconnected);
        }
        let mut state = lock(&self.inner);
        if state.closed {
            return Err(Error::Disconnected);
        }
        if state.commands.len() == COMMAND_CAPACITY {
            return Err(Error::QueueFull);
        }
        if matches!(command, ProviderCommand::Close) {
            self.closed.store(true, Ordering::Release);
            state.closed = true;
            state.close_count += 1;
        }
        state.commands.push(command);
        Ok(())
    }

    fn close(&self) -> Result<()> {
        if self.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let mut state = lock(&self.inner);
        if !state.closed {
            state.closed = true;
            state.close_count += 1;
            if state.commands.len() < COMMAND_CAPACITY {
                state.commands.push(ProviderCommand::Close);
            }
        }
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_commands_and_emits_on_demand() {
        let provider = MockProvider::new();
        let (tx, rx) = std::sync::mpsc::channel();
        let connection = provider
            .connect(
                &RealtimeConfig { model: "mock".into(), voice: "mock".into(), instructions: String::new() },
                Arc::new(move |event| tx.send(event).unwrap()),
            )
            .unwrap();
        connection.send(ProviderCommand::Text("hello".into())).unwrap();
        provider.emit(ProviderEvent::ResponseDone).unwrap();
        assert_eq!(rx.recv().unwrap(), ProviderEvent::ResponseDone);
        assert_eq!(provider.commands(), vec![ProviderCommand::Text("hello".into())]);
        connection.close().unwrap();
        connection.close().unwrap();
        assert_eq!(provider.close_count(), 1);
    }
}
