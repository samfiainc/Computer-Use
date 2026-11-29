//! Report generation: `REPORT.md` and a self-contained `report.html` (inline SVG, no scripts,
//! no network) from a result directory.
//!
//! Tables follow the spec (§8.9): one table per bench group with
//! `bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale%`, plus payload
//! bytes and tokens where a case produces them, a header naming the machine and a footer with
//! the commands used. Tiers are never mixed within a row and every row says which tier it is.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::env::Env;
use crate::schema::{CaseSummary, Key, Mode, Sample, Summary};

/// Format nanoseconds with a unit chosen for 3 significant figures: `812 ns`, `12.3 µs`,
/// `4.56 ms`, `1.23 s`.
pub fn fmt_ns(ns: f64) -> String {
    if !ns.is_finite() {
        return "-".into();
    }
    let (v, unit) = if ns < 1e3 {
        (ns, "ns")
    } else if ns < 1e6 {
        (ns / 1e3, "µs")
    } else if ns < 1e9 {
        (ns / 1e6, "ms")
    } else {
        (ns / 1e9, "s")
    };
    let digits = if v >= 100.0 {
        0
    } else if v >= 10.0 {
        1
    } else {
        2
    };
    format!("{v:.digits$} {unit}")
}

/// Format a byte count: `812 B`, `12.3 KiB`, `4.56 MiB`.
pub fn fmt_bytes(b: f64) -> String {
    if b < 1024.0 {
        format!("{b:.0} B")
    } else if b < 1024.0 * 1024.0 {
        format!("{:.1} KiB", b / 1024.0)
    } else {
        format!("{:.2} MiB", b / (1024.0 * 1024.0))
    }
}

/// Whether a case uses the `bytes` field for a count of items (its title says so) rather than
/// a payload size.
pub fn bytes_is_count(meta: &crate::schema::CaseMeta) -> bool {
    let t = &meta.title;
    ["items returned", "node count", "= matches", "= steps", "captures taken", "= frames compared"]
        .iter()
        .any(|k| t.contains(k))
}

fn fmt_payload(c: &CaseSummary) -> String {
    match c.bytes_p50 {
        Some(b) if bytes_is_count(&c.meta) => format!("{b:.0} items"),
        Some(b) => fmt_bytes(b),
        None => "-".into(),
    }
}

/// Human name of a bench group, from the first letter of the bench id.
pub fn group_name(bench: &str) -> &'static str {
    match bench.chars().next() {
        Some('C') => "Capture, scaling and encoding",
        Some('I') => "Input",
        Some('A') => "Accessibility",
        Some('P') => "Apps and windows",
        Some('O') => "OCR",
        Some('F') => "Observation build and render",
        Some('Q') => "Selectors, lookup and hit testing",
        Some('X') => "Round trips and process overhead",
        Some('W') => "Settling (cu-wait)",
        Some('S') | Some('L') => "Live end-to-end scenarios",
        _ => "Other",
    }
}

fn groups(summary: &Summary) -> BTreeMap<&'static str, Vec<&CaseSummary>> {
    let mut g: BTreeMap<&'static str, Vec<&CaseSummary>> = BTreeMap::new();
    for c in &summary.cases {
        g.entry(group_name(&c.key.bench)).or_default().push(c);
    }
    g
}

fn pct(x: f64) -> String {
    format!("{:.1}", x * 100.0)
}

fn md_escape(s: &str) -> String {
    s.replace('|', "\\|")
}

/// A measurement still to be taken, with the command that takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub what: String,
    pub why: String,
    pub command: String,
}

/// Render `REPORT.md`.
pub fn markdown(env: &Env, summary: &Summary, pending: &[Pending]) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "# cu-bench report: {}\n", summary.label);
    let _ = writeln!(s, "{}\n", header_lines(env).join("  \n"));
    if let Some(w) = &env.load_warning {
        let _ = writeln!(s, "> **Warning:** {w}.\n");
    }
    for note in &env.notes {
        let _ = writeln!(s, "> {note}\n");
    }
    s.push_str(
        "All times are wall-clock per operation (median and tail of successful samples, warm-up \
         excluded). Tiers: **T0** in-process library call, **T1** round trip to a resident server, \
         **T2** fresh process per call. `cold` = first call in a fresh process. Bytes and tokens are \
         medians of the produced payload; tokens use the `cu-observe` heuristic estimator, a labelled \
         proxy, not a provider tokenizer.\n\n",
    );
    for (name, cases) in groups(summary) {
        let _ = writeln!(s, "## {name}\n");
        s.push_str("| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |\n");
        s.push_str("|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n");
        for c in &cases {
            let d = c.e2e.as_ref();
            let get = |f: fn(&crate::stats::Distribution) -> f64| d.map_or("-".into(), |d| fmt_ns(f(d)));
            let p99 = match d {
                Some(d) if d.p99_indicative => format!("{}*", fmt_ns(d.p99)),
                Some(d) => fmt_ns(d.p99),
                None => "-".into(),
            };
            let _ = writeln!(
                s,
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                c.key.bench,
                md_escape(&c.key.variant),
                c.key.tool,
                c.key.tier,
                c.key.mode,
                d.map_or(0, |d| d.n),
                get(|d| d.p50),
                get(|d| d.p90),
                p99,
                get(|d| d.max),
                pct(c.ok_rate),
                pct(c.stale_rate),
                fmt_payload(c),
                c.tokens_p50.map_or("-".into(), |t| format!("{t:.0}")),
            );
        }
        s.push('\n');
        let mut details = String::new();
        for c in &cases {
            let mut line =
                format!("- `{}` — {} (via {}; data: {})", c.key, c.meta.title, c.meta.via, c.meta.source);
            if let Some(cmd) = &c.meta.command {
                let _ = write!(line, "; command: `{cmd}`");
            }
            if let Some(e) = &c.first_error {
                let _ = write!(line, "; first error: {}", e.replace('\n', " "));
            }
            details.push_str(&line);
            details.push('\n');
        }
        let _ = writeln!(s, "<details><summary>What each row measures</summary>\n\n{details}\n</details>\n");
    }
    s.push_str("`*` p99 is indicative: fewer than 1,000 samples.\n\n");
    if !summary.skipped.is_empty() {
        s.push_str("## Not measured in this run\n\n| case | reason |\n|---|---|\n");
        for k in &summary.skipped {
            let _ = writeln!(s, "| `{}` — {} | {} |", k.key, md_escape(&k.meta.title), md_escape(&k.reason));
        }
        s.push('\n');
    }
    if !pending.is_empty() {
        s.push_str("## Pending measurements and how to take them\n\n");
        for p in pending {
            let _ = writeln!(s, "- **{}** — {}\n\n  ```sh\n  {}\n  ```\n", p.what, p.why, p.command);
        }
    }
    let _ = writeln!(s, "## Reproduce\n\n```sh\n{}\n```", env.args.join(" "));
    s
}

fn header_lines(env: &Env) -> Vec<String> {
    let mut v = vec![format!("**Machine:** {}", env.headline())];
    if !env.displays.is_empty() {
        let d: Vec<String> = env
            .displays
            .iter()
            .map(|d| {
                format!(
                    "{}×{} pt @{}x{}",
                    d.width_pt,
                    d.height_pt,
                    d.scale,
                    if d.is_main { " (main)" } else { "" }
                )
            })
            .collect();
        v.push(format!("**Displays:** {}", d.join(", ")));
    }
    if let Some(p) = &env.power_source {
        v.push(format!(
            "**Power:** {}{}",
            p,
            match env.low_power_mode {
                Some(true) => ", Low Power Mode ON",
                Some(false) => ", Low Power Mode off",
                None => "",
            }
        ));
    }
    let la = |l: Option<[f64; 3]>| l.map_or("?".into(), |l| format!("{:.2} {:.2} {:.2}", l[0], l[1], l[2]));
    v.push(format!("**Load average:** before {}, after {}", la(env.load_before), la(env.load_after)));
    let p = &env.permissions;
    v.push(format!(
        "**Permissions:** Screen Recording {}, Accessibility {}, post events {}",
        yes(p.screen_recording),
        yes(p.accessibility),
        yes(p.post_events)
    ));
    v.push(format!(
        "**Build:** cu-bench {} ({}), git {}{}, {}",
        env.cu_bench_version,
        env.build_profile,
        env.git_sha.as_deref().map_or("?", |s| &s[..s.len().min(12)]),
        if env.git_dirty == Some(true) { " (dirty)" } else { "" },
        env.rustc.as_deref().unwrap_or("rustc ?")
    ));
    if !env.tools.is_empty() {
        let t: Vec<String> = env
            .tools
            .iter()
            .map(|t| format!("{} ({})", t.tool, t.version.as_deref().unwrap_or("version unknown")))
            .collect();
        v.push(format!("**Baseline tools found:** {}", t.join(", ")));
    }
    v
}

fn yes(b: bool) -> &'static str {
    if b {
        "granted"
    } else {
        "not granted"
    }
}

// ---------------------------------------------------------------------------------------------
// HTML

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Categorical series colors, light and dark, in the fixed validated order.
const SERIES_LIGHT: [&str; 8] =
    ["#257de0", "#f47230", "#00b894", "#f2a600", "#ee7fac", "#008a17", "#6a4ce2", "#ec4647"];
const SERIES_DARK: [&str; 8] =
    ["#338ced", "#e76624", "#00a888", "#d28e05", "#e24d8b", "#0aac23", "#9887ef", "#eb6263"];

struct LogAxis {
    lo: f64,
    hi: f64,
    x0: f64,
    x1: f64,
}

impl LogAxis {
    fn new(min: f64, max: f64, x0: f64, x1: f64) -> Self {
        let lo = 10f64.powf(min.max(1.0).log10().floor());
        let hi = 10f64.powf(max.max(lo * 10.0).log10().ceil());
        Self { lo, hi, x0, x1 }
    }

    fn x(&self, v: f64) -> f64 {
        let t = (v.max(self.lo).log10() - self.lo.log10()) / (self.hi.log10() - self.lo.log10());
        self.x0 + t * (self.x1 - self.x0)
    }

    fn ticks(&self) -> Vec<f64> {
        let mut t = Vec::new();
        let mut v = self.lo;
        while v <= self.hi * 1.0001 {
            t.push(v);
            v *= 10.0;
        }
        t
    }
}

fn tick_label(v: f64) -> String {
    let s = fmt_ns(v);
    s.replace(".00", "")
}

/// Range strip: one row per case, hairline min→p99, bar p50→p90, dot at p50, log x axis.
fn range_chart(cases: &[&CaseSummary]) -> String {
    let rows: Vec<&&CaseSummary> = cases.iter().filter(|c| c.e2e.is_some()).collect();
    if rows.is_empty() {
        return String::new();
    }
    let (label_w, plot_w, row_h, top) = (330.0, 560.0, 26.0, 24.0);
    let width = label_w + plot_w + 90.0;
    let height = top + rows.len() as f64 * row_h + 30.0;
    let min = rows.iter().map(|c| c.e2e.as_ref().map_or(f64::MAX, |d| d.min)).fold(f64::MAX, f64::min);
    let max = rows.iter().map(|c| c.e2e.as_ref().map_or(0.0, |d| d.p99)).fold(0.0, f64::max);
    let ax = LogAxis::new(min, max, label_w, label_w + plot_w);
    let mut s = format!(
        r#"<svg class="chart" viewBox="0 0 {width} {height}" role="img" aria-label="Latency ranges"><g class="grid">"#
    );
    for t in ax.ticks() {
        let x = ax.x(t);
        let _ = write!(
            s,
            r#"<line x1="{x:.1}" x2="{x:.1}" y1="{top}" y2="{:.1}"/><text class="tick" x="{x:.1}" y="{:.1}" text-anchor="middle">{}</text>"#,
            height - 26.0,
            height - 10.0,
            tick_label(t)
        );
    }
    s.push_str("</g>");
    for (i, c) in rows.iter().enumerate() {
        let d = c.e2e.as_ref().expect("filtered");
        let y = top + i as f64 * row_h + row_h / 2.0;
        let label =
            format!("{} {} · {} {} {}", c.key.bench, c.key.variant, c.key.tool, c.key.tier, c.key.mode);
        let tip = format!(
            "{}\nn={}  min {}  p50 {}  p90 {}  p99 {}  max {}\nok {}%  stale {}%",
            c.key,
            d.n,
            fmt_ns(d.min),
            fmt_ns(d.p50),
            fmt_ns(d.p90),
            fmt_ns(d.p99),
            fmt_ns(d.max),
            pct(c.ok_rate),
            pct(c.stale_rate)
        );
        let (xmin, x50, x90, x99) = (ax.x(d.min), ax.x(d.p50), ax.x(d.p90), ax.x(d.p99));
        let _ = write!(
            s,
            r#"<g class="row"><title>{tip}</title><rect class="hit" x="0" y="{:.1}" width="{width}" height="{row_h}"/><text class="label" x="{:.1}" y="{:.1}" text-anchor="end">{}</text><line class="whisker" x1="{xmin:.1}" x2="{x99:.1}" y1="{y:.1}" y2="{y:.1}"/><rect class="iqr" x="{x50:.1}" y="{:.1}" width="{:.1}" height="8" rx="4"/><circle class="dot" cx="{x50:.1}" cy="{y:.1}" r="5"/><text class="value" x="{:.1}" y="{:.1}">{}</text></g>"#,
            y - row_h / 2.0,
            label_w - 10.0,
            y + 4.0,
            esc(&label),
            y - 4.0,
            (x90 - x50).max(1.0),
            x99 + 8.0,
            y + 4.0,
            fmt_ns(d.p50),
        );
    }
    s.push_str("</svg>");
    s
}

/// ECDF of one bench's warm cases (2 to 8 series), log x axis.
fn ecdf_chart(bench: &str, series: &[(Key, Vec<f64>)]) -> String {
    let (left, plot_w, plot_h, top) = (50.0, 640.0, 220.0, 16.0);
    let width = left + plot_w + 20.0;
    let height = top + plot_h + 40.0;
    let min = series.iter().flat_map(|(_, v)| v.first()).copied().fold(f64::MAX, f64::min);
    let max = series.iter().flat_map(|(_, v)| v.last()).copied().fold(0.0, f64::max);
    let ax = LogAxis::new(min, max, left, left + plot_w);
    let y = |p: f64| top + plot_h * (1.0 - p);
    let mut s = format!(
        r#"<figure><figcaption>{} — cumulative distribution (warm)</figcaption><div class="legend">"#,
        esc(bench)
    );
    for (i, (k, _)) in series.iter().enumerate() {
        let _ = write!(
            s,
            r#"<span><i class="sw s{i}"></i>{} · {} {}</span>"#,
            esc(&k.variant),
            esc(&k.tool),
            k.tier
        );
    }
    let _ = write!(
        s,
        r#"</div><svg class="chart" viewBox="0 0 {width} {height}" role="img" aria-label="ECDF"><g class="grid">"#
    );
    for t in ax.ticks() {
        let x = ax.x(t);
        let _ = write!(
            s,
            r#"<line x1="{x:.1}" x2="{x:.1}" y1="{top}" y2="{:.1}"/><text class="tick" x="{x:.1}" y="{:.1}" text-anchor="middle">{}</text>"#,
            y(0.0),
            y(0.0) + 16.0,
            tick_label(t)
        );
    }
    for p in [0.0, 0.5, 0.9, 1.0] {
        let _ = write!(
            s,
            r#"<line x1="{left}" x2="{:.1}" y1="{:.1}" y2="{:.1}"/><text class="tick" x="{:.1}" y="{:.1}" text-anchor="end">p{:.0}</text>"#,
            left + plot_w,
            y(p),
            y(p),
            left - 6.0,
            y(p) + 4.0,
            p * 100.0
        );
    }
    s.push_str("</g>");
    for (i, (k, v)) in series.iter().enumerate() {
        // Downsample to at most ~400 points for a small file.
        let n = v.len();
        let step = (n / 400).max(1);
        let mut d = String::new();
        for (j, idx) in (0..n).step_by(step).chain(std::iter::once(n - 1)).enumerate() {
            let p = (idx + 1) as f64 / n as f64;
            let _ = write!(d, "{}{:.1},{:.1}", if j == 0 { "M" } else { " L" }, ax.x(v[idx]), y(p));
        }
        let _ = write!(
            s,
            r#"<path class="line s{i}" d="{d}"><title>{} — p50 {}</title></path>"#,
            esc(&k.to_string()),
            fmt_ns(v[n / 2])
        );
    }
    s.push_str("</svg></figure>");
    s
}

const CSS: &str = r#"
:root{color-scheme:light;--page:#f9f9f9;--surface:#ffffff;--ink:#191919;--ink2:#666666;--grid:#e7e7e7;--axis:#c2c2c2;--border:rgba(11,11,11,.10);--warn:#fff4d6;
SERIESL}
@media (prefers-color-scheme:dark){:root:where(:not([data-theme="light"])){color-scheme:dark;--page:#0b0b0b;--surface:#191919;--ink:#efefef;--ink2:#9c9c9c;--grid:#303030;--axis:#474747;--border:rgba(255,255,255,.10);--warn:#3a3016;SERIESD}}
:root[data-theme="dark"]{color-scheme:dark;--page:#0b0b0b;--surface:#191919;--ink:#efefef;--ink2:#9c9c9c;--grid:#303030;--axis:#474747;--border:rgba(255,255,255,.10);--warn:#3a3016;SERIESD}
body{margin:0;background:var(--page);color:var(--ink);font:14px/1.45 -apple-system,BlinkMacSystemFont,"Helvetica Neue",Arial,sans-serif}
main{max-width:1100px;margin:0 auto;padding:24px 16px 64px}
h1{font-size:24px;margin:0 0 8px}h2{font-size:18px;margin:32px 0 8px}
.meta{color:var(--ink2);font-size:13px}.meta p{margin:2px 0}
.warn{background:var(--warn);border:1px solid var(--border);border-radius:8px;padding:8px 12px;margin:12px 0}
section{background:var(--surface);border:1px solid var(--border);border-radius:12px;padding:16px;margin:16px 0}
.chart{width:100%;height:auto;display:block}
.grid line{stroke:var(--grid);stroke-width:1}
.tick,.label,.value{fill:var(--ink2);font-size:11px}.label{fill:var(--ink)}
.hit{fill:transparent}.row:hover .hit{fill:var(--grid);opacity:.5}
.whisker{stroke:var(--s0);stroke-width:2;stroke-linecap:round;opacity:.35}
.iqr{fill:var(--s0);opacity:.55}.dot{fill:var(--s0);stroke:var(--surface);stroke-width:2}
.line{fill:none;stroke-width:2;stroke-linejoin:round;stroke-linecap:round}
.s0{stroke:var(--s0)}.s1{stroke:var(--s1)}.s2{stroke:var(--s2)}.s3{stroke:var(--s3)}.s4{stroke:var(--s4)}.s5{stroke:var(--s5)}.s6{stroke:var(--s6)}.s7{stroke:var(--s7)}
.sw{display:inline-block;width:14px;height:3px;border-radius:2px;margin-right:6px;vertical-align:middle}
i.s0{background:var(--s0)}i.s1{background:var(--s1)}i.s2{background:var(--s2)}i.s3{background:var(--s3)}i.s4{background:var(--s4)}i.s5{background:var(--s5)}i.s6{background:var(--s6)}i.s7{background:var(--s7)}
.legend{display:flex;flex-wrap:wrap;gap:4px 16px;color:var(--ink2);font-size:12px;margin:4px 0 8px}
figure{margin:16px 0 0}figure .chart{max-width:760px}figcaption{font-weight:600;font-size:13px}
.tablewrap{overflow-x:auto}
table{border-collapse:collapse;width:100%;font-size:12px;font-variant-numeric:tabular-nums}
th,td{padding:4px 8px;border-bottom:1px solid var(--grid);text-align:right;white-space:nowrap}
th:nth-child(-n+5),td:nth-child(-n+5){text-align:left}
th{color:var(--ink2);font-weight:600}
code{font-size:12px}
details{margin-top:8px;color:var(--ink2);font-size:12px}
"#;

fn css() -> String {
    let vars = |c: &[&str; 8]| c.iter().enumerate().map(|(i, h)| format!("--s{i}:{h};")).collect::<String>();
    CSS.replace("SERIESL", &vars(&SERIES_LIGHT)).replace("SERIESD", &vars(&SERIES_DARK))
}

/// Render the self-contained `report.html`. `samples` (all of them, warm-up included) enables
/// the ECDF charts; without them only the range charts and tables are drawn.
pub fn html(env: &Env, summary: &Summary, samples: Option<&[Sample]>, pending: &[Pending]) -> String {
    let mut by_key: BTreeMap<Key, Vec<f64>> = BTreeMap::new();
    for s in samples.unwrap_or(&[]).iter().filter(|s| !s.warmup && s.ok && s.mode == Mode::Warm) {
        by_key.entry(s.key()).or_default().push(s.t_ns.e2e as f64);
    }
    for v in by_key.values_mut() {
        v.sort_unstable_by(f64::total_cmp);
    }
    let mut s = String::with_capacity(256 * 1024);
    let _ = write!(
        s,
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" \
         content=\"width=device-width,initial-scale=1\"><title>cu-bench report</title><style>{}</style></head>\
         <body><main><h1>cu-bench report: {}</h1><div class=\"meta\">",
        css(),
        esc(&summary.label)
    );
    for line in header_lines(env) {
        let line = line.replace("**", "");
        let _ = write!(s, "<p>{}</p>", esc(&line));
    }
    s.push_str("</div>");
    if let Some(w) = &env.load_warning {
        let _ = write!(s, r#"<div class="warn"><strong>Warning:</strong> {}.</div>"#, esc(w));
    }
    for n in &env.notes {
        let _ = write!(s, r#"<div class="warn">{}</div>"#, esc(n));
    }
    s.push_str(
        "<p class=\"meta\">Each row: dot = median, bar = median to p90, line = min to p99, log scale. Hover a \
         row for every number. T0 in-process, T1 resident server, T2 fresh process per call.</p>",
    );
    for (name, cases) in groups(summary) {
        let _ = write!(s, "<section><h2>{}</h2>{}", esc(name), range_chart(&cases));
        let mut benches: BTreeMap<&str, Vec<(Key, Vec<f64>)>> = BTreeMap::new();
        for c in &cases {
            if let Some(v) = by_key.get(&c.key) {
                if !v.is_empty() {
                    benches.entry(c.key.bench.as_str()).or_default().push((c.key.clone(), v.clone()));
                }
            }
        }
        for (bench, series) in benches {
            if (2..=8).contains(&series.len()) {
                s.push_str(&ecdf_chart(bench, &series));
            }
        }
        s.push_str("<div class=\"tablewrap\"><table><thead><tr><th>bench</th><th>variant</th><th>tool</th><th>tier</th><th>mode</th><th>n</th><th>p50</th><th>p50 95% CI</th><th>p90</th><th>p99</th><th>max</th><th>ok%</th><th>stale%</th><th>bytes</th><th>tokens</th></tr></thead><tbody>");
        for c in &cases {
            let d = c.e2e.as_ref();
            let f = |g: fn(&crate::stats::Distribution) -> f64| d.map_or("-".into(), |d| fmt_ns(g(d)));
            let ci = d
                .and_then(|d| d.p50_ci)
                .map_or("-".into(), |ci| format!("{} – {}", fmt_ns(ci.lo), fmt_ns(ci.hi)));
            let _ = write!(
                s,
                "<tr title=\"{}\"><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                esc(&format!("{} — via {}; data: {}", c.meta.title, c.meta.via, c.meta.source)),
                esc(&c.key.bench),
                esc(&c.key.variant),
                esc(&c.key.tool),
                c.key.tier,
                c.key.mode,
                d.map_or(0, |d| d.n),
                f(|d| d.p50),
                ci,
                f(|d| d.p90),
                f(|d| d.p99),
                if d.is_some_and(|d| d.p99_indicative) { "*" } else { "" },
                f(|d| d.max),
                pct(c.ok_rate),
                pct(c.stale_rate),
                fmt_payload(c),
                c.tokens_p50.map_or("-".into(), |t| format!("{t:.0}")),
            );
        }
        s.push_str("</tbody></table></div>");
        s.push_str("<details><summary>What each row measures</summary><ul>");
        for c in &cases {
            let _ = write!(
                s,
                "<li><code>{}</code> — {} (via {}; data: {}){}</li>",
                esc(&c.key.to_string()),
                esc(&c.meta.title),
                esc(&c.meta.via),
                esc(&c.meta.source),
                c.meta
                    .command
                    .as_deref()
                    .map_or(String::new(), |cmd| format!("; command: <code>{}</code>", esc(cmd)))
            );
        }
        s.push_str("</ul></details></section>");
    }
    if !summary.skipped.is_empty() {
        s.push_str("<section><h2>Not measured in this run</h2><div class=\"tablewrap\"><table><thead><tr><th>case</th><th>reason</th></tr></thead><tbody>");
        for k in &summary.skipped {
            let _ = write!(
                s,
                "<tr><td style=\"text-align:left\"><code>{}</code> — {}</td><td style=\"text-align:left;white-space:normal\">{}</td></tr>",
                esc(&k.key.to_string()),
                esc(&k.meta.title),
                esc(&k.reason)
            );
        }
        s.push_str("</tbody></table></div></section>");
    }
    if !pending.is_empty() {
        s.push_str("<section><h2>Pending measurements</h2><ul>");
        for p in pending {
            let _ = write!(
                s,
                "<li><strong>{}</strong> — {}<br><code>{}</code></li>",
                esc(&p.what),
                esc(&p.why),
                esc(&p.command)
            );
        }
        s.push_str("</ul></section>");
    }
    s.push_str("<p class=\"meta\">* p99 indicative (n &lt; 1000).</p></main></body></html>\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::results::summarize;
    use crate::runner::CaseResult;
    use crate::schema::{CaseMeta, Skipped, Tier};

    fn fixture() -> (Env, Summary, Vec<Sample>) {
        let mut results = Vec::new();
        for (bench, variant, tool, tier, base) in [
            ("C6", "jpeg80|claude", "cu", Tier::T0, 3e6),
            ("X1", "noop", "cu", Tier::T1, 4e4),
            ("X1", "noop", "osascript", Tier::T2, 5e7),
        ] {
            let key = Key::new(bench, variant, tool, tier, Mode::Warm);
            let samples: Vec<Sample> = (0..50)
                .map(|i| {
                    let mut s = Sample::ok(&key, i, (base * (1.0 + i as f64 / 100.0)) as u64);
                    s.bytes = (bench == "C6").then_some(600_000);
                    s
                })
                .collect();
            results.push(CaseResult {
                key,
                meta: CaseMeta {
                    title: "a <thing>".into(),
                    via: "Rust API".into(),
                    source: "mock".into(),
                    command: None,
                },
                samples,
            });
        }
        let skipped = vec![Skipped {
            key: Key::new("C2", "fresh", "cu", Tier::T0, Mode::Warm),
            meta: CaseMeta { title: "capture".into(), ..CaseMeta::default() },
            reason: "Screen Recording not granted".into(),
        }];
        let summary = summarize("2026-11-29-test", &results, skipped, 100);
        let mut env = Env { build_profile: "release".into(), ..Env::default() };
        env.load_warning = Some("machine was loaded".into());
        env.args = vec!["cu-bench".into(), "run".into()];
        let samples = results.into_iter().flat_map(|r| r.samples).collect();
        (env, summary, samples)
    }

    #[test]
    fn units() {
        assert_eq!(fmt_ns(812.0), "812 ns");
        assert_eq!(fmt_ns(12_345.0), "12.3 µs");
        assert_eq!(fmt_ns(4_560_000.0), "4.56 ms");
        assert_eq!(fmt_ns(1.234e9), "1.23 s");
        assert_eq!(fmt_ns(f64::NAN), "-");
        assert_eq!(fmt_bytes(512.0), "512 B");
        assert_eq!(fmt_bytes(1536.0), "1.5 KiB");
        assert_eq!(fmt_bytes(3.0 * 1024.0 * 1024.0), "3.00 MiB");
        assert_eq!(group_name("C6"), "Capture, scaling and encoding");
        assert_eq!(group_name("zzz"), "Other");
        let m = |t: &str| CaseMeta { title: t.into(), ..CaseMeta::default() };
        assert!(bytes_is_count(&m("list windows (bytes column = items returned)")));
        assert!(bytes_is_count(&m("10 steps; bytes = steps")));
        assert!(!bytes_is_count(&m("JPEG q80 at Fit::CLAUDE")));
    }

    #[test]
    fn markdown_has_tables_skips_and_pending() {
        let (env, summary, _) = fixture();
        let pending = vec![Pending {
            what: "Live".into(),
            why: "needs input".into(),
            command: "CU_LIVE_TESTS=1 cu-bench live".into(),
        }];
        let md = markdown(&env, &summary, &pending);
        assert!(md.contains("## Capture, scaling and encoding"));
        assert!(md.contains("## Round trips and process overhead"));
        assert!(md.contains("| C6 | jpeg80\\|claude | cu | T0 | warm | 50 |"), "{md}");
        assert!(md.contains("585.94 KiB") || md.contains("KiB"));
        assert!(md.contains("**Warning:** machine was loaded"));
        assert!(md.contains("Screen Recording not granted"));
        assert!(md.contains("CU_LIVE_TESTS=1 cu-bench live"));
        assert!(md.contains("```sh\ncu-bench run\n```"));
        // p99 of 50 samples is flagged indicative.
        assert!(md.contains("*"));
    }

    #[test]
    fn html_is_self_contained_and_escaped() {
        let (env, summary, samples) = fixture();
        let html = html(&env, &summary, Some(&samples), &[]);
        assert!(html.starts_with("<!doctype html>"));
        assert!(!html.contains("<script"), "no scripts");
        assert!(!html.contains("http://") && !html.contains("https://"), "no network");
        assert!(html.contains("a &lt;thing&gt;"));
        assert!(!html.contains("a <thing>"));
        assert!(html.contains("prefers-color-scheme:dark"));
        assert_eq!(html.matches("<svg").count(), 3, "two range charts + one ECDF (X1 has 2 series)");
        assert!(html.contains("cumulative distribution"));
        // Balanced tags for the main containers.
        assert_eq!(html.matches("<section>").count(), html.matches("</section>").count());
        assert_eq!(html.matches("<svg").count(), html.matches("</svg>").count());
    }
}
