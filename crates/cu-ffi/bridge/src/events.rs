//! Daemon subscriptions as a pollable, cancellable stream of JSON events.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use cu_core::{Error, Frame, Result};
use cu_daemon::{Client, Notification, Subscribe, Subscription};
use serde_json::{json, Value};

use crate::{invalid, to_value, Cancel};

/// A subscribe request from JSON:
/// `{"topics": ["frames","focus","apps","kill_switch"], "interval_ms": 0,
/// "capture": {...}, "transport": "auto"}`; a bare array of topics also works.
pub fn subscribe_request(value: &Value) -> Result<Subscribe> {
    let request = match value {
        Value::Array(_) => json!({ "topics": value }),
        Value::Object(_) => value.clone(),
        _ => return Err(invalid("`subscribe` must be an array of topics or an object with `topics`")),
    };
    let subscribe: Subscribe =
        serde_json::from_value(request).map_err(|e| invalid(format!("`subscribe`: {e}")))?;
    if subscribe.topics.is_empty() {
        return Err(invalid("`subscribe.topics` must name at least one of frames, focus, apps, kill_switch"));
    }
    Ok(subscribe)
}

/// One notification as JSON: `{"seq": 3, "event": "focus_changed", "data": {"app": {...}}}`
/// (the wire shape of `cu_daemon::Event` plus the per-subscription counter; a gap in `seq`
/// means the daemon dropped events).
pub fn notification_json(notification: &Notification) -> Result<Value> {
    let mut value = to_value(&notification.event)?;
    if let Value::Object(map) = &mut value {
        map.insert("seq".into(), json!(notification.seq));
        map.entry("data").or_insert(Value::Null);
    }
    Ok(value)
}

/// A daemon subscription that can be polled with a timeout, cancelled and closed from other
/// threads — the shape an async iterator in a host language needs.
pub struct EventStream {
    subscription: Mutex<Option<Subscription>>,
    closed: AtomicBool,
}

impl std::fmt::Debug for EventStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventStream").field("closed", &self.is_closed()).finish()
    }
}

impl EventStream {
    /// How long one blocking read may run before the stream re-checks for cancel and close.
    const SLICE: Duration = Duration::from_millis(50);

    /// Subscribe on a new connection to the daemon `client` talks to.
    pub fn open(client: &Client, request: &Value) -> Result<EventStream> {
        let subscription = client.subscribe(subscribe_request(request)?)?;
        Ok(EventStream { subscription: Mutex::new(Some(subscription)), closed: AtomicBool::new(false) })
    }

    /// Wait up to `timeout` (`None` = until an event, cancel or close) for the next event.
    ///
    /// Returns `Ok(None)` when the timeout passes or the stream is closed (check
    /// [`EventStream::is_closed`]); the event's JSON and, for frame events whose transport
    /// delivers pixels, the frame. `Error::Cancelled` when `cancel` fires. One reader at a
    /// time: concurrent calls take turns.
    pub fn next(
        &self,
        timeout: Option<Duration>,
        cancel: Option<&Cancel>,
    ) -> Result<Option<(Value, Option<Frame>)>> {
        let deadline = timeout.map(|t| Instant::now() + t);
        let mut guard = self.subscription.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(cancel) = cancel {
                cancel.check()?;
            }
            if self.is_closed() {
                *guard = None;
                return Ok(None);
            }
            let Some(subscription) = guard.as_mut() else { return Ok(None) };
            let slice = match deadline {
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Ok(None);
                    }
                    left.min(Self::SLICE)
                }
                None => Self::SLICE,
            };
            match subscription.recv_timeout(slice) {
                Ok(Some(notification)) => {
                    let frame = match &notification.frame {
                        Some(view) => view.to_frame()?,
                        None => None,
                    };
                    return Ok(Some((notification_json(&notification)?, frame)));
                }
                Ok(None) => {}
                Err(e) => {
                    // The connection is gone; a closed stream ends quietly, anything else is
                    // the caller's to see once.
                    *guard = None;
                    self.closed.store(true, Ordering::SeqCst);
                    return Err(match e {
                        Error::Io(io) => Error::Io(io),
                        other => other,
                    });
                }
            }
        }
    }

    /// Stop the stream. A blocked [`EventStream::next`] returns `Ok(None)` within
    /// [`EventStream::SLICE`]; the daemon-side subscription ends when it does. Idempotent.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        // Drop the connection now if nobody is reading; otherwise the reader drops it.
        if let Ok(mut guard) = self.subscription.try_lock() {
            *guard = None;
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::mock::MockComputer;
    use cu_daemon::{Server, ServerConfig};

    #[test]
    fn requests_are_validated() {
        assert_eq!(subscribe_request(&json!(["focus"])).unwrap().topics.len(), 1);
        assert_eq!(
            subscribe_request(&json!({"topics": ["apps", "frames"], "interval_ms": 5})).unwrap().interval_ms,
            5
        );
        for bad in [json!([]), json!({"topics": ["weather"]}), json!("focus"), json!({})] {
            assert!(subscribe_request(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn events_arrive_time_out_cancel_and_close() {
        let socket = std::env::temp_dir().join(format!("cu-bridge-{}.sock", std::process::id()));
        let daemon = Server::bind(MockComputer::new().backend(), ServerConfig::at(&socket)).unwrap().spawn();
        let client = Client::connect(&socket).unwrap();
        let stream = EventStream::open(&client, &json!({"topics": ["focus"], "interval_ms": 5})).unwrap();

        // `focus` reports the current frontmost app once on subscribe.
        let (event, frame) = stream.next(Some(Duration::from_secs(5)), None).unwrap().expect("first event");
        assert_eq!(event["event"], "focus_changed");
        assert_eq!(event["data"]["app"]["name"], "MockApp");
        assert_eq!(event["seq"], 1);
        assert!(frame.is_none());

        assert!(stream.next(Some(Duration::from_millis(30)), None).unwrap().is_none());
        assert!(!stream.is_closed());

        let cancel = Cancel::new();
        cancel.cancel("abort");
        assert_eq!(stream.next(None, Some(&cancel)).unwrap_err().code(), "cancelled");

        std::thread::scope(|scope| {
            let reader = scope.spawn(|| stream.next(None, None));
            std::thread::sleep(Duration::from_millis(20));
            stream.close();
            assert!(reader.join().unwrap().unwrap().is_none());
        });
        assert!(stream.is_closed());
        assert!(stream.next(Some(Duration::from_millis(5)), None).unwrap().is_none());
        daemon.stop().unwrap();
    }
}
