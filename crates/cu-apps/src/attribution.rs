//! Which binary macOS privacy (TCC) permissions are attributed to.
//!
//! TCC does not check the process asking; it checks that process's **responsible process**:
//! the app that launched it (Terminal, iTerm2, VS Code, an agent host app), or the binary
//! itself when it was started by launchd. That is why "I granted Screen Recording to my
//! binary but it still fails" is the most common setup problem: the grant has to go to the
//! terminal or IDE, and that app has to be restarted.
//!
//! The responsible pid comes from `responsibility_get_pid_responsible_for_pid`, a **private**
//! libsystem function (resolved at run time). When it is missing, the parent chain is walked
//! and the nearest ancestor inside an `.app` bundle is assumed responsible — a heuristic that
//! matches the common cases (terminals, IDEs, launchd agents) but not every one.

use cu_core::{Permission, Pid};
use serde::{Deserialize, Serialize};

/// One process in the attribution report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub pid: Pid,
    /// Short process name (`proc_bsdinfo`).
    pub name: String,
    /// Executable path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    /// The innermost `.app` bundle containing the executable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
}

impl ProcessIdentity {
    /// The name System Settings most likely lists: the bundle's file name without `.app`,
    /// else the executable's file name.
    pub fn display_name(&self) -> &str {
        if let Some(stem) = self.bundle_path.as_deref().and_then(bundle_stem) {
            return stem;
        }
        self.executable.as_deref().and_then(|p| p.rsplit('/').next()).unwrap_or(&self.name)
    }
}

/// What kind of host the responsible process is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostKind {
    /// This process is itself an app bundle and responsible for itself.
    AppBundle,
    /// A terminal emulator (Terminal, iTerm2, Ghostty, WezTerm, kitty, Alacritty, Warp, ...).
    Terminal,
    /// An IDE or editor (VS Code, Cursor, Windsurf, Zed, Xcode, JetBrains IDEs, ...).
    Ide,
    /// Some other app launched this process (an agent host, a launcher, ...).
    App,
    /// Started by launchd (LaunchAgent/LaunchDaemon) with no app in between: TCC attributes
    /// to the executable itself.
    Launchd,
    /// Inside an SSH session.
    Ssh,
    /// Could not tell.
    Unknown,
}

/// How the responsible process was determined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributionMethod {
    /// The private responsibility API (what TCC itself uses).
    ResponsibilityApi,
    /// Heuristic: the nearest ancestor inside an `.app` bundle, else this process.
    AncestorWalk,
}

/// The answer to "who does macOS think is asking for permissions?".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribution {
    /// This process.
    pub process: ProcessIdentity,
    /// The process TCC attributes permissions to.
    pub responsible: ProcessIdentity,
    pub host: HostKind,
    pub method: AttributionMethod,
    /// This process, its parent, and so on up to (excluding) launchd; at most 32 entries.
    pub chain: Vec<ProcessIdentity>,
}

impl Attribution {
    /// A user-facing explanation of where to grant `permission` and what to do afterwards.
    pub fn explain(&self, permission: Permission) -> String {
        let pane = format!("System Settings > Privacy & Security > {permission}");
        let r = &self.responsible;
        let who = match (&r.bundle_id, &r.executable) {
            (Some(id), _) => format!("\u{201c}{}\u{201d} ({id})", r.display_name()),
            (None, Some(exe)) => format!("\u{201c}{}\u{201d} ({exe})", r.display_name()),
            (None, None) => format!("\u{201c}{}\u{201d} (pid {})", r.display_name(), r.pid),
        };
        let mut s = match self.host {
            HostKind::AppBundle => format!("macOS attributes {permission} to this app itself, {who}. Enable it in {pane}."),
            HostKind::Terminal | HostKind::Ide | HostKind::App => {
                let kind = match self.host {
                    HostKind::Terminal => "terminal",
                    HostKind::Ide => "IDE",
                    _ => "app",
                };
                format!(
                    "macOS attributes {permission} for this process ({}) to the {kind} that launched it, {who}, \
                     not to the command-line binary. Enable {} in {pane}, then quit and reopen {} \
                     (processes that are already running keep the old answer).",
                    self.process.display_name(),
                    r.display_name(),
                    r.display_name()
                )
            }
            HostKind::Launchd => format!(
                "This process was started by launchd with no app in between, so macOS attributes {permission} \
                 to the executable itself, {who}. Add that binary with the + button in {pane}. Unsigned or \
                 ad-hoc-signed binaries are identified by their exact code, so the grant has to be repeated \
                 after every rebuild; signing with a stable identity avoids that."
            ),
            HostKind::Ssh => format!(
                "This process runs inside an SSH session. macOS cannot show permission prompts there and \
                 attributes {permission} to the SSH server side ({who}). Grant it to that binary in {pane}, or \
                 run from a local terminal or a LaunchAgent instead."
            ),
            HostKind::Unknown => format!("macOS attributes {permission} to {who}. Enable it in {pane}."),
        };
        if self.method == AttributionMethod::AncestorWalk {
            s.push_str(" (Determined heuristically from the parent processes; it may be wrong.)");
        }
        s
    }
}

/// The innermost `.app` bundle path containing `path`, if any.
pub fn innermost_bundle(path: &str) -> Option<&str> {
    let mut end = None;
    let mut search = 0;
    while let Some(i) = path[search..].find(".app/") {
        end = Some(search + i + 4);
        search += i + 5;
    }
    if end.is_none() && path.ends_with(".app") {
        end = Some(path.len());
    }
    end.map(|e| &path[..e])
}

fn bundle_stem(bundle: &str) -> Option<&str> {
    bundle.trim_end_matches('/').rsplit('/').next()?.strip_suffix(".app")
}

const TERMINALS: &[&str] = &[
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "com.github.wez.wezterm",
    "net.kovidgoyal.kitty",
    "org.alacritty",
    "io.alacritty",
    "dev.warp.Warp-Stable",
    "dev.warp.Warp",
    "co.zeit.hyper",
    "com.raphaelamorim.rio",
    "org.tabby",
    "com.termius-dmg.mac",
];

const IDES: &[&str] = &[
    "com.microsoft.VSCode",
    "com.microsoft.VSCodeInsiders",
    "com.visualstudio.code.oss",
    "com.vscodium",
    "com.todesktop.230313mzl4w4u92", // Cursor
    "com.exafunction.windsurf",
    "dev.zed.Zed",
    "dev.zed.Zed-Preview",
    "com.apple.dt.Xcode",
    "com.sublimetext.4",
    "com.panic.Nova",
];

/// Classify the responsible process. `chain_names` are the process names from this process up
/// to launchd; `responsible_is_self` says whether this process is its own responsible process;
/// `top_parent_is_launchd` whether the outermost ancestor before launchd was started by it.
pub fn classify(responsible: &ProcessIdentity, responsible_is_self: bool, chain_names: &[&str]) -> HostKind {
    if chain_names.iter().any(|n| n.starts_with("sshd")) {
        return HostKind::Ssh;
    }
    if let Some(id) = responsible.bundle_id.as_deref() {
        if TERMINALS.contains(&id) {
            return HostKind::Terminal;
        }
        if IDES.contains(&id)
            || id.starts_with("com.jetbrains.")
            || id.starts_with("com.google.android.studio")
        {
            return HostKind::Ide;
        }
    }
    match (responsible_is_self, responsible.bundle_path.is_some()) {
        (true, true) => HostKind::AppBundle,
        (true, false) => HostKind::Launchd,
        (false, true) => HostKind::App,
        (false, false) => HostKind::Unknown,
    }
}

/// Pick the responsible process by walking `chain` (this process first): the nearest entry
/// inside an `.app` bundle, else the last entry (the one launchd started).
pub fn responsible_by_walk(chain: &[ProcessIdentity]) -> Option<&ProcessIdentity> {
    chain.iter().find(|p| p.bundle_path.is_some()).or(chain.last())
}

/// Build the report for this process (macOS); `Unknown` everywhere else.
pub fn current() -> Attribution {
    imp::current()
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use crate::mac::sys;

    fn identity(pid: Pid) -> ProcessIdentity {
        let info = sys::bsd_info(pid);
        let executable = sys::pid_path(pid);
        let bundle_path = executable.as_deref().and_then(innermost_bundle).map(str::to_owned);
        let bundle_id = bundle_path.as_deref().and_then(read_bundle_id);
        ProcessIdentity {
            pid,
            name: info.map(|i| i.name).unwrap_or_default(),
            executable,
            bundle_path,
            bundle_id,
        }
    }

    fn read_bundle_id(bundle: &str) -> Option<String> {
        objc2::rc::autoreleasepool(|_| {
            let b =
                objc2_foundation::NSBundle::bundleWithPath(&objc2_foundation::NSString::from_str(bundle))?;
            b.bundleIdentifier().map(|s| s.to_string())
        })
    }

    pub fn current() -> Attribution {
        let me = std::process::id() as Pid;
        let mut chain = Vec::new();
        let mut pid = me;
        while pid > 1 && chain.len() < 32 {
            let ppid = sys::bsd_info(pid).map(|i| i.ppid).unwrap_or(0);
            chain.push(identity(pid));
            if ppid == pid {
                break;
            }
            pid = ppid;
        }
        let process = chain.first().cloned().unwrap_or_else(|| identity(me));
        let (responsible, method) = match sys::responsible_pid(me) {
            Some(r) => {
                let ident = chain.iter().find(|p| p.pid == r).cloned().unwrap_or_else(|| identity(r));
                (ident, AttributionMethod::ResponsibilityApi)
            }
            None => (
                responsible_by_walk(&chain).cloned().unwrap_or_else(|| process.clone()),
                AttributionMethod::AncestorWalk,
            ),
        };
        let names: Vec<&str> = chain.iter().map(|p| p.name.as_str()).collect();
        let host = classify(&responsible, responsible.pid == me, &names);
        Attribution { process, responsible, host, method, chain }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::*;

    pub fn current() -> Attribution {
        let pid = std::process::id() as Pid;
        let me = ProcessIdentity {
            pid,
            name: String::new(),
            executable: None,
            bundle_path: None,
            bundle_id: None,
        };
        Attribution {
            process: me.clone(),
            responsible: me.clone(),
            host: HostKind::Unknown,
            method: AttributionMethod::AncestorWalk,
            chain: vec![me],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident(pid: Pid, name: &str, exe: &str, bundle_id: Option<&str>) -> ProcessIdentity {
        ProcessIdentity {
            pid,
            name: name.into(),
            executable: Some(exe.into()),
            bundle_path: innermost_bundle(exe).map(str::to_owned),
            bundle_id: bundle_id.map(str::to_owned),
        }
    }

    #[test]
    fn finds_innermost_bundle() {
        assert_eq!(
            innermost_bundle("/Applications/iTerm.app/Contents/MacOS/iTerm2"),
            Some("/Applications/iTerm.app")
        );
        assert_eq!(
            innermost_bundle(
                "/Applications/Code.app/Contents/Frameworks/Code Helper.app/Contents/MacOS/Code Helper"
            ),
            Some("/Applications/Code.app/Contents/Frameworks/Code Helper.app")
        );
        assert_eq!(innermost_bundle("/usr/local/bin/agent"), None);
        assert_eq!(innermost_bundle("/Applications/Foo.app"), Some("/Applications/Foo.app"));
        assert_eq!(innermost_bundle("/opt/x.application/bin"), None);
    }

    #[test]
    fn classifies_hosts() {
        let term = ident(
            10,
            "Terminal",
            "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal",
            Some("com.apple.Terminal"),
        );
        assert_eq!(classify(&term, false, &["agent", "zsh", "login", "Terminal"]), HostKind::Terminal);
        let code = ident(
            11,
            "Code",
            "/Applications/Visual Studio Code.app/Contents/MacOS/Electron",
            Some("com.microsoft.VSCode"),
        );
        assert_eq!(classify(&code, false, &["agent", "zsh", "Code Helper", "Code"]), HostKind::Ide);
        let idea = ident(
            12,
            "idea",
            "/Applications/IntelliJ IDEA.app/Contents/MacOS/idea",
            Some("com.jetbrains.intellij"),
        );
        assert_eq!(classify(&idea, false, &[]), HostKind::Ide);
        let host =
            ident(13, "T3 Code", "/Applications/T3 Code.app/Contents/MacOS/T3 Code", Some("com.example.t3"));
        assert_eq!(classify(&host, false, &[]), HostKind::App);
        assert_eq!(classify(&host, true, &[]), HostKind::AppBundle);
        let daemon = ident(14, "cu-daemon", "/usr/local/bin/cu-daemon", None);
        assert_eq!(classify(&daemon, true, &["cu-daemon"]), HostKind::Launchd);
        assert_eq!(classify(&daemon, false, &[]), HostKind::Unknown);
        assert_eq!(classify(&term, false, &["agent", "zsh", "sshd-session", "sshd"]), HostKind::Ssh);
    }

    #[test]
    fn walk_prefers_nearest_bundled_ancestor() {
        let chain = vec![
            ident(100, "agent", "/Users/me/bin/agent", None),
            ident(99, "zsh", "/bin/zsh", None),
            ident(
                98,
                "iTerm2",
                "/Applications/iTerm.app/Contents/MacOS/iTerm2",
                Some("com.googlecode.iterm2"),
            ),
        ];
        assert_eq!(responsible_by_walk(&chain).unwrap().pid, 98);
        assert_eq!(responsible_by_walk(&chain[..2]).unwrap().pid, 99);
        assert!(responsible_by_walk(&[]).is_none());
        assert_eq!(chain[2].display_name(), "iTerm");
        assert_eq!(chain[0].display_name(), "agent");
    }

    #[test]
    fn explanations_name_the_right_binary() {
        let me = ident(100, "agent", "/Users/me/bin/agent", None);
        let term = ident(
            98,
            "iTerm2",
            "/Applications/iTerm.app/Contents/MacOS/iTerm2",
            Some("com.googlecode.iterm2"),
        );
        let a = Attribution {
            process: me.clone(),
            responsible: term,
            host: HostKind::Terminal,
            method: AttributionMethod::ResponsibilityApi,
            chain: vec![me.clone()],
        };
        let text = a.explain(Permission::ScreenRecording);
        assert!(text.contains("terminal"), "{text}");
        assert!(text.contains("iTerm") && text.contains("com.googlecode.iterm2"), "{text}");
        assert!(text.contains("Privacy & Security > Screen Recording"), "{text}");
        assert!(text.contains("quit and reopen"), "{text}");
        let launchd = Attribution {
            responsible: me.clone(),
            host: HostKind::Launchd,
            method: AttributionMethod::AncestorWalk,
            ..a.clone()
        };
        let text = launchd.explain(Permission::Accessibility);
        assert!(text.contains("/Users/me/bin/agent") && text.contains("rebuild"), "{text}");
        assert!(text.contains("heuristically"), "{text}");
        let json = serde_json::to_value(&a).unwrap();
        assert_eq!(json["host"], "terminal");
        assert_eq!(json["method"], "responsibility_api");
    }

    #[test]
    fn current_process_report_is_consistent() {
        let a = current();
        assert_eq!(a.process.pid, std::process::id() as Pid);
        assert!(!a.chain.is_empty());
        assert!(!a.explain(Permission::ScreenRecording).is_empty());
    }
}
