//! Event subscriptions and the watcher thread that serves them.
//!
//! The watcher polls the backend for subscriptions to `frames`, `focus` and `apps`, at each
//! subscription's interval. When the embedding process can tell the daemon that something
//! changed ([`ServerHandle::notify`](super::ServerHandle::notify), e.g. from a capture stream's
//! frame callback or an `NSWorkspace` notification), the affected subscriptions are checked at
//! once and polling for that topic relaxes to a slow safety net.
//!
//! Within one tick, every backend call is made at most once per distinct argument: subscribers
//! with identical capture options share one capture (and, through the frame ring's reuse
//! check, one copy into shared memory), and all `focus` / `apps` subscribers share one query.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use cu_core::{AppInfo, CaptureOptions, Frame, Pid};

use crate::proto::{Event, Topic, Transport};

use super::conn::{Conn, SubKey};
use super::{lock, Shared};

pub(super) const TOPIC_FRAMES: u8 = 1;
pub(super) const TOPIC_FOCUS: u8 = 2;
pub(super) const TOPIC_APPS: u8 = 4;
pub(super) const TOPIC_KILL: u8 = 8;
pub(super) const TOPICS_POLLED: u8 = TOPIC_FRAMES | TOPIC_FOCUS | TOPIC_APPS;
/// Not a topic: set in `Shared::dirty` when a subscription was activated.
pub(super) const SUBS_CHANGED: u8 = 0x80;

pub(super) fn topic_bit(topic: Topic) -> u8 {
    match topic {
        Topic::Frames => TOPIC_FRAMES,
        Topic::Focus => TOPIC_FOCUS,
        Topic::Apps => TOPIC_APPS,
        Topic::KillSwitch => TOPIC_KILL,
    }
}

/// Something the embedding process knows has changed; see
/// [`ServerHandle::notify`](super::ServerHandle::notify).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Change {
    /// The screen contents changed (a capture stream delivered a new frame).
    Frame,
    /// The frontmost application changed.
    Focus,
    /// An application launched or terminated.
    Apps,
}

impl Change {
    pub(super) fn bit(self) -> u8 {
        match self {
            Change::Frame => TOPIC_FRAMES,
            Change::Focus => TOPIC_FOCUS,
            Change::Apps => TOPIC_APPS,
        }
    }
}

pub(super) struct SubState {
    pub(super) next_due: Instant,
    pub(super) last_frame: Option<(u64, SystemTime)>,
    pub(super) front: Option<Pid>,
    pub(super) apps: Option<Vec<AppInfo>>,
}

pub(super) struct Sub {
    pub(super) id: u64,
    pub(super) conn: Arc<Conn>,
    pub(super) topics: u8,
    pub(super) interval: Duration,
    pub(super) capture: CaptureOptions,
    pub(super) transport: Transport,
    pub(super) seq: AtomicU64,
    pub(super) active: AtomicBool,
    pub(super) state: Mutex<SubState>,
}

impl Sub {
    pub(super) fn key(&self) -> SubKey<'_> {
        SubKey { id: self.id, seq: &self.seq, active: &self.active }
    }
}

impl Shared {
    /// Queue `event` for `sub`'s connection; never blocks on the socket.
    pub(super) fn send_event(&self, sub: &Sub, event: Event, blob: Option<Arc<[u8]>>) {
        if sub.conn.enqueue(sub.key(), event, blob, self.outbox_limits()) {
            self.counters.events_sent.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Backend answers gathered once per tick and shared by every subscription.
#[derive(Default)]
struct Tick {
    captures: Vec<(CaptureOptions, Option<Frame>)>,
    front: Option<Option<AppInfo>>,
    apps: Option<Option<Vec<AppInfo>>>,
}

impl Tick {
    fn capture(&mut self, shared: &Shared, options: &CaptureOptions) -> Option<Frame> {
        if let Some((_, frame)) = self.captures.iter().find(|(o, _)| o == options) {
            return frame.clone();
        }
        let frame = shared.backend.screen.capture(options).ok();
        self.captures.push((*options, frame.clone()));
        frame
    }

    fn front(&mut self, shared: &Shared) -> Option<AppInfo> {
        self.front.get_or_insert_with(|| shared.backend.apps.frontmost_app().ok()).clone()
    }

    fn apps(&mut self, shared: &Shared) -> Option<Vec<AppInfo>> {
        self.apps.get_or_insert_with(|| shared.backend.apps.running_apps().ok()).clone()
    }
}

/// How often `sub` is polled when nothing is pushed: its own interval, relaxed to the push
/// fallback once the host has notified every polled topic it covers.
fn effective_interval(shared: &Shared, sub: &Sub) -> Duration {
    let polled = sub.topics & TOPICS_POLLED;
    let pushed = shared.pushed.load(Ordering::Relaxed);
    if polled != 0 && polled & pushed == polled {
        sub.interval.max(shared.config.push_fallback_interval)
    } else {
        sub.interval
    }
}

/// The watcher thread's body.
pub(super) fn watch(shared: &Shared) {
    let mut subs = lock(&shared.subs);
    loop {
        if shared.shutdown.load(Ordering::SeqCst) {
            return;
        }
        let polled: Vec<Arc<Sub>> = subs
            .iter()
            .filter(|s| s.topics & TOPICS_POLLED != 0 && s.active.load(Ordering::Acquire))
            .cloned()
            .collect();
        if polled.is_empty() {
            shared.dirty.store(0, Ordering::Relaxed);
            subs = shared.subs_changed.wait(subs).unwrap_or_else(|e| e.into_inner());
            continue;
        }
        drop(subs);
        let dirty = shared.dirty.swap(0, Ordering::AcqRel);
        let now = Instant::now();
        let mut tick = Tick::default();
        let mut next_wake = now + Duration::from_secs(3600);
        for sub in &polled {
            let due = poll_subscription(shared, sub, now, dirty, &mut tick);
            next_wake = next_wake.min(due);
        }
        subs = lock(&shared.subs);
        if shared.shutdown.load(Ordering::SeqCst) {
            return;
        }
        if shared.dirty.load(Ordering::Acquire) != 0 {
            continue;
        }
        let wait = next_wake.saturating_duration_since(Instant::now()).max(Duration::from_micros(200));
        subs = shared.subs_changed.wait_timeout(subs, wait).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// Check `sub` if it is due (or if `dirty` names one of its topics); returns when it is next due.
fn poll_subscription(shared: &Shared, sub: &Sub, now: Instant, dirty: u8, tick: &mut Tick) -> Instant {
    let mut state = lock(&sub.state);
    let mut topics = sub.topics & dirty & TOPICS_POLLED;
    if now >= state.next_due {
        topics |= sub.topics & TOPICS_POLLED;
        state.next_due = now + effective_interval(shared, sub);
    }
    if topics == 0 || !sub.active.load(Ordering::Acquire) {
        return state.next_due;
    }

    if topics & TOPIC_FRAMES != 0 {
        if let Some(frame) = tick.capture(shared, &sub.capture) {
            let key = (frame.sequence, frame.captured_at);
            if state.last_frame != Some(key) {
                state.last_frame = Some(key);
                let shm_ok = sub.conn.shm.load(Ordering::Relaxed);
                let transport = match sub.transport {
                    Transport::Auto if shm_ok => Transport::Shm,
                    Transport::Auto => Transport::None,
                    other => other,
                };
                // A frame too big for a slot degrades to metadata rather than going missing.
                let delivered = shared
                    .deliver(&frame, transport, &sub.conn)
                    .or_else(|_| shared.deliver(&frame, Transport::None, &sub.conn));
                if let Ok((info, blob)) = delivered {
                    shared.send_event(sub, Event::Frame(info), blob);
                }
            }
        }
    }
    if topics & TOPIC_FOCUS != 0 {
        if let Some(app) = tick.front(shared) {
            if state.front != Some(app.pid) {
                state.front = Some(app.pid);
                shared.send_event(sub, Event::FocusChanged { app }, None);
            }
        }
    }
    if topics & TOPIC_APPS != 0 {
        if let Some(apps) = tick.apps(shared) {
            if let Some(before) = &state.apps {
                for app in apps.iter().filter(|a| !before.iter().any(|b| b.pid == a.pid)) {
                    shared.send_event(sub, Event::AppLaunched { app: app.clone() }, None);
                }
                for app in before.iter().filter(|b| !apps.iter().any(|a| a.pid == b.pid)) {
                    shared.send_event(sub, Event::AppTerminated { app: app.clone() }, None);
                }
            }
            state.apps = Some(apps);
        }
    }
    state.next_due
}
