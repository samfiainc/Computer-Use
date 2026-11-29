//! Turning raw samples into summaries, and reading / writing result directories.

use std::path::Path;

use crate::env::Env;
use crate::runner::CaseResult;
use crate::schema::{
    pack_samples, write_jsonl, write_jsonl_gz, CaseMeta, CaseSummary, Key, Sample, Skipped, Summary,
    DEFAULT_PACK_LIMIT, PACKED_FILE, SCHEMA_VERSION,
};
use crate::stats::{quantile_sorted, Distribution};

/// Summarise one case. Warm-up samples are excluded; latency statistics use successful samples
/// only, while `ok_rate` and `stale_rate` are over every counted sample.
pub fn summarize_case(key: &Key, meta: &CaseMeta, samples: &[Sample], resamples: usize) -> CaseSummary {
    let counted: Vec<&Sample> = samples.iter().filter(|s| !s.warmup).collect();
    let warmup_discarded = samples.len() - counted.len();
    let ok: Vec<f64> = counted.iter().filter(|s| s.ok).map(|s| s.t_ns.e2e as f64).collect();
    let n = counted.len();
    let rate = |f: &dyn Fn(&Sample) -> bool| {
        if n == 0 {
            0.0
        } else {
            counted.iter().filter(|s| f(s)).count() as f64 / n as f64
        }
    };
    let median_of = |vals: Vec<f64>| -> Option<f64> {
        if vals.is_empty() {
            return None;
        }
        let mut v = vals;
        v.sort_unstable_by(f64::total_cmp);
        Some(quantile_sorted(&v, 0.5))
    };
    // Seed the bootstrap from the key so every case gets an independent but reproducible stream.
    let seed = key
        .to_string()
        .bytes()
        .fold(0xCBF2_9CE4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3));
    CaseSummary {
        key: key.clone(),
        meta: meta.clone(),
        e2e: Distribution::of(&ok, resamples, seed),
        samples: n,
        warmup_discarded,
        ok_rate: rate(&|s| s.ok),
        stale_rate: rate(&|s| s.stale),
        bytes_p50: median_of(
            counted.iter().filter(|s| s.ok).filter_map(|s| s.bytes).map(|b| b as f64).collect(),
        ),
        tokens_p50: median_of(
            counted.iter().filter(|s| s.ok).filter_map(|s| s.tokens).map(|b| b as f64).collect(),
        ),
        first_error: counted.iter().find_map(|s| s.error.clone()),
    }
}

/// Summarise every case, running the bootstraps on all cores. Output order follows the
/// canonical key order (bench, variant, tool, tier, mode) so files diff cleanly between runs.
pub fn summarize(label: &str, results: &[CaseResult], skipped: Vec<Skipped>, resamples: usize) -> Summary {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(results.len().max(1));
    let mut cases: Vec<CaseSummary> = std::thread::scope(|scope| {
        let chunks: Vec<_> = results
            .chunks(results.len().div_ceil(threads).max(1))
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|r| summarize_case(&r.key, &r.meta, &r.samples, resamples))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        chunks.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    cases.sort_by(|a, b| a.key.cmp(&b.key));
    let mut skipped = skipped;
    skipped.sort_by(|a, b| a.key.cmp(&b.key));
    Summary { schema: SCHEMA_VERSION, label: label.to_string(), cases, skipped }
}

/// What raw sample data a result directory gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawOptions {
    /// Cap on packed samples per case in `samples.jsonl.gz` (0 = no packed file).
    pub pack_limit: usize,
    /// Also write every sample to `samples/*.jsonl` (large; git-ignored under
    /// `docs/benchmarks/`).
    pub full: bool,
}

impl Default for RawOptions {
    /// Packed only: what gets committed.
    fn default() -> Self {
        Self { pack_limit: DEFAULT_PACK_LIMIT, full: false }
    }
}

/// Write `env.json`, `samples/*.jsonl` (every sample) and `summary.json` into `dir` (created if
/// missing). Existing sample files for the same keys are replaced. Equivalent to
/// [`write_dir_with`] with full raw output and no packed file.
pub fn write_dir(dir: &Path, env: &Env, results: &[CaseResult], summary: &Summary) -> std::io::Result<()> {
    write_dir_with(dir, env, results, summary, RawOptions { pack_limit: 0, full: true })
}

/// Write `env.json`, `summary.json` and the raw data `raw` asks for into `dir`.
pub fn write_dir_with(
    dir: &Path,
    env: &Env,
    results: &[CaseResult],
    summary: &Summary,
    raw: RawOptions,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    if raw.full {
        let samples_dir = dir.join("samples");
        std::fs::create_dir_all(&samples_dir)?;
        for r in results {
            let path = samples_dir.join(format!("{}.jsonl", r.key.file_stem()));
            write_jsonl(std::io::BufWriter::new(std::fs::File::create(path)?), &r.samples)?;
        }
    }
    if raw.pack_limit > 0 {
        let all: Vec<Sample> = results.iter().flat_map(|r| r.samples.iter().cloned()).collect();
        write_jsonl_gz(&dir.join(PACKED_FILE), &pack_samples(&all, raw.pack_limit))?;
    }
    write_json(&dir.join("env.json"), env)?;
    write_json(&dir.join("summary.json"), summary)
}

/// Pretty-print a value as JSON into a file, with a trailing newline.
pub fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let mut text = serde_json::to_string_pretty(value).map_err(std::io::Error::other)?;
    text.push('\n');
    std::fs::write(path, text)
}

/// Load `env.json` from a result directory.
pub fn load_env(dir: &Path) -> std::io::Result<Env> {
    let text = std::fs::read_to_string(dir.join("env.json"))?;
    serde_json::from_str(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{load_samples, Mode, Tier};

    fn result(variant: &str, times: &[u64]) -> CaseResult {
        let key = Key::new("X1", variant, "cu", Tier::T0, Mode::Warm);
        let mut samples: Vec<Sample> =
            times.iter().enumerate().map(|(i, &t)| Sample::ok(&key, i as u64, t)).collect();
        samples[0].warmup = true;
        samples[1].ok = false;
        samples[1].error = Some("nope".into());
        samples[2].stale = true;
        samples[3].bytes = Some(100);
        samples[4].bytes = Some(300);
        CaseResult { key, meta: CaseMeta { title: "t".into(), ..CaseMeta::default() }, samples }
    }

    #[test]
    fn summary_excludes_warmup_and_failures_from_latency() {
        let r = result("a", &[1_000_000, 5, 10, 20, 30, 40]);
        let s = summarize_case(&r.key, &r.meta, &r.samples, 100);
        assert_eq!(s.samples, 5);
        assert_eq!(s.warmup_discarded, 1);
        let d = s.e2e.unwrap();
        assert_eq!(d.n, 4);
        assert_eq!((d.min, d.max), (10.0, 40.0));
        assert!((s.ok_rate - 0.8).abs() < 1e-12);
        assert!((s.stale_rate - 0.2).abs() < 1e-12);
        assert_eq!(s.bytes_p50, Some(200.0));
        assert_eq!(s.tokens_p50, None);
        assert_eq!(s.first_error.as_deref(), Some("nope"));
    }

    #[test]
    fn write_and_reload_directory() {
        let dir = std::env::temp_dir().join(format!("cu-bench-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let results = vec![result("b", &[9, 9, 9, 9, 9, 9]), result("a", &[1, 2, 3, 4, 5, 6])];
        let summary = summarize("test", &results, Vec::new(), 50);
        assert_eq!(summary.cases[0].key.variant, "a", "sorted by key");
        write_dir(&dir, &Env::default(), &results, &summary).unwrap();
        let back = Summary::load(&dir).unwrap();
        // serde_json may round floats by one ULP on parse; compare structure and values loosely.
        assert_eq!(back.cases.len(), summary.cases.len());
        for (x, y) in back.cases.iter().zip(&summary.cases) {
            assert_eq!(x.key, y.key);
            assert_eq!(x.samples, y.samples);
            let (dx, dy) = (x.e2e.as_ref().unwrap(), y.e2e.as_ref().unwrap());
            assert!((dx.p50 - dy.p50).abs() <= dy.p50.abs() * 1e-12);
        }
        let samples = load_samples(&dir).unwrap();
        assert_eq!(samples.len(), 12);
        assert!(load_env(&dir).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn default_raw_output_is_packed_only() {
        let dir = std::env::temp_dir().join(format!("cu-bench-packed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let results = vec![result("a", &[1, 2, 3, 4, 5, 6])];
        let summary = summarize("test", &results, Vec::new(), 50);
        write_dir_with(&dir, &Env::default(), &results, &summary, RawOptions::default()).unwrap();
        assert!(!dir.join("samples").exists());
        assert!(dir.join(PACKED_FILE).exists());
        // Warm-up dropped; the failed sample is kept.
        let back = load_samples(&dir).unwrap();
        assert_eq!(back.len(), 5);
        assert_eq!(back.iter().filter(|s| !s.ok).count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
