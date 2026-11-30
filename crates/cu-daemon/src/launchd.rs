//! launchd integration: describe the daemon as a per-user LaunchAgent, and install or remove
//! the property list.
//!
//! Nothing here runs unless called. Writing the file ([`LaunchAgent::install`]) and loading it
//! into launchd ([`LaunchAgent::bootstrap`]) are separate, explicit steps.
//!
//! A LaunchAgent (not a LaunchDaemon) is the right vehicle: Screen Recording and Accessibility
//! are granted per user to a GUI-session process, so the agent is limited to the `Aqua`
//! session type.

use std::io;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;

/// A per-user launchd job that keeps the daemon running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchAgent {
    /// Reverse-DNS job label; also the plist's file name.
    pub label: String,
    /// Absolute path of the daemon executable.
    pub program: PathBuf,
    /// Arguments after the program name.
    pub args: Vec<String>,
    /// Extra environment, e.g. `CU_DAEMON_SOCKET`.
    pub env: Vec<(String, String)>,
    /// Start at login (and as soon as the job is loaded).
    pub run_at_load: bool,
    /// Restart the daemon if it exits abnormally. A clean exit (idle timeout, `shutdown`
    /// request) is left alone.
    pub keep_alive: bool,
    /// Where launchd sends the daemon's stdout / stderr.
    pub stdout_path: Option<PathBuf>,
    pub stderr_path: Option<PathBuf>,
    /// Seconds launchd waits before restarting a job that exited.
    pub throttle_interval: u32,
}

/// The label used when none is given.
pub const DEFAULT_LABEL: &str = "dev.computer-use.daemon";

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Control characters other than tab / newline / CR are not legal in XML 1.0.
            c if c.is_control() && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

impl LaunchAgent {
    /// An agent for `program` with the default label, started at login and restarted on crash.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        LaunchAgent {
            label: DEFAULT_LABEL.to_string(),
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            run_at_load: true,
            keep_alive: true,
            stdout_path: None,
            stderr_path: None,
            throttle_interval: 5,
        }
    }

    /// Check that the description can be turned into a working job.
    pub fn validate(&self) -> io::Result<()> {
        let label_ok = !self.label.is_empty()
            && self.label.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            && !self.label.starts_with('.');
        if !label_ok {
            return Err(invalid(format!("launchd label {:?} must be a reverse-DNS style name", self.label)));
        }
        if !self.program.is_absolute() {
            return Err(invalid(format!(
                "launchd needs an absolute program path, got {}",
                self.program.display()
            )));
        }
        Ok(())
    }

    /// The property list, as XML text.
    pub fn plist(&self) -> String {
        let mut x = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
             \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n<dict>\n",
        );
        let key = |x: &mut String, name: &str| x.push_str(&format!("\t<key>{}</key>\n", escape(name)));
        let string =
            |x: &mut String, value: &str| x.push_str(&format!("\t<string>{}</string>\n", escape(value)));
        let boolean =
            |x: &mut String, value: bool| x.push_str(if value { "\t<true/>\n" } else { "\t<false/>\n" });

        key(&mut x, "Label");
        string(&mut x, &self.label);
        key(&mut x, "ProgramArguments");
        x.push_str("\t<array>\n");
        for arg in
            std::iter::once(self.program.to_string_lossy().into_owned()).chain(self.args.iter().cloned())
        {
            x.push_str(&format!("\t\t<string>{}</string>\n", escape(&arg)));
        }
        x.push_str("\t</array>\n");
        if !self.env.is_empty() {
            key(&mut x, "EnvironmentVariables");
            x.push_str("\t<dict>\n");
            for (name, value) in &self.env {
                x.push_str(&format!(
                    "\t\t<key>{}</key>\n\t\t<string>{}</string>\n",
                    escape(name),
                    escape(value)
                ));
            }
            x.push_str("\t</dict>\n");
        }
        key(&mut x, "RunAtLoad");
        boolean(&mut x, self.run_at_load);
        key(&mut x, "KeepAlive");
        if self.keep_alive {
            x.push_str("\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n");
        } else {
            boolean(&mut x, false);
        }
        key(&mut x, "ThrottleInterval");
        x.push_str(&format!("\t<integer>{}</integer>\n", self.throttle_interval));
        // Screen capture and synthetic input need the user's GUI session.
        key(&mut x, "LimitLoadToSessionType");
        string(&mut x, "Aqua");
        key(&mut x, "ProcessType");
        string(&mut x, "Interactive");
        for (name, path) in [("StandardOutPath", &self.stdout_path), ("StandardErrorPath", &self.stderr_path)]
        {
            if let Some(path) = path {
                key(&mut x, name);
                string(&mut x, &path.to_string_lossy());
            }
        }
        x.push_str("</dict>\n</plist>\n");
        x
    }

    /// `<label>.plist`.
    pub fn file_name(&self) -> String {
        format!("{}.plist", self.label)
    }

    /// `~/Library/LaunchAgents`, where per-user agents live.
    pub fn default_dir() -> io::Result<PathBuf> {
        let home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
        Ok(Path::new(&home).join("Library").join("LaunchAgents"))
    }

    /// Write the plist into `dir` (created if missing), atomically replacing an older copy.
    /// Returns the file's path. This does not load the job; see [`bootstrap`](Self::bootstrap).
    pub fn install_to(&self, dir: &Path) -> io::Result<PathBuf> {
        self.validate()?;
        std::fs::create_dir_all(dir)?;
        let path = dir.join(self.file_name());
        let staging = dir.join(format!(".{}.{}.tmp", self.file_name(), std::process::id()));
        std::fs::write(&staging, self.plist())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // launchd refuses agents that are writable by anyone but their owner.
            std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o644))?;
        }
        std::fs::rename(&staging, &path).inspect_err(|_| {
            let _ = std::fs::remove_file(&staging);
        })?;
        Ok(path)
    }

    /// Write the plist into [`default_dir`](Self::default_dir).
    pub fn install(&self) -> io::Result<PathBuf> {
        self.install_to(&Self::default_dir()?)
    }

    /// Remove the plist from `dir`. Returns whether there was one. This does not stop a job
    /// that is already loaded; see [`bootout`](Self::bootout).
    pub fn uninstall_from(&self, dir: &Path) -> io::Result<bool> {
        self.validate()?;
        match std::fs::remove_file(dir.join(self.file_name())) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Remove the plist from [`default_dir`](Self::default_dir).
    pub fn uninstall(&self) -> io::Result<bool> {
        self.uninstall_from(&Self::default_dir()?)
    }

    /// The launchd domain of the current user's GUI session, `gui/<uid>`.
    #[cfg(unix)]
    pub fn domain() -> String {
        // SAFETY: getuid has no preconditions and cannot fail.
        format!("gui/{}", unsafe { libc::getuid() })
    }

    /// The `launchctl` invocation that loads the installed plist at `plist` and starts the job.
    #[cfg(unix)]
    pub fn bootstrap_command(&self, plist: &Path) -> Vec<String> {
        vec!["launchctl".into(), "bootstrap".into(), Self::domain(), plist.to_string_lossy().into_owned()]
    }

    /// The `launchctl` invocation that stops the job and unloads it.
    #[cfg(unix)]
    pub fn bootout_command(&self) -> Vec<String> {
        vec!["launchctl".into(), "bootout".into(), format!("{}/{}", Self::domain(), self.label)]
    }

    /// Load the plist at `plist` into launchd, starting the daemon now and at every login.
    #[cfg(unix)]
    pub fn bootstrap(&self, plist: &Path) -> io::Result<()> {
        run(&self.bootstrap_command(plist))
    }

    /// Stop the daemon and unload the job from launchd.
    #[cfg(unix)]
    pub fn bootout(&self) -> io::Result<()> {
        run(&self.bootout_command())
    }
}

#[cfg(unix)]
fn run(command: &[String]) -> io::Result<()> {
    let output = Command::new(&command[0]).args(&command[1..]).output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "`{}` failed ({}): {}",
        command.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent() -> LaunchAgent {
        let mut agent = LaunchAgent::new("/usr/local/bin/cu");
        agent.args = vec!["daemon".into(), "--idle-timeout".into(), "0".into()];
        agent
    }

    #[test]
    fn plist_has_the_keys_launchd_needs() {
        let mut agent = agent();
        agent.env.push(("CU_DAEMON_SOCKET".into(), "/tmp/cu-501/daemon.sock".into()));
        agent.stdout_path = Some("/tmp/cu.log".into());
        let plist = agent.plist();
        assert!(plist.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist"));
        assert!(plist.trim_end().ends_with("</plist>"));
        for needle in [
            "<key>Label</key>\n\t<string>dev.computer-use.daemon</string>",
            "<key>ProgramArguments</key>\n\t<array>\n\t\t<string>/usr/local/bin/cu</string>\n\t\t<string>daemon</string>\n\t\t<string>--idle-timeout</string>\n\t\t<string>0</string>\n\t</array>",
            "<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>CU_DAEMON_SOCKET</key>\n\t\t<string>/tmp/cu-501/daemon.sock</string>\n\t</dict>",
            "<key>RunAtLoad</key>\n\t<true/>",
            "<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>",
            "<key>LimitLoadToSessionType</key>\n\t<string>Aqua</string>",
            "<key>StandardOutPath</key>\n\t<string>/tmp/cu.log</string>",
        ] {
            assert!(plist.contains(needle), "missing {needle:?} in\n{plist}");
        }
        assert!(!plist.contains("StandardErrorPath"));

        agent.keep_alive = false;
        agent.run_at_load = false;
        let plist = agent.plist();
        assert!(plist.contains("<key>KeepAlive</key>\n\t<false/>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n\t<false/>"));
    }

    #[test]
    fn values_are_xml_escaped() {
        let mut agent = LaunchAgent::new("/Applications/R&D <Tools>/cu");
        agent.args = vec!["--name=\"it's\"".into(), "ctl\u{1}char".into()];
        let plist = agent.plist();
        assert!(plist.contains("<string>/Applications/R&amp;D &lt;Tools&gt;/cu</string>"));
        assert!(plist.contains("<string>--name=&quot;it&apos;s&quot;</string>"));
        assert!(plist.contains("<string>ctlchar</string>"));
    }

    /// `plutil -lint` is the authority on whether launchd will accept the file.
    #[test]
    #[cfg(target_os = "macos")]
    fn plist_passes_plutil_lint() {
        let dir = std::env::temp_dir().join(format!("cu-daemon-plist-{}", std::process::id()));
        let mut agent = LaunchAgent::new("/Applications/R&D <Tools>/cu");
        agent.args = vec!["--name=\"it's\"".into()];
        agent.env.push(("A<B".into(), "x&y".into()));
        agent.stderr_path = Some("/tmp/cu err.log".into());
        let path = agent.install_to(&dir).unwrap();
        let lint = Command::new("/usr/bin/plutil").arg("-lint").arg(&path).output();
        if let Ok(output) = lint {
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
            let label = Command::new("/usr/bin/plutil")
                .args(["-extract", "ProgramArguments.0", "raw", "-o", "-"])
                .arg(&path)
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&label.stdout).trim(), "/Applications/R&D <Tools>/cu");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn install_and_uninstall_round_trip_in_a_scratch_directory() {
        let dir = std::env::temp_dir().join(format!("cu-daemon-agents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        #[allow(unused_mut)]
        let mut agent = agent();
        // `/usr/local/bin/cu` has no drive, so it is not absolute on Windows; the file handling
        // under test is the same everywhere.
        #[cfg(windows)]
        {
            agent.program = r"C:\Program Files\cu\cu.exe".into();
        }
        assert!(!agent.uninstall_from(&dir).unwrap(), "nothing installed yet");
        let path = agent.install_to(&dir).unwrap();
        assert_eq!(path, dir.join("dev.computer-use.daemon.plist"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), agent.plist());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o644);
        }
        // Reinstalling replaces the file and leaves no staging files behind.
        let mut changed = agent.clone();
        changed.args.push("--verbose".into());
        changed.install_to(&dir).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("--verbose"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert!(agent.uninstall_from(&dir).unwrap());
        assert!(!path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bad_descriptions_are_refused_before_touching_disk() {
        let dir = std::env::temp_dir().join(format!("cu-daemon-never-{}", std::process::id()));
        let relative = LaunchAgent::new("cu");
        assert_eq!(relative.install_to(&dir).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        for label in ["", "../../etc/evil", "has space", ".hidden"] {
            let mut agent = agent();
            agent.label = label.into();
            assert!(agent.install_to(&dir).is_err(), "{label:?}");
            assert!(agent.uninstall_from(&dir).is_err(), "{label:?}");
        }
        assert!(!dir.exists());
    }

    #[test]
    #[cfg(unix)]
    fn launchctl_commands_target_the_gui_domain() {
        let agent = agent();
        let domain = LaunchAgent::domain();
        assert!(domain.starts_with("gui/"));
        assert_eq!(
            agent.bootstrap_command(Path::new("/x/y.plist")),
            ["launchctl", "bootstrap", domain.as_str(), "/x/y.plist"]
        );
        assert_eq!(
            agent.bootout_command(),
            ["launchctl", "bootout", &format!("{domain}/dev.computer-use.daemon")]
        );
    }
}
