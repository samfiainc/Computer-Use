//! Snapshot ("golden") tests: every renderer on every fixture, plus deltas and budgets.
//!
//! Expected outputs live in `tests/golden/`. After an intentional change, regenerate with
//! `UPDATE_GOLDEN=1 cargo test -p cu-observe --test golden` and review the diff.

use std::path::PathBuf;

use cu_observe::fixtures::{self, Scenario};
use cu_observe::tokens::{chars_div4, heuristic};
use cu_observe::{observe, DeltaRenderOptions, Format, Observation, Profile, RenderOptions};

fn check(name: &str, actual: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("missing {}; run with UPDATE_GOLDEN=1", path.display()));
    if expected != actual {
        panic!("{name} differs from golden file (UPDATE_GOLDEN=1 to accept):\n--- expected\n{expected}\n--- actual\n{actual}");
    }
}

fn observe_scenario(s: &Scenario, profile: Profile) -> Observation {
    observe(&s.mock().backend(), &s.options(profile))
}

#[test]
fn renderers() {
    for s in fixtures::all() {
        let obs = observe_scenario(&s, Profile::Balanced);
        for format in Format::ALL {
            let r = obs.render(&RenderOptions::new(format));
            check(&format!("{}.{}.txt", s.name, format.name()), &r.text);
        }
    }
}

/// The realistic shapes: full outline, a budgeted brief with the affordance summary, and the
/// flat formats for the two web trees.
#[test]
fn shapes() {
    for s in fixtures::shapes::all() {
        let obs = observe_scenario(&s, Profile::Balanced);
        let outline = obs.render(&RenderOptions::new(Format::Outline));
        check(&format!("shapes/{}.outline.txt", s.name), &outline.text);
        let brief = RenderOptions::new(Format::Outline).with_affordances(true).with_budget(350);
        let r = obs.render(&brief);
        assert!(r.tokens <= 365, "{}: {}", s.name, r.tokens);
        check(&format!("shapes/{}.brief.txt", s.name), &r.text);
        if matches!(s.name, "browser" | "chat") {
            for format in [Format::Compact, Format::Markdown, Format::Json, Format::Html] {
                check(
                    &format!("shapes/{}.{}.txt", s.name, format.name()),
                    &obs.render(&RenderOptions::new(format)).text,
                );
            }
        }
    }
}

/// Where the tree does not explain the pixels, per shape.
#[test]
fn crop_suggestions() {
    let mut out = String::new();
    for s in fixtures::shapes::all() {
        let obs = observe_scenario(&s, Profile::Balanced);
        out.push_str(&format!("{}\n", s.name));
        let crops = obs.crop_suggestions(&cu_observe::CropOptions::default());
        if crops.is_empty() {
            out.push_str("  (nothing worth a screenshot)\n");
        }
        for c in crops {
            let r = c.rect;
            out.push_str(&format!(
                "  {:?} {:.0},{:.0} {:.0}x{:.0} score {:.2} marks {:?}\n",
                c.reason, r.x, r.y, r.width, r.height, c.score, c.marks
            ));
        }
    }
    check("shapes/crops.txt", &out);
}

#[test]
fn profiles_and_budgets() {
    let s = fixtures::finder();
    for profile in [Profile::Minimal, Profile::Full] {
        let obs = observe_scenario(&s, profile);
        let name = format!("finder.outline.{}.txt", format!("{profile:?}").to_lowercase());
        check(&name, &obs.render(&RenderOptions::new(Format::Outline)).text);
    }
    let obs = observe_scenario(&s, Profile::Balanced);
    let r = obs.render(&RenderOptions::new(Format::Outline).with_budget(300));
    assert!(r.tokens <= 310, "{}", r.tokens);
    check("finder.outline.budget300.txt", &r.text);
    let r = obs.render(&RenderOptions::new(Format::Compact).with_coords(cu_observe::Coords::Point));
    check("finder.compact.points.txt", &r.text);
}

#[test]
fn deltas() {
    let s = fixtures::settings();
    let mock = s.mock();
    let backend = mock.backend();
    let before = observe(&backend, &s.options(Profile::Balanced));
    let mut tree = s.tree.clone();
    fn edit(e: &mut cu_core::Element) {
        match e.subrole.as_deref() {
            Some("AXSwitch") => e.value = Some("0".into()),
            Some("AXSearchField") => e.value = Some("dark".into()),
            _ => {}
        }
        if e.role == "AXRadioButton" && matches!(e.title.as_deref(), Some("Auto" | "Dark")) {
            e.value = Some(if e.title.as_deref() == Some("Dark") { "1" } else { "0" }.into());
        }
        // The "Highlight color" row disappears; a confirmation appears.
        e.children.retain(|c| !c.children.iter().any(|k| k.value.as_deref() == Some("Accent Color")));
        e.children.iter_mut().for_each(edit);
    }
    edit(&mut tree.root);
    let mut saved = cu_core::Element::new("AXStaticText");
    saved.value = Some("Appearance changed".into());
    saved.frame = Some(cu_core::Rect::new(440.0, 680.0, 200.0, 16.0));
    tree.root.children[1].children.push(saved);
    mock.set_tree(tree);
    let after = observe(&backend, &s.options(Profile::Balanced));
    let delta = after.diff(&before);
    let text = delta.render(&DeltaRenderOptions::default());
    let full = after.render(&RenderOptions::default()).tokens;
    assert!(heuristic(&text) * 5 < full, "delta should be far smaller than a full observation:\n{text}");
    check("settings.delta.txt", &text);
}

/// Measured size of each representation for each fixture, as a reviewable table.
#[test]
fn size_report() {
    let mut out = String::from(
        "fixture   raw-nodes pruned-nodes marks  raw-json  outline  compact  markdown  json  html  minimal-compact  reduction(outline)\n",
    );
    for s in fixtures::all().into_iter().chain(fixtures::shapes::all()) {
        let raw_json = serde_json::to_string(&s.tree).unwrap();
        let raw = heuristic(&raw_json);
        let obs = observe_scenario(&s, Profile::Balanced);
        let t = |f: Format| obs.render(&RenderOptions::new(f)).tokens;
        let (outline, compact) = (t(Format::Outline), t(Format::Compact));
        let minimal =
            observe_scenario(&s, Profile::Minimal).render(&RenderOptions::new(Format::Compact)).tokens;
        out.push_str(&format!(
            "{:<9} {:>9} {:>12} {:>5} {:>9} {:>8} {:>8} {:>9} {:>5} {:>5} {:>16} {:>18}\n",
            s.name,
            obs.stats.raw_nodes,
            obs.stats.pruned_nodes,
            obs.marks.len(),
            raw,
            outline,
            compact,
            t(Format::Markdown),
            t(Format::Json),
            t(Format::Html),
            minimal,
            format!("{:.1}x", raw as f64 / outline as f64),
        ));
        // The authentication dialog is nine elements; there is little to remove.
        let factor = if s.name == "secure" { 3 } else { 10 };
        assert!(outline * factor < raw, "{}: outline {outline} vs raw {raw}", s.name);
        assert!(compact < outline, "{}", s.name);
        // The heuristic and chars/4 estimators should be in the same ballpark on real output.
        let text = obs.render(&RenderOptions::new(Format::Outline)).text;
        let (h, c) = (heuristic(&text), chars_div4(&text));
        assert!(h.abs_diff(c) * 2 < h.max(c), "{}: heuristic {h} vs chars/4 {c}", s.name);
    }
    out.push_str("\ntokens estimated with cu_observe::tokens::heuristic; raw-json = serde_json of the unpruned cu_core::Tree\n");
    check("sizes.txt", &out);
}
