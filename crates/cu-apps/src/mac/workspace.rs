//! NSWorkspace / NSRunningApplication / LaunchServices: apps, launching, opening.

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use block2::RcBlock;
use cu_core::{AppInfo, Error, Pid, Result};
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplicationActivationOptions, NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace,
    NSWorkspaceOpenConfiguration,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSString, NSURL};

use super::{ax, cg};
use crate::resolve::{
    best_candidate, classify_app, classify_open_target, name_score, AppCandidate, AppSpec, CandidateSource,
    OpenTarget,
};
use crate::{AppLocation, LaunchOptions, QuitOptions, WaitFor};

#[repr(C)]
#[derive(Clone, Copy)]
struct ProcessSerialNumber {
    high: u32,
    low: u32,
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    // Process Manager. Deprecated since 10.9 but still shipped and, unlike NSWorkspace, it asks
    // LaunchServices directly instead of returning a value cached until the main run loop turns.
    fn GetFrontProcess(psn: *mut ProcessSerialNumber) -> i16;
    fn GetProcessPID(psn: *const ProcessSerialNumber, pid: *mut Pid) -> i32;
    fn GetNextProcess(psn: *mut ProcessSerialNumber) -> i16;
    fn IsProcessVisible(psn: *const ProcessSerialNumber) -> u8;
}

const K_NO_PROCESS: u32 = 0;

/// The frontmost app's pid, straight from LaunchServices (~1.5 µs warm). Accurate even when no
/// one runs the main run loop.
pub fn front_pid() -> Option<Pid> {
    let mut psn = ProcessSerialNumber { high: 0, low: 0 };
    let mut pid: Pid = 0;
    // SAFETY: both out-pointers are valid for writes.
    let ok = unsafe { GetFrontProcess(&mut psn) == 0 && GetProcessPID(&psn, &mut pid) == 0 };
    (ok && pid > 0).then_some(pid)
}

/// Whether a process with this pid exists (one `kill(pid, 0)` syscall).
pub fn is_alive(pid: Pid) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 performs only the existence/permission check.
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn workspace() -> Retained<NSWorkspace> {
    NSWorkspace::sharedWorkspace()
}

/// A running app instance, plus its process serial number when it came from the Process
/// Manager (then its visibility can be read fresh).
struct Instance {
    app: Retained<NSRunningApplication>,
    psn: Option<ProcessSerialNumber>,
    /// Came from a possibly-cached snapshot: confirm the process still exists before use.
    check_alive: bool,
}

impl Instance {
    fn alive(&self) -> bool {
        !self.check_alive || is_alive(self.app.processIdentifier())
    }

    fn hidden(&self) -> bool {
        match &self.psn {
            // SAFETY: a PSN obtained from GetNextProcess; a stale one just reports "not visible".
            Some(psn) => unsafe { IsProcessVisible(psn) == 0 },
            None => self.app.isHidden(),
        }
    }
}

/// Every LaunchServices-registered process, freshly, via the Process Manager (~0.3 ms).
fn pm_processes() -> Processes {
    let mut out = Vec::with_capacity(256);
    let mut psn = ProcessSerialNumber { high: 0, low: K_NO_PROCESS };
    // SAFETY: `psn` is a valid in/out PSN starting at kNoProcess; `pid` a valid out-pointer.
    unsafe {
        while GetNextProcess(&mut psn) == 0 {
            let mut pid: Pid = 0;
            if GetProcessPID(&psn, &mut pid) == 0 && pid > 0 {
                out.push((pid, psn));
            }
        }
    }
    out
}

/// How long a Process Manager snapshot is reused (it costs ~0.5–1 ms to take). Within this window
/// apps that quit are still filtered out (by a `kill(pid, 0)` check) and a new frontmost app forces
/// a refresh, so only background launches can be up to this late.
const PM_TTL: Duration = Duration::from_millis(250);

type Processes = Vec<(Pid, ProcessSerialNumber)>;

fn pm_snapshot() -> Processes {
    static SNAP: Mutex<Option<(Instant, Processes)>> = Mutex::new(None);
    let front = front_pid();
    if let Ok(guard) = SNAP.lock() {
        if let Some((at, procs)) = guard.as_ref() {
            let knows_front = front.map_or(true, |f| procs.iter().any(|(p, _)| *p == f));
            if at.elapsed() < PM_TTL && knows_front {
                return procs.clone();
            }
        }
    }
    let procs = pm_processes();
    if let Ok(mut guard) = SNAP.lock() {
        *guard = Some((Instant::now(), procs.clone()));
    }
    procs
}

/// Running app instances, fresh.
///
/// `NSWorkspace.runningApplications` only updates when the main run loop turns, so in a process
/// that never runs it (a CLI, a plain daemon) newly launched apps would never appear. Once
/// workspace notifications are seen flowing it is trusted; until then the list is rebuilt from
/// the Process Manager, reusing `NSRunningApplication` instances where they exist
/// (`runningApplicationWithProcessIdentifier:` is itself fresh).
fn instances() -> Vec<Instance> {
    let listed = workspace().runningApplications();
    if super::watcher::Watcher::get().is_live() {
        return listed
            .iter()
            .filter(|a| !a.isTerminated())
            .map(|app| Instance { app, psn: None, check_alive: false })
            .collect();
    }
    let by_pid: HashMap<Pid, Retained<NSRunningApplication>> =
        listed.iter().map(|a| (a.processIdentifier(), a)).collect();
    pm_snapshot()
        .into_iter()
        .filter_map(|(pid, psn)| {
            let app = match by_pid.get(&pid) {
                Some(a) => a.clone(),
                None => NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?,
            };
            Some(Instance { app, psn: Some(psn), check_alive: true })
        })
        .collect()
}

fn url_path(url: Option<Retained<NSURL>>) -> Option<String> {
    url?.path().map(|p| p.to_string())
}

fn bundle_stem(path: &str) -> Option<&str> {
    let file = path.trim_end_matches('/').rsplit('/').next()?;
    Some(file.strip_suffix(".app").unwrap_or(file))
}

/// The parts of an app that never change while it runs. LaunchServices does not cache them
/// for every app (bundle-less processes re-query on each access, ~40 µs per property), so we do.
#[derive(Clone)]
struct Fixed {
    name: String,
    bundle_id: Option<String>,
    path: Option<String>,
}

type FixedKey = (Pid, usize);

fn fixed_cache() -> &'static Mutex<HashMap<FixedKey, Fixed>> {
    static CACHE: OnceLock<Mutex<HashMap<FixedKey, Fixed>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Keyed by pid *and* instance address, so a recycled pid never maps to a dead app's data.
fn fixed_key(app: &NSRunningApplication) -> FixedKey {
    (app.processIdentifier(), app as *const NSRunningApplication as usize)
}

fn fixed(app: &NSRunningApplication) -> Fixed {
    let key = fixed_key(app);
    if let Some(f) = fixed_cache().lock().ok().and_then(|c| c.get(&key).cloned()) {
        return f;
    }
    let path = url_path(app.bundleURL()).or_else(|| url_path(app.executableURL()));
    let name = app
        .localizedName()
        .map(|n| n.to_string())
        .or_else(|| path.as_deref().and_then(bundle_stem).map(str::to_owned))
        .unwrap_or_default();
    let f = Fixed { name, bundle_id: app.bundleIdentifier().map(|b| b.to_string()), path };
    if let Ok(mut c) = fixed_cache().lock() {
        c.insert(key, f.clone());
    }
    f
}

/// Build an [`AppInfo`]. `front` is the fresh frontmost pid; `active` is derived from it because
/// `NSRunningApplication.isActive` can be stale without a running main run loop.
pub fn app_info(app: &NSRunningApplication, front: Option<Pid>) -> AppInfo {
    info_with_hidden(app, front, app.isHidden())
}

fn info_with_hidden(app: &NSRunningApplication, front: Option<Pid>, hidden: bool) -> AppInfo {
    let pid = app.processIdentifier();
    let Fixed { name, bundle_id, path } = fixed(app);
    AppInfo {
        pid,
        name,
        bundle_id,
        path,
        active: match front {
            Some(f) => f == pid,
            None => app.isActive(),
        },
        hidden,
    }
}

/// Running apps. Regular (Dock) apps only unless `include_background`, which adds accessory
/// (menu-bar) and background-only apps.
pub fn running_apps(include_background: bool) -> Vec<AppInfo> {
    objc2::rc::autoreleasepool(|_| {
        let front = front_pid();
        let all = instances();
        let mut out = Vec::with_capacity(all.len());
        for inst in &all {
            let regular = inst.app.activationPolicy() == NSApplicationActivationPolicy::Regular;
            if (!include_background && !regular) || !inst.alive() {
                continue;
            }
            // A fresh visibility query is an IPC round trip; only Dock apps are commonly hidden.
            let hidden = if regular { inst.hidden() } else { inst.app.isHidden() };
            out.push(info_with_hidden(&inst.app, front, hidden));
        }
        prune_fixed(&all);
        out
    })
}

/// Drop cache entries of apps that are gone, once the cache has clearly outgrown the app list.
fn prune_fixed(all: &[Instance]) {
    let Ok(mut c) = fixed_cache().lock() else { return };
    if c.len() <= all.len() * 2 + 64 {
        return;
    }
    let live: std::collections::HashSet<FixedKey> = all.iter().map(|i| fixed_key(&i.app)).collect();
    c.retain(|k, _| live.contains(k));
}

pub fn running_app(pid: Pid) -> Result<Retained<NSRunningApplication>> {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .ok_or_else(|| Error::NotFound(format!("no running app with pid {pid}")))
}

pub fn app_info_for_pid(pid: Pid, front: Option<Pid>) -> Result<AppInfo> {
    objc2::rc::autoreleasepool(|_| running_app(pid).map(|a| app_info(&a, front)))
}

// ---------------------------------------------------------------------------------------------
// Resolution

fn home() -> Option<String> {
    std::env::var("HOME").ok().filter(|h| !h.is_empty())
}

fn app_dirs() -> Vec<(String, CandidateSource)> {
    use CandidateSource::*;
    let mut dirs: Vec<(String, CandidateSource)> = [
        "/Applications",
        "/Applications/Utilities",
        "/System/Applications",
        "/System/Applications/Utilities",
    ]
    .iter()
    .map(|d| (d.to_string(), Applications))
    .collect();
    if let Some(h) = home() {
        dirs.push((format!("{h}/Applications"), UserApplications));
    }
    for d in [
        "/System/Library/CoreServices",
        "/System/Library/CoreServices/Applications",
        "/System/Cryptexes/App/System/Applications",
    ] {
        dirs.push((d.to_string(), Other));
    }
    dirs
}

fn resolve_cache() -> &'static Mutex<HashMap<String, String>> {
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn running_match(pred: impl Fn(&NSRunningApplication) -> bool) -> Option<Retained<NSRunningApplication>> {
    instances().into_iter().filter(Instance::alive).map(|i| i.app).find(|a| pred(a))
}

fn location_from_running(app: &NSRunningApplication) -> Option<AppLocation> {
    let path = url_path(app.bundleURL())?;
    Some(AppLocation {
        name: app
            .localizedName()
            .map(|n| n.to_string())
            .unwrap_or_else(|| bundle_stem(&path).unwrap_or("").to_owned()),
        bundle_id: app.bundleIdentifier().map(|b| b.to_string()),
        pid: Some(app.processIdentifier()),
        path,
    })
}

fn location_from_path(path: String) -> AppLocation {
    let running = running_match(|a| url_path(a.bundleURL()).as_deref() == Some(path.as_str()));
    match running.as_deref().and_then(location_from_running) {
        Some(loc) => loc,
        None => AppLocation {
            name: bundle_stem(&path).unwrap_or("").to_owned(),
            bundle_id: None,
            pid: None,
            path,
        },
    }
}

fn resolve_bundle_id(id: &str) -> Option<AppLocation> {
    let ns_id = NSString::from_str(id);
    if let Some(app) = running_match(|a| fixed(a).bundle_id.as_deref() == Some(id)) {
        if let Some(loc) = location_from_running(&app) {
            return Some(loc);
        }
    }
    let path = url_path(workspace().URLForApplicationWithBundleIdentifier(&ns_id))?;
    Some(AppLocation {
        name: bundle_stem(&path).unwrap_or("").to_owned(),
        bundle_id: Some(id.to_owned()),
        pid: None,
        path,
    })
}

fn resolve_name(name: &str) -> Result<AppLocation> {
    if name.is_empty() {
        return Err(Error::InvalidArgument("empty app name".into()));
    }
    // 1. A running app with (nearly) this exact name.
    let apps: Vec<Retained<NSRunningApplication>> =
        instances().into_iter().filter(Instance::alive).map(|i| i.app).collect();
    let exact = apps.iter().find(|a| {
        a.localizedName().is_some_and(|n| name_score(name, &n.to_string()).is_some_and(|s| s >= 900))
    });
    if let Some(loc) = exact.and_then(|a| location_from_running(a)) {
        return Ok(loc);
    }
    // 2. Cached earlier resolution.
    let key = name.to_lowercase();
    if let Some(path) = resolve_cache().lock().ok().and_then(|c| c.get(&key).cloned()) {
        if Path::new(&path).exists() {
            return Ok(location_from_path(path));
        }
    }
    let found = resolve_name_uncached(name, &apps)?;
    if let Ok(mut c) = resolve_cache().lock() {
        c.insert(key, found.path.clone());
    }
    Ok(found)
}

fn resolve_name_uncached(name: &str, apps: &[Retained<NSRunningApplication>]) -> Result<AppLocation> {
    let dirs = app_dirs();
    // 3. `<dir>/<name>.app` in the standard locations.
    for (dir, _) in &dirs {
        let file = format!("{name}.app");
        if Path::new(dir).join(&file).exists() {
            // The volume is usually case-insensitive: recover the on-disk spelling.
            let actual = std::fs::read_dir(dir)
                .ok()
                .and_then(|rd| {
                    rd.flatten()
                        .filter_map(|e| e.file_name().into_string().ok())
                        .find(|f| f.eq_ignore_ascii_case(&file))
                })
                .unwrap_or(file);
            return Ok(location_from_path(format!("{dir}/{actual}")));
        }
    }
    // 4. LaunchServices' own name lookup (finds apps anywhere it has registered).
    #[allow(deprecated)]
    if let Some(p) = workspace().fullPathForApplication(&NSString::from_str(name)) {
        return Ok(location_from_path(p.to_string()));
    }
    // 5. Fuzzy match over running and installed apps.
    let mut candidates: Vec<AppCandidate> = apps
        .iter()
        .filter(|a| !a.isTerminated())
        .filter_map(|a| {
            Some(AppCandidate {
                name: a.localizedName()?.to_string(),
                path: url_path(a.bundleURL())?,
                source: CandidateSource::Running,
            })
        })
        .collect();
    for (dir, source) in &dirs {
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        for entry in rd.flatten() {
            let file = entry.file_name();
            let Some(stem) = file.to_str().and_then(|f| f.strip_suffix(".app")) else { continue };
            candidates.push(AppCandidate {
                name: stem.to_owned(),
                path: format!("{dir}/{stem}.app"),
                source: *source,
            });
        }
    }
    best_candidate(name, &candidates)
        .map(|c| location_from_path(c.path.clone()))
        .ok_or_else(|| Error::NotFound(format!("no application matching {name:?}")))
}

/// Resolve a bundle id, app name or bundle path to an installed (or running) app.
pub fn resolve(spec: &str) -> Result<AppLocation> {
    objc2::rc::autoreleasepool(|_| match classify_app(spec) {
        AppSpec::Path(p) => {
            let p = crate::resolve::expand_tilde(p, home().as_deref()).into_owned();
            if Path::new(&p).exists() {
                Ok(location_from_path(p.trim_end_matches('/').to_owned()))
            } else {
                Err(Error::NotFound(format!("no application at {p}")))
            }
        }
        AppSpec::BundleId(id) => match resolve_bundle_id(id) {
            Some(loc) => Ok(loc),
            None => resolve_name(id),
        },
        AppSpec::Name(n) => resolve_name(n),
    })
}

// ---------------------------------------------------------------------------------------------
// Launch / activate / hide / quit

type Completion = std::result::Result<Option<Pid>, Error>;

fn completion_block(
    tx: mpsc::SyncSender<Completion>,
) -> RcBlock<dyn Fn(*mut NSRunningApplication, *mut NSError)> {
    RcBlock::new(move |app: *mut NSRunningApplication, err: *mut NSError| {
        // SAFETY: AppKit passes either NULL or valid objects that live for the call.
        let result = match unsafe { (app.as_ref(), err.as_ref()) } {
            (Some(app), _) => Ok(Some(app.processIdentifier())),
            (None, Some(err)) => {
                Err(Error::platform(err.code() as i64, err.localizedDescription().to_string()))
            }
            (None, None) => Ok(None),
        };
        let _ = tx.try_send(result);
    })
}

fn configuration(opts: &LaunchOptions) -> Retained<NSWorkspaceOpenConfiguration> {
    let config = NSWorkspaceOpenConfiguration::configuration();
    config.setActivates(opts.activate);
    config.setHides(opts.hide);
    config.setCreatesNewApplicationInstance(opts.new_instance);
    config.setAddsToRecentItems(false);
    config.setPromptsUserIfNeeded(false);
    if !opts.args.is_empty() {
        let args: Vec<Retained<NSString>> = opts.args.iter().map(|a| NSString::from_str(a)).collect();
        config.setArguments(&NSArray::from_retained_slice(&args));
    }
    if !opts.env.is_empty() {
        let keys: Vec<Retained<NSString>> = opts.env.iter().map(|(k, _)| NSString::from_str(k)).collect();
        let vals: Vec<Retained<NSString>> = opts.env.iter().map(|(_, v)| NSString::from_str(v)).collect();
        let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
        let val_refs: Vec<&NSString> = vals.iter().map(|v| &**v).collect();
        config.setEnvironment(&NSDictionary::from_slices(&key_refs, &val_refs));
    }
    config
}

fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn is_ready(pid: Pid, wait: WaitFor) -> bool {
    match wait {
        WaitFor::Launched => true,
        WaitFor::FinishedLaunching => {
            NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
                .is_some_and(|a| a.isFinishedLaunching())
                || cg::pid_has_window(pid)
        }
        WaitFor::Window => cg::pid_has_window(pid),
    }
}

/// Poll until `pid` satisfies `wait`, with a short, growing interval.
fn wait_ready(pid: Pid, wait: WaitFor, deadline: Instant) -> Result<Pid> {
    let mut interval = Duration::from_millis(2);
    loop {
        if objc2::rc::autoreleasepool(|_| is_ready(pid, wait)) {
            return Ok(pid);
        }
        if !is_alive(pid) {
            return Err(Error::other(format!("app (pid {pid}) exited while launching")));
        }
        let left = remaining(deadline);
        if left.is_zero() {
            return Err(Error::Timeout(
                Duration::ZERO,
                format!("app launched (pid {pid}) but did not reach {wait:?} in time"),
            ));
        }
        std::thread::sleep(interval.min(left));
        interval = (interval * 2).min(Duration::from_millis(25));
    }
}

pub fn launch(spec: &str, opts: &LaunchOptions) -> Result<Pid> {
    let started = Instant::now();
    let deadline = started + opts.timeout;
    let loc = resolve(spec)?;
    if let (Some(pid), false) = (loc.pid, opts.new_instance) {
        if opts.hide {
            hide(pid)?;
        } else if opts.activate {
            activate(pid)?;
        }
        return wait_ready(pid, opts.wait, deadline).map_err(|e| with_elapsed(e, started));
    }
    let (tx, rx) = mpsc::sync_channel::<Completion>(1);
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&loc.path));
        let block = completion_block(tx);
        workspace().openApplicationAtURL_configuration_completionHandler(
            &url,
            &configuration(opts),
            Some(&block),
        );
    });
    let pid = match rx.recv_timeout(remaining(deadline)) {
        Ok(Ok(Some(pid))) => pid,
        Ok(Ok(None)) => {
            return Err(Error::other(format!("LaunchServices did not report a process for {}", loc.path)))
        }
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(Error::Timeout(opts.timeout, format!("launching {}", loc.path))),
    };
    wait_ready(pid, opts.wait, deadline).map_err(|e| with_elapsed(e, started))
}

fn with_elapsed(e: Error, started: Instant) -> Error {
    match e {
        Error::Timeout(_, msg) => Error::Timeout(started.elapsed(), msg),
        other => other,
    }
}

/// Bring an app to the front. Uses `NSRunningApplication.activate` and, when this process is
/// trusted for Accessibility, also sets `AXFrontmost` — macOS 14+ may refuse plain activation
/// requests from background processes.
pub fn activate(pid: Pid) -> Result<()> {
    let requested = objc2::rc::autoreleasepool(|_| {
        running_app(pid).map(|a| a.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows))
    })?;
    if crate::permissions::check(cu_core::Permission::Accessibility).is_granted() {
        match ax::set_frontmost(pid) {
            Ok(()) => return Ok(()),
            Err(e) if !requested => return Err(e),
            Err(_) => {}
        }
    }
    if requested {
        Ok(())
    } else {
        Err(Error::other(format!("the system refused to activate pid {pid}")))
    }
}

pub fn hide(pid: Pid) -> Result<()> {
    objc2::rc::autoreleasepool(|_| {
        if running_app(pid)?.hide() {
            Ok(())
        } else {
            Err(Error::other(format!("could not hide pid {pid}")))
        }
    })
}

pub fn unhide(pid: Pid) -> Result<()> {
    objc2::rc::autoreleasepool(|_| {
        if running_app(pid)?.unhide() {
            Ok(())
        } else {
            Err(Error::other(format!("could not unhide pid {pid}")))
        }
    })
}

fn wait_exit(pid: Pid, deadline: Instant) -> bool {
    let mut interval = Duration::from_millis(2);
    loop {
        if !is_alive(pid) {
            return true;
        }
        let left = remaining(deadline);
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(interval.min(left));
        interval = (interval * 2).min(Duration::from_millis(25));
    }
}

pub fn quit(pid: Pid, opts: &QuitOptions) -> Result<()> {
    let app = objc2::rc::autoreleasepool(|_| running_app(pid))?;
    let sent = app.terminate();
    if !sent && !is_alive(pid) {
        return Ok(());
    }
    if sent && wait_exit(pid, Instant::now() + opts.timeout) {
        return Ok(());
    }
    if opts.force {
        app.forceTerminate();
        if wait_exit(pid, Instant::now() + Duration::from_secs(2)) {
            return Ok(());
        }
        return Err(Error::Timeout(opts.timeout, format!("pid {pid} survived force-quit")));
    }
    if sent {
        Err(Error::Timeout(opts.timeout, format!("pid {pid} did not quit (it may be showing a dialog)")))
    } else {
        Err(Error::other(format!("pid {pid} refused to terminate")))
    }
}

// ---------------------------------------------------------------------------------------------
// Open

fn target_url(target: &str) -> Result<Retained<NSURL>> {
    match classify_open_target(target, home().as_deref()) {
        OpenTarget::Url(u) => NSURL::URLWithString(&NSString::from_str(u))
            .ok_or_else(|| Error::InvalidArgument(format!("malformed URL {u:?}"))),
        OpenTarget::Path(p) => {
            let path = Path::new(p.as_ref());
            let abs =
                if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir()?.join(path) };
            if !abs.exists() {
                return Err(Error::NotFound(format!("no such file: {}", abs.display())));
            }
            Ok(NSURL::fileURLWithPath(&NSString::from_str(&abs.to_string_lossy())))
        }
    }
}

/// Open a URL string with its default handler.
pub fn open_url_default(url: &str) -> Result<()> {
    open(url, None, Duration::from_secs(10))
}

/// Open a URL or file with its default app, or with `app` (bundle id, name or path).
pub fn open(target: &str, app: Option<&str>, timeout: Duration) -> Result<()> {
    let app_loc = app.map(resolve).transpose()?;
    let (tx, rx) = mpsc::sync_channel::<Completion>(1);
    objc2::rc::autoreleasepool(|_| -> Result<()> {
        let url = target_url(target)?;
        let ws = workspace();
        let config = NSWorkspaceOpenConfiguration::configuration();
        config.setAddsToRecentItems(false);
        let block = completion_block(tx);
        match &app_loc {
            None => ws.openURL_configuration_completionHandler(&url, &config, Some(&block)),
            Some(loc) => {
                let app_url = NSURL::fileURLWithPath(&NSString::from_str(&loc.path));
                let urls = NSArray::from_retained_slice(&[url]);
                ws.openURLs_withApplicationAtURL_configuration_completionHandler(
                    &urls,
                    &app_url,
                    &config,
                    Some(&block),
                );
            }
        }
        Ok(())
    })?;
    match rx.recv_timeout(timeout) {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(Error::Timeout(timeout, format!("opening {target}"))),
    }
}
