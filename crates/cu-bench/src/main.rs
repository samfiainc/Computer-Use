//! `cu-bench`: run the latency suite, generate reports, compare runs.
//!
//! ```text
//! cu-bench run      [options]          non-live suite (safe: no input, no prompts)
//! cu-bench live     --live [options]   live scenarios against the fixture app (needs CU_LIVE_TESTS=1)
//! cu-bench report   DIR                regenerate REPORT.md and report.html
//! cu-bench pack     DIR                write samples.jsonl.gz from samples/ (optionally delete samples/)
//! cu-bench compare  BASE NEW [opts]    regression check; exit code 1 on regression
//! cu-bench settle-sim [opts]           scripted settle-vs-fixed-sleep experiment (no OS)
//! cu-bench model [opts]                end-to-end per-step latency/token model from results
//! cu-bench env                         print the environment block
//! cu-bench list                        list baseline commands and named ops
//! ```

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use cu_bench::compare::{compare_paths, CompareOptions};
use cu_bench::env::{civil_date, Env, EnvOptions, Permissions};
use cu_bench::report::{self, Pending};
use cu_bench::results::{load_env, summarize, write_dir_with, RawOptions};
use cu_bench::runner::{run, RunOptions};
use cu_bench::schema::{load_samples, Summary};
use cu_bench::suite::{plan, SuiteOptions};
use cu_bench::{baselines, child, ops};

const USAGE: &str = "\
usage:
  cu-bench run [--out DIR] [--label L] [--quick] [--scale F] [--max-case-secs S]
               [--no-pure] [--no-system] [--no-ipc] [--no-spawn] [--no-baselines] [--no-5k]
               [--ax-app NAME]... [--filter SUBSTR]... [--resamples N] [--seed N]
               [--cold-gap-ms MS] [--record-app-names] [--raw] [--pack-limit N]
               [--cu PATH] [--cu-thin PATH] [--no-sim] [--sim-trials N]
               [--wait-for-load L] [--wait-max-secs S] [--note TEXT]...
  cu-bench live --live [--socket PATH] [--samples N] [--start-delay S] [--no-baselines]
               [--out DIR] [--label L] [--quick] [--resamples N] [--raw] [--pack-limit N]
               (also requires CU_LIVE_TESTS=1; the fixture app must already be running)
  cu-bench report DIR
  cu-bench pack DIR [--pack-limit N] [--remove-raw]
  cu-bench compare BASE NEW [--max-regression PCT] [--max-p99-regression PCT]
               [--noise-floor-ns NS] [--out FILE]
  cu-bench model [--results DIR] [--model-base-ms MS] [--prefill-tps N] [--output-tokens N]
               [--decode-tps N] [--batch K] [--profile NAME] [--out FILE.md] [--json FILE.json]
  cu-bench settle-sim [--trials N] [--seed N] [--capture-ms MS] [--jitter SIGMA]
               [--out FILE.md] [--json FILE.json]
  cu-bench env
  cu-bench list
";

struct Args(Vec<String>);

impl Args {
    fn flag(&mut self, name: &str) -> bool {
        match self.0.iter().position(|a| a == name) {
            Some(i) => {
                self.0.remove(i);
                true
            }
            None => false,
        }
    }

    fn value(&mut self, name: &str) -> Result<Option<String>, String> {
        match self.0.iter().position(|a| a == name) {
            Some(i) if i + 1 < self.0.len() => {
                let v = self.0.remove(i + 1);
                self.0.remove(i);
                Ok(Some(v))
            }
            Some(_) => Err(format!("{name} needs a value")),
            None => Ok(None),
        }
    }

    fn values(&mut self, name: &str) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        while let Some(v) = self.value(name)? {
            out.push(v);
        }
        Ok(out)
    }

    fn parsed<T: std::str::FromStr>(&mut self, name: &str) -> Result<Option<T>, String> {
        self.value(name)?.map(|v| v.parse().map_err(|_| format!("bad value for {name}: {v}"))).transpose()
    }

    fn finish(self) -> Result<Vec<String>, String> {
        if let Some(bad) = self.0.iter().find(|a| a.starts_with("--")) {
            return Err(format!("unknown option {bad}"));
        }
        Ok(self.0)
    }
}

fn main() -> ExitCode {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() || argv[0] == "-h" || argv[0] == "--help" {
        eprint!("{USAGE}");
        return ExitCode::from(if argv.is_empty() { 2 } else { 0 });
    }
    let cmd = argv.remove(0);
    let result = match cmd.as_str() {
        "run" => cmd_run(Args(argv)),
        "live" => cmd_live(Args(argv)),
        "report" => cmd_report(Args(argv)),
        "pack" => cmd_pack(Args(argv)),
        "compare" => return cmd_compare(Args(argv)),
        "settle-sim" => cmd_settle_sim(Args(argv)),
        "model" => cmd_model(Args(argv)),
        "env" => cmd_env(),
        "list" => cmd_list(),
        "__once" => {
            let op = argv.first().cloned().unwrap_or_default();
            let rep = ops::run_once(&op, false);
            println!("{}", serde_json::to_string(&rep).unwrap_or_default());
            return if rep.ok { ExitCode::SUCCESS } else { ExitCode::FAILURE };
        }
        "__daemon" => match (argv.first(), argv.get(1).and_then(|k| child::BackendKind::parse(k))) {
            (Some(sock), Some(kind)) => child::serve_daemon(Path::new(sock), kind).map_err(|e| e.to_string()),
            _ => Err("usage: __daemon SOCKET mock|system".into()),
        },
        "__mcp" => match argv.first().and_then(|k| child::BackendKind::parse(k)) {
            Some(kind) => child::serve_mcp(kind).map_err(|e| e.to_string()),
            None => Err("usage: __mcp mock|system".into()),
        },
        other => Err(format!("unknown command {other:?}\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cu-bench: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_options(a: &mut Args) -> Result<(RunOptions, usize), String> {
    let mut o = RunOptions::default();
    if a.flag("--quick") {
        o.scale = 0.1;
        o.max_case_time = Duration::from_secs(3);
        o.rounds = 5;
    }
    if let Some(s) = a.parsed::<f64>("--scale")? {
        o.scale = s;
    }
    if let Some(s) = a.parsed::<f64>("--max-case-secs")? {
        o.max_case_time = Duration::from_secs_f64(s);
    }
    if let Some(s) = a.parsed::<u64>("--seed")? {
        o.seed = s;
    }
    let resamples = a.parsed::<usize>("--resamples")?.unwrap_or(10_000);
    Ok((o, resamples))
}

/// `--raw` (also write every sample to `samples/`) and `--pack-limit N` (cap per case in
/// `samples.jsonl.gz`; 0 disables it).
fn raw_options(a: &mut Args) -> Result<RawOptions, String> {
    let mut r = RawOptions { full: a.flag("--raw"), ..RawOptions::default() };
    if let Some(n) = a.parsed::<usize>("--pack-limit")? {
        r.pack_limit = n;
    }
    Ok(r)
}

/// Wait until the 1-minute load average is at most `limit` (checked every 10 s), for at most
/// `max`. Returns a note for `env.json` saying what happened either way.
fn wait_for_load(limit: f64, max: Duration) -> String {
    let start = std::time::Instant::now();
    let first = cu_bench::env::load_average().map(|l| l[0]);
    loop {
        let now = cu_bench::env::load_average().map(|l| l[0]);
        match now {
            Some(l) if l <= limit => {
                return format!(
                    "waited {:.0} s for the 1-minute load average to fall to ≤ {limit} (it was {:.1} when \
                     waiting began, {l:.1} when the run started)",
                    start.elapsed().as_secs_f64(),
                    first.unwrap_or(f64::NAN)
                )
            }
            None => return "load average unavailable; did not wait".into(),
            Some(l) if start.elapsed() >= max => {
                return format!(
                "gave up waiting after {:.0} s for the 1-minute load average to fall to ≤ {limit} (it was \
                     {:.1} when waiting began, {l:.1} when the run started)",
                start.elapsed().as_secs_f64(),
                first.unwrap_or(f64::NAN)
            )
            }
            Some(l) => {
                eprintln!("cu-bench: 1-minute load {l:.1} > {limit}; waiting (up to {} s)…", max.as_secs());
                std::thread::sleep(Duration::from_secs(10));
            }
        }
    }
}

/// Samples the load average on a background thread for the duration of a run.
struct LoadSampler {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: std::thread::JoinHandle<Vec<[f64; 3]>>,
}

impl LoadSampler {
    fn start(every: Duration) -> Self {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            let mut v = Vec::new();
            let tick = Duration::from_millis(100);
            let mut since = every;
            while !flag.load(std::sync::atomic::Ordering::Relaxed) {
                if since >= every {
                    v.extend(cu_bench::env::load_average());
                    since = Duration::ZERO;
                }
                std::thread::sleep(tick);
                since += tick;
            }
            v
        });
        Self { stop, handle }
    }

    /// Stop sampling and describe the 1-minute load during the run.
    fn finish(self) -> Option<String> {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let v = self.handle.join().ok()?;
        let ones: Vec<f64> = v.iter().map(|l| l[0]).collect();
        if ones.is_empty() {
            return None;
        }
        let (min, max) = ones.iter().fold((f64::INFINITY, 0.0f64), |(a, b), &x| (a.min(x), b.max(x)));
        Some(format!(
            "1-minute load average during the run: min {min:.1}, mean {:.1}, max {max:.1} ({} samples, every 5 s)",
            cu_bench::stats::mean(&ones),
            ones.len()
        ))
    }
}

fn default_out(label: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/cu-bench/results")
        .join(label)
        .components()
        .collect()
}

/// Measurements a non-live run on this machine could not take, with the command for each.
fn pending(env: &Env, live_done: bool) -> Vec<Pending> {
    let slug = &env.machine_slug;
    let date = civil_date(env.started_unix);
    let base = "CARGO_TARGET_DIR=target/cu-bench cargo run -p cu-bench --release --";
    let mut v = Vec::new();
    if !env.permissions.screen_recording || !env.permissions.accessibility {
        let mut missing = Vec::new();
        if !env.permissions.screen_recording {
            missing.push("Screen Recording");
        }
        if !env.permissions.accessibility {
            missing.push("Accessibility");
        }
        v.push(Pending {
            what: "Capture (C2–C4, C6 with capture), AX (A2–A4, F1 observe-live), screencapture / peekaboo baselines".into(),
            why: format!(
                "{} not granted to the process that ran this suite. Grant it to the terminal in System Settings ▸ \
                 Privacy & Security, restart the terminal, then run (read-only, no input; docs/benchmarks/RUNBOOK.md §2–3):",
                missing.join(" and ")
            ),
            command: format!("{base} run --out docs/benchmarks/results/{date}-{slug}-permissions --ax-app Finder"),
        });
    }
    if !live_done {
        v.push(Pending {
            what: "Live scenarios: input→app-received (I3, I8, A6), input→pixels (C7), act→settled observation with stale rate (S2), 10-step script (S8), baseline click tools".into(),
            why: "These send real input and need Accessibility + Screen Recording. Run on a dedicated machine or VM \
                  (AGENTS.md); start the fixture, then click its window within the start delay. The interlock \
                  refuses (and aborts) unless the fixture is frontmost and the target is inside its window. \
                  Step by step: docs/benchmarks/RUNBOOK.md §4."
                .into(),
            command: format!(
                "testapp/build.sh && open -n testapp/build/CUTestApp.app --args --activate && \
                 CU_LIVE_TESTS=1 {base} live --live --start-delay 5 --out docs/benchmarks/results/{date}-{slug}-live"
            ),
        });
    }
    v.push(Pending {
        what: "Session spread".into(),
        why: "The spec asks for ≥3 independent sessions on different days after a fresh boot, on an idle machine on AC power. \
              Compare sessions with:"
            .into(),
        command: format!("{base} compare docs/benchmarks/results/<session-a> docs/benchmarks/results/<session-b>"),
    });
    v
}

fn write_reports(dir: &Path, env: &Env, summary: &Summary, pending: &[Pending]) -> Result<(), String> {
    let samples = load_samples(dir).ok();
    let mut md = report::markdown(env, summary, pending);
    let extra: Vec<(&str, &str)> = [
        ("settle-sim.md", "settle versus fixed sleeps, scripted simulation (not a live measurement)"),
        ("model.md", "end-to-end per-step latency and token model (a calculator over these results)"),
        ("compare.md", "comparison against the previous committed run"),
    ]
    .into_iter()
    .filter(|(f, _)| dir.join(f).exists())
    .collect();
    if !extra.is_empty() {
        md.push_str("\n## Further results in this directory\n\n");
        for (f, what) in extra {
            md.push_str(&format!("- [`{f}`]({f}): {what}\n"));
        }
    }
    std::fs::write(dir.join("REPORT.md"), md).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("report.html"), report::html(env, summary, samples.as_deref(), pending))
        .map_err(|e| e.to_string())
}

fn cmd_run(mut a: Args) -> Result<(), String> {
    let (run_opts, resamples) = run_options(&mut a)?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut s = SuiteOptions::safe_defaults(exe);
    s.pure = !a.flag("--no-pure");
    s.system = !a.flag("--no-system");
    s.ipc = !a.flag("--no-ipc");
    s.spawn = !a.flag("--no-spawn");
    s.baselines = !a.flag("--no-baselines");
    s.five_k = !a.flag("--no-5k");
    let apps = a.values("--ax-app")?;
    if !apps.is_empty() {
        s.ax_apps = apps;
    }
    s.filter = a.values("--filter")?;
    let cu = a.value("--cu")?.map(PathBuf::from);
    let cu_thin = a.value("--cu-thin")?.map(PathBuf::from);
    s.cu = cu_bench::cli::locate(cu.as_deref(), cu_thin.as_deref(), &s.exe);
    for build in [cu_bench::cli::Build::Default, cu_bench::cli::Build::Thin] {
        match s.cu.get(build) {
            Some(p) => eprintln!("cu-bench: cu ({}) = {}", build.as_str(), p.display()),
            None => eprintln!(
                "cu-bench: cu ({}) not found; build with: {}",
                build.as_str(),
                build.build_command()
            ),
        }
    }
    if let Some(ms) = a.parsed::<u64>("--cold-gap-ms")? {
        s.cold_gap = Duration::from_millis(ms);
    }
    let record_app_names = a.flag("--record-app-names");
    let wait_load = a.parsed::<f64>("--wait-for-load")?;
    let user_notes = a.values("--note")?;
    let wait_max = Duration::from_secs(a.parsed::<u64>("--wait-max-secs")?.unwrap_or(900));
    let raw = raw_options(&mut a)?;
    let no_sim = a.flag("--no-sim");
    let sim_trials = a.parsed::<usize>("--sim-trials")?;
    let sim = (!no_sim).then(|| cu_bench::settle_sim::SimOptions {
        trials: sim_trials.unwrap_or(1000).max(1),
        ..Default::default()
    });
    let label = a.value("--label")?;
    let out = a.value("--out")?;
    let rest = a.finish()?;
    if !rest.is_empty() {
        return Err(format!("unexpected arguments: {rest:?}"));
    }

    let waited = wait_load.map(|limit| wait_for_load(limit, wait_max));
    let mut env = Env::collect(&EnvOptions { record_app_names });
    if let Some(note) = waited {
        env.notes.push(note);
    }
    env.notes.extend(user_notes);
    // Built outside a checkout (e.g. from `git archive`): take the source revision from the
    // environment so the result still names it.
    if env.git_sha.is_none() {
        env.git_sha = std::env::var("CU_BENCH_GIT_SHA").ok().filter(|s| !s.is_empty());
    }
    if s.baselines {
        env.tools = baselines::Context::detect(&env.permissions).versions();
    }
    let label = label.unwrap_or_else(|| format!("{}-{}", civil_date(env.started_unix), env.machine_slug));
    let out = out.map(PathBuf::from).unwrap_or_else(|| default_out(&label));
    eprintln!("cu-bench: {}", env.headline());
    if let Some(w) = &env.load_warning {
        eprintln!("cu-bench: WARNING: {w}");
    }
    let perms = env.permissions.clone();
    let p = plan(&s, &perms);
    eprintln!(
        "cu-bench: {} cases to run, {} skipped; writing to {}",
        p.cases.len(),
        p.skipped.len(),
        out.display()
    );
    env.notes.extend(p.notes.iter().cloned());
    let sampler = LoadSampler::start(Duration::from_secs(5));
    let results = run(p.cases, &run_opts);
    drop(p.keep_alive);
    env.notes.extend(sampler.finish());
    env.finish();
    if run_opts.scale < 1.0 {
        env.notes
            .push(format!("reduced sample counts (scale {}): p99 values are indicative", run_opts.scale));
    }
    let summary = summarize(&label, &results, p.skipped, resamples);
    write_dir_with(&out, &env, &results, &summary, raw).map_err(|e| e.to_string())?;
    if let Some(o) = &sim {
        write_sim_and_model(&out, &summary, o)?;
    }
    write_reports(&out, &env, &summary, &pending(&env, false))?;
    eprintln!("cu-bench: wrote {}/REPORT.md and report.html", out.display());
    Ok(())
}

/// The live scenarios drive the macOS fixture app (`testapp/`) over its Unix socket.
#[cfg(not(unix))]
fn cmd_live(_a: Args) -> Result<(), String> {
    Err("cu-bench live drives the macOS fixture app (testapp/) and is not available on this OS; \
         `cu-bench run` measures everything else"
        .into())
}

#[cfg(unix)]
fn cmd_live(mut a: Args) -> Result<(), String> {
    let live_flag = a.flag("--live");
    cu_bench::live::gate(live_flag, std::env::var(cu_bench::live::LIVE_ENV).ok().as_deref())?;
    let (run_opts, resamples) = run_options(&mut a)?;
    let mut lo = cu_bench::live::scenarios::LiveOptions::default();
    if let Some(p) = a.value("--socket")? {
        lo.socket = PathBuf::from(p);
    }
    if let Some(n) = a.parsed::<usize>("--samples")? {
        lo.samples = n;
    }
    lo.baselines = !a.flag("--no-baselines");
    let delay = a.parsed::<u64>("--start-delay")?.unwrap_or(5);
    let raw = raw_options(&mut a)?;
    let label = a.value("--label")?;
    let out = a.value("--out")?;
    a.finish()?;

    let mut env = Env::collect(&EnvOptions::default());
    env.tools = baselines::Context::detect(&env.permissions).versions();
    let label =
        label.unwrap_or_else(|| format!("{}-{}-live", civil_date(env.started_unix), env.machine_slug));
    let out = out.map(PathBuf::from).unwrap_or_else(|| default_out(&label));
    for s in (1..=delay).rev() {
        eprintln!("cu-bench live: bring the CUTestApp window to the front — starting in {s} s");
        std::thread::sleep(Duration::from_secs(1));
    }
    let (results, skipped, abort) = cu_bench::live::scenarios::run(&lo, &run_opts)?;
    env.finish();
    if let Some(reason) = &abort {
        env.notes
            .push(format!("LIVE RUN ABORTED by the safety interlock: {reason}. Later samples are failures."));
        eprintln!("cu-bench live: aborted by the interlock: {reason}");
    }
    let summary = summarize(&label, &results, skipped, resamples);
    write_dir_with(&out, &env, &results, &summary, raw).map_err(|e| e.to_string())?;
    write_reports(&out, &env, &summary, &pending(&env, true))?;
    eprintln!("cu-bench live: wrote {}", out.display());
    Ok(())
}

fn cmd_report(a: Args) -> Result<(), String> {
    let rest = a.finish()?;
    let dir = PathBuf::from(rest.first().ok_or("usage: cu-bench report DIR")?);
    let env = load_env(&dir).map_err(|e| e.to_string())?;
    let summary = Summary::load(&dir).map_err(|e| e.to_string())?;
    let live = summary.cases.iter().any(|c| c.meta.source.contains("live input"));
    write_reports(&dir, &env, &summary, &pending(&env, live))
}

fn cmd_pack(mut a: Args) -> Result<(), String> {
    let limit = a.parsed::<usize>("--pack-limit")?.unwrap_or(cu_bench::schema::DEFAULT_PACK_LIMIT).max(1);
    let remove = a.flag("--remove-raw");
    let rest = a.finish()?;
    let dir = PathBuf::from(rest.first().ok_or("usage: cu-bench pack DIR [--pack-limit N] [--remove-raw]")?);
    let raw_dir = dir.join("samples");
    if !raw_dir.is_dir() {
        return Err(format!("{} has no samples/ directory to pack", dir.display()));
    }
    let all = load_samples(&dir).map_err(|e| e.to_string())?;
    let packed = cu_bench::schema::pack_samples(&all, limit);
    let path = dir.join(cu_bench::schema::PACKED_FILE);
    cu_bench::schema::write_jsonl_gz(&path, &packed).map_err(|e| e.to_string())?;
    // Verify before deleting anything.
    let back = cu_bench::schema::read_jsonl_gz(&path).map_err(|e| e.to_string())?;
    if back != packed {
        return Err("packed file did not read back identically; samples/ left in place".into());
    }
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    eprintln!(
        "cu-bench: packed {} of {} samples into {} ({:.0} KiB)",
        packed.len(),
        all.len(),
        path.display(),
        size as f64 / 1024.0
    );
    if remove {
        std::fs::remove_dir_all(&raw_dir).map_err(|e| e.to_string())?;
        eprintln!("cu-bench: removed {}", raw_dir.display());
    }
    Ok(())
}

fn cmd_compare(mut a: Args) -> ExitCode {
    let parse = |a: &mut Args| -> Result<(CompareOptions, Option<String>, Vec<String>), String> {
        let mut o = CompareOptions::default();
        if let Some(p) = a.parsed::<f64>("--max-regression")? {
            o.max_p50_regression = p / 100.0;
        }
        if let Some(p) = a.parsed::<f64>("--max-p99-regression")? {
            o.max_p99_regression = p / 100.0;
        }
        if let Some(n) = a.parsed::<f64>("--noise-floor-ns")? {
            o.noise_floor_ns = n;
        }
        let out = a.value("--out")?;
        let rest = std::mem::take(&mut a.0);
        Ok((o, out, Args(rest).finish()?))
    };
    match parse(&mut a) {
        Ok((o, out, rest)) if rest.len() == 2 => {
            match compare_paths(Path::new(&rest[0]), Path::new(&rest[1]), &o) {
                Ok(cmp) => {
                    let md = cmp.to_markdown();
                    match out {
                        Some(f) => {
                            if let Err(e) = std::fs::write(&f, &md) {
                                eprintln!("cu-bench: {e}");
                                return ExitCode::from(2);
                            }
                        }
                        None => print!("{md}"),
                    }
                    if cmp.regressions() > 0 {
                        eprintln!("cu-bench: {} regression(s)", cmp.regressions());
                        ExitCode::FAILURE
                    } else {
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("cu-bench: {e}");
                    ExitCode::from(2)
                }
            }
        }
        Ok(_) => {
            eprint!("{USAGE}");
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("cu-bench: {e}");
            ExitCode::from(2)
        }
    }
}

fn sim_options(a: &mut Args) -> Result<cu_bench::settle_sim::SimOptions, String> {
    let mut o = cu_bench::settle_sim::SimOptions::default();
    if let Some(n) = a.parsed::<usize>("--trials")? {
        o.trials = n.max(1);
    }
    if let Some(n) = a.parsed::<u64>("--seed")? {
        o.seed = n;
    }
    if let Some(x) = a.parsed::<f64>("--capture-ms")? {
        o.capture_ms = x.max(0.0);
    }
    if let Some(x) = a.parsed::<f64>("--jitter")? {
        o.jitter_sigma = x.max(0.0);
    }
    Ok(o)
}

fn cmd_settle_sim(mut a: Args) -> Result<(), String> {
    let o = sim_options(&mut a)?;
    let out = a.value("--out")?;
    let json = a.value("--json")?;
    a.finish()?;
    let started = std::time::Instant::now();
    let report = cu_bench::settle_sim::run(&o).map_err(|e| e.to_string())?;
    eprintln!("cu-bench: settle simulation took {:.1} s", started.elapsed().as_secs_f64());
    let md = report.to_markdown();
    match out {
        Some(f) => std::fs::write(&f, &md).map_err(|e| e.to_string())?,
        None => print!("{md}"),
    }
    if let Some(f) = json {
        cu_bench::results::write_json(Path::new(&f), &report).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Run the settle simulation and the step model next to a fresh result directory.
fn write_sim_and_model(
    dir: &Path,
    summary: &Summary,
    o: &cu_bench::settle_sim::SimOptions,
) -> Result<(), String> {
    let started = std::time::Instant::now();
    let report = cu_bench::settle_sim::run(o).map_err(|e| e.to_string())?;
    eprintln!("cu-bench: settle simulation took {:.1} s", started.elapsed().as_secs_f64());
    std::fs::write(dir.join("settle-sim.md"), report.to_markdown()).map_err(|e| e.to_string())?;
    cu_bench::results::write_json(&dir.join("settle-sim.json"), &report).map_err(|e| e.to_string())?;
    let m = cu_bench::model::build(
        Some(summary),
        &dir.display().to_string(),
        &report.cells,
        &cu_bench::model::ModelAssumptions::default(),
    );
    std::fs::write(dir.join("model.md"), m.to_markdown()).map_err(|e| e.to_string())?;
    cu_bench::results::write_json(&dir.join("model.json"), &m).map_err(|e| e.to_string())
}

/// The newest committed result directory with a summary (by name, which starts with the date).
fn latest_results() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/benchmarks/results");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(root)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("summary.json").exists() && !p.to_string_lossy().ends_with("-live"))
        .collect();
    dirs.sort();
    dirs.pop().map(|p| p.components().collect())
}

fn cmd_model(mut a: Args) -> Result<(), String> {
    let mut m = cu_bench::model::ModelAssumptions::default();
    if let Some(x) = a.parsed::<f64>("--model-base-ms")? {
        m.base_ms = x.max(0.0);
    }
    if let Some(x) = a.parsed::<f64>("--prefill-tps")? {
        m.prefill_tps = x.max(1.0);
    }
    if let Some(x) = a.parsed::<f64>("--output-tokens")? {
        m.output_tokens = x.max(0.0);
    }
    if let Some(x) = a.parsed::<f64>("--decode-tps")? {
        m.decode_tps = x.max(1.0);
    }
    if let Some(k) = a.parsed::<usize>("--batch")? {
        m.batch = k.max(1);
    }
    if let Some(p) = a.value("--profile")? {
        if !cu_bench::settle_sim::PROFILES.iter().any(|q| q.name == p) {
            return Err(format!("unknown profile {p:?}"));
        }
        m.profile = p;
    }
    let sim = sim_options(&mut a)?;
    let dir = a.value("--results")?.map(PathBuf::from).or_else(latest_results);
    let out = a.value("--out")?;
    let json = a.value("--json")?;
    a.finish()?;
    let summary = match &dir {
        Some(d) => Some(Summary::load(d).map_err(|e| format!("{}: {e}", d.display()))?),
        None => None,
    };
    let (cells, sim_source) = cu_bench::model::load_or_simulate(dir.as_deref(), &sim)?;
    let source = match &dir {
        Some(d) => format!("{} (settle: {sim_source})", d.display()),
        None => format!("no result directory: every primitive is assumed (settle: {sim_source})"),
    };
    let report = cu_bench::model::build(summary.as_ref(), &source, &cells, &m);
    let md = report.to_markdown();
    match out {
        Some(f) => std::fs::write(&f, &md).map_err(|e| e.to_string())?,
        None => print!("{md}"),
    }
    if let Some(f) = json {
        cu_bench::results::write_json(Path::new(&f), &report).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn cmd_env() -> Result<(), String> {
    let mut env = Env::collect(&EnvOptions::default());
    env.tools = baselines::Context::detect(&Permissions::current()).versions();
    println!("{}", serde_json::to_string_pretty(&env).map_err(|e| e.to_string())?);
    Ok(())
}

fn cmd_list() -> Result<(), String> {
    let ctx = baselines::Context::detect(&Permissions::current());
    println!("baseline commands:");
    for c in baselines::commands() {
        let status = baselines::blocker(&c, &ctx).unwrap_or_else(|| "runnable".into());
        println!(
            "  {:<12} {:<4} {:<26} {:<3} {}\n      -> {status}",
            c.tool,
            c.bench,
            c.variant,
            c.tier.to_string(),
            c.display()
        );
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let bins = cu_bench::cli::locate(None, None, &exe);
    println!("cu binaries (T2 cases):");
    for build in [cu_bench::cli::Build::Default, cu_bench::cli::Build::Thin] {
        match bins.get(build) {
            Some(p) => println!("  {:<8} {}", build.as_str(), p.display()),
            None => println!("  {:<8} not found -> {}", build.as_str(), build.build_command()),
        }
    }
    println!("named ops (cu-bench __once OP):");
    for o in ops::OPS {
        println!("  {:<22} {:<4} {}", o.name, o.bench, o.title);
    }
    Ok(())
}
