//! Live scenarios against the fixture app. **These send real input.** They are only reachable
//! through `cu-bench live --live` with `CU_LIVE_TESTS=1`, and every action passes the
//! [`super::GuardedInput`] interlock first. Ground truth comes from the fixture's journal, never
//! from the system under test.
//!
//! | case | what is timed | legs |
//! |---|---|---|
//! | `I3/click-push-button` | click → the fixture journals the button's `action` | l1 inject, l2 deliver (`mouse_down` dequeued) |
//! | `I8/type-char` | one typed character → `text_change` journaled | l1, l2 (`key_down` dequeued) |
//! | `A6/ax-press` | `AXPress` → `action` journaled | l1 |
//! | `C7/probe-pixels` | click on the latency probe → first fresh capture showing the new colour | l1, l2, l3 render, l4 observe; stale = a capture taken after the frame was drawn still showed the old colour |
//! | `S2/act-observe-immediate` | click → one AX read of the counter label; stale if it does not show the new count | — |
//! | `S2/act-observe-settle` | click → `cu-wait` `wait_for` (AX probe) until the label changes → checked against the journal | — |
//! | `S2/act-settle-screen` | click → `cu-wait` `act_and_settle` on the fixture window's pixels → one AX read → checked | — |
//! | `S2/act-sleep-{150,300,1000,2000}ms` | click → fixed sleep → one AX read; stale if it predates the effect (the live counterpart of `cu-bench settle-sim`) | — |
//! | `S8/script-10-steps` | reset, 10 clicks / typing / keys, each verified in the journal | — |
//! | `I3/<tool> …` | baseline click commands (cliclick, osascript, pyautogui, peekaboo) → `action` journaled | — |

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cu_core::{
    AppControl, Backend, CaptureOptions, CaptureTarget, ElementId, InputDriver, Key, KeyChord, Modifiers,
    MouseButton, Pid, Point, TreeOptions, TreeTarget,
};
use serde_json::Value;

use super::fixture::{classify_probe_pixel, probe_color_after, t_ns, Fixture};
use super::{window_owner_at, FixtureWindowState, GuardProbe, GuardSnapshot, GuardedEvent, GuardedInput};
use crate::baselines::{self, Requirement};
use crate::env::{uptime_ns, Permissions};
use crate::runner::{Case, CaseResult, Outcome, RunOptions};
use crate::schema::{CaseMeta, Key as CaseKey, Legs, Mode, Skipped, Tier};

/// Options for [`run`].
#[derive(Debug, Clone)]
pub struct LiveOptions {
    pub socket: PathBuf,
    /// Samples per scenario (scaled by the run options).
    pub samples: usize,
    /// Also drive installed baseline tools' click commands.
    pub baselines: bool,
    /// Journal wait timeout per step.
    pub timeout_ms: u64,
}

impl Default for LiveOptions {
    fn default() -> Self {
        Self { socket: super::fixture::default_socket(), samples: 200, baselines: true, timeout_ms: 2000 }
    }
}

/// Interlock probe backed by the fixture socket and the OS window list.
pub struct LiveProbe {
    fixture: Fixture,
    apps: Arc<dyn AppControl>,
    pid: Pid,
}

impl GuardProbe for LiveProbe {
    fn snapshot(&mut self, at: Option<Point>) -> std::io::Result<GuardSnapshot> {
        let front = self.apps.frontmost_app().ok();
        let info = self.fixture.window_info()?;
        let main = info.main().map(|w| FixtureWindowState {
            content: w.content_frame,
            visible: w.visible,
            key: w.key,
            miniaturized: w.miniaturized,
        });
        let under = match at {
            Some(p) => window_owner_at(&self.apps.windows().map_err(std::io::Error::other)?, p),
            None => None,
        };
        Ok(GuardSnapshot {
            fixture_pid: self.pid,
            frontmost_pid: front.as_ref().map(|a| a.pid),
            frontmost_name: front.map(|a| a.name),
            main_window: main,
            window_under_point: under,
        })
    }
}

struct Ctx {
    fx: Fixture,
    guard: Arc<GuardedInput>,
    sys: Backend,
    pid: Pid,
    timeout_ms: u64,
}

fn io<T, E: std::fmt::Display>(r: Result<T, E>) -> Result<T, String> {
    r.map_err(|e| e.to_string())
}

impl Ctx {
    fn centre(&mut self, id: &str) -> Result<Point, String> {
        io(self.fx.query(id))?
            .screen_frame
            .map(|r| r.center())
            .ok_or_else(|| format!("{id} has no screen frame"))
    }

    fn seq(&mut self) -> Result<u64, String> {
        Ok(io(self.fx.ping())?.last_seq)
    }

    fn wait(&mut self, since: u64, kind: &str, id: Option<&str>) -> Result<Value, String> {
        io(self.fx.wait(since, kind, id, self.timeout_ms))?
            .ok_or_else(|| format!("no {kind} {} journaled within {} ms", id.unwrap_or(""), self.timeout_ms))
    }

    fn first_t(&mut self, since: u64, kind: &str) -> Option<u64> {
        self.fx.read(since, &[kind]).ok()?.first().and_then(t_ns)
    }

    fn click(&mut self, at: Point) -> Result<(u64, u64), String> {
        io(self.guard.click(at, MouseButton::Left, 1, Modifiers::NONE))?;
        Ok(self.guard.last_injection())
    }

    /// AX value of the push-count label in the fixture, read fresh.
    fn label_value(&self) -> Result<String, String> {
        let tree = io(self.sys.accessibility.tree(&TreeOptions {
            target: TreeTarget::App(self.pid),
            visible_only: true,
            ..TreeOptions::default()
        }))?;
        let el = tree
            .root
            .find(|e| e.identifier.as_deref() == Some("push_count_label"))
            .ok_or("push_count_label not in the AX tree")?;
        Ok(el.value.clone().or_else(|| el.title.clone()).unwrap_or_default())
    }
}

type Shared = Rc<RefCell<Ctx>>;

fn outcome(r: Result<Outcome, String>) -> Outcome {
    r.unwrap_or_else(Outcome::err)
}

fn click_push_button(c: &Shared) -> Outcome {
    outcome((|| {
        let mut c = c.borrow_mut();
        let at = c.centre("push_button")?;
        let before = io(c.fx.query("push_button"))?.value.as_u64().unwrap_or(0);
        let since = c.seq()?;
        let (t0, t1) = c.click(at)?;
        let action = c.wait(since, "action", Some("push_button"))?;
        let down = c.first_t(since, "mouse_down");
        let t_action = t_ns(&action).ok_or("action without t_ns")?;
        let ok = action.get("value").and_then(Value::as_u64) == Some(before + 1);
        Ok(Outcome {
            ok,
            error: (!ok).then(|| format!("expected value {}, journal says {}", before + 1, action["value"])),
            legs: Some(Legs {
                e2e: t_action.saturating_sub(t0),
                l1: Some(t1 - t0),
                l2: down.map(|d| d.saturating_sub(t0)),
                ..Legs::default()
            }),
            ..Outcome::default()
        })
    })())
}

fn type_char(c: &Shared, count: &mut u32) -> Outcome {
    outcome((|| {
        let mut c = c.borrow_mut();
        if count.is_multiple_of(50) {
            io(c.fx.reset())?;
            let at = c.centre("text_field")?;
            c.click(at)?;
            std::thread::sleep(Duration::from_millis(50));
        }
        *count += 1;
        let since = c.seq()?;
        io(c.guard.type_text("a"))?;
        let (t0, t1) = c.guard.last_injection();
        let change = c.wait(since, "text_change", Some("text_field"))?;
        let down = c.first_t(since, "key_down");
        Ok(Outcome {
            legs: Some(Legs {
                e2e: t_ns(&change).unwrap_or(t0).saturating_sub(t0),
                l1: Some(t1 - t0),
                l2: down.map(|d| d.saturating_sub(t0)),
                ..Legs::default()
            }),
            ..Outcome::ok()
        })
    })())
}

fn ax_press(c: &Shared, id: &ElementId) -> Outcome {
    outcome((|| {
        let mut c = c.borrow_mut();
        let pid = c.sys.accessibility.element_pid(id).ok().flatten().or(Some(c.pid));
        io(c.guard.check(&GuardedEvent::Element(pid)))?;
        let since = c.seq()?;
        let t0 = uptime_ns();
        io(c.sys.accessibility.perform_action(id, "AXPress"))?;
        let t1 = uptime_ns();
        let action = c.wait(since, "action", Some("push_button"))?;
        Ok(Outcome {
            legs: Some(Legs {
                e2e: t_ns(&action).unwrap_or(t1).saturating_sub(t0),
                l1: Some(t1 - t0),
                ..Legs::default()
            }),
            ..Outcome::ok()
        })
    })())
}

fn probe_pixels(c: &Shared) -> Outcome {
    outcome((|| {
        let mut c = c.borrow_mut();
        let probe = io(c.fx.query("probe"))?;
        let frame = probe.screen_frame.ok_or("probe has no screen frame")?;
        let flips = probe.value.get("flips").and_then(Value::as_u64).unwrap_or(0);
        // A click is two input events (down, up): two flips.
        let expected = probe_color_after(flips + 2);
        let region = CaptureOptions {
            max_age_ms: 0,
            ..CaptureOptions::target(CaptureTarget::Region(frame.inset(25.0)))
        };
        let since = c.seq()?;
        let (t0, t1) = c.click(frame.center())?;
        let deadline = Instant::now() + Duration::from_millis(c.timeout_ms);
        let mut captures: Vec<(u64, &'static str)> = Vec::new();
        let t_obs = loop {
            let f = io(c.sys.screen.capture(&region))?;
            let t = uptime_ns();
            let [r, g, b, _] = f.rgba(f.width / 2, f.height / 2);
            let colour = classify_probe_pixel([r, g, b]);
            captures.push((t, colour));
            if colour == expected {
                break t;
            }
            if Instant::now() > deadline {
                return Err(format!("probe never showed {expected} (last {colour})"));
            }
        };
        let records = io(c.fx.read(since, &["probe"]))?;
        let last = records.iter().rev().find(|r| r.get("coalesced").and_then(Value::as_bool) != Some(true));
        let draw = last.and_then(|r| r.get("draw_ns")).and_then(Value::as_u64);
        let recv = last.and_then(|r| r.get("recv_ns")).and_then(Value::as_u64);
        let journal_colour = last.and_then(|r| r.get("color")).and_then(Value::as_str);
        let up = c.first_t(since, "mouse_up");
        // Stale: a capture returned more than two 60 Hz frames after the draw and still showed
        // something else.
        let stale =
            draw.is_some_and(|d| captures.iter().any(|&(t, col)| t > d + 33_400_000 && col != expected));
        let ok = journal_colour.is_none_or(|j| j == expected);
        Ok(Outcome {
            ok,
            stale,
            bytes: Some(captures.len() as u64),
            error: (!ok).then(|| format!("journal colour {journal_colour:?} != expected {expected}")),
            legs: Some(Legs {
                e2e: t_obs.saturating_sub(t0),
                l1: Some(t1 - t0),
                l2: up.map(|u| u.saturating_sub(t0)),
                l3: draw.zip(recv).map(|(d, r)| d.saturating_sub(r)),
                l4: draw.map(|d| t_obs.saturating_sub(d)),
            }),
            ..Outcome::default()
        })
    })())
}

/// How an `S2` scenario decides when to read the result of its click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObserveAfter {
    /// Read once, immediately.
    Immediate,
    /// `cu-wait` `wait_for` with an AX probe: re-read the label until it differs from before.
    AxChange,
    /// `cu-wait` `act_and_settle_with` on the fixture window's pixels (after-action defaults),
    /// then read the label once. Needs Screen Recording.
    ScreenSettle,
    /// Sleep a fixed time, then read once (the waits competing stacks use).
    Sleep(u64),
}

impl ObserveAfter {
    /// Every variant the live harness runs, in report order: the fixed sleeps are the ones the
    /// settle simulation compares against.
    pub fn all() -> Vec<ObserveAfter> {
        vec![
            ObserveAfter::Immediate,
            ObserveAfter::AxChange,
            ObserveAfter::ScreenSettle,
            ObserveAfter::Sleep(150),
            ObserveAfter::Sleep(300),
            ObserveAfter::Sleep(1000),
            ObserveAfter::Sleep(2000),
        ]
    }

    /// Case variant name under `S2`.
    pub fn variant(self) -> String {
        match self {
            ObserveAfter::Immediate => "act-observe-immediate".into(),
            ObserveAfter::AxChange => "act-observe-settle".into(),
            ObserveAfter::ScreenSettle => "act-settle-screen".into(),
            ObserveAfter::Sleep(ms) => format!("act-sleep-{ms}ms"),
        }
    }

    pub fn title(self) -> String {
        match self {
            ObserveAfter::Immediate => {
                "click → one immediate AX read of the counter label; stale if it predates the effect".into()
            }
            ObserveAfter::AxChange => "click → cu-wait wait_for(AX probe: counter label changed), verified \
                                       against the journal"
                .into(),
            ObserveAfter::ScreenSettle => "click → cu-wait act_and_settle on the fixture window's pixels \
                                           (after_action defaults), then one AX read, verified against the journal"
                .into(),
            ObserveAfter::Sleep(ms) => {
                format!("click → fixed {ms} ms sleep → one AX read; stale if it predates the effect")
            }
        }
    }

    /// Samples for a run asking for `n`: long fixed sleeps get fewer, so a run stays bounded.
    pub fn samples(self, n: usize) -> usize {
        match self {
            ObserveAfter::Sleep(ms) if ms >= 1000 => (n / 4).max(10),
            _ => n,
        }
    }
}

fn act_observe(c: &Shared, how: ObserveAfter) -> Outcome {
    outcome((|| {
        let mut c = c.borrow_mut();
        let at = c.centre("push_button")?;
        let before = c.label_value()?;
        let since = c.seq()?;
        let guard = c.guard.clone();
        let click = |g: &GuardedInput| -> cu_core::Result<(u64, u64)> {
            g.click(at, MouseButton::Left, 1, Modifiers::NONE)?;
            Ok(g.last_injection())
        };
        let waiter = cu_wait::Waiter::new(c.sys.clone());
        let timeout = Duration::from_millis(c.timeout_ms);
        let (t0, seen) = match how {
            ObserveAfter::Immediate => {
                let (t0, _) = io(click(&guard))?;
                (t0, c.label_value()?)
            }
            ObserveAfter::Sleep(ms) => {
                let (t0, _) = io(click(&guard))?;
                std::thread::sleep(Duration::from_millis(ms));
                (t0, c.label_value()?)
            }
            ObserveAfter::AxChange => {
                let (t0, _) = io(click(&guard))?;
                let cc: &Ctx = &c;
                let probe = cu_wait::FnProbe {
                    description: "push_count_label changed".into(),
                    interest: cu_wait::ChangeKinds::ACCESSIBILITY,
                    check: |_: &Backend| -> cu_core::Result<Option<String>> {
                        let v = cc.label_value().map_err(cu_core::Error::NotFound)?;
                        Ok((v != before).then_some(v))
                    },
                };
                // A timeout is a stale observation, not a harness error: read what is there.
                let seen = match waiter.wait_for(probe, &cu_wait::WaitOptions::timeout(timeout)) {
                    Ok(w) => w.value,
                    Err(cu_core::Error::Timeout(..)) => cc.label_value()?,
                    Err(e) => return Err(e.to_string()),
                };
                (t0, seen)
            }
            ObserveAfter::ScreenSettle => {
                let content = io(c.fx.window_info())?
                    .main()
                    .map(|w| w.content_frame)
                    .ok_or("fixture main window not found")?;
                let options =
                    cu_wait::SettleOptions { max_wait: timeout, ..cu_wait::SettleOptions::after_action() }
                        .with_region(content);
                let ((t0, _), _report) = io(waiter.act_and_settle_with(|_| click(&guard), &options))?;
                (t0, c.label_value()?)
            }
        };
        let t_obs = uptime_ns();
        let action = c.wait(since, "action", Some("push_button"))?;
        let truth = format!("Pushed: {}", action.get("value").and_then(Value::as_u64).unwrap_or(0));
        let fresh = seen == truth;
        Ok(Outcome {
            ok: fresh,
            stale: !fresh,
            error: (!fresh).then(|| format!("observation showed {seen:?}, journal says {truth:?}")),
            legs: Some(Legs { e2e: t_obs.saturating_sub(t0), ..Legs::default() }),
            ..Outcome::default()
        })
    })())
}

fn script(c: &Shared) -> Outcome {
    outcome((|| {
        let mut c = c.borrow_mut();
        io(c.fx.reset())?;
        std::thread::sleep(Duration::from_millis(100));
        let start = uptime_ns();
        let mut steps = 0;
        let push = c.centre("push_button")?;
        for _ in 0..3 {
            let since = c.seq()?;
            c.click(push)?;
            c.wait(since, "action", Some("push_button"))?;
            steps += 1;
        }
        for id in ["checkbox", "radio_b"] {
            let at = c.centre(id)?;
            let since = c.seq()?;
            c.click(at)?;
            c.wait(since, "action", Some(id))?;
            steps += 1;
        }
        let field = c.centre("text_field")?;
        let since = c.seq()?;
        c.click(field)?;
        c.wait(since, "focus", None)?;
        steps += 1;
        let since = c.seq()?;
        io(c.guard.type_text("hello cu"))?;
        let deadline = Instant::now() + Duration::from_millis(c.timeout_ms);
        loop {
            let ev = c.wait(since, "text_change", Some("text_field"))?;
            if ev.get("value").and_then(Value::as_str) == Some("hello cu") {
                break;
            }
            if Instant::now() > deadline || io(c.fx.query("text_field"))?.value.as_str() == Some("hello cu") {
                break;
            }
        }
        steps += 1;
        let since = c.seq()?;
        io(c.guard.key_chord(KeyChord::new(Key::Return, Modifiers::NONE)))?;
        c.wait(since, "action", Some("text_field"))?;
        steps += 1;
        let since = c.seq()?;
        io(c.guard.key_chord("cmd+a".parse().map_err(|e: cu_core::Error| e.to_string())?))?;
        c.wait(since, "key_down", None)?;
        steps += 1;
        let since = c.seq()?;
        c.click(push)?;
        c.wait(since, "action", Some("push_button"))?;
        steps += 1;
        let total = uptime_ns() - start;
        let checks = [
            ("push_button", Value::from(4)),
            ("checkbox", Value::from(true)),
            ("radio_b", Value::from(true)),
            ("text_field", Value::from("hello cu")),
        ];
        for (id, want) in checks {
            let got = io(c.fx.query(id))?.value;
            if got != want {
                return Ok(Outcome::err(format!("after the script {id} = {got}, expected {want}")));
            }
        }
        Ok(Outcome {
            bytes: Some(steps),
            legs: Some(Legs { e2e: total, ..Legs::default() }),
            ..Outcome::ok()
        })
    })())
}

fn baseline_click(c: &Shared, cmd: &baselines::BaselineCommand) -> Outcome {
    outcome((|| {
        let mut c = c.borrow_mut();
        let at = c.centre("push_button")?;
        io(c.guard.check(&GuardedEvent::Pointer(at)))?;
        let argv = baselines::fill(&cmd.argv, at.x, at.y, "", std::path::Path::new("/dev/null"));
        let since = c.seq()?;
        let t0 = uptime_ns();
        let status = io(std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(std::process::Stdio::null())
            .status())?;
        let t1 = uptime_ns();
        if !status.success() {
            return Ok(Outcome::err(format!("{} exited with {status}", cmd.tool)));
        }
        let action = c.wait(since, "action", Some("push_button"))?;
        Ok(Outcome {
            legs: Some(Legs {
                e2e: t_ns(&action).unwrap_or(t1).saturating_sub(t0),
                l1: Some(t1 - t0),
                ..Legs::default()
            }),
            ..Outcome::ok()
        })
    })())
}

fn meta(title: &str, via: &str) -> CaseMeta {
    CaseMeta {
        title: title.into(),
        via: via.into(),
        source: "CUTestApp fixture (live input)".into(),
        command: None,
    }
}

/// Results of a live run: the cases, the scenarios skipped, and the interlock's abort reason.
pub type LiveRun = (Vec<CaseResult>, Vec<Skipped>, Option<String>);

/// Run every live scenario. The caller must have passed [`super::gate`]. Returns the results,
/// skipped scenarios, and the abort reason if the interlock stopped the run.
pub fn run(opts: &LiveOptions, run_opts: &RunOptions) -> Result<LiveRun, String> {
    let mut fx = Fixture::connect(&opts.socket).map_err(|e| {
        format!(
            "fixture not reachable at {}: {e} (start it first; cu-bench never launches apps)",
            opts.socket.display()
        )
    })?;
    let ping = io(fx.ping())?;
    if ping.window_mode != "normal" {
        return Err(format!(
            "fixture runs in {:?} mode; live input needs --window-mode normal",
            ping.window_mode
        ));
    }
    let sys = io(computer_use::system_backend())?;
    let perms = Permissions::current();
    if !perms.post_events || !perms.accessibility {
        return Err(
            "live scenarios need Accessibility (to post events and read the fixture's AX tree)".into()
        );
    }
    let probe =
        LiveProbe { fixture: io(Fixture::connect(&opts.socket))?, apps: sys.apps.clone(), pid: ping.pid };
    let guard = Arc::new(GuardedInput::new(sys.input.clone(), Box::new(probe)));
    // Verify the interlock opens before doing anything else.
    io(guard.check(&GuardedEvent::Keyboard))?;
    io(fx.reset())?;
    let ctx: Shared = Rc::new(RefCell::new(Ctx {
        fx,
        guard: guard.clone(),
        sys: sys.clone(),
        pid: ping.pid,
        timeout_ms: opts.timeout_ms,
    }));

    let n = opts.samples;
    let via = "Rust API (system backend) through the safety interlock";
    let mut cases = Vec::new();
    let mut skipped = Vec::new();
    let c = ctx.clone();
    cases.push(Case::single(
        CaseKey::new("I3", "click-push-button", "cu", Tier::T0, Mode::Warm),
        meta("click → button action journaled by the fixture", via),
        n,
        move || click_push_button(&c),
    ));
    let c = ctx.clone();
    let mut count = 0;
    cases.push(Case::single(
        CaseKey::new("I8", "type-char", "cu", Tier::T0, Mode::Warm),
        meta("type one character → text_change journaled", via),
        n,
        move || type_char(&c, &mut count),
    ));
    let button = sys
        .accessibility
        .tree(&TreeOptions {
            target: TreeTarget::App(ping.pid),
            visible_only: true,
            ..TreeOptions::default()
        })
        .ok()
        .and_then(|t| {
            t.root.find(|e| e.identifier.as_deref() == Some("push_button")).and_then(|e| e.id.clone())
        });
    let key = CaseKey::new("A6", "ax-press", "cu", Tier::T0, Mode::Warm);
    match button {
        Some(id) => {
            let c = ctx.clone();
            cases.push(Case::single(
                key,
                meta("AXPress on push_button → action journaled", via),
                n,
                move || ax_press(&c, &id),
            ));
        }
        None => skipped.push(Skipped {
            key,
            meta: meta("AXPress", via),
            reason: "push_button not found in the fixture's AX tree".into(),
        }),
    }
    let key = CaseKey::new("C7", "probe-pixels", "cu", Tier::T0, Mode::Warm);
    if perms.screen_recording {
        io(ctx.borrow_mut().fx.probe(true))?;
        let c = ctx.clone();
        cases.push(Case::single(
            key,
            meta("click → first fresh capture showing the probe's new colour (bytes = captures taken)", via),
            n,
            move || probe_pixels(&c),
        ));
    } else {
        skipped.push(Skipped {
            key,
            meta: meta("input → pixels", via),
            reason: "Screen Recording not granted".into(),
        });
    }
    for how in ObserveAfter::all() {
        let key = CaseKey::new("S2", &how.variant(), "cu", Tier::T0, Mode::Warm);
        if how == ObserveAfter::ScreenSettle && !perms.screen_recording {
            skipped.push(Skipped {
                key,
                meta: meta(&how.title(), via),
                reason: "Screen Recording not granted (the pixel settle captures the fixture window)".into(),
            });
            continue;
        }
        let c = ctx.clone();
        cases.push(Case::single(key, meta(&how.title(), via), how.samples(n), move || act_observe(&c, how)));
    }
    let c = ctx.clone();
    cases.push(Case::single(
        CaseKey::new("S8", "script-10-steps", "cu", Tier::T0, Mode::Warm),
        meta("reset, then 10 verified steps (clicks, focus, typing, keys); bytes = steps", via),
        (n / 4).max(10),
        move || script(&c),
    ));

    if opts.baselines {
        let bctx = baselines::Context::detect(&perms);
        for cmd in baselines::commands()
            .into_iter()
            .filter(|c| c.bench == "I3" && c.requires.contains(&Requirement::LiveInput))
        {
            let key = CaseKey::new(
                "I3",
                &format!("click-push-button-{}", cmd.variant),
                cmd.tool,
                cmd.tier,
                Mode::Warm,
            );
            let m = CaseMeta {
                command: Some(cmd.display()),
                ..meta(
                    &format!("{} click → action journaled ({})", cmd.tool, cmd.note),
                    "process spawn through the safety interlock",
                )
            };
            let exe_present = bctx.tools.0.contains_key(
                std::path::Path::new(baselines::program_of(&cmd))
                    .file_name()
                    .and_then(|f| f.to_str())
                    .unwrap_or(""),
            );
            let module_missing = cmd.requires.iter().find_map(|r| match r {
                Requirement::PythonModule(m) if !bctx.python_modules.contains(m) => Some(*m),
                _ => None,
            });
            if !exe_present {
                skipped.push(Skipped { key, meta: m, reason: format!("{} not installed", cmd.tool) });
            } else if let Some(m2) = module_missing {
                skipped.push(Skipped { key, meta: m, reason: format!("python module {m2} not installed") });
            } else if cmd.requires.contains(&Requirement::Automation) {
                skipped.push(Skipped { key, meta: m, reason: "needs Automation consent for System Events; never requested by cu-bench (it could prompt)".into() });
            } else {
                let c = ctx.clone();
                cases.push(Case::single(key, m, (n / 2).max(20), move || baseline_click(&c, &cmd)));
            }
        }
    }

    let results = crate::runner::run(cases, run_opts);
    let mut c = ctx.borrow_mut();
    let _ = c.fx.probe(false);
    let _ = c.fx.reset();
    let _ = c.guard.release_all();
    Ok((results, skipped, guard.abort_reason()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observe_strategies_cover_the_simulated_sleeps() {
        let all = ObserveAfter::all();
        let names: Vec<String> = all.iter().map(|h| h.variant()).collect();
        for ms in [150, 300, 1000, 2000] {
            assert!(names.contains(&format!("act-sleep-{ms}ms")), "{names:?}");
        }
        // The first pass's keys are kept so runs stay comparable.
        assert!(names.contains(&"act-observe-immediate".to_string()));
        assert!(names.contains(&"act-observe-settle".to_string()));
        let mut dedup = names.clone();
        dedup.sort();
        dedup.dedup();
        assert_eq!(dedup.len(), names.len());
        assert_eq!(ObserveAfter::Sleep(2000).samples(200), 50);
        assert_eq!(ObserveAfter::Sleep(150).samples(200), 200);
        assert!(ObserveAfter::ScreenSettle.title().contains("cu-wait"));
    }
}
