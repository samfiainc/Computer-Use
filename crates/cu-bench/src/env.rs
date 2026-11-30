//! Machine and environment metadata recorded with every run (spec §8.2), plus the clock.
//!
//! Collection is read-only and prompt-free: `sysctl` values through `sysctlbyname`, the load
//! average through `getloadavg`, permission states through preflight calls that never show a
//! dialog, and a few read-only helper commands (`pmset -g`, `git rev-parse`, `rustc -V`).
//!
//! Privacy: this ends up in a public repository, so the host name, user name and the names of
//! running applications are **not** recorded unless explicitly asked for
//! ([`EnvOptions::record_app_names`]). Only the count of running apps is kept by default.

use std::process::Command;

use serde::{Deserialize, Serialize};

/// Nanoseconds of `CLOCK_UPTIME_RAW` — the clock the fixture app journals with
/// (`mach_absolute_time`, `CGEventGetTimestamp`, `NSEvent.timestamp`). Monotonic, does not
/// advance during sleep. Off macOS, a process-local monotonic clock.
pub fn uptime_ns() -> u64 {
    #[cfg(target_os = "macos")]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `ts` is a valid, writable timespec and CLOCK_UPTIME_RAW is a valid clock id on
        // every supported macOS version.
        let rc = unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut ts) };
        if rc == 0 {
            return ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64;
        }
    }
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
}

/// The 1, 5 and 15 minute load averages, if the OS reports them.
pub fn load_average() -> Option<[f64; 3]> {
    #[cfg(unix)]
    {
        let mut l = [0.0f64; 3];
        // SAFETY: `l` has room for the 3 doubles requested.
        let n = unsafe { libc::getloadavg(l.as_mut_ptr(), 3) };
        if n == 3 {
            return Some(l);
        }
    }
    None
}

/// Read a string `sysctl` by name.
pub fn sysctl_string(name: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let cname = std::ffi::CString::new(name).ok()?;
        let mut len: libc::size_t = 0;
        // SAFETY: a null output buffer asks for the required length only.
        let rc = unsafe {
            libc::sysctlbyname(cname.as_ptr(), std::ptr::null_mut(), &mut len, std::ptr::null_mut(), 0)
        };
        if rc != 0 || len == 0 {
            return None;
        }
        let mut buf = vec![0u8; len];
        // SAFETY: `buf` has exactly `len` writable bytes, as reported by the previous call.
        let rc = unsafe {
            libc::sysctlbyname(cname.as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0)
        };
        if rc != 0 {
            return None;
        }
        buf.truncate(len);
        while buf.last() == Some(&0) {
            buf.pop();
        }
        return String::from_utf8(buf).ok();
    }
    #[allow(unreachable_code)]
    {
        let _ = name;
        None
    }
}

/// Read an integer `sysctl` by name (32- or 64-bit).
pub fn sysctl_u64(name: &str) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let cname = std::ffi::CString::new(name).ok()?;
        let mut v: u64 = 0;
        let mut len: libc::size_t = std::mem::size_of::<u64>();
        // SAFETY: `v` provides 8 writable bytes and `len` says so; the kernel writes 4 or 8.
        let rc = unsafe {
            libc::sysctlbyname(cname.as_ptr(), (&mut v as *mut u64).cast(), &mut len, std::ptr::null_mut(), 0)
        };
        if rc != 0 {
            return None;
        }
        return Some(if len == 4 { v & 0xFFFF_FFFF } else { v });
    }
    #[allow(unreachable_code)]
    {
        let _ = name;
        None
    }
}

/// Hardware description.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Machine {
    /// `hw.model`, e.g. `Mac17,9`.
    pub model: Option<String>,
    /// `machdep.cpu.brand_string`, e.g. `Apple M5 Pro`.
    pub chip: Option<String>,
    pub logical_cpus: Option<u64>,
    pub performance_cores: Option<u64>,
    pub efficiency_cores: Option<u64>,
    pub memory_bytes: Option<u64>,
    /// `kern.hv_vmm_present`: running as a virtual machine guest.
    pub vm_guest: Option<bool>,
}

/// One display, as the capture backend reports it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Display {
    pub width_pt: f64,
    pub height_pt: f64,
    pub scale: f64,
    pub is_main: bool,
}

/// Permission states at the start of the run (never prompts).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Permissions {
    pub screen_recording: bool,
    pub accessibility: bool,
    pub post_events: bool,
}

impl Permissions {
    /// Query the current process's permissions without prompting.
    pub fn current() -> Self {
        use cu_apps::permissions;
        use cu_core::Permission;
        Self {
            screen_recording: permissions::check_uncached(Permission::ScreenRecording).is_granted(),
            accessibility: permissions::check_uncached(Permission::Accessibility).is_granted(),
            post_events: permissions::check_post_events().is_granted(),
        }
    }
}

/// Version string of an external tool used as a baseline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolVersion {
    pub tool: String,
    pub path: String,
    pub version: Option<String>,
}

/// Everything in `env.json`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Env {
    pub schema: u32,
    /// Seconds since the Unix epoch when the run started.
    pub started_unix: u64,
    pub finished_unix: Option<u64>,
    /// Short machine identifier for directory names, e.g. `mac17-9-macos26.6`.
    pub machine_slug: String,
    pub machine: Machine,
    pub os_version: Option<String>,
    pub os_build: Option<String>,
    pub kernel: Option<String>,
    pub displays: Vec<Display>,
    /// `pmset -g batt` first line (power source).
    pub power_source: Option<String>,
    pub low_power_mode: Option<bool>,
    /// `pmset -g therm` summary.
    pub thermal: Option<String>,
    pub load_before: Option<[f64; 3]>,
    pub load_after: Option<[f64; 3]>,
    /// Set when the 1-minute load average exceeds half the logical CPU count.
    pub load_warning: Option<String>,
    pub running_apps: Option<usize>,
    /// Only with [`EnvOptions::record_app_names`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_app_names: Option<Vec<String>>,
    pub permissions: Permissions,
    pub git_sha: Option<String>,
    pub git_dirty: Option<bool>,
    pub rustc: Option<String>,
    /// `release` or `debug` build of cu-bench.
    pub build_profile: String,
    pub cu_bench_version: String,
    pub tools: Vec<ToolVersion>,
    /// The command line that produced the run.
    pub args: Vec<String>,
    pub notes: Vec<String>,
}

/// What [`Env::collect`] records.
#[derive(Debug, Clone, Default)]
pub struct EnvOptions {
    pub record_app_names: bool,
}

fn run_text(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Machine slug from model and OS version: lowercase, `[a-z0-9.-]` only.
pub fn slug(model: Option<&str>, os: Option<&str>) -> String {
    let raw = format!("{}-macos{}", model.unwrap_or("unknown"), os.unwrap_or("unknown"));
    let mut s: String = raw
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '-' })
        .collect();
    while s.contains("--") {
        s = s.replace("--", "-");
    }
    s.trim_matches('-').to_string()
}

/// A warning if the machine is busy enough to distort results.
pub fn load_warning(load: Option<[f64; 3]>, cpus: Option<u64>) -> Option<String> {
    let (l, c) = (load?, cpus? as f64);
    (l[0] > c * 0.5).then(|| {
        format!(
            "machine was loaded: 1-min load average {:.1} on {} logical CPUs (> 50%); treat medians as \
             pessimistic and prefer min/p50 CIs",
            l[0], c as u64
        )
    })
}

/// `(version, build)` from the output of `cmd /c ver`, e.g. `Microsoft Windows [Version
/// 10.0.26100.2314]` gives `("10.0.26100", Some("2314"))`.
pub fn parse_windows_ver(text: &str) -> Option<(String, Option<String>)> {
    let start = text.find("Version ")? + "Version ".len();
    let version: String = text[start..].chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let parts: Vec<&str> = version.split('.').filter(|p| !p.is_empty()).collect();
    match parts.len() {
        0 => None,
        1..=3 => Some((parts.join("."), None)),
        _ => Some((parts[..3].join("."), Some(parts[3..].join(".")))),
    }
}

/// Machine slug on Windows: processor architecture and OS version, e.g. `amd64-windows10.0.26100`.
/// (The computer name is deliberately left out: result directories get shared.)
pub fn windows_slug(arch: Option<&str>, os: Option<&str>) -> String {
    slug(arch, os).replacen("-macos", "-windows", 1)
}

/// Current Unix time in seconds.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Civil date `YYYY-MM-DD` (UTC) for Unix seconds.
pub fn civil_date(unix: u64) -> String {
    // Howard Hinnant's days-from-civil inverse.
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

impl Env {
    /// Collect the environment block. Takes a few tens of milliseconds (a handful of helper
    /// processes); call it before and outside any timed region.
    pub fn collect(options: &EnvOptions) -> Env {
        let machine = Machine {
            model: sysctl_string("hw.model"),
            chip: sysctl_string("machdep.cpu.brand_string"),
            logical_cpus: sysctl_u64("hw.logicalcpu"),
            performance_cores: sysctl_u64("hw.perflevel0.physicalcpu"),
            efficiency_cores: sysctl_u64("hw.perflevel1.physicalcpu"),
            memory_bytes: sysctl_u64("hw.memsize"),
            vm_guest: sysctl_u64("kern.hv_vmm_present").map(|v| v != 0),
        };
        let (os_version, os_build) = if cfg!(windows) {
            run_text("cmd", &["/c", "ver"])
                .and_then(|t| parse_windows_ver(&t))
                .map_or((None, None), |(v, b)| (Some(v), b))
        } else {
            (run_text("sw_vers", &["-productVersion"]), run_text("sw_vers", &["-buildVersion"]))
        };
        let machine = Machine {
            logical_cpus: machine
                .logical_cpus
                .or_else(|| std::thread::available_parallelism().ok().map(|n| n.get() as u64)),
            ..machine
        };
        let displays: Vec<Display> = crate::safe::system_read_only()
            .and_then(|b| b.screen.displays())
            .map(|ds| {
                ds.iter()
                    .map(|d| Display {
                        width_pt: d.bounds.width,
                        height_pt: d.bounds.height,
                        scale: d.scale,
                        is_main: d.is_main,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut notes = Vec::new();
        if displays.is_empty() {
            notes.push(
                "the capture backend reported no displays to this process (display metadata missing)".into(),
            );
        }
        let batt = run_text("pmset", &["-g", "batt"]);
        let power_source = batt.as_deref().and_then(|b| b.lines().next()).map(str::to_string);
        let low_power_mode = run_text("pmset", &["-g"]).and_then(|t| {
            t.lines().find(|l| l.trim_start().starts_with("lowpowermode")).map(|l| l.trim().ends_with('1'))
        });
        let thermal = run_text("pmset", &["-g", "therm"]).map(|t| {
            t.lines().filter(|l| !l.trim().is_empty()).map(str::trim).collect::<Vec<_>>().join("; ")
        });
        let load_before = load_average();
        let apps = cu_apps::Apps::new();
        let running = cu_core::AppControl::running_apps(&apps).ok();
        let repo = env!("CARGO_MANIFEST_DIR");
        let git_sha = run_text("git", &["-C", repo, "rev-parse", "HEAD"]);
        let git_dirty =
            run_text("git", &["-C", repo, "status", "--porcelain", "--", "crates"]).map(|s| !s.is_empty());
        let slug = if cfg!(windows) {
            windows_slug(std::env::var("PROCESSOR_ARCHITECTURE").ok().as_deref(), os_version.as_deref())
        } else {
            slug(machine.model.as_deref(), os_version.as_deref())
        };
        let load_warning = load_warning(load_before, machine.logical_cpus);
        Env {
            schema: crate::schema::SCHEMA_VERSION,
            started_unix: unix_now(),
            finished_unix: None,
            machine_slug: slug,
            machine,
            os_version,
            os_build,
            kernel: sysctl_string("kern.osrelease"),
            displays,
            power_source,
            low_power_mode,
            thermal,
            load_before,
            load_after: None,
            load_warning,
            running_apps: running.as_ref().map(Vec::len),
            running_app_names: if options.record_app_names {
                running.map(|a| a.into_iter().map(|a| a.name).collect())
            } else {
                None
            },
            permissions: Permissions::current(),
            git_sha,
            git_dirty,
            rustc: run_text("rustc", &["-V"]),
            build_profile: if cfg!(debug_assertions) { "debug".into() } else { "release".into() },
            cu_bench_version: env!("CARGO_PKG_VERSION").into(),
            tools: Vec::new(),
            args: std::env::args().collect(),
            notes,
        }
    }

    /// Record the end of the run: finish time and load average; re-evaluates the load warning
    /// against the worse of before / after.
    pub fn finish(&mut self) {
        self.finished_unix = Some(unix_now());
        self.load_after = load_average();
        let worst = match (self.load_before, self.load_after) {
            (Some(a), Some(b)) => Some(if b[0] > a[0] { b } else { a }),
            (a, b) => a.or(b),
        };
        self.load_warning = load_warning(worst, self.machine.logical_cpus);
    }

    /// One-line machine description for report headers.
    pub fn headline(&self) -> String {
        let m = &self.machine;
        format!(
            "{} ({}), {} logical CPUs ({}P+{}E), {} GB RAM, macOS {} ({}), {}{}",
            m.chip.as_deref().unwrap_or("unknown chip"),
            m.model.as_deref().unwrap_or("unknown model"),
            m.logical_cpus.map_or("?".into(), |v| v.to_string()),
            m.performance_cores.map_or("?".into(), |v| v.to_string()),
            m.efficiency_cores.map_or("?".into(), |v| v.to_string()),
            m.memory_bytes.map_or("?".into(), |v| (v >> 30).to_string()),
            self.os_version.as_deref().unwrap_or("?"),
            self.os_build.as_deref().unwrap_or("?"),
            match m.vm_guest {
                Some(true) => "VM guest",
                Some(false) => "bare metal",
                None => "bare metal / VM unknown",
            },
            if self.build_profile == "release" { "" } else { ", DEBUG BUILD (numbers not representative)" },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_and_date() {
        assert_eq!(slug(Some("Mac17,9"), Some("26.6")), "mac17-9-macos26.6");
        assert_eq!(slug(None, None), "unknown-macosunknown");
        assert_eq!(windows_slug(Some("AMD64"), Some("10.0.26100")), "amd64-windows10.0.26100");
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(1_795_910_400 + 3600), "2026-11-29");
        assert_eq!(civil_date(951_782_400), "2000-02-29");
    }

    #[test]
    fn windows_version_is_parsed() {
        let ver = "\r\nMicrosoft Windows [Version 10.0.26100.2314]\r\n";
        assert_eq!(parse_windows_ver(ver), Some(("10.0.26100".into(), Some("2314".into()))));
        assert_eq!(parse_windows_ver("Microsoft Windows [Version 10.0]"), Some(("10.0".into(), None)));
        assert_eq!(parse_windows_ver("no version here"), None);
    }

    #[test]
    fn load_warning_threshold() {
        assert!(load_warning(Some([8.0, 1.0, 1.0]), Some(15)).is_some());
        assert!(load_warning(Some([7.0, 50.0, 50.0]), Some(15)).is_none());
        assert!(load_warning(None, Some(15)).is_none());
        assert!(load_warning(Some([8.0, 0.0, 0.0]), None).is_none());
    }

    #[test]
    fn clock_is_monotonic() {
        let a = uptime_ns();
        let b = uptime_ns();
        assert!(b >= a);
        if cfg!(target_os = "macos") {
            // Uptime is at least a second on any machine that can run this test.
            assert!(a > 1_000_000_000);
            assert!(sysctl_u64("hw.logicalcpu").unwrap_or(0) >= 1);
            assert!(sysctl_string("kern.ostype").as_deref() == Some("Darwin"));
        }
    }
}
