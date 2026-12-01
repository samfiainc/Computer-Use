//! Change events: one fan-out between whatever can observe the machine and whatever waits on it.
//!
//! On the real machine three sources feed it — the capture stream (new frames with their
//! dirty rectangles), an accessibility observer on the frontmost application, and the app /
//! window monitor. Every signal goes to
//!
//! * the `cu-wait` hub behind [`Computer::waiter`](crate::Computer::waiter), so `settle`,
//!   `act`, `step` and the `wait_*` methods sleep until something happens instead of polling
//!   (`wait` feature);
//! * region hubs, which only hear about frames whose dirty rectangles touch their region;
//! * every daemon this computer hosts, through `ServerHandle::notify` (`daemon` feature).
//!
//! Nothing is subscribed until the first wait (or the first hosted daemon), and with a mock,
//! a daemon client or a custom backend nothing is subscribed at all: waits poll, as before.
//! Linux's local helper currently has no event stream, so its waits also poll.
//! [`ChangeFeed`] lets a custom backend push its own events.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(feature = "wait")]
use std::sync::Weak;
use std::sync::{Arc, Mutex, MutexGuard};
#[cfg(not(target_os = "linux"))]
use std::time::{Duration, Instant};

#[cfg(not(target_os = "linux"))]
use cu_core::ScreenCapture;
use cu_core::{CaptureOptions, Rect};
#[cfg(any(not(target_os = "linux"), feature = "wait"))]
use cu_core::Pid;

use crate::system::System;

/// How long to leave a source alone after it refused to start.
#[cfg(not(target_os = "linux"))]
const RETRY_AFTER: Duration = Duration::from_secs(2);
/// Accessibility observers kept at once; the least recently registered goes first.
#[cfg(not(target_os = "linux"))]
const MAX_AX_WATCHES: usize = 8;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One change, in the facade's own terms, so the fan-out exists with or without `cu-wait`.
#[cfg(any(not(target_os = "linux"), feature = "wait"))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Signal {
    /// New pixels. `dirty` is where, in global points; `None` when the source cannot say.
    Screen { dirty: Option<Rect> },
    /// The accessibility tree of `pid` changed.
    Accessibility { pid: Option<Pid> },
    /// Keyboard focus moved.
    Focus { pid: Option<Pid> },
    /// A window appeared, went away, moved or was resized.
    Windows,
    /// An application launched or exited.
    Apps,
    /// Another application came to the front.
    Frontmost,
}

/// Which change notifications are live for a [`Computer`](crate::Computer), and how many have
/// arrived. See [`Computer::event_status`](crate::Computer::event_status).
///
/// ```
/// let computer = computer_use::Computer::mock();
/// // A mock has no event sources: waits poll.
/// assert!(!computer.event_status().any());
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EventStatus {
    /// Frame notifications are live: settles sleep until the capture stream delivers a
    /// changed frame, and sample only to confirm.
    pub screen: bool,
    /// An accessibility observer is registered for the frontmost application.
    pub accessibility: bool,
    /// App, frontmost-app and window-list notifications are live.
    pub apps: bool,
    /// Frame notifications received.
    pub screen_events: u64,
    /// Accessibility notifications received (focus changes included).
    pub accessibility_events: u64,
    /// App, frontmost-app and window notifications received.
    pub app_events: u64,
}

impl EventStatus {
    /// Whether any source is live.
    pub fn any(&self) -> bool {
        self.screen || self.accessibility || self.apps
    }
}

/// What the window server said was redrawn since [`Events::dirty_mark`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Dirty {
    /// Frame notifications since the mark.
    pub events: u64,
    /// Union of their dirty rectangles; `None` when there were none or one had no extent.
    pub bounds: Option<Rect>,
}

#[derive(Default)]
struct DirtyLog {
    events: u64,
    bounds: Option<Rect>,
    unknown: bool,
}

#[cfg(feature = "wait")]
struct Tap {
    hub: Weak<cu_wait::ChangeHub>,
    region: Rect,
}

/// What keeps the real machine's sources subscribed.
#[derive(Default)]
struct Sources {
    #[cfg(not(target_os = "linux"))]
    apps: Option<cu_apps::Subscription>,
    #[cfg(not(target_os = "linux"))]
    screen_callback: Option<cu_capture::ChangeSubscription>,
    /// Keeps the capture stream running (and so delivering) between waits.
    #[cfg(not(target_os = "linux"))]
    screen_pin: Option<cu_capture::ChangeSignal>,
    #[cfg(not(target_os = "linux"))]
    screen_retry: Option<Instant>,
    #[cfg(not(target_os = "linux"))]
    ax: Vec<(Pid, cu_ax::ChangeCallback)>,
    #[cfg(not(target_os = "linux"))]
    ax_retry: Option<(Pid, Instant)>,
}

#[derive(Default)]
struct Counters {
    screen: AtomicU64,
    accessibility: AtomicU64,
    apps: AtomicU64,
}

/// The fan-out. Shared by every clone of a computer; sources hold it weakly.
pub(crate) struct Events {
    /// False when the builder switched event sources off: nothing is ever subscribed.
    enabled: bool,
    #[cfg(feature = "wait")]
    hub: Arc<cu_wait::ChangeHub>,
    #[cfg(feature = "wait")]
    taps: Mutex<Vec<Tap>>,
    dirty: Mutex<DirtyLog>,
    counters: Counters,
    sources: Mutex<Sources>,
    /// The frontmost application may have changed since its observer was registered.
    #[cfg(not(target_os = "linux"))]
    ax_stale: AtomicBool,
    screen_live: AtomicBool,
    ax_live: AtomicBool,
    apps_live: AtomicBool,
    #[cfg(all(feature = "daemon", any(unix, windows)))]
    servers: Mutex<Vec<cu_daemon::ServerHandle>>,
}

impl Events {
    pub(crate) fn new(enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            enabled,
            #[cfg(feature = "wait")]
            hub: cu_wait::ChangeHub::new(),
            #[cfg(feature = "wait")]
            taps: Mutex::new(Vec::new()),
            dirty: Mutex::default(),
            counters: Counters::default(),
            sources: Mutex::default(),
            #[cfg(not(target_os = "linux"))]
            ax_stale: AtomicBool::new(true),
            screen_live: AtomicBool::new(false),
            ax_live: AtomicBool::new(false),
            apps_live: AtomicBool::new(false),
            #[cfg(all(feature = "daemon", any(unix, windows)))]
            servers: Mutex::new(Vec::new()),
        })
    }

    /// The hub waits sleep on.
    #[cfg(feature = "wait")]
    pub(crate) fn hub(&self) -> &Arc<cu_wait::ChangeHub> {
        &self.hub
    }

    pub(crate) fn status(&self) -> EventStatus {
        EventStatus {
            screen: self.screen_live.load(Ordering::Acquire),
            accessibility: self.ax_live.load(Ordering::Acquire),
            apps: self.apps_live.load(Ordering::Acquire),
            screen_events: self.counters.screen.load(Ordering::Relaxed),
            accessibility_events: self.counters.accessibility.load(Ordering::Relaxed),
            app_events: self.counters.apps.load(Ordering::Relaxed),
        }
    }

    /// Whether frame notifications drive settles right now.
    pub(crate) fn screen_live(&self) -> bool {
        self.screen_live.load(Ordering::Acquire)
    }

    /// Deliver one signal to every consumer. Called from the sources' own threads: a few
    /// atomic operations and uncontended locks, never a wait.
    #[cfg(any(not(target_os = "linux"), feature = "wait"))]
    pub(crate) fn publish(&self, signal: Signal) {
        match signal {
            Signal::Screen { dirty } => {
                self.counters.screen.fetch_add(1, Ordering::Relaxed);
                let mut log = lock(&self.dirty);
                log.events += 1;
                match dirty {
                    Some(rect) => log.bounds = Some(log.bounds.map_or(rect, |all| all.union(&rect))),
                    None => log.unknown = true,
                }
            }
            Signal::Accessibility { .. } | Signal::Focus { .. } => {
                self.counters.accessibility.fetch_add(1, Ordering::Relaxed);
            }
            Signal::Windows | Signal::Apps => {
                self.counters.apps.fetch_add(1, Ordering::Relaxed);
            }
            Signal::Frontmost => {
                self.counters.apps.fetch_add(1, Ordering::Relaxed);
                // Its observer is registered by the next wait, not on the monitor's thread.
                #[cfg(not(target_os = "linux"))]
                self.ax_stale.store(true, Ordering::Release);
            }
        }
        #[cfg(feature = "wait")]
        self.publish_to_hubs(signal);
        #[cfg(all(feature = "daemon", any(unix, windows)))]
        self.publish_to_servers(signal);
    }

    #[cfg(feature = "wait")]
    fn publish_to_hubs(&self, signal: Signal) {
        use cu_wait::{ChangeEvent, ChangeKind};
        let with_pid = |event: ChangeEvent, pid: Option<Pid>| match pid {
            Some(pid) => event.with_pid(pid),
            None => event,
        };
        let event = match signal {
            Signal::Screen { dirty: Some(rect) } => ChangeEvent::new(ChangeKind::Screen).with_rect(rect),
            Signal::Screen { dirty: None } => ChangeEvent::new(ChangeKind::Screen),
            Signal::Accessibility { pid } => with_pid(ChangeEvent::new(ChangeKind::Accessibility), pid),
            Signal::Focus { pid } => with_pid(ChangeEvent::new(ChangeKind::Focus), pid),
            Signal::Windows => ChangeEvent::new(ChangeKind::Windows),
            Signal::Apps => ChangeEvent::new(ChangeKind::Apps),
            Signal::Frontmost => ChangeEvent::new(ChangeKind::FrontmostApp),
        };
        self.hub.publish(event);
        if let Signal::Screen { dirty } = signal {
            let mut taps = lock(&self.taps);
            if !taps.is_empty() {
                taps.retain(|tap| match tap.hub.upgrade() {
                    Some(hub) => {
                        // A frame of unknown extent may have touched anything.
                        let touches = match dirty {
                            Some(rect) => rect.intersects(&tap.region),
                            None => true,
                        };
                        if touches {
                            hub.publish(event);
                        }
                        true
                    }
                    None => false,
                });
            }
        }
    }

    #[cfg(all(feature = "daemon", any(unix, windows), any(not(target_os = "linux"), feature = "wait")))]
    fn publish_to_servers(&self, signal: Signal) {
        let change = match signal {
            Signal::Screen { .. } => cu_daemon::Change::Frame,
            Signal::Frontmost => cu_daemon::Change::Focus,
            Signal::Apps => cu_daemon::Change::Apps,
            _ => return,
        };
        let mut servers = lock(&self.servers);
        if !servers.is_empty() {
            servers.retain(|server| !server.is_shutting_down());
            servers.iter().for_each(|server| server.notify(change));
        }
    }

    /// Start telling `server` about changes, until it shuts down.
    #[cfg(all(feature = "daemon", any(unix, windows)))]
    pub(crate) fn add_server(&self, server: cu_daemon::ServerHandle) {
        lock(&self.servers).push(server);
    }

    /// Forget what was redrawn so far.
    pub(crate) fn dirty_mark(&self) {
        *lock(&self.dirty) = DirtyLog::default();
    }

    /// What was redrawn since the last [`dirty_mark`](Self::dirty_mark).
    pub(crate) fn dirty_since_mark(&self) -> Dirty {
        let log = lock(&self.dirty);
        Dirty { events: log.events, bounds: if log.unknown { None } else { log.bounds } }
    }

    /// A hub that only hears about frames touching `region`, for a settle that watches just
    /// that region: redraws elsewhere on the display do not wake it. `None` while frame
    /// notifications are not live (the settle then polls the region).
    #[cfg(feature = "wait")]
    pub(crate) fn region_hub(&self, region: Rect) -> Option<Arc<cu_wait::ChangeHub>> {
        if !self.hub.pushed().contains(cu_wait::ChangeKind::Screen) {
            return None;
        }
        let hub = cu_wait::ChangeHub::new();
        hub.declare(cu_wait::ChangeKinds::SCREEN);
        lock(&self.taps).push(Tap { hub: Arc::downgrade(&hub), region });
        Some(hub)
    }

    /// Mark `kinds` as pushed reliably by a [`ChangeFeed`].
    #[cfg(feature = "wait")]
    fn declare(&self, kinds: cu_wait::ChangeKinds) {
        use cu_wait::ChangeKind;
        self.hub.declare(kinds);
        if kinds.contains(ChangeKind::Screen) {
            self.screen_live.store(true, Ordering::Release);
        }
        if kinds.contains(ChangeKind::Accessibility) {
            self.ax_live.store(true, Ordering::Release);
        }
        if kinds.intersects(
            cu_wait::ChangeKinds::WINDOWS | cu_wait::ChangeKinds::APPS | cu_wait::ChangeKinds::FRONTMOST_APP,
        ) {
            self.apps_live.store(true, Ordering::Release);
        }
    }

    /// Subscribe to the app and window monitor and to frame deliveries, without starting a
    /// capture stream: what a hosted daemon needs. Idempotent.
    #[cfg(all(feature = "daemon", any(unix, windows)))]
    pub(crate) fn connect_passive(self: &Arc<Self>, system: &System) {
        if !self.enabled {
            return;
        }
        let mut sources = lock(&self.sources);
        self.connect_apps(&mut sources, system);
        self.connect_frames(&mut sources, system);
    }

    /// Bring every source up to date for a wait that is about to start: subscribe what is
    /// not subscribed yet, restart a capture stream that stopped, and follow the frontmost
    /// application with the accessibility observer. Cheap when nothing needs doing.
    pub(crate) fn connect(self: &Arc<Self>, system: &System, capture: &CaptureOptions) {
        if !self.enabled {
            return;
        }
        let mut sources = lock(&self.sources);
        self.connect_apps(&mut sources, system);
        self.connect_frames(&mut sources, system);
        self.pin_stream(&mut sources, system, capture);
        self.follow_frontmost(&mut sources, system);
    }

    #[cfg(target_os = "linux")]
    fn connect_apps(self: &Arc<Self>, _sources: &mut Sources, _system: &System) {}

    #[cfg(not(target_os = "linux"))]
    fn connect_apps(self: &Arc<Self>, sources: &mut Sources, system: &System) {
        if sources.apps.is_some() {
            return;
        }
        use cu_apps::{Change, ChangeMask};
        let events = Arc::downgrade(self);
        let mask = ChangeMask::FRONTMOST | ChangeMask::APPS | ChangeMask::WINDOWS;
        sources.apps = Some(system.apps.changes().subscribe(mask, move |event| {
            let Some(events) = events.upgrade() else { return };
            events.publish(match event.change {
                Change::FrontmostChanged { .. } => Signal::Frontmost,
                Change::WindowsChanged => Signal::Windows,
                _ => Signal::Apps,
            });
        }));
        self.apps_live.store(true, Ordering::Release);
        #[cfg(feature = "wait")]
        self.hub.declare(
            cu_wait::ChangeKinds::FRONTMOST_APP | cu_wait::ChangeKinds::APPS | cu_wait::ChangeKinds::WINDOWS,
        );
    }

    #[cfg(target_os = "linux")]
    fn connect_frames(self: &Arc<Self>, _sources: &mut Sources, _system: &System) {}

    #[cfg(not(target_os = "linux"))]
    fn connect_frames(self: &Arc<Self>, sources: &mut Sources, system: &System) {
        if sources.screen_callback.is_some() {
            return;
        }
        let events = Arc::downgrade(self);
        sources.screen_callback = Some(system.capture.on_change(move |change| {
            let Some(events) = events.upgrade() else { return };
            // Rectangles are only trusted when the window server reported some.
            let dirty =
                change.dirty.as_deref().filter(|rects| !rects.is_empty()).map(|_| change.dirty_bounds());
            events.publish(Signal::Screen { dirty });
        }));
    }

    /// Keep the stream behind `capture` running, so frames keep arriving between captures.
    /// Only then may a settle trust the absence of frame events.
    #[cfg(target_os = "linux")]
    fn pin_stream(&self, _sources: &mut Sources, _system: &System, _capture: &CaptureOptions) {}

    #[cfg(not(target_os = "linux"))]
    fn pin_stream(&self, sources: &mut Sources, system: &System, capture: &CaptureOptions) {
        if sources.screen_pin.as_ref().is_some_and(|pin| !pin.is_stopped()) {
            return;
        }
        // The stream ended (displays reconfigured, window closed) or never started.
        sources.screen_pin = None;
        let now = Instant::now();
        if sources.screen_retry.is_some_and(|at| now < at) {
            return;
        }
        // Asked through the trait; a capturer that cannot tell defers to the process-wide
        // check. Neither prompts, and without the permission no stream is attempted.
        let permitted =
            ScreenCapture::has_permission(&*system.capture).unwrap_or_else(cu_capture::has_permission);
        match permitted.then(|| system.capture.watch(capture)) {
            Some(Ok(pin)) => {
                sources.screen_pin = Some(pin);
                sources.screen_retry = None;
                self.screen_live.store(true, Ordering::Release);
                #[cfg(feature = "wait")]
                self.hub.declare(cu_wait::ChangeKinds::SCREEN);
            }
            // No permission, streaming switched off, or the stream would not start: settles
            // keep sampling on their own, which is always correct.
            _ => sources.screen_retry = Some(now + RETRY_AFTER),
        }
    }

    #[cfg(target_os = "linux")]
    fn follow_frontmost(self: &Arc<Self>, _sources: &mut Sources, _system: &System) {}

    #[cfg(not(target_os = "linux"))]
    fn follow_frontmost(self: &Arc<Self>, sources: &mut Sources, system: &System) {
        use cu_core::{Accessibility, AppControl};
        if !self.ax_stale.swap(false, Ordering::AcqRel) {
            return;
        }
        if !system.ax.is_trusted() {
            // Look again at the next wait: the permission may have been granted meanwhile.
            self.ax_stale.store(true, Ordering::Release);
            return;
        }
        let Ok(front) = system.apps.frontmost_app() else {
            self.ax_stale.store(true, Ordering::Release);
            return;
        };
        let pid = front.pid;
        if sources.ax.iter().any(|(watched, _)| *watched == pid) {
            return;
        }
        let now = Instant::now();
        if sources.ax_retry.is_some_and(|(refused, at)| refused == pid && now < at) {
            return;
        }
        let events = Arc::downgrade(self);
        let registered = system.ax.on_change(pid, cu_ax::ChangeMask::ALL, move |event| {
            use cu_ax::ChangeKind as Kind;
            let Some(events) = events.upgrade() else { return };
            let pid = Some(event.pid);
            events.publish(Signal::Accessibility { pid });
            match event.kind {
                Kind::FocusChanged => events.publish(Signal::Focus { pid }),
                Kind::WindowCreated | Kind::WindowMoved | Kind::WindowResized | Kind::WindowMinimized => {
                    events.publish(Signal::Windows)
                }
                _ => {}
            }
        });
        match registered {
            Ok(callback) => {
                if sources.ax.len() >= MAX_AX_WATCHES {
                    sources.ax.remove(0);
                }
                sources.ax.push((pid, callback));
                self.ax_live.store(true, Ordering::Release);
                #[cfg(feature = "wait")]
                self.hub.declare(cu_wait::ChangeKinds::ACCESSIBILITY | cu_wait::ChangeKinds::FOCUS);
            }
            // The application accepts no observer. Waits on it fall back to the screen
            // events and the fallback poll.
            Err(_) => sources.ax_retry = Some((pid, now + RETRY_AFTER)),
        }
    }
}

/// Pushes change events into a [`Computer`](crate::Computer) from outside: how a custom
/// backend, a test, or anything else that can observe the machine makes this computer's waits
/// event-driven. Get one from [`Computer::change_feed`](crate::Computer::change_feed).
///
/// Events pushed here reach the same consumers as the built-in sources: the waiter's hub,
/// region settles (frame events are filtered by their rectangle) and hosted daemons.
///
/// ```
/// use computer_use::wait::{ChangeEvent, ChangeKind, ChangeKinds};
/// use computer_use::{Computer, Rect};
///
/// let computer = Computer::mock();
/// let feed = computer.change_feed();
/// // Promise that every screen change will be announced; settles now sleep on the feed.
/// feed.declare(ChangeKinds::SCREEN);
/// feed.push(ChangeEvent::new(ChangeKind::Screen).with_rect(Rect::new(0.0, 0.0, 40.0, 20.0)));
/// assert!(computer.event_status().screen);
/// assert_eq!(computer.event_status().screen_events, 1);
/// ```
#[cfg(feature = "wait")]
#[derive(Clone)]
pub struct ChangeFeed {
    events: Arc<Events>,
}

#[cfg(feature = "wait")]
impl ChangeFeed {
    pub(crate) fn new(events: Arc<Events>) -> Self {
        Self { events }
    }

    /// Deliver one event. Callable from any thread; never blocks on a waiter.
    pub fn push(&self, event: impl Into<cu_wait::ChangeEvent>) {
        use cu_wait::ChangeKind;
        let event = event.into();
        self.events.publish(match event.kind {
            ChangeKind::Screen => Signal::Screen { dirty: event.rect },
            ChangeKind::Accessibility => Signal::Accessibility { pid: event.pid },
            ChangeKind::Focus => Signal::Focus { pid: event.pid },
            ChangeKind::Windows => Signal::Windows,
            ChangeKind::Apps => Signal::Apps,
            ChangeKind::FrontmostApp => Signal::Frontmost,
            // A kind added to cu-wait later: wake waiters, tell nobody else.
            _ => return self.events.hub.publish(event),
        });
    }

    /// Promise that `kinds` are pushed reliably. Waits that depend only on declared kinds
    /// stop polling and trust the absence of events (apart from a slow fallback poll), so
    /// declare a kind only if its events are never missed in normal operation.
    pub fn declare(&self, kinds: cu_wait::ChangeKinds) {
        self.events.declare(kinds);
    }
}

#[cfg(feature = "wait")]
impl std::fmt::Debug for ChangeFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeFeed").field("status", &self.events.status()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_log_unions_rectangles_and_gives_up_on_unknown_extents() {
        let events = Events::new(true);
        assert_eq!(events.dirty_since_mark(), Dirty::default());
        events.publish(Signal::Screen { dirty: Some(Rect::new(0.0, 0.0, 10.0, 10.0)) });
        events.publish(Signal::Screen { dirty: Some(Rect::new(20.0, 20.0, 10.0, 10.0)) });
        let dirty = events.dirty_since_mark();
        assert_eq!((dirty.events, dirty.bounds), (2, Some(Rect::new(0.0, 0.0, 30.0, 30.0))));

        events.publish(Signal::Screen { dirty: None });
        assert_eq!(events.dirty_since_mark(), Dirty { events: 3, bounds: None });

        events.dirty_mark();
        assert_eq!(events.dirty_since_mark(), Dirty::default());
        assert_eq!(events.status().screen_events, 3, "the counters are not reset by a mark");
    }

    #[test]
    fn nothing_is_live_until_a_source_says_so() {
        let events = Events::new(true);
        events.publish(Signal::Windows);
        events.publish(Signal::Frontmost);
        events.publish(Signal::Focus { pid: Some(7) });
        let status = events.status();
        assert!(!status.any());
        assert_eq!((status.app_events, status.accessibility_events), (2, 1));
    }

    #[cfg(feature = "wait")]
    #[test]
    fn region_hubs_only_hear_frames_that_touch_them() {
        use cu_wait::{ChangeKind, ChangeKinds};
        let events = Events::new(true);
        let region = Rect::new(100.0, 100.0, 50.0, 50.0);
        assert!(events.region_hub(region).is_none(), "frame events are not live yet");

        ChangeFeed::new(events.clone()).declare(ChangeKinds::SCREEN);
        let hub = events.region_hub(region).expect("frame events are live");
        assert!(hub.pushed().contains(ChangeKind::Screen));
        let mut cursor = hub.cursor();
        let mut everything = events.hub().cursor();

        events.publish(Signal::Screen { dirty: Some(Rect::new(0.0, 0.0, 20.0, 20.0)) });
        assert!(hub.poll(&mut cursor).is_empty(), "a redraw elsewhere is not this region's business");
        assert!(events.hub().poll(&mut everything).contains(ChangeKind::Screen));

        events.publish(Signal::Screen { dirty: Some(Rect::new(120.0, 120.0, 5.0, 5.0)) });
        assert!(hub.poll(&mut cursor).contains(ChangeKind::Screen));
        events.publish(Signal::Screen { dirty: None });
        assert!(hub.poll(&mut cursor).contains(ChangeKind::Screen), "unknown extent may be anywhere");
        events.publish(Signal::Windows);
        assert!(hub.poll(&mut cursor).is_empty(), "only frames are forwarded");

        drop(hub);
        events.publish(Signal::Screen { dirty: None });
        assert!(lock(&events.taps).is_empty(), "a finished settle leaves no tap behind");
    }

    #[test]
    fn a_disabled_fan_out_still_carries_pushed_events() {
        let events = Events::new(false);
        events.publish(Signal::Apps);
        assert_eq!(events.status().app_events, 1);
        assert!(!events.status().any());
    }
}
