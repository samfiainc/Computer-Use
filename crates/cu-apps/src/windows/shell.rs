//! Resolving, launching and opening.
//!
//! An app reference is resolved, in order, against: running apps (name, executable stem,
//! AppUserModelID), the Start menu's app list (`shell:AppsFolder`, which covers Start-menu
//! shortcuts and packaged apps, enumerated once and cached), the `App Paths` registry key,
//! `PATH`, and finally a fuzzy match over running and Start-menu apps.
//!
//! Launching: an `.exe` starts with `CreateProcessW` (arguments, environment, show state; an
//! app that requires elevation fails with `PermissionDenied` instead of raising a UAC prompt);
//! a packaged app through `IApplicationActivationManager` (which returns its pid); anything
//! else (`.lnk`, `shell:AppsFolder\…` ids of unpackaged apps) through `ShellExecuteExW`. If the
//! started process hands off to another one and exits (single-instance apps, the Windows 11
//! `notepad.exe` stub), the app's first new window identifies the real pid.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cu_core::{AppInfo, Error, Pid, Result};
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::EnhancedStorage::PKEY_Link_TargetParsingPath;
use windows::Win32::Storage::FileSystem::SearchPathW;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_LOCAL_SERVER};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetProcessId, WaitForInputIdle, WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT,
    PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
};
use windows::Win32::UI::Shell::{
    ApplicationActivationManager, BHID_EnumItems, FOLDERID_AppsFolder, IApplicationActivationManager,
    IEnumShellItems, IShellItem, IShellItem2, IShellItemArray, SHCreateItemFromParsingName,
    SHCreateShellItemArrayFromShellItem, SHGetKnownFolderItem, SHGetKnownFolderPath, ShellExecuteExW,
    AO_NONE, KF_FLAG_DEFAULT, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ASFW_ANY, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
};

use super::{com_error, ensure_com, from_wide, on_sta_thread, procs, wide, wins, OwnedHandle};
use crate::resolve::{
    best_candidate, classify_open_target, expand_tilde, AppCandidate, CandidateSource, OpenTarget,
};
use crate::winlogic::{self, WinAppSpec};
use crate::{AppLocation, LaunchOptions, WaitFor};

const APPS_FOLDER: &str = "shell:AppsFolder\\";

fn home() -> Option<String> {
    std::env::var("USERPROFILE").ok()
}

fn env_lookup(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Take ownership of a `CoTaskMemAlloc`ed wide string.
fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: the shell returned a NUL-terminated string allocated with CoTaskMemAlloc, which
    // we free exactly once after copying it.
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    // SAFETY: valid shell item; the result is freed by `take_pwstr`.
    unsafe { item.GetDisplayName(kind) }.ok().map(take_pwstr).filter(|s| !s.is_empty())
}

/// The display name of the Start-menu entry for an AppUserModelID (`Calculator` for
/// `Microsoft.WindowsCalculator_8wekyb3d8bbwe!App`), cached, `None` if there is no such entry.
pub fn aumid_display_name(aumid: &str) -> Option<String> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(v) = cache.lock().ok().and_then(|c| c.get(aumid).cloned()) {
        return v;
    }
    ensure_com();
    let path = wide(&format!("{APPS_FOLDER}{aumid}"));
    // SAFETY: COM is initialised on this thread; NUL-terminated path.
    let item: Option<IShellItem> = unsafe { SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None) }.ok();
    let name = item.as_ref().and_then(|i| display_name(i, SIGDN_NORMALDISPLAY));
    if let Ok(mut c) = cache.lock() {
        if c.len() > 512 {
            c.clear();
        }
        c.insert(aumid.to_owned(), name.clone());
    }
    name
}

/// One entry of the Start menu's app list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartApp {
    /// Display name.
    pub name: String,
    /// Parsing name inside `shell:AppsFolder`: an AppUserModelID, or a known-folder-relative
    /// path (`{GUID}\notepad.exe`) for unregistered desktop apps.
    pub id: String,
    /// The executable or document it launches, when the shell says (`System.Link.TargetParsingPath`)
    /// or the id is a path.
    pub target: Option<String>,
}

fn known_folder_path(guid: &str) -> Option<String> {
    let g = windows::core::GUID::try_from(guid.trim_matches(['{', '}'])).ok()?;
    // SAFETY: valid GUID pointer; the result is freed by `take_pwstr`.
    let p = unsafe { SHGetKnownFolderPath(&g, KF_FLAG_DEFAULT, None) }.ok()?;
    Some(take_pwstr(p))
}

/// Turn an AppsFolder parsing name that is a path (`{GUID}\rel\app.exe` or `C:\…`) into a path.
fn id_as_path(id: &str) -> Option<String> {
    if id.starts_with('{') {
        let (guid, rest) = id.split_once("}\\")?;
        let base = known_folder_path(&format!("{guid}}}"))?;
        return Some(format!("{}\\{}", base.trim_end_matches('\\'), rest));
    }
    let b = id.as_bytes();
    (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':').then(|| id.to_owned())
}

fn enumerate_apps_folder() -> Vec<StartApp> {
    let mut out = Vec::new();
    // SAFETY: called on an STA thread with COM initialised; every interface is released on
    // drop and every returned string freed by `take_pwstr`.
    unsafe {
        let Ok(folder) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)
        else {
            return out;
        };
        let Ok(items) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else { return out };
        loop {
            let mut batch: [Option<IShellItem>; 32] = Default::default();
            let mut fetched = 0u32;
            if items.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            for item in batch.iter().take(fetched as usize).flatten() {
                let (Some(name), Some(id)) = (
                    display_name(item, SIGDN_NORMALDISPLAY),
                    display_name(item, SIGDN_PARENTRELATIVEPARSING),
                ) else {
                    continue;
                };
                let target = item
                    .cast::<IShellItem2>()
                    .ok()
                    .and_then(|i2| i2.GetString(&PKEY_Link_TargetParsingPath).ok())
                    .map(take_pwstr)
                    .filter(|s| !s.is_empty())
                    .or_else(|| id_as_path(&id));
                out.push(StartApp { name, id, target });
            }
            if (fetched as usize) < batch.len() {
                break;
            }
        }
    }
    out
}

/// How long the Start-menu app list is reused (enumerating it costs tens to hundreds of ms).
const INDEX_TTL: Duration = Duration::from_secs(60);

/// The Start menu's app list (`shell:AppsFolder`), cached for a minute.
pub fn start_apps() -> Arc<Vec<StartApp>> {
    static CACHE: Mutex<Option<(Instant, Arc<Vec<StartApp>>)>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, list)) = guard.as_ref() {
        if at.elapsed() < INDEX_TTL {
            return list.clone();
        }
    }
    let list = Arc::new(on_sta_thread(enumerate_apps_folder).unwrap_or_default());
    *guard = Some((Instant::now(), list.clone()));
    list
}

fn reg_string(root: HKEY, subkey: &str) -> Option<String> {
    let key = wide(subkey);
    let mut buf = vec![0u16; 1024];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: `buf` holds `bytes` bytes; REG_EXPAND_SZ values are expanded by the API.
    let r = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    (r.0 == 0).then(|| from_wide(&buf)).filter(|s| !s.is_empty())
}

/// `HKCU`/`HKLM\Software\Microsoft\Windows\CurrentVersion\App Paths\<exe>`.
fn app_paths(exe: &str) -> Option<String> {
    let sub = format!("Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{exe}");
    let p = reg_string(HKEY_CURRENT_USER, &sub).or_else(|| reg_string(HKEY_LOCAL_MACHINE, &sub))?;
    let p = winlogic::expand_env(p.trim_matches('"'), env_lookup);
    Path::new(&p).exists().then_some(p)
}

fn search_path(exe: &str) -> Option<String> {
    let name = wide(exe);
    let ext = wide(".exe");
    let mut buf = vec![0u16; 1024];
    // SAFETY: NUL-terminated inputs; `buf` length is passed via the slice.
    let n = unsafe {
        SearchPathW(PCWSTR::null(), PCWSTR(name.as_ptr()), PCWSTR(ext.as_ptr()), Some(&mut buf), None)
    };
    (n > 0 && (n as usize) < buf.len()).then(|| from_wide(&buf))
}

fn same_path(a: &str, b: &str) -> bool {
    a.replace('/', "\\").eq_ignore_ascii_case(&b.replace('/', "\\"))
}

fn location_from_running(app: &AppInfo) -> AppLocation {
    let path = match &app.bundle_id {
        Some(b) if winlogic::is_packaged_aumid(b) => format!("{APPS_FOLDER}{b}"),
        _ => app.path.clone().unwrap_or_default(),
    };
    AppLocation { name: app.name.clone(), path, bundle_id: app.bundle_id.clone(), pid: Some(app.pid) }
}

fn running_pid(running: &[AppInfo], path: Option<&str>, bundle: Option<&str>) -> Option<Pid> {
    running
        .iter()
        .find(|a| {
            bundle.is_some_and(|b| a.bundle_id.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(b)))
                || path.is_some_and(|p| a.path.as_deref().is_some_and(|x| same_path(x, p)))
        })
        .map(|a| a.pid)
}

fn location_from_path(path: String, running: &[AppInfo]) -> AppLocation {
    let is_exe = path.to_ascii_lowercase().ends_with(".exe");
    let name = if is_exe { procs::exe_display_name(&path) } else { winlogic::exe_stem(&path).to_owned() };
    let pid = running_pid(running, Some(&path), None);
    AppLocation { name, bundle_id: is_exe.then(|| path.clone()), path, pid }
}

fn location_from_start(app: &StartApp, running: &[AppInfo]) -> AppLocation {
    let packaged = winlogic::is_packaged_aumid(&app.id);
    let id_is_path = id_as_path(&app.id).is_some();
    let target_exe =
        app.target.as_deref().filter(|t| t.to_ascii_lowercase().ends_with(".exe") && Path::new(t).exists());
    let path = match target_exe {
        Some(t) if !packaged => t.to_owned(),
        _ => format!("{APPS_FOLDER}{}", app.id),
    };
    let bundle_id = if id_is_path { target_exe.map(str::to_owned) } else { Some(app.id.clone()) };
    let pid = running_pid(running, target_exe, bundle_id.as_deref());
    AppLocation { name: app.name.clone(), path, bundle_id, pid }
}

/// Resolve an app reference (name, executable name, path, AppUserModelID or
/// `shell:AppsFolder\…`) without launching anything.
pub fn resolve(spec: &str) -> Result<AppLocation> {
    let running = super::control::running_apps(false).unwrap_or_default();
    match winlogic::classify_win_app(spec) {
        WinAppSpec::Path(p) => {
            let p = winlogic::expand_env(&expand_tilde(p, home().as_deref()), env_lookup);
            let path = Path::new(&p);
            let abs =
                if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir()?.join(path) };
            if !abs.exists() {
                return Err(Error::NotFound(format!("no such file: {}", abs.display())));
            }
            Ok(location_from_path(abs.to_string_lossy().into_owned(), &running))
        }
        WinAppSpec::Aumid(id) => {
            if let Some(app) = start_apps().iter().find(|a| a.id.eq_ignore_ascii_case(id)) {
                return Ok(location_from_start(app, &running));
            }
            let name =
                aumid_display_name(id).ok_or_else(|| Error::NotFound(format!("no app with id {id}")))?;
            Ok(AppLocation {
                name,
                path: format!("{APPS_FOLDER}{id}"),
                bundle_id: Some(id.to_owned()),
                pid: running_pid(&running, None, Some(id)),
            })
        }
        WinAppSpec::Name(name) => resolve_name(name, &running),
    }
}

fn resolve_name(query: &str, running: &[AppInfo]) -> Result<AppLocation> {
    if query.is_empty() {
        return Err(Error::InvalidArgument("empty app name".into()));
    }
    let stem = winlogic::strip_exe(query);
    let exact = |a: &AppInfo| {
        a.name.eq_ignore_ascii_case(query)
            || a.bundle_id.as_deref().is_some_and(|b| b.eq_ignore_ascii_case(query))
            || a.path.as_deref().is_some_and(|p| winlogic::exe_stem(p).eq_ignore_ascii_case(stem))
    };
    if let Some(app) = running.iter().find(|a| exact(a)) {
        return Ok(location_from_running(app));
    }
    let index = start_apps();
    let by_id = index.iter().find(|a| a.id.eq_ignore_ascii_case(query));
    let by_name =
        || index.iter().find(|a| a.name.eq_ignore_ascii_case(query) || a.name.eq_ignore_ascii_case(stem));
    if let Some(app) = by_id.or_else(by_name) {
        return Ok(location_from_start(app, running));
    }
    let exe = format!("{stem}.exe");
    if let Some(p) = app_paths(&exe).or_else(|| search_path(&exe)) {
        return Ok(location_from_path(p, running));
    }
    // Fuzzy: running apps first, then Start-menu entries.
    let mut candidates: Vec<AppCandidate> = running
        .iter()
        .map(|a| AppCandidate {
            name: a.name.clone(),
            path: format!("pid:{}", a.pid),
            source: CandidateSource::Running,
        })
        .collect();
    candidates.extend(index.iter().enumerate().map(|(i, a)| AppCandidate {
        name: a.name.clone(),
        path: format!("start:{i}"),
        source: CandidateSource::Applications,
    }));
    let best = best_candidate(query, &candidates)
        .ok_or_else(|| Error::NotFound(format!("no app matches {query:?}")))?;
    if let Some(pid) = best.path.strip_prefix("pid:").and_then(|p| p.parse::<Pid>().ok()) {
        if let Some(app) = running.iter().find(|a| a.pid == pid) {
            return Ok(location_from_running(app));
        }
    }
    let i: usize = best.path.strip_prefix("start:").and_then(|p| p.parse().ok()).unwrap_or(usize::MAX);
    index
        .get(i)
        .map(|a| location_from_start(a, running))
        .ok_or_else(|| Error::NotFound(format!("no app matches {query:?}")))
}

// ---- launching -----------------------------------------------------------------------------

/// What started: a process handle when the launcher gave one, and the pid when known.
struct Started {
    pid: Option<Pid>,
    handle: Option<OwnedHandle>,
}

fn show_cmd(opts: &LaunchOptions) -> i32 {
    if opts.hide {
        SW_SHOWMINNOACTIVE.0
    } else if opts.activate {
        SW_SHOWNORMAL.0
    } else {
        SW_SHOWNOACTIVATE.0
    }
}

fn environment_block(extra: &[(String, String)]) -> Vec<u16> {
    let mut vars: Vec<(String, String)> = std::env::vars().collect();
    for (k, v) in extra {
        vars.retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
        vars.push((k.clone(), v.clone()));
    }
    vars.sort_by_key(|(k, _)| k.to_ascii_uppercase());
    let mut block: Vec<u16> = Vec::new();
    for (k, v) in vars {
        block.extend(format!("{k}={v}").encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

fn create_process(exe: &str, opts: &LaunchOptions) -> Result<Started> {
    let mut args = vec![exe.to_owned()];
    args.extend(opts.args.iter().cloned());
    let mut cmdline = wide(&winlogic::quote_args(&args));
    let app = wide(exe);
    let dir = Path::new(exe).parent().map(|d| wide(&d.to_string_lossy()));
    let env = (!opts.env.is_empty()).then(|| environment_block(&opts.env));
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: show_cmd(opts) as u16,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: all strings are NUL-terminated and outlive the call; `cmdline` is mutable as the
    // API requires; the returned handles are owned below.
    unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(cmdline.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            env.as_ref().map(|e| e.as_ptr().cast()),
            dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            &si,
            &mut pi,
        )
    }
    .map_err(|e| {
        if e.code().0 as u32 == 0x8007_02E4 {
            // ERROR_ELEVATION_REQUIRED: never raise a UAC prompt on the user's behalf.
            Error::PermissionDenied(cu_core::Permission::Accessibility)
        } else {
            com_error(&e, &format!("starting {exe}"))
        }
    })?;
    drop(OwnedHandle(pi.hThread));
    Ok(Started { pid: Some(pi.dwProcessId as Pid), handle: Some(OwnedHandle(pi.hProcess)) })
}

fn shell_execute(file: &str, params: Option<&str>, show: i32) -> Result<Started> {
    let file_w = wide(file);
    let params_w = params.map(wide);
    let file_s = file.to_owned();
    // The struct holds raw pointers, so run the call on the STA worker with owned copies.
    let (pid, handle) = on_sta_thread(move || -> Result<(Option<Pid>, Option<isize>)> {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
            lpFile: PCWSTR(file_w.as_ptr()),
            lpParameters: params_w.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
            nShow: show,
            ..Default::default()
        };
        // SAFETY: the strings live until the end of this closure.
        unsafe { ShellExecuteExW(&mut info) }.map_err(|e| com_error(&e, &format!("opening {file_s}")))?;
        if info.hProcess.is_invalid() || info.hProcess.0.is_null() {
            return Ok((None, None));
        }
        // SAFETY: valid process handle.
        let pid = unsafe { GetProcessId(info.hProcess) } as Pid;
        Ok((Some(pid).filter(|&p| p > 0), Some(info.hProcess.0 as isize)))
    })??;
    Ok(Started { pid, handle: handle.map(|h| OwnedHandle(HANDLE(h as *mut _))) })
}

fn activate_packaged(aumid: &str, args: &[String]) -> Result<Started> {
    let id = wide(aumid);
    let args = (!args.is_empty()).then(|| wide(&winlogic::quote_args(args)));
    let aumid_s = aumid.to_owned();
    let pid = on_sta_thread(move || -> Result<u32> {
        // SAFETY: COM is initialised on this STA worker; strings outlive the call.
        unsafe {
            let mgr: IApplicationActivationManager =
                CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)
                    .map_err(|e| com_error(&e, "creating the app activation manager"))?;
            mgr.ActivateApplication(
                PCWSTR(id.as_ptr()),
                args.as_ref().map_or(PCWSTR::null(), |a| PCWSTR(a.as_ptr())),
                AO_NONE,
            )
            .map_err(|e| com_error(&e, &format!("activating {aumid_s}")))
        }
    })??;
    Ok(Started { pid: Some(pid as Pid), handle: procs::open(pid as Pid, super::control::WAIT_ACCESS) })
}

fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn exited(h: &OwnedHandle) -> bool {
    // SAFETY: valid process handle with SYNCHRONIZE access.
    (unsafe { WaitForSingleObject(h.0, 0) }) == WAIT_OBJECT_0
}

/// A new app window (not in `before`) that belongs to the launched app, by identity.
fn handoff_window(before: &HashSet<isize>, loc: &AppLocation) -> Option<Pid> {
    let stem = winlogic::exe_stem(&loc.path).to_ascii_lowercase();
    wins::snapshot(true)
        .into_iter()
        .filter(|e| e.app_window && !before.contains(&(e.hwnd().0 as isize)))
        .find(|e| {
            let d = &e.details;
            d.info.app_name.eq_ignore_ascii_case(&loc.name)
                || (d.bundle_id.is_some() && d.bundle_id == loc.bundle_id)
                || d.bundle_id.as_deref().is_some_and(|b| winlogic::exe_stem(b).eq_ignore_ascii_case(&stem))
        })
        .map(|e| e.pid())
}

/// Grace period after `WaitForInputIdle` for a first window under [`WaitFor::FinishedLaunching`].
const WINDOW_GRACE: Duration = Duration::from_secs(5);

fn wait_ready(
    started: Started,
    loc: &AppLocation,
    wait: WaitFor,
    deadline: Instant,
    before: &HashSet<isize>,
) -> Result<Pid> {
    let pid = started.pid;
    if wait == WaitFor::Launched {
        if let Some(p) = pid {
            return Ok(p);
        }
    }
    let mut idle_at: Option<Instant> = None;
    if let (WaitFor::FinishedLaunching, Some(h)) = (wait, &started.handle) {
        let ms = remaining(deadline).as_millis().min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: valid process handle. Returns at once (WAIT_FAILED) for console processes.
        let r = unsafe { WaitForInputIdle(h.0, ms) };
        if r == u32::MAX && !exited(h) {
            if let Some(p) = pid {
                return Ok(p); // a console process: no message queue, nothing more to wait for
            }
        }
        idle_at = Some(Instant::now());
    }
    let mut interval = Duration::from_millis(2);
    let mut handed_off = started.handle.is_none() || pid.is_none();
    loop {
        if let Some(p) = pid {
            if super::wins::pid_has_window(p) {
                return Ok(p);
            }
        }
        if !handed_off && started.handle.as_ref().is_some_and(exited) {
            handed_off = true;
        }
        if handed_off {
            if let Some(p) = handoff_window(before, loc) {
                return Ok(p);
            }
        }
        if wait == WaitFor::FinishedLaunching && !handed_off {
            if let (Some(p), Some(at)) = (pid, idle_at) {
                if at.elapsed() >= WINDOW_GRACE {
                    return Ok(p); // idle and windowless (tray or background app)
                }
            }
        }
        let left = remaining(deadline);
        if left.is_zero() {
            return Err(match pid {
                Some(p) if !handed_off => Error::Timeout(
                    Duration::ZERO,
                    format!("app launched (pid {p}) but did not reach {wait:?} in time"),
                ),
                _ => Error::Timeout(
                    Duration::ZERO,
                    format!("{} started but no window of it appeared", loc.name),
                ),
            });
        }
        std::thread::sleep(interval.min(left));
        interval = (interval * 2).min(Duration::from_millis(25));
    }
}

fn with_elapsed(e: Error, started: Instant) -> Error {
    match e {
        Error::Timeout(_, msg) => Error::Timeout(started.elapsed(), msg),
        other => other,
    }
}

/// Launch (or activate a running instance of) an app and wait until it is ready.
pub fn launch(spec: &str, opts: &LaunchOptions) -> Result<Pid> {
    let t0 = Instant::now();
    let deadline = t0 + opts.timeout;
    let loc = resolve(spec)?;
    if let (Some(pid), false) = (loc.pid, opts.new_instance) {
        if opts.hide {
            super::control::hide(pid)?;
        } else if opts.activate {
            super::control::activate(pid)?;
        }
        return Ok(pid);
    }
    // SAFETY: plain call; lets whatever we start take the foreground if we may.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    let before: HashSet<isize> = wins::snapshot(true).iter().map(|e| e.hwnd().0 as isize).collect();
    let packaged = loc.bundle_id.as_deref().filter(|b| winlogic::is_packaged_aumid(b));
    let started = if let Some(aumid) = packaged {
        activate_packaged(aumid, &opts.args)?
    } else if loc.path.to_ascii_lowercase().ends_with(".exe") {
        create_process(&loc.path, opts)?
    } else {
        let params = (!opts.args.is_empty()).then(|| winlogic::quote_args(&opts.args));
        shell_execute(&loc.path, params.as_deref(), show_cmd(opts))?
    };
    let pid = wait_ready(started, &loc, opts.wait, deadline, &before).map_err(|e| with_elapsed(e, t0))?;
    if opts.hide {
        let _ = super::control::hide(pid);
    } else if opts.activate {
        let _ = super::control::activate(pid);
    }
    Ok(pid)
}

// ---- opening -------------------------------------------------------------------------------

fn shell_item_array(target: &str) -> Result<IShellItemArray> {
    let t = wide(target);
    // SAFETY: COM initialised by the caller's STA worker; NUL-terminated path.
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(t.as_ptr()), None)
            .map_err(|e| com_error(&e, &format!("resolving {target}")))?;
        SHCreateShellItemArrayFromShellItem(&item).map_err(|e| com_error(&e, &format!("resolving {target}")))
    }
}

/// Open a URL or file with its default handler, or with `app`.
pub fn open(target: &str, app: Option<&str>) -> Result<()> {
    let app_loc = app.map(resolve).transpose()?;
    let (resolved, is_url) = match classify_open_target(target, home().as_deref()) {
        OpenTarget::Url(u) => (u.to_owned(), true),
        OpenTarget::Path(p) => {
            let p = winlogic::expand_env(&p, env_lookup);
            let path = Path::new(&p);
            let abs =
                if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir()?.join(path) };
            if !abs.exists() {
                return Err(Error::NotFound(format!("no such file: {}", abs.display())));
            }
            (abs.to_string_lossy().into_owned(), false)
        }
    };
    let Some(loc) = app_loc else {
        return shell_execute(&resolved, None, SW_SHOWNORMAL.0).map(drop);
    };
    match loc.bundle_id.as_deref().filter(|b| winlogic::is_packaged_aumid(b)) {
        Some(aumid) => {
            let aumid = wide(aumid);
            on_sta_thread(move || -> Result<()> {
                let items = shell_item_array(&resolved)?;
                // SAFETY: COM initialised on this STA worker; strings outlive the call.
                unsafe {
                    let mgr: IApplicationActivationManager =
                        CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)
                            .map_err(|e| com_error(&e, "creating the app activation manager"))?;
                    let r = if is_url {
                        mgr.ActivateForProtocol(PCWSTR(aumid.as_ptr()), &items)
                    } else {
                        mgr.ActivateForFile(PCWSTR(aumid.as_ptr()), &items, PCWSTR::null())
                    };
                    r.map(drop).map_err(|e| com_error(&e, &format!("opening {resolved}")))
                }
            })?
        }
        None => {
            let quoted = winlogic::quote_args(std::slice::from_ref(&resolved));
            shell_execute(&loc.path, Some(&quoted), SW_SHOWNORMAL.0).map(drop)
        }
    }
}
