//! Reproducible latency benchmark suite and baseline comparisons.
//!
//! This crate implements the latency and reliability suite specified in
//! `docs/research/benchmarks.md` §8 as a library plus the `cu-bench` binary:
//!
//! * [`runner`] — warm-up, sub-microsecond batching, interleaved rounds, time budgets;
//! * [`stats`] — percentiles, bootstrap CIs, Mann-Whitney U, ratio of medians;
//! * [`schema`] — the per-sample JSONL format and summaries;
//! * [`env`](mod@env) — machine metadata (model, OS, load, permissions) and the uptime clock;
//! * [`results`], [`report`], [`compare`] — result directories, Markdown / HTML reports and
//!   CI-ready regression checks;
//! * [`suite`], [`ops`], [`child`], [`cli`] — the non-live cases at every tier (in-process, C ABI,
//!   daemon and MCP children, the `cu` binary per call, cold first call);
//! * [`settle_sim`] — the scripted settle-versus-fixed-sleep experiment (a simulation, no OS);
//! * [`model`] — the end-to-end per-step latency and token calculator;
//! * [`baselines`] — other tools invoked fairly, auto-skipped when absent or not permitted;
//! * [`safe`] — the read-only backend wrapper every non-live system case goes through;
//! * `live` — scripted scenarios against the fixture app behind a safety interlock.
//!
//! Results are only as good as their labels: every case carries its tier (in-process,
//! resident server, spawn per call), its mode (cold or warm) and what data it ran on.

pub mod baselines;
pub mod child;
pub mod cli;
pub mod compare;
pub mod env;
pub mod ffi;
#[cfg(unix)]
pub mod live;
pub mod model;
pub mod ops;
pub mod report;
pub mod results;
pub mod runner;
pub mod safe;
pub mod schema;
pub mod settle_sim;
pub mod stats;
pub mod suite;
