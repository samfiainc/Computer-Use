//! Reproducible latency benchmark suite and baseline comparisons.
//!
//! This crate implements the latency and reliability suite specified in
//! `docs/research/benchmarks.md` §8 as a library plus the `cu-bench` binary:
//!
//! * [`runner`] — warm-up, sub-microsecond batching, interleaved rounds, time budgets;
//! * [`stats`] — percentiles, bootstrap CIs, Mann-Whitney U, ratio of medians;
//! * [`schema`] — the per-sample JSONL format and summaries;
//! * [`env`] — machine metadata (model, OS, load, permissions) and the uptime clock;
//! * [`results`], [`report`], [`compare`] — result directories, Markdown / HTML reports and
//!   CI-ready regression checks;
//! * [`safe`] — the read-only backend wrapper every non-live system case goes through;
//!
//! Results are only as good as their labels: every case carries its tier (in-process,
//! resident server, spawn per call), its mode (cold or warm) and what data it ran on.

pub mod compare;
pub mod env;
pub mod report;
pub mod results;
pub mod runner;
pub mod safe;
pub mod schema;
pub mod stats;
