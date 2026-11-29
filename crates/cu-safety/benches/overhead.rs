//! Per-action overhead of the safety layer.
//!
//! The backend underneath is a no-op with a realistic desktop (24 windows, 12 apps), so the
//! numbers are the guard's own cost: `direct/*` is the floor, everything under `guard/*` minus
//! that floor is what wrapping a backend adds. Window and app lists are cloned by the fake
//! backend the way a real one would hand them over, but without the OS query behind them.

use std::sync::Arc;
use std::time::Duration;

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use cu_core::{
    Accessibility, Action, AppControl, AppInfo, Backend, CaptureOptions, DisplayId, DisplayInfo, Element,
    ElementId, Frame, InputDriver, Key, KeyChord, Modifiers, MouseButton, Pid, PixelFormat, Point, Rect,
    Result, ScreenCapture, Tree, TreeOptions, WindowId, WindowInfo,
};
use cu_safety::{
    apply_redactions, redaction_rects, AbortHandle, AuditLog, AuditOptions, AuditRecord, CompiledPolicy,
    GuardedBackend, Op, Outcome, Pattern, Policy, RateLimiter, TargetView,
};

struct Null {
    windows: Vec<WindowInfo>,
    apps: Vec<AppInfo>,
    focused: Element,
    frame: Frame,
}

impl Null {
    fn new() -> Self {
        let apps: Vec<AppInfo> = (0..12)
            .map(|i| AppInfo {
                pid: 1000 + i,
                name: format!("Application {i}"),
                bundle_id: Some(format!("com.example.app{i}")),
                path: Some(format!("/Applications/Application {i}.app")),
                active: i == 0,
                hidden: false,
            })
            .collect();
        let windows = (0..24u32)
            .map(|i| WindowInfo {
                id: WindowId(i + 1),
                pid: 1000 + (i as Pid % 12),
                app_name: format!("Application {}", i % 12),
                title: format!("Document {i} — Application"),
                // Staggered so the probe point lands in a window part-way down the list.
                bounds: Rect::new(f64::from(i) * 40.0, f64::from(i) * 20.0, 300.0, 200.0),
                layer: 0,
                on_screen: true,
            })
            .collect();
        let mut focused = Element::new("AXTextField");
        focused.id = Some(ElementId::new("field"));
        focused.frame = Some(Rect::new(500.0, 300.0, 200.0, 24.0));
        let bounds = Rect::new(0.0, 0.0, 1280.0, 800.0);
        let frame =
            Frame::new(2560, 1600, 2560 * 4, PixelFormat::Bgra8, bounds, vec![128u8; 2560 * 1600 * 4]);
        Self { windows, apps, focused, frame }
    }

    fn backend(self) -> Backend {
        let me = Arc::new(self);
        Backend { screen: me.clone(), input: me.clone(), accessibility: me.clone(), apps: me, ocr: None }
    }
}

impl ScreenCapture for Null {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        Ok(vec![DisplayInfo {
            id: DisplayId(1),
            bounds: self.frame.bounds,
            scale: 2.0,
            is_main: true,
            name: None,
        }])
    }

    fn capture(&self, _: &CaptureOptions) -> Result<Frame> {
        Ok(self.frame.clone())
    }
}

impl InputDriver for Null {
    fn cursor_position(&self) -> Result<Point> {
        Ok(Point::new(600.0, 310.0))
    }
    fn mouse_move(&self, to: Point) -> Result<()> {
        black_box(to);
        Ok(())
    }
    fn mouse_down(&self, at: Point, _: MouseButton, _: u8, _: Modifiers) -> Result<()> {
        black_box(at);
        Ok(())
    }
    fn mouse_up(&self, at: Point, _: MouseButton, _: u8, _: Modifiers) -> Result<()> {
        black_box(at);
        Ok(())
    }
    fn mouse_drag_to(&self, to: Point, _: MouseButton) -> Result<()> {
        black_box(to);
        Ok(())
    }
    fn scroll(&self, at: Option<Point>, _: f64, _: f64) -> Result<()> {
        black_box(at);
        Ok(())
    }
    fn key_down(&self, key: Key, _: Modifiers) -> Result<()> {
        black_box(key);
        Ok(())
    }
    fn key_up(&self, key: Key, _: Modifiers) -> Result<()> {
        black_box(key);
        Ok(())
    }
    fn type_text(&self, text: &str) -> Result<()> {
        black_box(text);
        Ok(())
    }
}

impl Accessibility for Null {
    fn is_trusted(&self) -> bool {
        true
    }
    fn tree(&self, _: &TreeOptions) -> Result<Tree> {
        Ok(Tree { pid: 1000, app_name: "Application 0".into(), root: self.focused.clone(), truncated: false })
    }
    fn element_at(&self, _: Point) -> Result<Element> {
        Ok(self.focused.clone())
    }
    fn focused_element(&self) -> Result<Element> {
        Ok(self.focused.clone())
    }
    fn element(&self, _: &ElementId) -> Result<Element> {
        Ok(self.focused.clone())
    }
    fn perform_action(&self, id: &ElementId, _: &str) -> Result<()> {
        black_box(id);
        Ok(())
    }
    fn set_value(&self, id: &ElementId, _: &str) -> Result<()> {
        black_box(id);
        Ok(())
    }
    fn focus(&self, id: &ElementId) -> Result<()> {
        black_box(id);
        Ok(())
    }
}

impl AppControl for Null {
    fn running_apps(&self) -> Result<Vec<AppInfo>> {
        Ok(self.apps.clone())
    }
    fn frontmost_app(&self) -> Result<AppInfo> {
        Ok(self.apps[0].clone())
    }
    fn windows(&self) -> Result<Vec<WindowInfo>> {
        Ok(self.windows.clone())
    }
    fn launch(&self, _: &str) -> Result<Pid> {
        Ok(1000)
    }
    fn activate(&self, _: Pid) -> Result<()> {
        Ok(())
    }
    fn quit(&self, _: Pid) -> Result<()> {
        Ok(())
    }
    fn focus_window(&self, _: WindowId) -> Result<()> {
        Ok(())
    }
    fn open(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

/// The default policy with the rate limiter still in the path but never the bottleneck.
fn default_policy() -> Policy {
    let mut policy = Policy::default();
    policy.limits.actions_per_second = 1e12;
    policy.limits.burst = u32::MAX;
    policy
}

/// A policy with every kind of rule populated, none of which matches the benchmark actions.
fn heavy_policy() -> Policy {
    let mut policy = default_policy();
    policy.apps.allow = vec!["com.example.*".into(), "com.apple.Safari".into(), "com.apple.TextEdit".into()];
    policy.apps.deny = (0..10).map(|i| format!("com.blocked.app{i}*")).collect();
    policy.windows.deny_titles = vec!["Private".into(), "Incognito".into(), "*secret*".into()];
    policy.regions.deny = vec![Rect::new(0.0, 0.0, 1280.0, 24.0), Rect::new(0.0, 760.0, 1280.0, 40.0)];
    policy
}

fn guard(policy: Policy) -> (GuardedBackend, Backend) {
    let guard = GuardedBackend::new(Null::new().backend(), policy).expect("valid policy");
    let backend = guard.backend();
    (guard, backend)
}

fn temp_log(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("cu-safety-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join(name);
    let _ = std::fs::remove_file(&path);
    path
}

const AT: Point = Point::new(600.0, 310.0);

fn actions(c: &mut Criterion) {
    let click = Action::click(AT);
    let typing = Action::type_text("The quick brown fox jumps over the lazy dog");
    let copy = Action::key("cmd+c".parse::<KeyChord>().expect("chord"));
    let quit = Action::key("cmd+q".parse::<KeyChord>().expect("chord"));
    let press = Action::Press { element: ElementId::new("field"), action: None };

    let direct = Null::new().backend();
    c.bench_function("direct/click", |b| b.iter(|| direct.perform(black_box(&click))));
    c.bench_function("direct/type_text", |b| b.iter(|| direct.perform(black_box(&typing))));

    // No rules at all: the fixed cost of going through the wrapper.
    let (_g, permissive) = guard(Policy::permissive());
    c.bench_function("guard/permissive/click", |b| b.iter(|| permissive.perform(black_box(&click))));
    c.bench_function("guard/permissive/type_text", |b| b.iter(|| permissive.perform(black_box(&typing))));
    c.bench_function("guard/permissive/mouse_move", |b| {
        b.iter(|| permissive.input.mouse_move(black_box(AT)))
    });

    // The default policy: rate limiter, denied chords, sensitive-context detector.
    let (_g, default) = guard(default_policy());
    c.bench_function("guard/default/mouse_move", |b| b.iter(|| default.input.mouse_move(black_box(AT))));
    c.bench_function("guard/default/scroll", |b| {
        b.iter(|| default.input.scroll(Some(black_box(AT)), 0.0, 10.0))
    });
    c.bench_function("guard/default/type_text", |b| b.iter(|| default.perform(black_box(&typing))));
    // Clicks, key presses and element actions drop the target cache, so each of these also
    // pays for one window-list and one app-list fetch from the (fake) backend.
    c.bench_function("guard/default/click", |b| b.iter(|| default.perform(black_box(&click))));
    c.bench_function("guard/default/key_chord", |b| b.iter(|| default.perform(black_box(&copy))));
    c.bench_function("guard/default/press_element", |b| b.iter(|| default.perform(black_box(&press))));
    c.bench_function("guard/default/denied_chord", |b| b.iter(|| default.perform(black_box(&quit)).is_err()));

    // Same, relying on the cache timer alone.
    let mut cached = default_policy();
    cached.resolution.invalidate_on_action = false;
    cached.resolution.cache_ms = 60_000;
    let (_g, cached) = guard(cached);
    c.bench_function("guard/default_cached/click", |b| b.iter(|| cached.perform(black_box(&click))));
    c.bench_function("guard/default_cached/key_chord", |b| b.iter(|| cached.perform(black_box(&copy))));
    // The cached path pays for re-validation before delivery (a frontmost-app query for keys,
    // a fresh window list for clicks); this is the same without it.
    let mut unchecked = default_policy();
    unchecked.resolution.invalidate_on_action = false;
    unchecked.resolution.cache_ms = 60_000;
    unchecked.resolution.revalidate = false;
    let (_g, unchecked) = guard(unchecked);
    c.bench_function("guard/cached_no_revalidate/click", |b| b.iter(|| unchecked.perform(black_box(&click))));
    c.bench_function("guard/cached_no_revalidate/key_chord", |b| {
        b.iter(|| unchecked.perform(black_box(&copy)))
    });

    // Newer checks: reads under the sensitive rules, chunked long text, drags with
    // intermediate-point checks, open-target parsing, the single-app preset.
    c.bench_function("guard/default/tree", |b| {
        b.iter(|| default.accessibility.tree(black_box(&TreeOptions::default())))
    });
    let long = Action::type_text("lorem ipsum dolor sit amet ".repeat(80)); // 2160 bytes, 9 pieces
    c.bench_function("guard/default/type_text_2k", |b| b.iter(|| default.perform(black_box(&long))));
    c.bench_function("guard/default/open_url", |b| {
        b.iter(|| default.apps.open(black_box("https://docs.example.com/guide?x=1")))
    });
    let path = [
        AT,
        Point::new(640.0, 330.0),
        Point::new(680.0, 350.0),
        Point::new(720.0, 370.0),
        Point::new(760.0, 390.0),
    ];
    // A glob covering the fake apps, so the benchmark measures the allowed path.
    let mut single = Policy::single_app("com.example.*");
    single.limits = default_policy().limits;
    let (_g, single) = guard(single);
    c.bench_function("guard/single_app/click", |b| b.iter(|| single.perform(black_box(&click))));
    c.bench_function("guard/single_app/key_chord", |b| b.iter(|| single.perform(black_box(&copy))));
    c.bench_function("guard/single_app/drag_5pt", |b| {
        b.iter(|| single.input.drag(black_box(&path), MouseButton::Left, Duration::ZERO))
    });

    // Allow list, ten deny globs, title rules and regions on top of the defaults.
    let (_g, heavy) = guard(heavy_policy());
    c.bench_function("guard/heavy/mouse_move", |b| b.iter(|| heavy.input.mouse_move(black_box(AT))));
    c.bench_function("guard/heavy/click", |b| b.iter(|| heavy.perform(black_box(&click))));
    let mut uncached = heavy_policy();
    uncached.resolution.cache_ms = 0;
    let (_g, uncached) = guard(uncached);
    c.bench_function("guard/heavy_uncached/mouse_move", |b| {
        b.iter(|| uncached.input.mouse_move(black_box(AT)))
    });

    // With the audit log: one JSON record and one write(2) per action.
    let mut audited = default_policy();
    audited.audit.path = Some(temp_log("actions.jsonl"));
    audited.audit.max_bytes = 0;
    let (_g, audited) = guard(audited);
    c.bench_function("guard/audit/mouse_move", |b| b.iter(|| audited.input.mouse_move(black_box(AT))));
    c.bench_function("guard/audit/type_text", |b| b.iter(|| audited.perform(black_box(&typing))));

    // Same, batching records of performed actions in memory (`audit.buffer_bytes`).
    let mut buffered = default_policy();
    buffered.audit.path = Some(temp_log("buffered.jsonl"));
    buffered.audit.max_bytes = 0;
    buffered.audit.buffer_bytes = 64 * 1024;
    let (_g, buffered) = guard(buffered);
    c.bench_function("guard/audit_buffered/mouse_move", |b| {
        b.iter(|| buffered.input.mouse_move(black_box(AT)))
    });
    c.bench_function("guard/audit_buffered/type_text", |b| b.iter(|| buffered.perform(black_box(&typing))));

    // Dry run and the kill switch.
    let mut dry = default_policy();
    dry.dry_run = true;
    let (_g, dry) = guard(dry);
    c.bench_function("guard/dry_run/mouse_move", |b| b.iter(|| dry.input.mouse_move(black_box(AT))));
    let (aborted_guard, aborted) = guard(default_policy());
    aborted_guard.abort_handle().abort("bench");
    c.bench_function("guard/aborted/click", |b| b.iter(|| aborted.perform(black_box(&click)).is_err()));

    // Screenshots: untouched when nothing is denied, redacted when a window is.
    c.bench_function("guard/default/capture", |b| b.iter(|| default.screenshot().map(|f| f.sequence)));
    let mut hiding = default_policy();
    hiding.apps.deny = vec!["com.example.app5".into()];
    let (_g, hiding) = guard(hiding);
    let mut group = c.benchmark_group("guard/redacting");
    group.sample_size(20).measurement_time(Duration::from_secs(3));
    group.bench_function("capture_2560x1600", |b| b.iter(|| hiding.screenshot().map(|f| f.sequence)));
    group.finish();
}

fn primitives(c: &mut Criterion) {
    let pattern = Pattern::new("com.apple.*");
    c.bench_function("glob/prefix", |b| b.iter(|| pattern.matches(black_box("com.apple.Safari"))));
    let keyword = Pattern::substring("bank");
    c.bench_function("glob/substring_miss", |b| {
        b.iter(|| keyword.matches(black_box("cu-safety — guard.rs — Visual Studio Code")))
    });

    let policy = CompiledPolicy::new(heavy_policy()).expect("valid policy");
    let click = Op::Click { at: AT, button: MouseButton::Left, count: 1 };
    let chord = Op::Key { chord: "cmd+shift+s".parse().expect("chord") };
    let open = Op::Open { target: "https://docs.example.com/guide/getting-started?utm=1" };
    c.bench_function("policy/check_static/click", |b| b.iter(|| policy.check_static(black_box(&click))));
    c.bench_function("policy/check_static/key", |b| b.iter(|| policy.check_static(black_box(&chord))));
    c.bench_function("policy/check_static/open_url", |b| b.iter(|| policy.check_static(black_box(&open))));
    let ip = Op::Open { target: "http://0x7f.1:8080/admin" };
    c.bench_function("policy/check_static/open_ip_literal", |b| {
        b.iter(|| policy.check_static(black_box(&ip)))
    });
    let mut files = heavy_policy();
    files.urls.allow_schemes.push("file".into());
    let files = CompiledPolicy::new(files).expect("valid policy");
    let file = Op::Open { target: "/Users/someone/Documents/Quarterly report.pdf" };
    c.bench_function("policy/check_static/open_file", |b| b.iter(|| files.check_static(black_box(&file))));
    let text = "The quick brown fox jumps over the lazy dog. ".repeat(23); // ~1 KB
    let typing = Op::TypeText { text: &text };
    c.bench_function("policy/check_static/type_text_1k", |b| {
        b.iter(|| policy.check_static(black_box(&typing)))
    });
    let shifted = Op::Key { chord: "cmd+#".parse().expect("chord") };
    c.bench_function("policy/check_static/key_denied_shifted", |b| {
        b.iter(|| policy.check_static(black_box(&shifted)))
    });
    let target = TargetView {
        pid: Some(1005),
        app_name: Some("Application 5"),
        bundle_id: Some("com.example.app5"),
        window_id: Some(WindowId(6)),
        window_title: Some("Quarterly report — Application"),
        ..TargetView::default()
    };
    c.bench_function("policy/check_target", |b| b.iter(|| policy.check_target(&click, black_box(&target))));

    let limiter = RateLimiter::new(1e12, u32::MAX, Duration::ZERO);
    c.bench_function("rate/try_acquire", |b| {
        b.iter(|| limiter.try_acquire(black_box(Duration::from_secs(1))))
    });
    let abort = AbortHandle::new();
    c.bench_function("abort/is_aborted", |b| b.iter(|| black_box(&abort).is_aborted()));

    let log =
        AuditLog::open(temp_log("append.jsonl"), &AuditOptions { max_bytes: 0, ..AuditOptions::default() })
            .expect("audit log");
    let points = [AT];
    c.bench_function("audit/append", |b| {
        b.iter(|| {
            let mut record = AuditRecord::new("click", Outcome::Allowed);
            record.points = std::borrow::Cow::Borrowed(&points);
            record.app = Some("Application 5".into());
            record.bundle_id = Some("com.example.app5".into());
            record.window = Some("Quarterly report — Application".into());
            record.check_ns = 420;
            log.append(&mut record)
        })
    });
    let untracked = AuditLog::open(
        temp_log("append-untracked.jsonl"),
        &AuditOptions { max_bytes: 0, detect_tampering: false, ..AuditOptions::default() },
    )
    .expect("audit log");
    c.bench_function("audit/append_no_tamper_check", |b| {
        b.iter(|| {
            let mut record = AuditRecord::new("click", Outcome::Allowed);
            record.points = std::borrow::Cow::Borrowed(&points);
            record.app = Some("Application 5".into());
            record.bundle_id = Some("com.example.app5".into());
            record.window = Some("Quarterly report — Application".into());
            record.check_ns = 420;
            untracked.append(&mut record)
        })
    });
    c.bench_function("audit/digest_text", |b| {
        b.iter(|| log.digest(black_box("correct horse battery staple")))
    });

    let null = Null::new();
    let mut hiding = default_policy();
    hiding.apps.deny = vec!["com.example.app5".into()];
    let hiding = CompiledPolicy::new(hiding).expect("valid policy");
    c.bench_function("redact/rects_24_windows", |b| {
        b.iter(|| redaction_rects(&hiding, black_box(&null.windows), &null.apps, &[]))
    });
    let rects = [Rect::new(200.0, 100.0, 300.0, 200.0)];
    let mut group = c.benchmark_group("redact");
    group.sample_size(20).measurement_time(Duration::from_secs(3));
    group.bench_function("apply_one_window_2560x1600", |b| {
        b.iter(|| apply_redactions(&null.frame, &rects).sequence)
    });
    group.finish();
    c.bench_function("redact/apply_nothing", |b| b.iter(|| apply_redactions(&null.frame, &[]).sequence));

    let _ =
        std::fs::remove_dir_all(std::env::temp_dir().join(format!("cu-safety-bench-{}", std::process::id())));
}

criterion_group! {
    name = benches;
    config = Criterion::default().warm_up_time(Duration::from_millis(500)).measurement_time(Duration::from_secs(2));
    targets = actions, primitives
}
criterion_main!(benches);
