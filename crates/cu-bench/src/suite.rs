//! The non-live suite: which cases exist, what they run on, and which are skipped and why.
//!
//! Nothing here injects input. System cases use [`crate::safe::read_only`]; capture and AX
//! cases are only built when this process already holds the permission (checked without
//! prompting) and are reported as skipped otherwise.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cu_core::{Backend, CaptureOptions, CaptureTarget, Permission, Point, Rect, TreeOptions, TreeTarget};
use serde_json::json;

use crate::baselines;
use crate::child::{cold_outcome, BackendKind, DaemonChild, McpChild};
use crate::env::Permissions;
use crate::ops::{self, Need, OpCtx};
use crate::runner::{Case, Outcome};
use crate::schema::{CaseMeta, Key, Mode, Skipped, Tier};

/// What to include in a run.
#[derive(Debug, Clone)]
pub struct SuiteOptions {
    /// This binary, used to spawn daemon / MCP / one-shot children.
    pub exe: PathBuf,
    /// Pure-CPU and mock-backed cases (encoders, observation, selectors, input planning).
    pub pure: bool,
    /// Read-only cases against the real OS through the system backend.
    pub system: bool,
    /// T1 cases through a daemon child and an MCP stdio child.
    pub ipc: bool,
    /// T2 (process per call) and cold (first call in a fresh process) cases.
    pub spawn: bool,
    /// External baseline tools (auto-skipped when absent or when they need a permission).
    pub baselines: bool,
    /// Also encode 5120x2880 frames.
    pub five_k: bool,
    /// Apps whose AX tree to snapshot (A4), by name. Needs Accessibility.
    pub ax_apps: Vec<String>,
    /// Pause before each cold / spawn sample.
    pub cold_gap: Duration,
    /// Only keep cases whose `bench/variant` contains one of these substrings (empty = all).
    pub filter: Vec<String>,
    /// The `cu` binaries for the T2 process-per-call cases ([`crate::cli::locate`]).
    pub cu: crate::cli::CuBinaries,
}

impl SuiteOptions {
    /// Everything that is safe without permissions, with this executable as the child binary.
    pub fn safe_defaults(exe: PathBuf) -> Self {
        Self {
            exe,
            pure: true,
            system: true,
            ipc: true,
            spawn: true,
            baselines: true,
            five_k: true,
            ax_apps: vec!["Finder".into()],
            cold_gap: Duration::from_millis(200),
            filter: Vec::new(),
            cu: crate::cli::CuBinaries::default(),
        }
    }
}

/// Cases to run plus the cases that were deliberately not built.
pub struct Plan {
    pub cases: Vec<Case>,
    pub skipped: Vec<Skipped>,
    /// Resources (daemon / MCP children) kept alive for the duration of the run.
    pub keep_alive: Vec<Box<dyn std::any::Any>>,
    /// Notes for the report (e.g. a child that failed to start).
    pub notes: Vec<String>,
}

/// Lazily resolved capture options (`None` = no suitable target on this machine).
type TargetFn = Box<dyn Fn() -> Option<CaptureOptions>>;
/// A boxed operation under test.
type BoxedOp = Box<dyn FnMut() -> Outcome>;
/// Planner closure for input-construction cases.
type PlanFn = Box<dyn Fn(&cu_input::Driver<cu_input::NullSink>) -> cu_core::Result<()>>;

fn meta(title: &str, via: &str, source: &str) -> CaseMeta {
    CaseMeta { title: title.into(), via: via.into(), source: source.into(), command: None }
}

const RUST_API: &str = "Rust API, in-process";
const SYNTH: &str = "synthetic 2560x1600 Retina desktop (cu_image::synth::desktop)";

struct Builder<'a> {
    opts: &'a SuiteOptions,
    cases: Vec<Case>,
    skipped: Vec<Skipped>,
}

impl Builder<'_> {
    fn wanted(&self, key: &Key) -> bool {
        self.opts.filter.is_empty() || {
            let s = format!("{}/{} {}", key.bench, key.variant, key.tool);
            self.opts.filter.iter().any(|f| s.contains(f.as_str()))
        }
    }

    fn push(&mut self, case: Case) {
        if self.wanted(&case.key) {
            self.cases.push(case);
        }
    }

    fn skip(&mut self, key: Key, meta: CaseMeta, reason: impl Into<String>) {
        if self.wanted(&key) {
            self.skipped.push(Skipped { key, meta, reason: reason.into() });
        }
    }
}

/// Build the plan for this machine. `perms` should be [`Permissions::current`].
pub fn plan(opts: &SuiteOptions, perms: &Permissions) -> Plan {
    let mut b = Builder { opts, cases: Vec::new(), skipped: Vec::new() };
    let mut keep_alive: Vec<Box<dyn std::any::Any>> = Vec::new();
    let mut notes = Vec::new();
    if opts.pure {
        pure_cases(&mut b);
        ffi_mock_cases(&mut b);
    }
    let system = if opts.system || opts.ipc || opts.spawn {
        match crate::safe::system_read_only() {
            Ok(s) => Some(s),
            Err(e) => {
                notes.push(format!("system backend unavailable: {e}"));
                None
            }
        }
    } else {
        None
    };
    if opts.system {
        if system.is_some() {
            ffi_system_cases(&mut b);
        }
        match &system {
            Some(sys) => system_cases(&mut b, sys, perms),
            None => b.skip(
                Key::new("C1", "displays", "cu", Tier::T0, Mode::Warm),
                meta("system read-only cases", RUST_API, "live OS"),
                "system backend unavailable on this platform",
            ),
        }
    }
    if opts.ipc {
        ipc_cases(&mut b, system.is_some(), &mut keep_alive, &mut notes);
    }
    if opts.spawn {
        spawn_cases(&mut b, system.is_some(), perms);
        cli_cases(&mut b, system.is_some(), &mut keep_alive, &mut notes);
    }
    if opts.baselines {
        let (cases, skipped) = baselines::cases(&baselines::Context::detect(perms));
        for c in cases {
            b.push(c);
        }
        for s in skipped {
            b.skip(s.key, s.meta, s.reason);
        }
    }
    Plan { cases: b.cases, skipped: b.skipped, keep_alive, notes }
}

// ---------------------------------------------------------------------------------------------
// Pure CPU and mock-backed cases (T0)

fn pure_cases(b: &mut Builder<'_>) {
    use cu_image::{scale, EncodeOptions, Encoder, Filter, Fit};

    let frame = ops::synthetic_frame();
    // C5: downscale only.
    for (variant, fit) in
        [("fit-claude", Fit::CLAUDE), ("box-2x-points", Fit::POINTS), ("max-1280", Fit::max_dimension(1280))]
    {
        let f = frame.clone();
        b.push(Case::warm(
            Key::new("C5", variant, "cu", Tier::T0, Mode::Warm),
            meta(&format!("downscale 2560x1600 BGRA to {variant}"), RUST_API, SYNTH),
            1000,
            move || match scale::fit(&f, &fit, Filter::Auto) {
                Ok(s) => Outcome::bytes(s.frame.data.len()),
                Err(e) => Outcome::err(e),
            },
        ));
    }
    // C6: the MCP payload — downscale + encode + base64.
    let mut encodes: Vec<(String, EncodeOptions, cu_core::Frame, usize)> = vec![
        ("png-native+b64".into(), EncodeOptions::png(), frame.clone(), 300),
        ("jpeg80-native+b64".into(), EncodeOptions::jpeg(80), frame.clone(), 300),
        ("png-claude+b64".into(), EncodeOptions::png().with_fit(Fit::CLAUDE), frame.clone(), 1000),
        ("jpeg80-claude+b64".into(), EncodeOptions::jpeg(80).with_fit(Fit::CLAUDE), frame.clone(), 1000),
        (
            "jpeg80-max1280+b64".into(),
            EncodeOptions::jpeg(80).with_fit(Fit::max_dimension(1280)),
            frame.clone(),
            1000,
        ),
        (
            "jpeg80-openai-high+b64".into(),
            EncodeOptions::jpeg(80).with_fit(Fit::OPENAI_HIGH),
            frame.clone(),
            1000,
        ),
        ("png-points+b64".into(), EncodeOptions::png().with_fit(Fit::POINTS), frame.clone(), 1000),
    ];
    if b.opts.five_k {
        let big = cu_image::synth::desktop(5120, 2880);
        encodes.push(("5k-png-native+b64".into(), EncodeOptions::png(), big.clone(), 100));
        encodes.push((
            "5k-jpeg80-claude+b64".into(),
            EncodeOptions::jpeg(80).with_fit(Fit::CLAUDE),
            big,
            300,
        ));
    }
    for (variant, opts, f, n) in encodes {
        let mut enc = Encoder::new();
        let source = if variant.starts_with("5k") { "synthetic 5120x2880 desktop" } else { SYNTH };
        b.push(Case::warm(
            Key::new("C6", &variant, "cu", Tier::T0, Mode::Warm),
            meta(&format!("BGRA frame → {variant} (cu_image::Encoder, reused)"), RUST_API, source),
            n,
            move || match enc.encode_base64(&f, &opts) {
                Ok(t) => Outcome::bytes(t.text.len()),
                Err(e) => Outcome::err(e),
            },
        ));
    }
    let blob: Arc<Vec<u8>> = Arc::new((0..1 << 20).map(|i| (i * 31 % 251) as u8).collect());
    let mut out = String::new();
    b.push(Case::warm(
        Key::new("C6", "base64-1MiB", "cu", Tier::T0, Mode::Warm),
        meta(
            "base64 of 1 MiB (cu_image::base64::encode_into, reused buffer)",
            RUST_API,
            "deterministic bytes",
        ),
        2000,
        move || {
            out.clear();
            cu_image::base64::encode_into(&blob, &mut out);
            Outcome::bytes(out.len())
        },
    ));

    // F1: observation build and render on the realistic fixtures.
    use cu_observe::{fixtures, observe, Format, ObserveOptions, RenderOptions};
    let mut scenarios = fixtures::all();
    scenarios.push(fixtures::Scenario {
        name: "synthetic-2k",
        tree: fixtures::synthetic(2000),
        ..fixtures::finder()
    });
    for sc in scenarios {
        let backend = sc.mock().backend();
        let opts = ObserveOptions::default();
        b.push(Case::warm(
            Key::new("F1", &format!("observe+outline-{}", sc.name), "cu", Tier::T0, Mode::Warm),
            meta(
                &format!(
                    "observe() + outline render, {} fixture (prune, marks, fuse, render; tokens = estimate)",
                    sc.name
                ),
                RUST_API,
                "cu-observe fixture on MockComputer",
            ),
            1000,
            move || {
                let obs = observe(&backend, &opts);
                let r = obs.render(&RenderOptions::new(Format::Outline));
                Outcome { bytes: Some(r.text.len() as u64), tokens: Some(r.tokens as u64), ..Outcome::ok() }
            },
        ));
    }
    let finder = fixtures::finder();
    let obs = Arc::new(observe(&finder.mock().backend(), &ObserveOptions::default()));
    for format in Format::ALL {
        let obs = obs.clone();
        b.push(Case::warm(
            Key::new("F1", &format!("render-{}-finder", format.name()), "cu", Tier::T0, Mode::Warm),
            meta(
                &format!("render a built Finder observation as {}", format.name()),
                RUST_API,
                "cu-observe Finder fixture",
            ),
            2000,
            move || {
                let r = obs.render(&RenderOptions::new(format));
                Outcome { bytes: Some(r.text.len() as u64), tokens: Some(r.tokens as u64), ..Outcome::ok() }
            },
        ));
    }
    let raw_tokens = {
        let json = serde_json::to_string(&finder.tree).unwrap_or_default();
        (json.len(), cu_observe::Estimator::Heuristic.estimate(&json))
    };
    let tree_for_json = finder.tree.clone();
    b.push(Case::warm(
        Key::new("F1", "raw-tree-json-finder", "cu", Tier::T0, Mode::Warm),
        meta(
            "serialize the raw Finder AX tree as JSON (the unpruned baseline payload)",
            RUST_API,
            "cu-observe Finder fixture",
        ),
        1000,
        move || match serde_json::to_string(&tree_for_json) {
            Ok(s) => {
                Outcome { bytes: Some(s.len() as u64), tokens: Some(raw_tokens.1 as u64), ..Outcome::ok() }
            }
            Err(e) => Outcome::err(e),
        },
    ));

    // F2: an observation turn as a delta against the previous one (cu_observe::Observer), on the
    // Finder fixture with one button title changing between turns.
    {
        let mut changed = finder.tree.clone();
        fn retitle(e: &mut cu_core::Element) -> bool {
            if e.role == "AXButton" && e.title.is_some() {
                e.title = Some(format!("{} (renamed)", e.title.as_deref().unwrap_or("")));
                return true;
            }
            e.children.iter_mut().any(retitle)
        }
        let did = retitle(&mut changed.root);
        let a = finder.mock().backend();
        let mb = finder.mock();
        mb.set_tree(changed);
        let bk = mb.backend();
        let mut observer = cu_observe::Observer::new(ObserveOptions::default());
        let ropts = RenderOptions::new(Format::Outline);
        observer.render(&a, &ropts);
        let mut flip = false;
        b.push(Case::warm(
            Key::new("F2", "observer-delta-finder", "cu", Tier::T0, Mode::Warm),
            meta(
                "Observer::render turn on the Finder fixture where one button title changed since the last \
                 turn: observe + match + delta render (tokens = estimate; compare F1/observe+outline-finder)",
                RUST_API,
                "cu-observe Finder fixture on MockComputer",
            ),
            1000,
            move || {
                flip = !flip;
                let t = observer.render(if flip { &bk } else { &a }, &ropts);
                Outcome {
                    ok: did && !t.full,
                    bytes: Some(t.text.len() as u64),
                    tokens: Some(t.tokens as u64),
                    error: (t.full || !did).then(|| "expected a delta, got a full observation".to_string()),
                    ..Outcome::default()
                }
            },
        ));
    }

    // W1: CPU cost of the cu-wait settle algorithm itself, on 2560x1600 frames: a scripted screen
    // on a virtual clock, so no time is spent waiting and capture cost is excluded.
    {
        use crate::settle_sim::{run_trial, strategies, Scene, SimOptions, World, PROFILES, REFERENCE};
        let opts = SimOptions { jitter_sigma: 0.0, capture_ms: 5.0, ..SimOptions::default() };
        let mock = cu_core::mock::MockComputer::new();
        for name in ["120ms", "never"] {
            let profile = PROFILES.iter().find(|p| p.name == name).expect("profile");
            let scene = Arc::new(Scene::new(profile, (1280.0, 800.0)));
            let world = World::draw(profile, &opts, &mut crate::stats::Rng::new(1));
            let strategy = strategies()[REFERENCE].clone();
            let (o, m) = (opts.clone(), mock.clone());
            b.push(Case::single(
                Key::new("W1", &format!("settle-cpu-{name}-2560x1600"), "cu", Tier::T0, Mode::Warm),
                meta(
                    &format!(
                        "cu-wait act_and_settle CPU time, `{name}` profile, 2560x1600 BGRA frames (scripted \
                         screen on a virtual clock: diffing and bookkeeping only, no waiting, capture cost \
                         excluded); bytes column = frames compared"
                    ),
                    RUST_API,
                    "scripted screen (cu_wait::testing::ScriptedScreen)",
                ),
                300,
                move || match run_trial(&scene, world, &strategy, &o, &m) {
                    Ok(t) if !t.stale => Outcome::bytes(t.captures as usize),
                    Ok(t) => Outcome::err(format!("stale settle: {t:?}")),
                    Err(e) => Outcome::err(e),
                },
            ));
        }
    }

    // Q: selectors, lookup and hit testing on fixture trees.
    let ftree = Arc::new(finder.tree.clone());
    for (variant, sel) in [
        ("select-all-buttons", "button"),
        ("select-search-field", "searchfield, textfield"),
        ("select-row-has-text", "row:has(text)"),
    ] {
        let t = ftree.clone();
        b.push(Case::warm(
            Key::new("Q1", variant, "cu", Tier::T0, Mode::Warm),
            meta(
                &format!("cu_query::select_all({sel:?}) on the Finder tree, parse included; bytes column = matches"),
                RUST_API,
                "cu-observe Finder fixture",
            ),
            2000,
            move || match cu_query::select_all(&*t, sel) {
                Ok(m) => Outcome::bytes(m.len()),
                Err(e) => Outcome::err(e),
            },
        ));
    }
    let t = ftree.clone();
    b.push(Case::warm(
        Key::new("Q1", "index-build", "cu", Tier::T0, Mode::Warm),
        meta("cu_query::Index::new on the Finder tree", RUST_API, "cu-observe Finder fixture"),
        2000,
        move || {
            std::hint::black_box(cu_query::Index::new(&*t));
            Outcome::ok()
        },
    ));
    let t = ftree.clone();
    b.push(Case::warm(
        Key::new("Q1", "fuzzy-find-best", "cu", Tier::T0, Mode::Warm),
        meta(
            "cu_query::find_best(\"search\") ranking on the Finder tree; bytes column = matches",
            RUST_API,
            "cu-observe Finder fixture",
        ),
        2000,
        move || Outcome::bytes(cu_query::find_best(&*t, "search").len()),
    ));
    let big = Arc::new(fixtures::synthetic(10_000));
    let last_id = big.root.iter().filter_map(|(e, _)| e.id.clone()).last();
    let nodes = big.root.count();
    let t = big.clone();
    b.push(Case::warm(
        Key::new("Q2", "find-by-id-10k", "cu", Tier::T0, Mode::Warm),
        meta(
            &format!("Element::find_by_id, worst case (last of {nodes} nodes)"),
            RUST_API,
            "synthetic 10k-node tree",
        ),
        2000,
        move || match &last_id {
            Some(id) => Outcome::from_result(t.root.find_by_id(id).ok_or("not found")),
            None => Outcome::err("synthetic tree has no ids"),
        },
    ));
    let t = big.clone();
    b.push(Case::warm(
        Key::new("Q3", "hit-test-10k", "cu", Tier::T0, Mode::Warm),
        meta(&format!("Element::hit_test on a {nodes}-node tree"), RUST_API, "synthetic 10k-node tree"),
        5000,
        move || Outcome::from_result(t.root.hit_test(Point::new(250.0, 400.0)).ok_or("no hit")),
    ));
    let t = big.clone();
    b.push(Case::warm(
        Key::new("Q1", "select-button-10k", "cu", Tier::T0, Mode::Warm),
        meta(
            &format!(
                "cu_query::select_all(\"button:enabled\") on a {nodes}-node tree; bytes column = matches"
            ),
            RUST_API,
            "synthetic 10k-node tree",
        ),
        300,
        move || match cu_query::select_all(&*t, "button:enabled") {
            Ok(m) => Outcome::bytes(m.len()),
            Err(e) => Outcome::err(e),
        },
    ));

    // I0: input event construction (planning only, events discarded).
    use cu_core::{InputDriver, KeyChord, Modifiers, MouseButton};
    let driver = Arc::new(cu_input::Driver::with_sink(cu_input::NullSink, cu_input::InputConfig::default()));
    let chord: KeyChord = "cmd+shift+a".parse().expect("valid chord");
    let ascii: String = "The quick brown fox jumps over the lazy dog. ".repeat(3).chars().take(100).collect();
    let unicode: String = "héllo wörld 你好世界 👋🏽 ".repeat(8).chars().take(100).collect();
    let input_cases: Vec<(&str, &str, PlanFn)> = vec![
        (
            "click",
            "click: move + down + up",
            Box::new(|d| d.click(Point::new(400.0, 300.0), MouseButton::Left, 1, Modifiers::NONE)),
        ),
        (
            "key-chord",
            "key chord cmd+shift+a (modifier presses included)",
            Box::new(move |d| d.key_chord(chord)),
        ),
        ("type-100-ascii", "type 100 ASCII characters", Box::new(move |d| d.type_text(&ascii))),
        (
            "type-100-unicode",
            "type 100 characters with accents, CJK and emoji",
            Box::new(move |d| d.type_text(&unicode)),
        ),
    ];
    for (variant, title, f) in input_cases {
        let d = driver.clone();
        b.push(Case::warm(
            Key::new("I0", variant, "cu", Tier::T0, Mode::Warm),
            meta(
                &format!(
                    "plan synthetic events for {title} (cu_input::Driver + NullSink: nothing is posted)"
                ),
                RUST_API,
                "none (no OS calls)",
            ),
            5000,
            move || Outcome::from_result(f(&d)),
        ));
    }
    let action_json = r#"{"type":"click","at":{"x":320,"y":415}}"#;
    let mock = cu_core::mock::MockComputer::new();
    let mb = mock.backend();
    b.push(Case::warm(
        Key::new("X1", "action-json-dispatch-mock", "cu", Tier::T0, Mode::Warm),
        meta("parse an Action from JSON and Backend::perform it on MockComputer", RUST_API, "mock backend"),
        5000,
        move || {
            let r = serde_json::from_str::<cu_core::Action>(action_json)
                .map_err(|e| e.to_string())
                .and_then(|a| mb.perform(&a).map_err(|e| e.to_string()));
            mock.take_events();
            Outcome::from_result(r)
        },
    ));
    let mb = cu_core::mock::MockComputer::new().backend();
    b.push(Case::warm(
        Key::new("X1", "trait-call-mock", "cu", Tier::T0, Mode::Warm),
        meta("cursor_position() through the Backend trait object (dispatch floor)", RUST_API, "mock backend"),
        10_000,
        move || Outcome::from_result(mb.input.cursor_position()),
    ));
}

// ---------------------------------------------------------------------------------------------
// The C ABI (T0 through cu-ffi's extern "C" functions)

const C_ABI: &str = "C ABI, in-process (cu-ffi extern \"C\" functions)";

fn ffi_mock_cases(b: &mut Builder<'_>) {
    use crate::ffi::{abi_version, null_handle_error, MockHandle};
    b.push(Case::warm(
        Key::new("X1", "ffi-abi-version", "cu", Tier::T0, Mode::Warm),
        meta("cu_abi_version(): one call across the C boundary (the floor)", C_ABI, "none"),
        10_000,
        || Outcome::from_result(if abi_version() > 0 { Ok(()) } else { Err("zero ABI version") }),
    ));
    b.push(Case::warm(
        Key::new("X1", "ffi-error-path", "cu", Tier::T0, Mode::Warm),
        meta(
            "cu_cursor_position(NULL): argument check, error formatting, thread-local error store",
            C_ABI,
            "none",
        ),
        10_000,
        || Outcome::from_result(if null_handle_error() != 0 { Ok(()) } else { Err("NULL accepted") }),
    ));
    let mock = match MockHandle::new() {
        Ok(m) => std::rc::Rc::new(std::cell::RefCell::new(m)),
        Err(e) => {
            b.skip(
                Key::new("X1", "ffi-cursor-mock", "cu", Tier::T0, Mode::Warm),
                meta("cu-ffi mock computer", C_ABI, "mock backend"),
                e,
            );
            return;
        }
    };
    let m = mock.clone();
    b.push(Case::warm(
        Key::new("X1", "ffi-cursor-mock", "cu", Tier::T0, Mode::Warm),
        meta(
            "cu_cursor_position on the mock: handle check + backend call + struct out-parameter \
             (compare X1/trait-call-mock)",
            C_ABI,
            "mock backend",
        ),
        10_000,
        move || Outcome::from_result(m.borrow().cursor()),
    ));
    let m = mock.clone();
    b.push(Case::warm(
        Key::new("X1", "ffi-click-mock", "cu", Tier::T0, Mode::Warm),
        meta("cu_click on the mock (3 recorded events; compare I0/click)", C_ABI, "mock backend"),
        5000,
        move || Outcome::from_result(m.borrow_mut().click(10.0, 20.0)),
    ));
    let m = mock;
    b.push(Case::warm(
        Key::new("X1", "ffi-perform-json-mock", "cu", Tier::T0, Mode::Warm),
        meta(
            "cu_perform with a JSON click on the mock (compare X1/action-json-dispatch-mock)",
            C_ABI,
            "mock backend",
        ),
        5000,
        move || {
            Outcome::from_result(
                m.borrow_mut().perform_json(c"{\"type\":\"click\",\"at\":{\"x\":10,\"y\":20}}"),
            )
        },
    ));
}

/// Read-only queries on the real computer through the C ABI. The system handle type exposes
/// no input or app-control call at all.
fn ffi_system_cases(b: &mut Builder<'_>) {
    let key = Key::new("I1", "ffi-cursor-system", "cu", Tier::T0, Mode::Warm);
    let m =
        meta("cu_cursor_position on the system computer (compare I1/cursor)", C_ABI, "live OS (read-only)");
    let sys = match crate::ffi::SystemHandle::new() {
        Ok(s) => std::rc::Rc::new(s),
        Err(e) => {
            b.skip(key, m, e);
            return;
        }
    };
    let s = sys.clone();
    b.push(Case::warm(key, m, 10_000, move || Outcome::from_result(s.cursor())));
    let s = sys;
    b.push(Case::single(
        Key::new("P1", "ffi-windows-json-system", "cu", Tier::T0, Mode::Warm),
        meta(
            "cu_windows_json + cu_string_free on the system computer (compare P1/windows); bytes = JSON",
            C_ABI,
            "live OS (read-only)",
        ),
        2000,
        move || match s.windows_json_len() {
            Ok(n) => Outcome::bytes(n),
            Err(e) => Outcome::err(e),
        },
    ));
}

// ---------------------------------------------------------------------------------------------
// Read-only OS cases (T0)

fn op_case(name: &str, backend: Option<Backend>, n: usize) -> Case {
    let spec = ops::spec(name).expect("known op");
    let mut ctx = OpCtx::default();
    let op_name = spec.name;
    let batch = matches!(spec.need, Need::Nothing) || matches!(name, "is-trusted" | "cursor" | "displays");
    let key = Key::new(spec.bench, spec.name, "cu", Tier::T0, Mode::Warm);
    let m = meta(spec.title, RUST_API, spec.source);
    let f = move || ops::call(op_name, backend.as_ref(), &mut ctx);
    if batch {
        Case::warm(key, m, n, f)
    } else {
        Case::single(key, m, n, f)
    }
}

fn system_cases(b: &mut Builder<'_>, sys: &Backend, perms: &Permissions) {
    for (op, n) in [
        ("displays", 10_000),
        ("running-apps", 2000),
        ("frontmost", 5000),
        ("windows", 2000),
        ("cursor", 10_000),
        ("is-trusted", 10_000),
        ("permissions", 2000),
        ("ocr-fast", 200),
        ("ocr-accurate", 100),
        ("ocr-fast-region", 1000),
        ("ocr-accurate-region", 300),
    ] {
        b.push(op_case(op, Some(sys.clone()), n));
    }

    // Screen Recording.
    let cap_cases: Vec<(&str, &str, TargetFn, usize)> = {
        let s = sys.clone();
        let s2 = sys.clone();
        vec![
            (
                "capture-cached",
                "main display, cached (max_age 50 ms)",
                Box::new(|| Some(CaptureOptions { max_age_ms: 50, ..CaptureOptions::default() })),
                2000,
            ),
            (
                "capture-fresh",
                "main display, fresh (max_age 0)",
                Box::new(|| Some(CaptureOptions::default())),
                2000,
            ),
            (
                "capture-window-frontmost",
                "frontmost normal-layer window",
                Box::new(move || {
                    let w = s.apps.windows().ok()?.into_iter().find(|w| w.layer == 0 && w.on_screen)?;
                    Some(CaptureOptions::target(CaptureTarget::Window(w.id)))
                }),
                2000,
            ),
            (
                "capture-region-400x300",
                "400x300 pt region at the centre of the main display",
                Box::new(move || {
                    let d = s2.screen.displays().ok()?.into_iter().find(|d| d.is_main)?;
                    let c = d.bounds.center();
                    Some(CaptureOptions {
                        max_age_ms: 0,
                        ..CaptureOptions::target(CaptureTarget::Region(Rect::new(
                            c.x - 200.0,
                            c.y - 150.0,
                            400.0,
                            300.0,
                        )))
                    })
                }),
                2000,
            ),
        ]
    };
    for (variant, title, opts, n) in cap_cases {
        let bench = if variant.contains("window") {
            "C3"
        } else if variant.contains("region") {
            "C4"
        } else {
            "C2"
        };
        let key = Key::new(bench, variant, "cu", Tier::T0, Mode::Warm);
        let m = meta(
            &format!("capture {title} to an in-memory BGRA frame"),
            RUST_API,
            "live screen (pixels stay in memory)",
        );
        if !perms.screen_recording {
            b.skip(key, m, "Screen Recording not granted to this process");
            continue;
        }
        match opts() {
            Some(o) => {
                let s = sys.clone();
                b.push(Case::single(key, m, n, move || match s.screen.capture(&o) {
                    Ok(f) => Outcome::bytes(f.data.len()),
                    Err(e) => Outcome::err(e),
                }));
            }
            None => b.skip(key, m, "no suitable target found"),
        }
    }
    let key = Key::new("C6", "capture+jpeg80-claude+b64", "cu", Tier::T0, Mode::Warm);
    let m = meta(
        "fresh capture → JPEG q80 at Fit::CLAUDE → base64 (the full MCP screenshot payload)",
        RUST_API,
        "live screen (pixels stay in memory)",
    );
    if perms.screen_recording {
        let s = sys.clone();
        let mut enc = cu_image::Encoder::new();
        let opts = cu_image::EncodeOptions::jpeg(80).with_fit(cu_image::Fit::CLAUDE);
        b.push(Case::single(key, m, 1000, move || {
            match s
                .screen
                .capture(&CaptureOptions::default())
                .map_err(|e| e.to_string())
                .and_then(|f| enc.encode_base64(&f, &opts).map(|t| t.text.len()).map_err(|e| e.to_string()))
            {
                Ok(n) => Outcome::bytes(n),
                Err(e) => Outcome::err(e),
            }
        }));
    } else {
        b.skip(key, m, "Screen Recording not granted to this process");
    }

    // Accessibility.
    let apps = sys.apps.running_apps().unwrap_or_default();
    let mut ax: Vec<(String, String, BoxedOp, usize)> = Vec::new();
    for name in &b.opts.ax_apps {
        let pid = apps.iter().find(|a| &a.name == name).map(|a| a.pid);
        for (variant, visible_only, max_nodes) in
            [("full", false, None), ("visible", true, None), ("limited-200", true, Some(200))]
        {
            let label = format!("{name}-{variant}");
            let title = format!("AX tree snapshot of {name} ({variant}); bytes column = node count");
            match pid {
                Some(pid) => {
                    let s = sys.clone();
                    let opts = TreeOptions {
                        target: TreeTarget::App(pid),
                        visible_only,
                        max_nodes,
                        ..TreeOptions::default()
                    };
                    ax.push((
                        label,
                        title,
                        Box::new(move || match s.accessibility.tree(&opts) {
                            Ok(t) => Outcome::bytes(t.root.count()),
                            Err(e) => Outcome::err(e),
                        }),
                        200,
                    ));
                }
                None => b.skip(
                    Key::new("A4", &label, "cu", Tier::T0, Mode::Warm),
                    meta(&title, RUST_API, "live OS (read-only)"),
                    format!("{name} is not running (cu-bench never launches apps)"),
                ),
            }
        }
    }
    let s = sys.clone();
    let centre =
        sys.screen.displays().ok().and_then(|d| d.into_iter().find(|d| d.is_main)).map(|d| d.bounds.center());
    if let Some(c) = centre {
        ax.push((
            "element-at-centre".into(),
            "AX element_at(centre of main display)".into(),
            Box::new(move || Outcome::from_result(s.accessibility.element_at(c))),
            2000,
        ));
    } else {
        b.skip(
            Key::new("A2", "element-at-centre", "cu", Tier::T0, Mode::Warm),
            meta("AX element_at(centre of main display)", RUST_API, "live OS (read-only)"),
            "no main display reported, so no point to hit-test",
        );
    }
    let s = sys.clone();
    ax.push((
        "focused-element".into(),
        "AX focused_element()".into(),
        Box::new(move || Outcome::from_result(s.accessibility.focused_element())),
        2000,
    ));
    let s = sys.clone();
    ax.push((
        "observe-live".into(),
        "cu_observe::observe() of the frontmost app + outline render (tokens = estimate)".into(),
        Box::new(move || {
            let obs = cu_observe::observe(
                &s,
                &cu_observe::ObserveOptions { ocr: cu_observe::OcrMode::Off, ..Default::default() },
            );
            let r = obs.render(&cu_observe::RenderOptions::new(cu_observe::Format::Outline));
            Outcome {
                bytes: Some(r.text.len() as u64),
                tokens: Some(r.tokens as u64),
                ok: obs.stats.raw_nodes > 0,
                ..Outcome::default()
            }
        }),
        200,
    ));
    for (variant, title, f, n) in ax {
        let bench = if variant.starts_with("element-at") {
            "A2"
        } else if variant.starts_with("focused") {
            "A3"
        } else if variant.starts_with("observe") {
            "F1"
        } else {
            "A4"
        };
        let key = Key::new(bench, &variant, "cu", Tier::T0, Mode::Warm);
        let m = meta(&title, RUST_API, "live OS (read-only)");
        if perms.accessibility {
            b.push(Case::single(key, m, n, f));
        } else {
            b.skip(key, m, "Accessibility not granted to this process");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// T1: daemon and MCP children

fn ipc_cases(
    b: &mut Builder<'_>,
    system: bool,
    keep: &mut Vec<Box<dyn std::any::Any>>,
    notes: &mut Vec<String>,
) {
    let exe = b.opts.exe.clone();
    for kind in [BackendKind::Mock, BackendKind::System] {
        if kind == BackendKind::System && !system {
            continue;
        }
        let src = if kind == BackendKind::Mock {
            "mock backend in the daemon process"
        } else {
            "live OS (read-only) in the daemon process"
        };
        match DaemonChild::spawn(&exe, kind) {
            Ok(d) => {
                let via = "cu-daemon child process over a Unix socket";
                let client = d.client.clone();
                let backend = d.backend();
                if kind == BackendKind::Mock {
                    let c = client.clone();
                    b.push(Case::single(
                        Key::new("X1", "daemon-ping", "cu", Tier::T1, Mode::Warm),
                        meta("daemon ping round trip", via, src),
                        10_000,
                        move || Outcome::from_result(c.ping()),
                    ));
                    let bk = backend.clone();
                    b.push(Case::single(
                        Key::new("X1", "daemon-cursor-mock", "cu", Tier::T1, Mode::Warm),
                        meta("cursor_position() through the daemon", via, src),
                        10_000,
                        move || Outcome::from_result(bk.input.cursor_position()),
                    ));
                    let bk = backend.clone();
                    b.push(Case::single(
                        Key::new("X1", "daemon-click-mock", "cu", Tier::T1, Mode::Warm),
                        meta("Backend::perform(click) through the daemon (mock records it)", via, src),
                        5000,
                        move || {
                            Outcome::from_result(
                                bk.perform(&cu_core::Action::click(Point::new(320.0, 415.0))),
                            )
                        },
                    ));
                    let c = client.clone();
                    let batch: Vec<cu_core::Action> = (0..10)
                        .map(|i| cu_core::Action::click(Point::new(100.0 + i as f64, 100.0)))
                        .collect();
                    b.push(Case::single(
                        Key::new("X1", "daemon-batch10-mock", "cu", Tier::T1, Mode::Warm),
                        meta("one batch call with 10 clicks through the daemon", via, src),
                        2000,
                        move || Outcome::from_result(c.batch(batch.clone(), true)),
                    ));
                    let bk = backend.clone();
                    b.push(Case::single(Key::new("C2", "daemon-capture-shm-mock", "cu", Tier::T1, Mode::Warm), meta("capture of the mock 2560x1600 frame through the daemon (pixels via shared memory)", via, src), 2000, move || match bk.screenshot() {
                        Ok(f) => Outcome::bytes(f.data.len()),
                        Err(e) => Outcome::err(e),
                    }));
                } else {
                    for (variant, bench, title) in [
                        ("daemon-displays", "C1", "list displays (bytes column = items returned)"),
                        ("daemon-running-apps", "P1", "list running apps (bytes column = items returned)"),
                        ("daemon-windows", "P1", "list windows (bytes column = items returned)"),
                        ("daemon-cursor", "I1", "cursor position"),
                    ] {
                        let bk = backend.clone();
                        b.push(Case::single(
                            Key::new(bench, variant, "cu", Tier::T1, Mode::Warm),
                            meta(&format!("{title} through the daemon"), via, src),
                            2000,
                            move || match variant {
                                "daemon-displays" => match bk.screen.displays() {
                                    Ok(v) if v.is_empty() => Outcome::err("returned no displays"),
                                    r => ops::count(r),
                                },
                                "daemon-running-apps" => ops::count(bk.apps.running_apps()),
                                "daemon-windows" => ops::count(bk.apps.windows()),
                                _ => Outcome::from_result(bk.input.cursor_position()),
                            },
                        ));
                    }
                }
                keep.push(Box::new(d));
            }
            Err(e) => notes.push(format!("daemon child ({}) failed to start: {e}", kind.as_str())),
        }

        let src = if kind == BackendKind::Mock {
            "mock backend in the MCP server process"
        } else {
            "live OS (read-only) in the MCP server process"
        };
        match McpChild::spawn(&exe, kind) {
            Ok(m) => {
                let via = "cu-mcp stdio child process (JSON-RPC over pipes)";
                let m = Arc::new(std::sync::Mutex::new(m));
                let calls: Vec<(&str, &str, &str, serde_json::Value, usize)> = if kind == BackendKind::Mock {
                    vec![
                        ("X1", "mcp-ping", "ping", json!({}), 10_000),
                        ("X1", "mcp-tools-list", "tools/list", json!({}), 2000),
                        (
                            "X1",
                            "mcp-click-mock",
                            "tools/call",
                            json!({"name": "click", "arguments": {"x": 100, "y": 100}}),
                            5000,
                        ),
                        (
                            "C6",
                            "mcp-screenshot-mock",
                            "tools/call",
                            json!({"name": "screenshot", "arguments": {}}),
                            300,
                        ),
                    ]
                } else {
                    vec![
                        (
                            "P1",
                            "mcp-list-apps",
                            "tools/call",
                            json!({"name": "list_apps", "arguments": {}}),
                            1000,
                        ),
                        (
                            "P1",
                            "mcp-list-windows",
                            "tools/call",
                            json!({"name": "list_windows", "arguments": {}}),
                            1000,
                        ),
                    ]
                };
                for (bench, variant, method, params, n) in calls {
                    let m = m.clone();
                    let title = match method {
                        "tools/call" => format!(
                            "MCP tools/call {} round trip; bytes = response line",
                            params["name"].as_str().unwrap_or("?")
                        ),
                        other => format!("MCP {other} round trip; bytes = response line"),
                    };
                    b.push(Case::single(
                        Key::new(bench, variant, "cu", Tier::T1, Mode::Warm),
                        meta(&title, via, src),
                        n,
                        move || {
                            let mut c = m.lock().unwrap_or_else(|e| e.into_inner());
                            match c.request(method, params.clone()) {
                                Ok(r)
                                    if r.get("isError").and_then(serde_json::Value::as_bool)
                                        == Some(true) =>
                                {
                                    Outcome::err(r)
                                }
                                Ok(_) => Outcome::bytes(c.last_response_len()),
                                Err(e) => Outcome::err(e),
                            }
                        },
                    ));
                }
                keep.push(Box::new(m));
            }
            Err(e) => notes.push(format!("MCP child ({}) failed to start: {e}", kind.as_str())),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// T2 and cold

fn spawn_cases(b: &mut Builder<'_>, system: bool, perms: &Permissions) {
    let exe = b.opts.exe.clone();
    let gap = b.opts.cold_gap;
    let cold_ops = [
        "backend",
        "displays",
        "running-apps",
        "windows",
        "cursor",
        "ocr-fast",
        "ocr-accurate",
        "encode-jpeg-claude",
        "observe-mock",
        "capture-fresh",
        "ax-tree-frontmost",
    ];
    let usable = |spec: &ops::OpSpec| -> Result<(), String> {
        match spec.need {
            Need::Nothing => Ok(()),
            Need::System if system => Ok(()),
            Need::System => Err("system backend unavailable".into()),
            Need::Permission(Permission::ScreenRecording) if perms.screen_recording => Ok(()),
            Need::Permission(Permission::Accessibility) if perms.accessibility => Ok(()),
            Need::Permission(p) => Err(format!("{p} not granted to this process")),
        }
    };
    for op in cold_ops {
        let spec = ops::spec(op).expect("known op");
        let key = Key::new(spec.bench, op, "cu", Tier::T0, Mode::Cold);
        let m = CaseMeta {
            title: format!("{} — first call in a fresh process (measured inside the child)", spec.title),
            via: "Rust API, fresh process (cu-bench __once)".into(),
            source: spec.source.into(),
            command: Some(format!("cu-bench __once {op}")),
        };
        match usable(spec) {
            Ok(()) => {
                let exe = exe.clone();
                b.push(Case::single(key, m, 30, move || cold_outcome(&exe, op)).with_gap(gap));
            }
            Err(r) => b.skip(key, m, r),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// T2: the `cu` binary, one process per call

fn cli_cases(
    b: &mut Builder<'_>,
    system: bool,
    keep: &mut Vec<Box<dyn std::any::Any>>,
    notes: &mut Vec<String>,
) {
    use crate::cli::{self, Build};
    let wanted = [Build::Default, Build::Thin].into_iter().any(|bd| b.opts.cu.get(bd).is_some());
    // A read-only system daemon of our own for the `--daemon` cases (never the owner's).
    let daemon = if system && wanted {
        match DaemonChild::spawn(&b.opts.exe, BackendKind::System) {
            Ok(d) => Some(d),
            Err(e) => {
                notes.push(format!("read-only daemon for the cu --daemon cases failed to start: {e}"));
                None
            }
        }
    } else {
        None
    };
    let socket = daemon.as_ref().map(|d| d.socket().to_path_buf());
    let no_daemon = Arc::new(cli::no_daemon_socket());
    let gap = b.opts.cold_gap / 4;
    for build in [Build::Default, Build::Thin] {
        let bin = b.opts.cu.get(build).map(|p| p.to_path_buf());
        for call in cli::calls(build, socket.as_deref()) {
            let key = Key::new(call.bench, &cli::variant(build, &call), "cu", Tier::T2, Mode::Warm);
            let route = match call.route {
                cli::Route::None => "no backend",
                cli::Route::Mock => "mock backend",
                cli::Route::InProcess => "live OS (read-only commands), in-process backend",
                cli::Route::Daemon(_) => "live OS (read-only) via the suite's read-only daemon child",
            };
            let via = format!("process spawn: `cu` CLI, {} build", build.as_str());
            match &bin {
                Some(cu) => {
                    let argv = cli::argv(cu, &call);
                    let m = CaseMeta {
                        title: format!("{} — whole process per call", call.title),
                        via,
                        source: route.into(),
                        command: Some(cli::display(&argv)),
                    };
                    let nd = no_daemon.clone();
                    b.push(Case::single(key, m, 50, move || cli::run_once(&argv, &nd)).with_gap(gap));
                }
                None => b.skip(
                    key,
                    meta(call.title, &via, route),
                    format!(
                        "cu ({}) binary not found; build it with: {}",
                        build.as_str(),
                        build.build_command()
                    ),
                ),
            }
        }
    }
    if let Some(d) = daemon {
        keep.push(Box::new(d));
    }
}
