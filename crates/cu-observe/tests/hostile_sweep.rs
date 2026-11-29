//! Hostile-input sweep: observations are serialized and read back (agent memory, logs,
//! tool arguments), and render / observe options arrive as JSON from frontends. Mutated real
//! inputs must be rejected, or rendered, diffed and summarised without a panic (the release
//! profile aborts), a hang, or an outsized allocation. Text helpers are fed arbitrary
//! strings. Uses the workspace's shared deterministic mutator; raise `CU_FUZZ_ITERS` for a
//! longer run.

use std::time::Duration;

use cu_observe::{
    fixtures, fuzzy, observe, tokens, CropOptions, DeltaRenderOptions, Format, Observation, ObserveOptions,
    Profile, RenderOptions,
};
use cu_wait::testing::fuzz::{fuzz, nested, FuzzConfig, PeakAlloc};

#[global_allocator]
static A: PeakAlloc = PeakAlloc;

fn config(name: &str) -> FuzzConfig {
    FuzzConfig::new(name).iterations(800).max_alloc(32 << 20).max_case_time(Duration::from_secs(3))
}

fn observations() -> Vec<Observation> {
    fixtures::all()
        .iter()
        .map(|s| observe(&s.mock().backend(), &s.options(Profile::Balanced)))
        .chain([observe(&cu_core::mock::MockComputer::new().backend(), &ObserveOptions::default())])
        .collect()
}

/// Everything a consumer does with an observation it read back.
fn exercise(obs: &Observation, prev: &Observation) {
    for format in Format::ALL {
        let _ = obs.render(&RenderOptions::new(format));
        let _ = obs.render(&RenderOptions::new(format).with_budget(40));
    }
    let _ = obs.header();
    let _ = obs.affordances();
    let _ = obs.crop_suggestions(&CropOptions::default());
    let _ = obs.overlay();
    for index in [0, 1, 2, 7, u32::MAX] {
        let _ = obs.click_action(index);
        let _ = obs.resolve(index);
    }
    let delta = obs.diff(prev);
    let _ = delta.render(&DeltaRenderOptions::default());
    let _ = prev.diff(obs).render(&DeltaRenderOptions::default());
    let mut copy = obs.clone();
    let _ = copy.stabilize_indices(prev);
}

#[test]
fn serialized_observations_survive_mutation() {
    let observations = observations();
    // Small observations keep more mutants valid; the fixtures exercise everything else.
    let corpus: Vec<Vec<u8>> = observations.iter().map(|o| serde_json::to_vec(o).unwrap()).collect();
    let prev = observations.last().unwrap().clone();
    let mut loaded = 0;
    let n = fuzz(&config("Observation JSON"), &corpus, |bytes| {
        if let Ok(obs) = serde_json::from_slice::<Observation>(bytes) {
            loaded += 1;
            exercise(&obs, &prev);
        }
    });
    assert!(loaded * 100 >= n, "only {loaded} of {n} mutated observations loaded");
}

/// Observations whose fields are individually made hostile: duplicate and extreme mark
/// numbers, nodes that point nowhere, non-finite geometry, huge labels, dangling focus.
#[test]
fn structurally_hostile_observations_render_and_diff() {
    use cu_core::{Point, Rect};
    let observations = observations();
    let mut rng = cu_wait::testing::fuzz::Rng::new(0x0b5e);
    let iterations = std::env::var("CU_FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(200usize);
    let weird = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.0, 1e308, -1e308, f64::MIN_POSITIVE];
    let pick = |rng: &mut cu_wait::testing::fuzz::Rng| weird[rng.below(weird.len())];
    for _ in 0..iterations {
        let mut obs = observations[rng.below(observations.len())].clone();
        let prev = observations[rng.below(observations.len())].clone();
        let n = obs.marks.len();
        for _ in 0..1 + rng.below(6) {
            if n == 0 {
                break;
            }
            let m = &mut obs.marks[rng.below(n)];
            match rng.below(8) {
                0 => m.index = [0, 1, u32::MAX, m.index][rng.below(4)],
                1 => m.node = Some([usize::MAX, 1 << 40, 0][rng.below(3)]),
                2 => {
                    m.frame = Some(Rect::new(pick(&mut rng), pick(&mut rng), pick(&mut rng), pick(&mut rng)))
                }
                3 => m.point = Some(Point::new(pick(&mut rng), pick(&mut rng))),
                4 => m.label = Some("\u{202e}x\n".repeat(2_000)),
                5 => m.confidence = Some(f32::NAN),
                6 => m.role = std::borrow::Cow::Owned(String::new()),
                _ => obs.marks.swap(0, n - 1),
            }
        }
        if let Some(focus) = obs.focused.as_mut() {
            focus.mark = Some(rng.below(3) as u32 * (u32::MAX / 2));
        }
        if rng.one_in(4) {
            obs.tree = None;
        }
        if let Some(w) = obs.windows.first_mut() {
            w.bounds = Rect::new(pick(&mut rng), 0.0, pick(&mut rng), 1.0);
        }
        exercise(&obs, &prev);
        exercise(&prev, &obs);
    }
}

/// Regression: mark numbers near `u32::MAX` — from a deserialized observation or from
/// `marks.first_index` in options JSON — overflowed `index + 1` while renumbering, a panic in
/// debug builds and silently wrapped (colliding) numbers in release.
#[test]
fn mark_numbers_at_the_top_of_the_range_do_not_overflow() {
    use cu_observe::{stabilize, MatchOptions, Observer};
    let scenario = fixtures::finder();
    let backend = scenario.mock().backend();
    let mut options = scenario.options(Profile::Balanced);
    options.marks.first_index = u32::MAX - 1;
    let top = observe(&backend, &options);
    assert!(top.marks.len() > 2 && top.marks.iter().all(|m| m.index >= u32::MAX - 1));
    // Renumbering a later observation against it.
    let mut next = observe(&backend, &scenario.options(Profile::Balanced));
    next.marks.retain(|m| m.label.is_some());
    next.marks.push(top.marks[0].clone());
    next.marks.last_mut().unwrap().label = Some("brand new".into());
    let _ = stabilize(&top.marks, &mut next.marks, &MatchOptions::default());
    let _ = next.diff(&top).render(&DeltaRenderOptions::default());
    // An observer adopting such an observation, then observing again.
    let mut observer = Observer::new(options);
    observer.advance(top.clone());
    let _ = observer.observe(&backend);
    let _ = observer.advance(top);
}

#[test]
fn option_json_survives_mutation() {
    let mut corpus: Vec<Vec<u8>> = Vec::new();
    for format in Format::ALL {
        corpus.push(serde_json::to_vec(&RenderOptions::new(format).with_budget(100)).unwrap());
    }
    for profile in [Profile::Minimal, Profile::Balanced, Profile::Full] {
        corpus.push(serde_json::to_vec(&ObserveOptions::profile(profile)).unwrap());
    }
    corpus.push(serde_json::to_vec(&CropOptions::default()).unwrap());
    let scenario = fixtures::finder();
    let backend = scenario.mock().backend();
    let obs = observe(&backend, &scenario.options(Profile::Balanced));
    fuzz(&config("options JSON").iterations(1_500), &corpus, |bytes| {
        if let Ok(options) = serde_json::from_slice::<RenderOptions>(bytes) {
            let _ = obs.render(&options);
        }
        if let Ok(options) = serde_json::from_slice::<ObserveOptions>(bytes) {
            let o = observe(&backend, &options);
            let _ = o.render(&RenderOptions::new(Format::Outline));
        }
        if let Ok(options) = serde_json::from_slice::<CropOptions>(bytes) {
            let _ = obs.crop_suggestions(&options);
        }
    });
}

#[test]
fn text_helpers_survive_arbitrary_strings() {
    let corpus: Vec<Vec<u8>> = [
        "Save As…",
        "report-00.pdf · Nov 1, 2026 at 9:00 AM",
        "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} e\u{301}\u{301}\u{301}",
        "ǅǈǋ İıẞß ﬃ",
        "                                                        ",
        "a",
    ]
    .iter()
    .map(|s| s.as_bytes().to_vec())
    .collect();
    fuzz(&config("text").iterations(4_000), &corpus, |bytes| {
        let text = String::from_utf8_lossy(bytes);
        let (a, b) = text.split_at(text.char_indices().nth(text.chars().count() / 2).map_or(0, |(i, _)| i));
        let _ = tokens::heuristic(&text);
        let _ = tokens::heuristic_centi(&text);
        let _ = tokens::chars_div4(&text);
        let _ = fuzzy::normalize(&text);
        let s = fuzzy::similarity(a, b);
        assert!((0.0..=1.0).contains(&s) || s.is_nan(), "similarity {s}");
        let c = fuzzy::coverage(a, b);
        assert!((0.0..=1.0).contains(&c) || c.is_nan(), "coverage {c}");
        let _ = fuzzy::normalized_eq(a, b);
    });
}

#[test]
fn deeply_nested_json_is_rejected_without_overflowing() {
    // Default-sized test thread on purpose: unbounded recursion would overflow here.
    for json in [
        nested("[", "", "]", 100_000),
        format!(r#"{{"marks":{}}}"#, nested("[", "", "]", 100_000)),
        format!(r#"{{"tree":{}}}"#, nested(r#"{"role":"x","children":["#, "", "]}", 50_000)),
    ] {
        assert!(serde_json::from_str::<Observation>(&json).is_err());
        assert!(serde_json::from_str::<RenderOptions>(&json).is_err());
        assert!(serde_json::from_str::<ObserveOptions>(&json).is_err());
    }
}
