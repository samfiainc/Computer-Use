//! [`ComputerBuilder`]: choose where the computer lives and what wraps it.

#[cfg(any(feature = "safety", all(feature = "daemon", any(unix, windows))))]
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_core::{Backend, CaptureOptions, Result, TreeOptions};
use cu_image::EncodeOptions;
use cu_observe::ObserveOptions;

use crate::computer::{Computer, Inner, Mode};
use crate::settle::SettleOptions;
use crate::system::{System, SystemConfig};

enum Source {
    System,
    Mock(MockComputer),
    Backend(Backend),
    #[cfg(all(feature = "daemon", any(unix, windows)))]
    Daemon(cu_daemon::ClientOptions),
}

#[cfg(feature = "safety")]
struct SharedConfirmer(Arc<dyn cu_safety::Confirmer>);

#[cfg(feature = "safety")]
impl cu_safety::Confirmer for SharedConfirmer {
    fn confirm(&self, request: &cu_safety::ConfirmRequest<'_>) -> bool {
        self.0.confirm(request)
    }
}

/// Configures and builds a [`Computer`].
///
/// Pick one source — the real machine (the default), [`mock`](Self::mock), a running
/// [`daemon`](Self::daemon), or any [`backend`](Self::backend) — then optionally layer a
/// safety [`policy`](Self::policy) and a [recording](Self::record_to) around it. The layers
/// apply to every source, so a policy can be tested against the mock.
///
/// ```
/// use std::time::Duration;
/// use computer_use::{Computer, SettleOptions};
///
/// let computer = Computer::builder()
///     .mock()
///     .settle(SettleOptions::with_timeout(Duration::from_millis(500)))
///     .auto_settle(true)
///     .build()?;
/// computer.click((320.0, 410.0))?; // returns once the (mock) screen is stable
/// # Ok::<(), computer_use::core::Error>(())
/// ```
#[must_use = "a builder does nothing until `build` is called"]
pub struct ComputerBuilder {
    source: Source,
    system: SystemConfig,
    capture_options: CaptureOptions,
    encode: EncodeOptions,
    tree: TreeOptions,
    observe: ObserveOptions,
    settle: SettleOptions,
    auto_settle: bool,
    poll_interval: Option<Duration>,
    event_fallback: Duration,
    event_driven: bool,
    #[cfg(feature = "wait")]
    clock: Option<std::sync::Arc<dyn cu_wait::Clock>>,
    drag_duration: Duration,
    #[cfg(feature = "kill-switch")]
    watch: Option<cu_safety::WatchConfig>,
    #[cfg(feature = "record")]
    keep_text: Option<bool>,
    #[cfg(feature = "safety")]
    policy: Option<cu_safety::Policy>,
    #[cfg(feature = "safety")]
    confirmer: Option<Arc<dyn cu_safety::Confirmer>>,
    #[cfg(feature = "safety")]
    dry_run: Option<bool>,
    #[cfg(feature = "safety")]
    abort: Option<cu_safety::AbortHandle>,
    #[cfg(feature = "record")]
    record: Option<(cu_record::Sink, cu_record::RecordOptions)>,
}

impl Default for ComputerBuilder {
    fn default() -> Self {
        Self {
            source: Source::System,
            system: SystemConfig::new(),
            capture_options: CaptureOptions::default(),
            encode: EncodeOptions::default(),
            tree: TreeOptions::default(),
            observe: ObserveOptions::default(),
            settle: SettleOptions::default(),
            auto_settle: false,
            poll_interval: None,
            event_fallback: Duration::from_millis(250),
            event_driven: true,
            #[cfg(feature = "wait")]
            clock: None,
            drag_duration: Duration::ZERO,
            #[cfg(feature = "kill-switch")]
            watch: None,
            #[cfg(feature = "record")]
            keep_text: None,
            #[cfg(feature = "safety")]
            policy: None,
            #[cfg(feature = "safety")]
            confirmer: None,
            #[cfg(feature = "safety")]
            dry_run: None,
            #[cfg(feature = "safety")]
            abort: None,
            #[cfg(feature = "record")]
            record: None,
        }
    }
}

impl ComputerBuilder {
    /// A builder for the real machine with default configuration.
    pub fn new() -> Self {
        Self::default()
    }

    // ------------------------------------------------------------------ source

    /// Drive a fresh in-memory [`MockComputer`] instead of the real machine: no permissions,
    /// no side effects, every input recorded for assertions. Reach it afterwards through
    /// [`Computer::mock_computer`].
    pub fn mock(self) -> Self {
        self.mock_with(MockComputer::new())
    }

    /// Like [`mock`](Self::mock), with a mock you prepared (custom tree, frame, windows).
    pub fn mock_with(mut self, mock: MockComputer) -> Self {
        self.source = Source::Mock(mock);
        self
    }

    /// Drive any [`Backend`]: a replayed trajectory, a remote machine, your own
    /// implementation of the `cu-core` traits.
    pub fn backend(mut self, backend: Backend) -> Self {
        self.source = Source::Backend(backend);
        self
    }

    /// Connect to the daemon at its default socket (`$CU_DAEMON_SOCKET`, else under the home
    /// directory) instead of using in-process backends. The daemon holds the macOS
    /// permissions and the warm capture stream, so this process needs none.
    #[cfg(all(feature = "daemon", any(unix, windows)))]
    pub fn daemon(self) -> Self {
        self.daemon_at(cu_daemon::default_socket_path())
    }

    /// Connect to a daemon listening on this Unix socket.
    #[cfg(all(feature = "daemon", any(unix, windows)))]
    pub fn daemon_at(self, socket: impl Into<std::path::PathBuf>) -> Self {
        self.daemon_with(cu_daemon::ClientOptions::unix(socket))
    }

    /// Connect to a daemon with full control over endpoint, encoding and timeouts.
    #[cfg(all(feature = "daemon", any(unix, windows)))]
    pub fn daemon_with(mut self, options: cu_daemon::ClientOptions) -> Self {
        self.source = Source::Daemon(options);
        self
    }

    // ------------------------------------------------------- in-process backends

    /// Replace the whole configuration of the in-process backends. Only used for the real
    /// machine; ignored for mock, daemon and custom backends.
    pub fn system_config(mut self, config: SystemConfig) -> Self {
        self.system = config;
        self
    }

    /// Screen capture configuration: streaming, frame rate, pixel format, timeouts.
    pub fn capture(mut self, config: cu_capture::CaptureConfig) -> Self {
        self.system.capture = config;
        self
    }

    /// Synthetic input configuration: timing, pointer motion, text chunking.
    pub fn input(mut self, config: cu_input::InputConfig) -> Self {
        self.system.input = config;
        self
    }

    /// Only the pauses between input events. The default is as fast as apps tolerate;
    /// [`cu_input::Timing::RELAXED`] suits apps that drop fast synthetic input.
    pub fn input_timing(mut self, timing: cu_input::Timing) -> Self {
        self.system.input.timing = timing;
        self
    }

    /// Accessibility configuration: walker threads, messaging timeout, snapshot cache.
    pub fn ax(mut self, config: cu_ax::AxConfig) -> Self {
        self.system.ax = config;
        self
    }

    /// Text recognition options (languages, accuracy level, tiling).
    #[cfg(feature = "ocr")]
    pub fn ocr(mut self, options: cu_ocr::OcrOptions) -> Self {
        self.system.ocr = Some(options);
        self
    }

    /// Build the real backend without text recognition.
    #[cfg(feature = "ocr")]
    pub fn without_ocr(mut self) -> Self {
        self.system.ocr = None;
        self
    }

    // ------------------------------------------------------------ facade defaults

    /// What [`Computer::screenshot`] and text search capture. Default: the main display at
    /// native resolution, always fresh.
    pub fn capture_options(mut self, options: CaptureOptions) -> Self {
        self.capture_options = options;
        self
    }

    /// How [`Computer::screenshot`] encodes. Default: PNG at native size. Use
    /// `EncodeOptions::jpeg(80).with_fit(Fit::CLAUDE)` and the like to shrink for a model.
    pub fn encode(mut self, options: EncodeOptions) -> Self {
        self.encode = options;
        self
    }

    /// Which accessibility tree selectors run against and how deep it is walked. Default: the
    /// frontmost application, visible elements only. Also applied to observations.
    pub fn tree_options(mut self, options: TreeOptions) -> Self {
        self.tree = options;
        self.observe.tree = options;
        self
    }

    /// How [`Computer::observe`] prunes, marks and fuses.
    pub fn observe_options(mut self, options: ObserveOptions) -> Self {
        self.observe = options;
        self
    }

    /// How [`Computer::settle`] and [`Computer::act`] decide the screen is stable.
    pub fn settle(mut self, options: SettleOptions) -> Self {
        self.settle = options;
        self
    }

    /// Make every action method wait for the screen to settle before returning, so the next
    /// observation never sees a half-drawn UI. Off by default: every action then costs at
    /// least the quiet period, and the reaction window when it changes nothing.
    pub fn auto_settle(mut self, on: bool) -> Self {
        self.auto_settle = on;
        self
    }

    /// Make the `wait_*` methods re-check at this fixed interval when no change event drives
    /// them. By default they back off adaptively, from 8 ms up to 64 ms between looks (with
    /// the `wait` feature; 50 ms fixed without it).
    pub fn poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = Some(interval);
        self
    }

    /// Whether the real machine's change notifications drive waits (default true): the
    /// capture stream's new-frame events, an accessibility observer on the frontmost
    /// application, and the app and window monitor. They are subscribed by the first wait,
    /// settle or step — never by [`build`](Self::build) — and from then on a capture stream
    /// stays running and the window list is watched in the background.
    ///
    /// Turn this off to keep an idle process completely idle; waits then poll, exactly as
    /// they do for a mock, a daemon client or a custom backend. Events pushed through
    /// [`Computer::change_feed`] are unaffected.
    pub fn event_driven(mut self, on: bool) -> Self {
        self.event_driven = on;
        self
    }

    /// How often an event-driven wait looks anyway, in case a notification was lost (default
    /// 250 ms). Applications do not announce every change through accessibility, so this is
    /// the upper bound on how late such a wait can notice one that also drew nothing.
    pub fn event_fallback(mut self, interval: Duration) -> Self {
        self.event_fallback = interval;
        self
    }

    /// The time source of settles and waits. The default is the real clock; a
    /// [`cu_wait::ManualClock`] makes them deterministic in tests (time then moves only when
    /// something waits), together with [`Computer::change_feed`] for scripted change events.
    #[cfg(feature = "wait")]
    pub fn clock(mut self, clock: std::sync::Arc<dyn cu_wait::Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// How long [`Computer::drag`] spends moving. Default zero (as fast as possible); some
    /// apps only recognise a drag that takes a few hundred milliseconds.
    pub fn drag_duration(mut self, duration: Duration) -> Self {
        self.drag_duration = duration;
        self
    }

    // ------------------------------------------------------------------ safety

    /// Guard every action with a safety policy: app allow / deny lists, off-limits regions,
    /// denied key chords, rate limits, sensitive-context detection, screenshot redaction.
    /// Refused actions fail with [`cu_core::Error::Blocked`].
    #[cfg(feature = "safety")]
    pub fn policy(mut self, policy: cu_safety::Policy) -> Self {
        self.policy = Some(policy);
        self
    }

    /// [`policy`](Self::policy) with `Policy::default()`: quitting apps and the quit / force
    /// quit / empty-trash chords are refused, and sensitive contexts (password fields,
    /// password managers, privacy settings) need confirmation.
    #[cfg(feature = "safety")]
    pub fn guarded(self) -> Self {
        self.policy(cu_safety::Policy::default())
    }

    /// Who approves actions the policy marks "confirm". Without one they are refused. Implies
    /// [`guarded`](Self::guarded) when no policy was set.
    #[cfg(feature = "safety")]
    pub fn confirm_with(mut self, confirmer: impl cu_safety::Confirmer + 'static) -> Self {
        self.confirmer = Some(Arc::new(confirmer));
        self
    }

    /// Validate and log every action but perform none. Implies [`guarded`](Self::guarded)
    /// when no policy was set.
    #[cfg(feature = "safety")]
    pub fn dry_run(mut self, on: bool) -> Self {
        self.dry_run = Some(on);
        self
    }

    /// Share a kill switch with the rest of your program: once it is tripped every action
    /// fails fast and held keys and buttons are released. Implies [`guarded`](Self::guarded)
    /// when no policy was set.
    #[cfg(feature = "safety")]
    pub fn abort_handle(mut self, handle: cu_safety::AbortHandle) -> Self {
        self.abort = Some(handle);
        self
    }

    /// Watch for the *user* taking over, and trip the kill switch when they do: by default
    /// when they press Escape, and optionally when they move the mouse or press another key
    /// ([`cu_safety::WatchConfig`]). Every action then fails fast, held keys and buttons are
    /// released, and running waits return [`cu_core::Error::Cancelled`]. Implies
    /// [`guarded`](Self::guarded) when no policy was set. The watcher runs until the last
    /// clone of the computer is dropped.
    ///
    /// This is opt-in because it observes the person at the keyboard, whatever the computer's
    /// source (a mock or daemon client is watched from *this* machine all the same):
    ///
    /// * `WatchMode::Poll` (the default) samples the hardware key state and the time since
    ///   the last mouse event a few dozen times a second. It needs **no permission**, and
    ///   cannot tell the agent's own Escape presses from the user's except by timing.
    /// * `WatchMode::EventTap` installs a listen-only event tap, which reacts within the
    ///   event and tells hardware input from synthetic input exactly. It needs the **Input
    ///   Monitoring** permission. Neither this method nor [`build`](Self::build) asks for it:
    ///   without the permission `build` fails with
    ///   `PermissionDenied(InputMonitoring)`. To ask, call
    ///   [`Computer::request_permission`]`(Permission::InputMonitoring)` on a computer built
    ///   without the watcher — macOS then shows its "would like to receive keystrokes from any
    ///   application" prompt, once, and the grant usually applies after the responsible app
    ///   restarts.
    ///
    /// On Windows neither mode needs a permission: poll mode reads `GetAsyncKeyState` and
    /// `GetLastInputInfo`, and `EventTap` installs low-level keyboard and mouse hooks that tell
    /// injected input from the user's by its `INJECTED` flag.
    ///
    /// Neither mode can alter or delay the user's input. `build` fails with
    /// [`cu_core::Error::Unsupported`] on operating systems other than macOS and Windows.
    #[cfg(feature = "kill-switch")]
    pub fn watch_for_user(mut self, config: cu_safety::WatchConfig) -> Self {
        self.watch = Some(config);
        self
    }

    // --------------------------------------------------------------- recording

    /// Record everything that goes through this computer — calls, results, timing, frames
    /// and trees — as a trajectory. Finish it with [`Computer::finish_recording`].
    ///
    /// Recordings are private by default: typed text and values set through accessibility
    /// are stored as salted hashes, and the contents of secure fields are never stored. Such
    /// a recording shows what happened but cannot re-type the text when replayed; see
    /// [`keep_text`](Self::keep_text) for recordings that must.
    #[cfg(feature = "record")]
    pub fn record_to(self, sink: cu_record::Sink) -> Self {
        self.record_with(sink, cu_record::RecordOptions::default())
    }

    /// [`record_to`](Self::record_to) with explicit options (frame capture, tree capture,
    /// encoder, metadata).
    #[cfg(feature = "record")]
    pub fn record_with(mut self, sink: cu_record::Sink, options: cu_record::RecordOptions) -> Self {
        self.record = Some((sink, options));
        self
    }

    /// Whether the recording stores typed text and set values verbatim. Off by default (they
    /// are stored as salted hashes); turn it on for recordings that must be re-executable —
    /// scripts, fixtures of synthetic sessions — and contain nothing private. Secure fields
    /// stay protected either way.
    ///
    /// This overrides the text policy of options given to
    /// [`record_with`](Self::record_with); leave it unset to use those options as they are.
    #[cfg(feature = "record")]
    pub fn keep_text(mut self, on: bool) -> Self {
        self.keep_text = Some(on);
        self
    }

    // ------------------------------------------------------------------- build

    /// Build the computer. No permission dialog appears. The Linux system source connects to
    /// its local X11 helper; other system sources do not start capture until requested.
    ///
    /// Fails with [`cu_core::Error::Unsupported`] for the real machine on unsupported
    /// operating systems or Linux sessions, with the
    /// connection error when a daemon is not reachable, and with the I/O error when a
    /// recording or audit file cannot be opened.
    pub fn build(self) -> Result<Computer> {
        let mut system = None;
        let mut mock = None;
        #[cfg(all(feature = "daemon", any(unix, windows)))]
        let mut client = None;

        #[cfg(not(target_os = "linux"))]
        let background_input = self.system.input;
        let (mode, base) = match self.source {
            Source::System => {
                let sys = System::with_config(self.system)?;
                let backend = sys.backend();
                system = Some(sys);
                (Mode::System, backend)
            }
            Source::Mock(m) => {
                let backend = m.backend();
                mock = Some(m);
                (Mode::Mock, backend)
            }
            Source::Backend(backend) => (Mode::Custom, backend),
            #[cfg(all(feature = "daemon", any(unix, windows)))]
            Source::Daemon(options) => {
                let c = Arc::new(cu_daemon::Client::with_options(options)?);
                let backend = c.backend();
                client = Some(c);
                (Mode::Daemon, backend)
            }
        };
        // Reassigned by whichever layers are compiled in and asked for.
        #[allow(unused_mut)]
        let mut backend = base.clone();
        #[cfg(feature = "safety")]
        let confirmer = self.confirmer.clone();
        #[cfg(feature = "kill-switch")]
        let watch = self.watch;

        // Innermost wrapper: the guard, so a recording shows exactly what was attempted and
        // what the policy answered, and recorded screenshots are already redacted.
        #[cfg(feature = "safety")]
        let guard = {
            let wanted = self.policy.is_some()
                || self.confirmer.is_some()
                || self.dry_run.is_some()
                || self.abort.is_some();
            #[cfg(feature = "kill-switch")]
            let wanted = wanted || watch.is_some();
            if wanted {
                let accessibility = backend.accessibility.clone();
                let mut guard =
                    cu_safety::GuardedBackend::builder(backend.clone(), self.policy.unwrap_or_default())
                        .element_owner(move |id: &cu_core::ElementId| {
                            accessibility.element_pid(id).ok().flatten()
                        });
                if let Some(confirmer) = self.confirmer {
                    guard = guard.confirmer(SharedConfirmer(confirmer));
                }
                if let Some(dry_run) = self.dry_run {
                    guard = guard.dry_run(dry_run);
                }
                if let Some(abort) = self.abort {
                    guard = guard.abort_handle(abort);
                }
                let guard = guard.build()?;
                backend = guard.backend();
                Some(guard)
            } else {
                None
            }
        };

        #[cfg(feature = "record")]
        let recorder = match self.record {
            Some((sink, mut options)) => {
                match self.keep_text {
                    Some(true) => {
                        let text = cu_record::Redaction::keep_text();
                        options.redaction.typed_text = text.typed_text;
                        options.redaction.set_values = text.set_values;
                    }
                    Some(false) => {
                        let private = cu_record::Redaction::default();
                        options.redaction.typed_text = private.typed_text;
                        options.redaction.set_values = private.set_values;
                    }
                    None => {}
                }
                let (recording, recorder) = cu_record::RecordingBackend::wrap(backend, sink, options)?;
                backend = recording;
                Some(recorder)
            }
            None => None,
        };

        // Waits run through the finished stack, and stop when the kill switch fires.
        let events = crate::events::Events::new(self.event_driven);
        #[cfg(feature = "wait")]
        let waiter = {
            let waiter = cu_wait::Waiter::new(backend.clone()).with_hub(events.hub().clone());
            match self.clock {
                Some(clock) => waiter.with_clock(clock),
                None => waiter,
            }
        };
        // The kill switch can be re-armed, which a cu-wait signal cannot: waits watch a flag
        // that mirrors the switch instead, and tripping it wakes whoever is asleep.
        #[cfg(all(feature = "wait", feature = "safety"))]
        let (waiter, abort_flag) = match &guard {
            Some(guard) => {
                let flag = Arc::new(std::sync::atomic::AtomicBool::new(guard.abort_handle().is_aborted()));
                let (tripped, sleepers) = (flag.clone(), events.hub().notify().clone());
                guard.abort_handle().on_abort(move |_| {
                    tripped.store(true, std::sync::atomic::Ordering::SeqCst);
                    sleepers.notify();
                });
                (waiter.with_abort(cu_wait::AbortSignal::from_flag(flag.clone())), Some(flag))
            }
            None => (waiter, None),
        };

        // Started last, so a build that fails for another reason never leaves it running.
        #[cfg(feature = "kill-switch")]
        let watcher = match (watch, &guard) {
            (Some(config), Some(guard)) => {
                Some(cu_safety::KillSwitchWatcher::spawn(guard.abort_handle(), config)?)
            }
            _ => None,
        };

        Ok(Computer::from_inner(Inner {
            base,
            events,
            #[cfg(all(feature = "wait", feature = "safety"))]
            abort_flag,
            turns: Mutex::new(crate::step::Turns::new(self.observe.clone())),
            #[cfg(not(target_os = "linux"))]
            background_input,
            #[cfg(feature = "safety")]
            confirmer,
            #[cfg(feature = "kill-switch")]
            watcher: Mutex::new(watcher),
            #[cfg(feature = "ocr")]
            #[cfg(not(target_os = "linux"))]
            text_tracker: std::sync::OnceLock::new(),
            #[cfg(feature = "wait")]
            event_fallback: self.event_fallback,
            backend,
            mode,
            system,
            mock,
            #[cfg(all(feature = "daemon", any(unix, windows)))]
            client,
            #[cfg(feature = "safety")]
            guard,
            #[cfg(feature = "record")]
            recorder: Mutex::new(recorder),
            #[cfg(feature = "wait")]
            waiter,
            encoder: Mutex::new(cu_image::Encoder::new()),
            capture_options: self.capture_options,
            encode: self.encode,
            tree: self.tree,
            observe: self.observe,
            settle: self.settle,
            auto_settle: self.auto_settle,
            poll_interval: self.poll_interval,
            drag_duration: self.drag_duration,
            last_observation: Mutex::new(None),
        }))
    }
}

impl std::fmt::Debug for ComputerBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let source = match &self.source {
            Source::System => "system",
            Source::Mock(_) => "mock",
            Source::Backend(_) => "custom",
            #[cfg(all(feature = "daemon", any(unix, windows)))]
            Source::Daemon(_) => "daemon",
        };
        f.debug_struct("ComputerBuilder").field("source", &source).finish_non_exhaustive()
    }
}
