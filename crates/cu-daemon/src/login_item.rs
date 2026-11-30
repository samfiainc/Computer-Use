//! Windows login item: start the daemon when the user logs in, through a value under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` — the per-user, no-admin equivalent of
//! [`crate::launchd`]'s LaunchAgent.
//!
//! Nothing here runs unless called, and [`LoginItem::install`] only registers the command for
//! the next login; it does not start anything now. The command should be one that returns
//! quickly (such as `cu daemon start`, which spawns the daemon without a console window and
//! exits), because Windows runs `Run` entries in a console that is visible until the command
//! returns. Unlike launchd's `KeepAlive`, Windows does not restart a daemon that exits.
//!
//! The command line is built here on every OS so it can be tested anywhere; touching the
//! registry is Windows-only and fails with `Unsupported` elsewhere.

use std::io;
use std::path::{Path, PathBuf};

/// The registry key holding per-user login items.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// The value name used when none is given.
pub const DEFAULT_NAME: &str = "cu-daemon";

/// A command Windows runs at every login of the current user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginItem {
    /// Value name under [`RUN_KEY`]; also the script's file name for [`write_script`](Self::write_script).
    pub name: String,
    /// Absolute path of the executable.
    pub program: PathBuf,
    /// Arguments after the program name.
    pub args: Vec<String>,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

/// Quote one argument so that the Microsoft C runtime (and `CommandLineToArgvW`) parses it
/// back unchanged: wrap in quotes when needed, double the backslashes that precede a quote or
/// the closing quote, and escape embedded quotes.
pub fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            c => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

impl LoginItem {
    /// A login item for `program` with the default name and no arguments.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        LoginItem { name: DEFAULT_NAME.to_string(), program: program.into(), args: Vec::new() }
    }

    /// Check that the description can be registered.
    pub fn validate(&self) -> io::Result<()> {
        let name_ok = !self.name.is_empty()
            && self.name.len() <= 200
            && self.name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
        if !name_ok {
            return Err(invalid(format!(
                "login item name {:?} must be letters, digits, '.', '-' or '_'",
                self.name
            )));
        }
        // `Path::is_absolute` follows the host's rules; a drive or UNC prefix counts too, so
        // command lines for Windows can be built (and tested) on any OS.
        let text = self.program.to_string_lossy();
        let windows_absolute = text.len() > 2 && text.as_bytes()[1] == b':' || text.starts_with(r"\\");
        if !(self.program.is_absolute() || windows_absolute) {
            return Err(invalid(format!("a login item needs an absolute program path, got {text}")));
        }
        if self.args.iter().any(|a| a.contains('\0')) || text.contains('\0') {
            return Err(invalid("a login item's command line cannot contain NUL"));
        }
        Ok(())
    }

    /// The command line stored in the registry: the quoted program, then the quoted
    /// arguments.
    pub fn command_line(&self) -> String {
        // The program is always quoted: an unquoted path with spaces is ambiguous to Windows.
        let program = self.program.to_string_lossy();
        let mut line = format!("\"{program}\"");
        for arg in &self.args {
            line.push(' ');
            line.push_str(&quote_arg(arg));
        }
        line
    }

    /// `<name>.cmd`.
    pub fn script_name(&self) -> String {
        format!("{}.cmd", self.name)
    }

    /// Write the command as `<dir>\<name>.cmd` instead of registering it: for review, or for
    /// a Startup folder or task scheduler of the user's choosing. Returns the file's path.
    pub fn write_script(&self, dir: &Path) -> io::Result<PathBuf> {
        self.validate()?;
        std::fs::create_dir_all(dir)?;
        let path = dir.join(self.script_name());
        // `%` would be expanded by cmd.exe; double it so the command runs as written.
        let line = self.command_line().replace('%', "%%");
        std::fs::write(&path, format!("@echo off\r\n{line}\r\n"))?;
        Ok(path)
    }

    /// Remove `<dir>\<name>.cmd`. Returns whether there was one.
    pub fn remove_script(&self, dir: &Path) -> io::Result<bool> {
        self.validate()?;
        match std::fs::remove_file(dir.join(self.script_name())) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Register the command to run at every login of this user (replacing an older entry of
    /// the same name). Nothing starts now.
    pub fn install(&self) -> io::Result<()> {
        self.validate()?;
        registry::set(&self.name, &self.command_line())
    }

    /// Remove the entry. Returns whether there was one. A daemon already running is not
    /// stopped.
    pub fn uninstall(&self) -> io::Result<bool> {
        self.validate()?;
        registry::delete(&self.name)
    }

    /// The command currently registered under this item's name, if any.
    pub fn installed_command(&self) -> io::Result<Option<String>> {
        self.validate()?;
        registry::get(&self.name)
    }
}

#[cfg(windows)]
mod registry {
    use std::io;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
    use windows::Win32::System::Registry::{
        RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    fn check(code: WIN32_ERROR) -> io::Result<()> {
        if code == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code.0 as i32))
        }
    }

    pub(super) fn set(name: &str, value: &str) -> io::Result<()> {
        let (key, name, value) = (wide(super::RUN_KEY), wide(name), wide(value));
        // SAFETY: NUL-terminated strings that outlive the call; the data length covers the
        // value including its terminating NUL, as REG_SZ requires.
        check(unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(name.as_ptr()),
                REG_SZ.0,
                Some(value.as_ptr().cast()),
                (value.len() * 2) as u32,
            )
        })
    }

    pub(super) fn delete(name: &str) -> io::Result<bool> {
        let (key, name) = (wide(super::RUN_KEY), wide(name));
        // SAFETY: NUL-terminated strings that outlive the call.
        match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr())) } {
            ERROR_FILE_NOT_FOUND => Ok(false),
            code => check(code).map(|()| true),
        }
    }

    pub(super) fn get(name: &str) -> io::Result<Option<String>> {
        let (key, name) = (wide(super::RUN_KEY), wide(name));
        let mut len = 0u32;
        // SAFETY: a size query: no buffer, `len` receives the byte count.
        let code = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut len),
            )
        };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        check(code)?;
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        // SAFETY: `buf` holds `len` bytes; RegGetValueW NUL-terminates REG_SZ data.
        check(unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut len),
            )
        })?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(Some(String::from_utf16_lossy(&buf[..end])))
    }
}

#[cfg(not(windows))]
mod registry {
    use std::io;

    fn unsupported() -> io::Error {
        io::Error::new(io::ErrorKind::Unsupported, "login items are a Windows feature; use launchd on macOS")
    }

    pub(super) fn set(_name: &str, _value: &str) -> io::Result<()> {
        Err(unsupported())
    }

    pub(super) fn delete(_name: &str) -> io::Result<bool> {
        Err(unsupported())
    }

    pub(super) fn get(_name: &str) -> io::Result<Option<String>> {
        Err(unsupported())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_quoted_the_way_the_c_runtime_parses_them() {
        assert_eq!(quote_arg("plain"), "plain");
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(quote_arg("two words"), "\"two words\"");
        assert_eq!(quote_arg(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(quote_arg(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote_arg(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(quote_arg(r"C:\no\spaces\"), r"C:\no\spaces\");
    }

    #[test]
    fn command_line_quotes_the_program_and_arguments() {
        let mut item = LoginItem::new(r"C:\Program Files\cu\cu.exe");
        item.args = ["daemon", "start", "--socket", r"C:\Users\A B\AppData\Local\cu\run\daemon.sock"]
            .map(String::from)
            .to_vec();
        item.validate().unwrap();
        assert_eq!(
            item.command_line(),
            r#""C:\Program Files\cu\cu.exe" daemon start --socket "C:\Users\A B\AppData\Local\cu\run\daemon.sock""#
        );
    }

    #[test]
    fn bad_names_and_relative_programs_are_refused() {
        let mut item = LoginItem::new(r"C:\cu.exe");
        item.validate().unwrap();
        item.name = r"..\evil".into();
        assert!(item.validate().is_err());
        let item = LoginItem::new("cu.exe");
        assert!(item.validate().is_err());
    }

    #[test]
    fn script_is_written_and_removed() {
        let dir = std::env::temp_dir().join(format!("cu-login-item-{}", std::process::id()));
        let mut item = LoginItem::new(r"C:\cu.exe");
        item.args = vec!["daemon".into(), "start".into(), "100%".into()];
        let path = item.write_script(&dir).unwrap();
        assert_eq!(path, dir.join("cu-daemon.cmd"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "@echo off\r\n\"C:\\cu.exe\" daemon start 100%%\r\n");
        assert!(item.remove_script(&dir).unwrap());
        assert!(!item.remove_script(&dir).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn the_registry_is_windows_only() {
        let item = LoginItem::new("/usr/local/bin/cu");
        assert_eq!(item.install().unwrap_err().kind(), io::ErrorKind::Unsupported);
    }
}
