//! Daemon subscriptions for an async iterator.
//!
//! `cu_bridge::EventStream::next` blocks until an event arrives, which may be never. Parking a
//! libuv pool thread in it would take one of (by default) four threads away from every other
//! native call, `fs`, `dns` and `crypto` for as long as someone iterates, so each subscription
//! gets a thread of its own instead:
//!
//! * JavaScript asks for one event with [`NativeSubscription::request`]; the thread reads
//!   exactly one, queues it and wakes JavaScript through a threadsafe function; JavaScript
//!   collects it with [`NativeSubscription::take`]. Reading on demand means a slow consumer
//!   buffers nothing here (the daemon drops what a subscriber does not read, and `seq` shows
//!   the gap).
//! * Between requests the thread sleeps on a channel. The threadsafe function is weak, so
//!   neither it nor the sleeping thread keeps the process alive; the JavaScript side holds the
//!   event loop open only while a `next()` is pending.
//! * `close()`, or the garbage collector finalizing an abandoned subscription, closes the
//!   stream (a blocked read returns within `EventStream`'s 50 ms slice) and drops the channel,
//!   which ends the thread and with it the daemon connection.

use napi_derive::napi;

use crate::computer::NativeComputer;
use crate::frame::NativeFrame;

#[cfg(any(unix, windows))]
mod imp {
    use std::collections::VecDeque;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};

    use cu_bridge::EventStream;
    use cu_core::Frame;
    use cu_daemon::Client;
    use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
    use napi::Status;
    use serde_json::Value;

    use crate::computer::camel;
    use crate::error::{panicked, to_napi};

    /// Wakes JavaScript; weak, so it never keeps the event loop alive.
    pub type Wake = ThreadsafeFunction<(), (), (), Status, false, true, 0>;

    /// One answer to one request.
    pub enum Delivery {
        Event {
            json: String,
            frame: Option<Frame>,
        },
        /// The stream has ended (closed, or the error before this was the end of it).
        Done,
        /// The encoded error (see `error::to_napi`), delivered once.
        Failed(String),
    }

    pub struct Shared {
        closed: AtomicBool,
        stream: OnceLock<EventStream>,
        deliveries: Mutex<VecDeque<Delivery>>,
    }

    impl Shared {
        pub fn new() -> Self {
            Self {
                closed: AtomicBool::new(false),
                stream: OnceLock::new(),
                deliveries: Mutex::new(VecDeque::new()),
            }
        }

        pub fn take(&self) -> Option<Delivery> {
            self.deliveries.lock().unwrap_or_else(PoisonError::into_inner).pop_front()
        }

        fn push(&self, delivery: Delivery) {
            self.deliveries.lock().unwrap_or_else(PoisonError::into_inner).push_back(delivery);
        }

        /// Stop the stream from any thread. Idempotent.
        pub fn close(&self) {
            self.closed.store(true, Ordering::SeqCst);
            // Either this sees the stream, or the reader (which stores the stream first and
            // checks the flag second) sees the flag.
            if let Some(stream) = self.stream.get() {
                stream.close();
            }
        }

        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::SeqCst)
        }

        /// Read one event, connecting on first use. `Ok(None)` once closed.
        fn read(&self, client: &Client, request: &Value) -> cu_core::Result<Option<(Value, Option<Frame>)>> {
            if self.is_closed() {
                return Ok(None);
            }
            let stream = match self.stream.get() {
                Some(stream) => stream,
                None => {
                    let opened = EventStream::open(client, request)?;
                    let stream = self.stream.get_or_init(|| opened);
                    if self.is_closed() {
                        stream.close();
                    }
                    stream
                }
            };
            stream.next(None, None)
        }

        /// One request, answered: never panics, and an error ends the stream.
        fn answer(&self, client: &Client, request: &Value) -> Delivery {
            let outcome = catch_unwind(AssertUnwindSafe(|| match self.read(client, request) {
                Ok(Some((event, frame))) => camel(&event).map(|json| Some((json, frame))),
                Ok(None) => Ok(None),
                Err(e) => Err(e),
            }));
            match outcome {
                Ok(Ok(Some((json, frame)))) => Delivery::Event { json, frame },
                Ok(Ok(None)) => Delivery::Done,
                Ok(Err(e)) => {
                    self.close();
                    Delivery::Failed(to_napi(e).reason.clone())
                }
                Err(payload) => {
                    self.close();
                    Delivery::Failed(panicked(payload).reason.clone())
                }
            }
        }
    }

    /// The subscription's own thread: one read per request until the channel is dropped.
    pub fn reader(
        client: Arc<Client>,
        request: Value,
        shared: Arc<Shared>,
        demand: Receiver<()>,
        wake: Wake,
    ) {
        while demand.recv().is_ok() {
            let delivery = shared.answer(&client, &request);
            shared.push(delivery);
            // Not `Ok` once the environment is gone (a terminated worker): nobody is listening.
            if wake.call((), ThreadsafeFunctionCallMode::NonBlocking) != Status::Ok {
                break;
            }
        }
        shared.close();
        // `wake` is dropped here, off the JavaScript thread, which releases the function.
    }

    pub fn start(
        client: Arc<Client>,
        request: Value,
        wake: Wake,
    ) -> std::io::Result<(Arc<Shared>, Sender<()>)> {
        let shared = Arc::new(Shared::new());
        let (sender, receiver) = channel();
        let for_thread = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("cu-subscription".into())
            .spawn(move || reader(client, request, for_thread, receiver, wake))?;
        Ok((shared, sender))
    }
}

/// One event (or the end) of a subscription, as collected by `NativeSubscription.take()`.
#[napi]
pub struct NativeEvent {
    json: Option<String>,
    frame: Option<cu_core::Frame>,
}

#[napi]
impl NativeEvent {
    /// `{"seq": n, "event": "...", "data": ...}` with camelCase keys; null when the stream
    /// has ended.
    #[napi(catch_unwind, getter)]
    pub fn json(&self) -> Option<&str> {
        self.json.as_deref()
    }

    /// The pixels of a frame event, when the subscription's transport delivers them.
    #[napi(catch_unwind)]
    pub fn frame(&self) -> Option<NativeFrame> {
        self.frame.clone().map(NativeFrame::from)
    }
}

/// A daemon subscription read on its own thread. See the module docs for the protocol.
#[napi]
pub struct NativeSubscription {
    #[cfg(any(unix, windows))]
    shared: std::sync::Arc<imp::Shared>,
    #[cfg(any(unix, windows))]
    demand: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

#[napi]
impl NativeSubscription {
    /// Ask for one more event. The wake callback runs when its answer can be taken.
    /// Returns false when the subscription is closed (no answer will come).
    #[napi(catch_unwind)]
    pub fn request(&self) -> bool {
        #[cfg(any(unix, windows))]
        {
            let demand = self.demand.lock().unwrap_or_else(|e| e.into_inner());
            demand.as_ref().is_some_and(|sender| sender.send(()).is_ok())
        }
        #[cfg(not(any(unix, windows)))]
        false
    }

    /// The oldest answer not yet collected: an event, the end (an event whose `json` is
    /// null), or — thrown — the error that ended the stream. Null when nothing is waiting.
    #[napi(catch_unwind)]
    pub fn take(&self) -> napi::Result<Option<NativeEvent>> {
        #[cfg(any(unix, windows))]
        {
            Ok(match self.shared.take() {
                None => None,
                Some(imp::Delivery::Event { json, frame }) => Some(NativeEvent { json: Some(json), frame }),
                Some(imp::Delivery::Done) => Some(NativeEvent { json: None, frame: None }),
                Some(imp::Delivery::Failed(reason)) => return Err(napi::Error::from_reason(reason)),
            })
        }
        #[cfg(not(any(unix, windows)))]
        Ok(None)
    }

    /// End the subscription: the daemon connection closes and the thread exits. Idempotent.
    #[napi(catch_unwind)]
    pub fn close(&self) {
        #[cfg(any(unix, windows))]
        {
            self.shared.close();
            self.demand.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }
}

#[cfg(any(unix, windows))]
impl Drop for NativeSubscription {
    // Runs when the garbage collector finalizes an abandoned subscription, inside an N-API
    // finalizer: nothing may unwind out of it.
    fn drop(&mut self) {
        let shared = std::sync::Arc::clone(&self.shared);
        if let Err(payload) = std::panic::catch_unwind(move || shared.close()) {
            std::mem::forget(payload);
        }
    }
}

#[napi]
impl NativeComputer {
    /// Subscribe to daemon events. `request` is a JSON array of topics or a subscribe request;
    /// `wake` is called (with no arguments) whenever an answer can be taken. Only a
    /// daemon-connected computer has events: anything else is `unsupported`.
    #[napi(catch_unwind)]
    pub fn subscribe(
        &self,
        request: String,
        wake: napi::bindgen_prelude::Function<'_, (), ()>,
    ) -> napi::Result<NativeSubscription> {
        #[cfg(any(unix, windows))]
        {
            use crate::error::{invalid, to_napi};
            let Some(client) = self.client.clone() else {
                return Err(to_napi(cu_core::Error::Unsupported(
                    "events need a daemon-connected computer (Computer.connect)".into(),
                )));
            };
            let request = crate::bridge::value(Some(&request), "subscribe")?;
            cu_bridge::subscribe_request(&request).map_err(to_napi)?;
            let wake = wake.build_threadsafe_function::<()>().weak::<true>().build()?;
            let (shared, sender) = imp::start(client, request, wake)
                .map_err(|e| invalid(format!("cannot start the subscription thread: {e}")))?;
            Ok(NativeSubscription { shared, demand: std::sync::Mutex::new(Some(sender)) })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (request, wake);
            Err(crate::error::to_napi(cu_core::Error::Unsupported(
                "the daemon client needs Unix-domain sockets (Unix, or Windows 10 1803+)".into(),
            )))
        }
    }
}
