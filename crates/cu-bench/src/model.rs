//! `cu-bench model`: an end-to-end per-step latency and token model of common agent loop
//! shapes, built from measured primitive latencies, the settle simulation, and **stated** model
//! latency assumptions.
//!
//! It is a calculator, not a measurement: every input carries its provenance — measured by
//! this suite (with the result key), assumed (with the basis), or published by someone else
//! (with the source, and labelled *not measured by us*). Published competitor numbers appear
//! only as context rows, never folded into our numbers, and the output says so.
//!
//! Per step (one model turn that emits actions, then one observation for the next turn):
//!
//! ```text
//! step  = model + tool
//! model = base + observation_tokens / prefill_rate + output_tokens / decode_rate
//! tool  = actions × (action call + wait) + observation
//! expected time per action = step × (1 + P(turn saw a stale observation)) / actions
//! ```
//!
//! The last line prices a stale observation (from the settle simulation) as exactly one wasted
//! turn: by the time the model has answered (seconds), every simulated UI has finished, so the
//! next observation is correct. That is the best case — acting on a stale screen can also cause
//! a wrong action, which nothing here prices.

use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;

use crate::schema::{Key, Mode, Summary, Tier};
use crate::settle_sim::{Cell, SimOptions};

/// Where a number comes from.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Provenance {
    /// Measured by this suite: the case key and its sample count.
    Measured { key: String, n: usize },
    /// Not measured: a stated assumption and what it is based on.
    Assumed { basis: String },
    /// From the settle simulation (a simulation, not a measurement).
    Simulated { cell: String },
    /// Someone else's published number — not measured by us.
    Published { source: String, conditions: String },
}

impl Provenance {
    fn label(&self) -> String {
        match self {
            Provenance::Measured { key, n } => format!("measured: `{key}` p50, n={n}"),
            Provenance::Assumed { basis } => format!("**ASSUMED** ({basis})"),
            Provenance::Simulated { cell } => format!("simulated: {cell}"),
            Provenance::Published { source, conditions } => {
                format!("published, **not measured by us**: {source}; {conditions}")
            }
        }
    }
}

/// One input to the model, in milliseconds (or tokens, for token inputs).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Input {
    pub name: String,
    pub value: f64,
    pub unit: &'static str,
    pub provenance: Provenance,
}

/// Model-side assumptions. None of these are measured; all are printed.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelAssumptions {
    /// Fixed per-turn latency: network, queueing, time to first token (ms).
    pub base_ms: f64,
    /// Uncached input processing rate (tokens/s). Only the new observation is counted; the
    /// rest of the context is assumed prompt-cached.
    pub prefill_tps: f64,
    /// Tokens the model writes per turn (reasoning + tool call).
    pub output_tokens: f64,
    /// Output rate (tokens/s).
    pub decode_tps: f64,
    /// Actions per model turn in the batched loop.
    pub batch: usize,
    /// UI response profile whose settle-simulation results price the waits.
    pub profile: String,
}

impl Default for ModelAssumptions {
    fn default() -> Self {
        Self {
            base_ms: 1500.0,
            prefill_tps: 5000.0,
            output_tokens: 150.0,
            decode_tps: 80.0,
            batch: 3,
            profile: "120ms".into(),
        }
    }
}

impl ModelAssumptions {
    /// Model time for one turn that reads `tokens` of new observation.
    pub fn turn_ms(&self, tokens: f64) -> f64 {
        self.base_ms + tokens / self.prefill_tps * 1e3 + self.output_tokens / self.decode_tps * 1e3
    }
}

/// How the harness waits after acting, priced from the settle simulation.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Wait {
    pub name: String,
    pub ms: f64,
    pub stale: f64,
    pub provenance: Provenance,
}

/// The loop shapes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    /// Act, wait, screenshot → image to the model (Anthropic-tool style).
    ScreenshotOnly,
    /// Act, wait, read the AX tree → compact indexed text.
    AxText,
    /// As AxText, but send only what changed since the last turn.
    AxDiff,
    /// k actions per model turn (each followed by a wait), then one AX-diff observation.
    Batched,
}

impl Shape {
    pub fn name(self) -> &'static str {
        match self {
            Shape::ScreenshotOnly => "screenshot-only",
            Shape::AxText => "AX-text",
            Shape::AxDiff => "AX-diff",
            Shape::Batched => "batched AX-diff",
        }
    }
}

/// One row of the loop table.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    pub shape: Shape,
    pub wait: String,
    /// Actions per model turn.
    pub actions: usize,
    pub tool_ms: f64,
    pub model_ms: f64,
    pub tokens: f64,
    /// Per model turn.
    pub step_ms: f64,
    pub stale: f64,
    /// Expected wall time per *action*, with a stale turn costing one extra turn.
    pub per_action_ms: f64,
    /// Share of the step spent outside the model.
    pub tool_share: f64,
}

/// A published end-to-end tool number from another stack, shown for context only.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Reference {
    pub what: String,
    pub tool_ms: f64,
    pub provenance: Provenance,
}

/// Inputs gathered from a summary (or assumed where the summary lacks them).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Inputs {
    /// Action tool call through MCP (mock backend: transport + dispatch).
    pub action_call: Input,
    /// Posting the real events (not measurable without sending input).
    pub inject: Input,
    /// MCP round trip carrying an observation request (transport only).
    pub transport: Input,
    /// Fresh display capture.
    pub capture: Input,
    /// Screenshot tool call minus capture: MCP + downscale + JPEG + base64.
    pub screenshot_call: Input,
    pub screenshot_tokens: Input,
    /// Reading the frontmost app's AX tree.
    pub ax_read: Input,
    /// Pruning, marking and rendering the outline.
    pub observe_render: Input,
    pub outline_tokens: Input,
    /// Observer turn producing a delta.
    pub delta_render: Input,
    pub delta_tokens: Input,
}

fn find<'a>(
    s: Option<&'a Summary>,
    bench: &str,
    variant: &str,
    tier: Tier,
) -> Option<&'a crate::schema::CaseSummary> {
    s?.case(&Key::new(bench, variant, "cu", tier, Mode::Warm)).filter(|c| c.e2e.is_some() && c.ok_rate > 0.5)
}

fn measured_ms(s: Option<&Summary>, bench: &str, variant: &str, tier: Tier) -> Option<(f64, Provenance)> {
    let c = find(s, bench, variant, tier)?;
    let d = c.e2e.as_ref()?;
    Some((d.p50 / 1e6, Provenance::Measured { key: c.key.to_string(), n: d.n }))
}

fn input(name: &str, unit: &'static str, m: Option<(f64, Provenance)>, fallback: f64, basis: &str) -> Input {
    let (value, provenance) = m.unwrap_or((fallback, Provenance::Assumed { basis: basis.into() }));
    Input { name: name.into(), value, unit, provenance }
}

/// Image tokens for a screenshot downscaled to the Claude budget from a 2560×1600 Retina
/// display, by Anthropic's published estimate `tokens ≈ width × height / 750`.
pub fn claude_image_tokens() -> (f64, u32, u32) {
    let (w, h) = cu_image::Fit::CLAUDE.size_for(&crate::ops::synthetic_frame());
    (f64::from(w) * f64::from(h) / 750.0, w, h)
}

impl Inputs {
    /// Take every input from `summary` where it was measured; fall back to stated assumptions.
    pub fn gather(summary: Option<&Summary>) -> Inputs {
        let tokens = |bench: &str, variant: &str| -> Option<(f64, Provenance)> {
            let c = find(summary, bench, variant, Tier::T0)?;
            Some((c.tokens_p50?, Provenance::Measured { key: c.key.to_string(), n: c.samples }))
        };
        let (img_tokens, w, h) = claude_image_tokens();
        let ax_live = measured_ms(summary, "F1", "observe-live", Tier::T0);
        let live = ax_live.is_some();
        Inputs {
            action_call: input(
                "action tool call (MCP stdio round trip, mock click)",
                "ms",
                measured_ms(summary, "X1", "mcp-click-mock", Tier::T1),
                0.02,
                "no measurement in this summary",
            ),
            inject: input(
                "post the real input events",
                "ms",
                None,
                0.1,
                "not measurable without sending input; CGEventPost is not timed here (I0 times event \
                 construction only); the live harness's I3 l1 leg will replace this",
            ),
            transport: input(
                "observation request transport (MCP stdio ping)",
                "ms",
                measured_ms(summary, "X1", "mcp-ping", Tier::T1),
                0.01,
                "no measurement in this summary",
            ),
            capture: input(
                "fresh display capture",
                "ms",
                measured_ms(summary, "C2", "capture-fresh", Tier::T0),
                35.0,
                "needs Screen Recording, not granted on the measuring machine; cu-capture's README \
                 expects a fresh streamed capture within 1–2 frame intervals (≤ ~35 ms at 60 Hz)",
            ),
            screenshot_call: input(
                "screenshot tool call without capture (MCP + downscale + JPEG + base64)",
                "ms",
                measured_ms(summary, "C6", "mcp-screenshot-mock", Tier::T1),
                7.0,
                "no measurement in this summary",
            ),
            screenshot_tokens: Input {
                name: format!("screenshot tokens ({w}×{h} after Fit::CLAUDE)"),
                value: img_tokens.round(),
                unit: "tokens",
                provenance: Provenance::Published {
                    source: "Anthropic vision docs: tokens ≈ width × height / 750".into(),
                    conditions: "a provider formula applied to our output size, not a tokenizer count".into(),
                },
            },
            ax_read: match ax_live {
                Some((v, p)) => Input {
                    name: "AX tree read of the frontmost app".into(),
                    value: v,
                    unit: "ms",
                    provenance: p,
                },
                None => input(
                    "AX tree read of the frontmost app",
                    "ms",
                    None,
                    30.0,
                    "needs Accessibility, not granted on the measuring machine; cu-ax's README measured \
                     4.5–6.7 ms for 37–108-element menu trees and 113 ms for a 1,507-element window",
                ),
            },
            observe_render: input(
                "prune + mark + render the outline (Finder fixture)",
                "ms",
                if live { None } else { measured_ms(summary, "F1", "observe+outline-finder", Tier::T0) },
                if live { 0.0 } else { 0.3 },
                if live {
                    "included in the live AX observation above"
                } else {
                    "no measurement in this summary"
                },
            ),
            outline_tokens: match tokens("F1", "observe-live") {
                Some((v, p)) => Input {
                    name: "outline tokens (live frontmost app, heuristic estimate)".into(),
                    value: v,
                    unit: "tokens",
                    provenance: p,
                },
                None => input(
                    "outline tokens (Finder fixture, heuristic estimate)",
                    "tokens",
                    tokens("F1", "observe+outline-finder"),
                    1300.0,
                    "no measurement in this summary",
                ),
            },
            delta_render: input(
                "Observer delta turn (Finder fixture, one title changed)",
                "ms",
                measured_ms(summary, "F2", "observer-delta-finder", Tier::T0),
                0.3,
                "no measurement in this summary",
            ),
            delta_tokens: input(
                "delta tokens (heuristic estimate)",
                "tokens",
                tokens("F2", "observer-delta-finder"),
                30.0,
                "no measurement in this summary",
            ),
        }
    }

    fn all(&self) -> [&Input; 11] {
        [
            &self.action_call,
            &self.inject,
            &self.transport,
            &self.capture,
            &self.screenshot_call,
            &self.screenshot_tokens,
            &self.ax_read,
            &self.observe_render,
            &self.outline_tokens,
            &self.delta_render,
            &self.delta_tokens,
        ]
    }

    /// Observation cost (ms) and tokens for a shape.
    pub fn observation(&self, shape: Shape) -> (f64, f64) {
        match shape {
            Shape::ScreenshotOnly => {
                (self.capture.value + self.screenshot_call.value, self.screenshot_tokens.value)
            }
            Shape::AxText => (
                self.transport.value + self.ax_read.value + self.observe_render.value,
                self.outline_tokens.value,
            ),
            Shape::AxDiff | Shape::Batched => {
                (self.transport.value + self.ax_read.value + self.delta_render.value, self.delta_tokens.value)
            }
        }
    }
}

/// Waits priced from settle-simulation cells for `profile`.
pub fn waits(cells: &[Cell], profile: &str) -> Vec<Wait> {
    let pick = [
        "cu-wait settle (quiet 100 ms, reaction 250 ms)",
        "cu-wait settle (quiet 100 ms, reaction 1000 ms)",
        "sleep 300 ms",
        "sleep 2 s",
    ];
    pick.iter()
        .filter_map(|name| cells.iter().find(|c| c.profile == profile && c.strategy == *name))
        .map(|c| Wait {
            name: c.strategy.clone(),
            ms: c.return_ms.mean,
            stale: c.stale_rate,
            provenance: Provenance::Simulated {
                cell: format!("`{}` × {}, mean return over {} trials", c.profile, c.strategy, c.trials),
            },
        })
        .collect()
}

/// Compute one row.
pub fn row(shape: Shape, wait: &Wait, inputs: &Inputs, m: &ModelAssumptions) -> Row {
    let actions = if shape == Shape::Batched { m.batch.max(1) } else { 1 };
    let (obs_ms, tokens) = inputs.observation(shape);
    let per_action = inputs.action_call.value + inputs.inject.value + wait.ms;
    let tool_ms = actions as f64 * per_action + obs_ms;
    let model_ms = m.turn_ms(tokens);
    let step_ms = tool_ms + model_ms;
    // Each action's observation is stale with the simulated rate; one stale observation in a
    // turn wastes that turn once (the next turn, seconds later, sees the finished UI).
    let fresh = (1.0 - wait.stale).clamp(0.0, 1.0).powi(actions as i32);
    Row {
        shape,
        wait: wait.name.clone(),
        actions,
        tool_ms,
        model_ms,
        tokens,
        step_ms,
        stale: 1.0 - fresh,
        per_action_ms: step_ms * (2.0 - fresh) / actions as f64,
        tool_share: tool_ms / step_ms,
    }
}

/// Published numbers from `docs/research/landscape.md` and `docs/research/benchmarks.md`,
/// as context rows. **None of these were measured by us**, and they were taken on other
/// machines (often VMs) with other tasks.
pub fn references() -> Vec<Reference> {
    let synara =
        "Synara docs/computer-use-cua/workstream-c-speed-spec.md via docs/research/landscape.md §Synara";
    let synara_cond = "vendor-measured p50, n=30, M4 Pro VM, macOS 26.5.2, contention noted by the authors";
    vec![
        Reference {
            what: "Synara (patched cua-driver): click, input plus observation".into(),
            tool_ms: 659.0,
            provenance: Provenance::Published { source: synara.into(), conditions: synara_cond.into() },
        },
        Reference {
            what: "Synara (patched cua-driver): get_state, AX only".into(),
            tool_ms: 219.0,
            provenance: Provenance::Published { source: synara.into(), conditions: synara_cond.into() },
        },
        Reference {
            what: "Peekaboo: `see` (screenshot plus AX), warm, CLI".into(),
            tool_ms: 759.0,
            provenance: Provenance::Published {
                source: "Peekaboo changelog (3.0.0 betas) via docs/research/landscape.md §Peekaboo".into(),
                conditions: "vendor changelog, \"Playground\" test app, CLI invocations, machine not stated"
                    .into(),
            },
        },
        Reference {
            what: "Anthropic reference demo: fixed delay before each screenshot".into(),
            tool_ms: 2000.0,
            provenance: Provenance::Published {
                source:
                    "anthropics/claude-quickstarts computer.py `_screenshot_delay = 2.0` via landscape.md"
                        .into(),
                conditions: "a constant in source (verified), excluding capture and encode".into(),
            },
        },
        Reference {
            what: "OSWorld infrastructure: one click (median of 20)".into(),
            tool_ms: 2515.0,
            provenance: Provenance::Published {
                source: "cua-speedrun (arXiv 2609.40284) Table 1 via docs/research/benchmarks.md §3.1".into(),
                conditions: "Linux VMs; about 2 s of it is a fixed post-action sleep".into(),
            },
        },
    ]
}

/// One cell of the profile sweep: the AX-diff loop under one wait strategy and UI profile.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SweepCell {
    pub profile: String,
    pub wait: String,
    pub step_ms: f64,
    pub stale: f64,
    pub per_action_ms: f64,
}

/// The whole model output.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelReport {
    pub source: String,
    pub assumptions: ModelAssumptions,
    pub inputs: Inputs,
    pub waits: Vec<Wait>,
    pub rows: Vec<Row>,
    /// The AX-diff loop under every simulated UI profile.
    pub sweep: Vec<SweepCell>,
    pub references: Vec<Reference>,
}

/// Build the report from an optional summary and settle-simulation cells.
pub fn build(summary: Option<&Summary>, source: &str, cells: &[Cell], m: &ModelAssumptions) -> ModelReport {
    let inputs = Inputs::gather(summary);
    let waits = waits(cells, &m.profile);
    let mut rows = Vec::new();
    for shape in [Shape::ScreenshotOnly, Shape::AxText, Shape::AxDiff, Shape::Batched] {
        for w in &waits {
            rows.push(row(shape, w, &inputs, m));
        }
    }
    let mut profiles: Vec<&str> = Vec::new();
    for c in cells {
        if !profiles.contains(&c.profile.as_str()) {
            profiles.push(&c.profile);
        }
    }
    let mut sweep = Vec::new();
    for p in profiles {
        for w in self::waits(cells, p) {
            let r = row(Shape::AxDiff, &w, &inputs, m);
            sweep.push(SweepCell {
                profile: p.into(),
                wait: w.name,
                step_ms: r.step_ms,
                stale: r.stale,
                per_action_ms: r.per_action_ms,
            });
        }
    }
    ModelReport {
        source: source.into(),
        assumptions: m.clone(),
        inputs,
        waits,
        rows,
        sweep,
        references: references(),
    }
}

/// Settle-simulation cells: from `<dir>/settle-sim.json` when present, otherwise computed
/// now with `opts` (deterministic).
pub fn load_or_simulate(dir: Option<&Path>, opts: &SimOptions) -> Result<(Vec<Cell>, String), String> {
    if let Some(d) = dir {
        let path = d.join("settle-sim.json");
        if let Ok(text) = std::fs::read_to_string(&path) {
            let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            let cells: Vec<Cell> = serde_json::from_value(v["cells"].clone()).map_err(|e| e.to_string())?;
            return Ok((cells, path.display().to_string()));
        }
    }
    let r = crate::settle_sim::run(opts).map_err(|e| e.to_string())?;
    Ok((
        r.cells,
        format!("settle simulation run now ({} trials per cell, seed {:#x})", opts.trials, opts.seed),
    ))
}

fn ms(x: f64) -> String {
    if x >= 1000.0 {
        format!("{:.2} s", x / 1000.0)
    } else if x >= 10.0 {
        format!("{x:.0} ms")
    } else if x >= 0.1 {
        format!("{x:.1} ms")
    } else {
        format!("{:.0} µs", x * 1000.0)
    }
}

impl ModelReport {
    pub fn to_markdown(&self) -> String {
        let m = &self.assumptions;
        let mut s = String::new();
        s.push_str("## End-to-end step model (calculator)\n\n");
        s.push_str(
            "> **A model, not a measurement.** It combines measured primitive latencies, the settle *simulation* \
             and stated model-latency assumptions. Every input below says where it comes from. Rows for other \
             stacks are their published numbers, **not measured by us**, taken on other machines (often VMs) and \
             tasks: context, not a like-for-like comparison.\n\n",
        );
        let _ = writeln!(s, "Measured inputs from: `{}`.\n", self.source);
        s.push_str("### Model assumptions (not measured)\n\n");
        let _ = writeln!(
            s,
            "- model turn = {} ms fixed (network, queueing, time to first token) + new observation tokens at {} tokens/s \
             (the rest of the context assumed prompt-cached) + {} output tokens at {} tokens/s\n\
             - batched loop: {} actions per model turn, each followed by its own wait\n\
             - UI response profile pricing the waits: `{}` (settle simulation)\n\
             - a stale observation wastes the whole turn once: the next turn, seconds later, sees the finished UI \
             (best case; a wrong action taken on the stale screen is not priced)\n\
             - override any of these: `cu-bench model --model-base-ms … --prefill-tps … --output-tokens … --decode-tps … --batch … --profile …`\n",
            m.base_ms, m.prefill_tps, m.output_tokens, m.decode_tps, m.batch, m.profile
        );
        s.push_str("### Inputs\n\n| input | value | provenance |\n|---|---:|---|\n");
        for i in self.inputs.all() {
            let v = if i.unit == "ms" { ms(i.value) } else { format!("{:.0} {}", i.value, i.unit) };
            let _ = writeln!(s, "| {} | {} | {} |", i.name, v, i.provenance.label());
        }
        for w in &self.waits {
            let _ = writeln!(
                s,
                "| wait: {} | {} (stale {:.1}%) | {} |",
                w.name,
                ms(w.ms),
                w.stale * 100.0,
                w.provenance.label()
            );
        }
        s.push_str(
            "\n### Per-step wall time by loop shape\n\n\
             *per action* = expected wall time per action, a turn with a stale observation costing one extra turn. \
             *tool share* = time outside the model.\n\n\
             | loop | wait | actions/turn | tool | model | step | obs tokens | stale/turn | per action | tool share |\n\
             |---|---|---:|---:|---:|---:|---:|---:|---:|---:|\n",
        );
        for r in &self.rows {
            let _ = writeln!(
                s,
                "| {} | {} | {} | {} | {} | {} | {:.0} | {:.1}% | {} | {:.0}% |",
                r.shape.name(),
                r.wait,
                r.actions,
                ms(r.tool_ms),
                ms(r.model_ms),
                ms(r.step_ms),
                r.tokens,
                r.stale * 100.0,
                ms(r.per_action_ms),
                r.tool_share * 100.0
            );
        }
        let waits: Vec<&str> = {
            let mut v: Vec<&str> = Vec::new();
            for c in &self.sweep {
                if !v.contains(&c.wait.as_str()) {
                    v.push(&c.wait);
                }
            }
            v
        };
        if !waits.is_empty() {
            s.push_str(
                "\n### AX-diff loop across UI response profiles\n\n\
                 Expected wall time per action (share of turns that saw a stale observation in brackets), \
                 for every simulated profile.\n\n| profile |",
            );
            for w in &waits {
                let _ = write!(s, " {w} |");
            }
            s.push_str("\n|---|");
            s.push_str(&"---:|".repeat(waits.len()));
            s.push('\n');
            let mut profiles: Vec<&str> = Vec::new();
            for c in &self.sweep {
                if !profiles.contains(&c.profile.as_str()) {
                    profiles.push(&c.profile);
                }
            }
            for p in profiles {
                let _ = write!(s, "| `{p}` |");
                for w in &waits {
                    match self.sweep.iter().find(|c| c.profile == p && c.wait == *w) {
                        Some(c) => {
                            let _ = write!(s, " {} [{:.1}%] |", ms(c.per_action_ms), c.stale * 100.0);
                        }
                        None => s.push_str(" - |"),
                    }
                }
                s.push('\n');
            }
        }
        let turn = m.turn_ms(self.inputs.screenshot_tokens.value);
        s.push_str(
            "\n### Other stacks' published tool times (context only, not measured by us)\n\n\
             Each step adds the same assumed model turn as above (with screenshot-sized input) to the published tool \
             time. Different machines, tasks and conditions: do not read these as a comparison with the rows above.\n\n\
             | what | published tool time | + assumed model turn | step | source (not measured by us) |\n|---|---:|---:|---:|---|\n",
        );
        for r in &self.references {
            let _ = writeln!(
                s,
                "| {} | {} | {} | {} | {} |",
                r.what,
                ms(r.tool_ms),
                ms(turn),
                ms(r.tool_ms + turn),
                r.provenance.label()
            );
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{CaseMeta, CaseSummary};
    use crate::settle_sim::Quantiles;
    use crate::stats::Distribution;

    fn case(bench: &str, variant: &str, tier: Tier, p50_ns: f64, tokens: Option<f64>) -> CaseSummary {
        CaseSummary {
            key: Key::new(bench, variant, "cu", tier, Mode::Warm),
            meta: CaseMeta::default(),
            e2e: Distribution::of(&[p50_ns; 5], 0, 1),
            samples: 5,
            warmup_discarded: 0,
            ok_rate: 1.0,
            stale_rate: 0.0,
            bytes_p50: None,
            tokens_p50: tokens,
            first_error: None,
        }
    }

    fn cell(strategy: &str, mean: f64, stale: f64) -> Cell {
        let q = Quantiles { p50: mean, p90: mean, p99: mean, mean, p50_ci: None };
        Cell {
            profile: "120ms".into(),
            strategy: strategy.into(),
            trials: 10,
            return_ms: q,
            stale_rate: stale,
            stale_ci: None,
            ttco_ms: Some(q),
            ttco_missing: 0,
            completion_ms: q,
            overhead_p50_ms: None,
            observations_mean: 1.0,
            captures_mean: 1.0,
            faster_than_reference: None,
        }
    }

    fn summary() -> Summary {
        Summary {
            schema: 1,
            label: "t".into(),
            cases: vec![
                case("X1", "mcp-click-mock", Tier::T1, 20_000.0, None),
                case("X1", "mcp-ping", Tier::T1, 10_000.0, None),
                case("C6", "mcp-screenshot-mock", Tier::T1, 7_000_000.0, None),
                case("F1", "observe+outline-finder", Tier::T0, 200_000.0, Some(1300.0)),
                case("F2", "observer-delta-finder", Tier::T0, 300_000.0, Some(20.0)),
            ],
            skipped: vec![],
        }
    }

    #[test]
    fn turn_time_formula() {
        let m = ModelAssumptions {
            base_ms: 1000.0,
            prefill_tps: 1000.0,
            output_tokens: 100.0,
            decode_tps: 100.0,
            ..Default::default()
        };
        assert!((m.turn_ms(500.0) - (1000.0 + 500.0 + 1000.0)).abs() < 1e-9);
    }

    #[test]
    fn inputs_prefer_measurements_and_label_assumptions() {
        let s = summary();
        let i = Inputs::gather(Some(&s));
        assert!((i.action_call.value - 0.02).abs() < 1e-12);
        assert!(matches!(i.action_call.provenance, Provenance::Measured { .. }));
        assert_eq!(i.outline_tokens.value, 1300.0);
        assert_eq!(i.delta_tokens.value, 20.0);
        // Not in the summary → assumed, and the label says so.
        assert!(matches!(i.capture.provenance, Provenance::Assumed { .. }));
        assert!(i.capture.provenance.label().contains("ASSUMED"));
        assert!(matches!(i.ax_read.provenance, Provenance::Assumed { .. }));
        // Screenshot tokens: 2560x1600 → ≤ 1.15 MP at the Claude budget → ~1,530 tokens.
        let (t, w, h) = claude_image_tokens();
        assert!(w <= 1568 && f64::from(w) * f64::from(h) <= 1_150_000.0, "{w}x{h}");
        assert!((1400.0..1540.0).contains(&t), "{t}");
        let none = Inputs::gather(None);
        assert!(none.all().iter().all(|i| !matches!(i.provenance, Provenance::Measured { .. })));
    }

    #[test]
    fn rows_add_up_and_price_staleness() {
        let s = summary();
        let i = Inputs::gather(Some(&s));
        let m = ModelAssumptions::default();
        let fresh = Wait {
            name: "settle".into(),
            ms: 250.0,
            stale: 0.0,
            provenance: Provenance::Assumed { basis: "t".into() },
        };
        let r = row(Shape::AxText, &fresh, &i, &m);
        let (obs, tokens) = i.observation(Shape::AxText);
        assert!((r.tool_ms - (i.action_call.value + i.inject.value + 250.0 + obs)).abs() < 1e-9);
        assert!((r.model_ms - m.turn_ms(tokens)).abs() < 1e-9);
        assert!((r.step_ms - r.tool_ms - r.model_ms).abs() < 1e-9);
        assert_eq!(r.per_action_ms, r.step_ms);
        // A stale observation costs exactly one extra turn.
        let half = Wait { stale: 0.5, ..fresh.clone() };
        let r2 = row(Shape::AxText, &half, &i, &m);
        assert!((r2.per_action_ms - 1.5 * r2.step_ms).abs() < 1e-6);
        let always = Wait { stale: 1.0, ..fresh.clone() };
        let r3 = row(Shape::AxText, &always, &i, &m);
        assert!((r3.per_action_ms - 2.0 * r3.step_ms).abs() < 1e-6);
        // Batching: k actions share one model turn; any stale observation in it wastes it.
        let b = row(Shape::Batched, &fresh, &i, &m);
        assert_eq!(b.actions, 3);
        assert!(b.per_action_ms < row(Shape::AxDiff, &fresh, &i, &m).per_action_ms);
        let bs = row(Shape::Batched, &Wait { stale: 0.1, ..fresh.clone() }, &i, &m);
        assert!((bs.stale - (1.0 - 0.9f64.powi(3))).abs() < 1e-12);
        assert!((bs.per_action_ms - bs.step_ms * (1.0 + bs.stale) / 3.0).abs() < 1e-6);
        // Diffs send fewer tokens than the full outline, screenshots more.
        assert!(row(Shape::AxDiff, &fresh, &i, &m).tokens < r.tokens);
        assert!(row(Shape::ScreenshotOnly, &fresh, &i, &m).tokens > r.tokens);
    }

    #[test]
    fn report_labels_every_published_number() {
        let cells = vec![
            cell("cu-wait settle (quiet 100 ms, reaction 250 ms)", 288.0, 0.007),
            cell("cu-wait settle (quiet 100 ms, reaction 1000 ms)", 290.0, 0.0),
            cell("sleep 300 ms", 305.0, 0.001),
            cell("sleep 2 s", 2005.0, 0.0),
        ];
        let rep = build(Some(&summary()), "test", &cells, &ModelAssumptions::default());
        assert_eq!(rep.waits.len(), 4);
        assert_eq!(rep.rows.len(), 16);
        assert_eq!(rep.sweep.len(), 4, "one profile in the fixture cells");
        let md = rep.to_markdown();
        for r in &rep.references {
            assert!(matches!(r.provenance, Provenance::Published { .. }));
        }
        // Every reference row carries the "not measured by us" label and a source.
        let ref_lines: Vec<&str> = md
            .lines()
            .filter(|l| l.contains("Synara") || l.contains("Peekaboo") || l.contains("OSWorld"))
            .collect();
        assert!(!ref_lines.is_empty());
        for l in ref_lines.iter().filter(|l| l.starts_with('|')) {
            assert!(l.contains("not measured by us"), "{l}");
        }
        assert!(md.contains("ASSUMED") && md.contains("A model, not a measurement"));
        let json = serde_json::to_string(&rep).unwrap();
        assert!(json.contains("\"published\""));
    }
}
