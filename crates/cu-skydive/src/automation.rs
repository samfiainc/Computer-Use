//! macOS automation that the core backend traits do not cover: window placement across displays,
//! media and volume control, the clipboard, and model-written AppleScript.
//!
//! Everything goes through `osascript`, `pbcopy`, and `pbpaste` (tens of milliseconds) so no new
//! framework bindings are needed. Window geometry is computed here from
//! [`cu_core::ScreenCapture::displays`]; AppleScript only applies the final frame.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use cu_core::{Backend, DisplayInfo, Error, Rect, Result};
use serde::{Deserialize, Serialize};

const SCRIPT_TIMEOUT: Duration = Duration::from_secs(4);

/// These operations bypass the `cu-safety` input guard, so they are off until the host has the
/// same consent it needs for real input (the CLI's `--allow-real-input`).
static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Allow (or forbid) every operation in this module. Off by default.
pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, std::sync::atomic::Ordering::Release);
}

fn ensure_enabled() -> Result<()> {
    if ENABLED.load(std::sync::atomic::Ordering::Acquire) {
        Ok(())
    } else {
        Err(Error::Blocked("Mac automation requires real-input consent".into()))
    }
}
/// Approximate macOS menu bar height; windows are placed below it.
const MENU_BAR: f64 = 25.0;

/// Where to put a window on its target display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    /// Fill the display (below the menu bar).
    #[default]
    Fill,
    Left,
    Right,
    Top,
    Bottom,
    Center,
    /// Keep the window's size and relative position, only change display.
    Keep,
}

impl Placement {
    /// Parse loose spoken/model forms: "left half", "maximize", "full".
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_lowercase();
        Some(match text.as_str() {
            "fill" | "full" | "maximize" | "maximized" | "full screen" | "fullscreen" | "max" => Self::Fill,
            "left" | "left half" | "left side" => Self::Left,
            "right" | "right half" | "right side" => Self::Right,
            "top" | "top half" => Self::Top,
            "bottom" | "bottom half" => Self::Bottom,
            "center" | "centre" | "middle" => Self::Center,
            "keep" | "same" | "" => Self::Keep,
            _ => return None,
        })
    }

    /// The frame for this placement inside `display`, given the window's current frame.
    pub fn frame(self, display: Rect, current: Rect, from: Option<Rect>) -> Rect {
        let area = Rect::new(display.x, display.y + MENU_BAR, display.width, display.height - MENU_BAR);
        let half_w = area.width / 2.0;
        let half_h = area.height / 2.0;
        match self {
            Self::Fill => area,
            Self::Left => Rect::new(area.x, area.y, half_w, area.height),
            Self::Right => Rect::new(area.x + half_w, area.y, half_w, area.height),
            Self::Top => Rect::new(area.x, area.y, area.width, half_h),
            Self::Bottom => Rect::new(area.x, area.y + half_h, area.width, half_h),
            Self::Center => {
                let width = current.width.min(area.width);
                let height = current.height.min(area.height);
                Rect::new(
                    area.x + (area.width - width) / 2.0,
                    area.y + (area.height - height) / 2.0,
                    width,
                    height,
                )
            }
            Self::Keep => {
                let width = current.width.min(area.width);
                let height = current.height.min(area.height);
                let (dx, dy) = match from {
                    Some(from) => (current.x - from.x, current.y - from.y),
                    None => (0.0, 0.0),
                };
                let x = (area.x + dx).clamp(area.x, area.x + area.width - width);
                let y = (area.y + dy.max(0.0)).clamp(area.y, area.y + area.height - height);
                Rect::new(x, y, width, height)
            }
        }
    }
}

/// Choose a display from a spoken/model selector: "main", "left", "right", "other", "next", "2".
pub fn pick_display<'a>(
    displays: &'a [DisplayInfo],
    selector: &str,
    current: Option<Rect>,
) -> Option<&'a DisplayInfo> {
    let selector = selector.trim().to_lowercase();
    let containing = |rect: Rect| {
        let (cx, cy) = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        displays.iter().position(|d| {
            cx >= d.bounds.x
                && cx < d.bounds.x + d.bounds.width
                && cy >= d.bounds.y
                && cy < d.bounds.y + d.bounds.height
        })
    };
    match selector.as_str() {
        "" | "same" | "current" | "this" => {
            current.and_then(containing).map(|i| &displays[i]).or(displays.first())
        }
        "main" | "primary" | "main monitor" | "main display" | "built in" | "laptop" => {
            displays.iter().find(|d| d.is_main).or(displays.first())
        }
        "left" | "left monitor" | "left display" | "leftmost" => {
            displays.iter().min_by(|a, b| a.bounds.x.total_cmp(&b.bounds.x))
        }
        "right" | "right monitor" | "right display" | "rightmost" => {
            displays.iter().max_by(|a, b| a.bounds.x.total_cmp(&b.bounds.x))
        }
        "other" | "next" | "second" | "external" | "other monitor" => {
            let here = current.and_then(containing);
            displays
                .iter()
                .enumerate()
                .find(|(i, d)| Some(*i) != here && (selector != "external" || !d.is_main))
                .map(|(_, d)| d)
                .or(displays.first())
        }
        number => {
            let index: usize = number.trim_start_matches('#').parse().ok()?;
            displays.get(index.checked_sub(1)?)
        }
    }
}

/// Human-readable display list for the model, numbered from 1.
pub fn describe_displays(displays: &[DisplayInfo]) -> String {
    displays
        .iter()
        .enumerate()
        .map(|(i, d)| {
            format!(
                "{}: {}{} at x={}, y={}, {}x{}",
                i + 1,
                d.name.as_deref().unwrap_or("display"),
                if d.is_main { " (main)" } else { "" },
                d.bounds.x,
                d.bounds.y,
                d.bounds.width,
                d.bounds.height
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Move the front window of `app` (or the frontmost app) to a display and placement.
pub fn move_window(
    backend: &Backend,
    app: Option<&str>,
    display: &str,
    placement: Placement,
) -> Result<String> {
    ensure_enabled()?;
    let displays = backend.screen.displays()?;
    let apps = backend.apps.running_apps()?;
    let target = match app.map(str::trim).filter(|a| !a.is_empty()) {
        Some(name) => {
            let wanted = name.to_lowercase();
            apps.iter()
                .find(|a| a.name.to_lowercase() == wanted)
                .or_else(|| apps.iter().find(|a| a.name.to_lowercase().contains(&wanted)))
                .or_else(|| apps.iter().find(|a| wanted.contains(&a.name.to_lowercase())))
                .ok_or_else(|| Error::NotFound(format!("{name} is not running")))?
        }
        None => apps.iter().find(|a| a.active).ok_or_else(|| Error::NotFound("no frontmost app".into()))?,
    };
    let windows = backend.apps.windows()?;
    let current = windows
        .iter()
        .find(|w| w.pid == target.pid && w.layer == 0 && w.on_screen && w.bounds.width > 50.0)
        .map(|w| w.bounds)
        .ok_or_else(|| Error::NotFound(format!("{} has no visible window", target.name)))?;
    let from = pick_display(&displays, "current", Some(current)).map(|d| d.bounds);
    let to = pick_display(&displays, display, Some(current))
        .ok_or_else(|| Error::NotFound(format!("no display matches {display:?}")))?;
    let frame = placement.frame(to.bounds, current, from);
    let script = format!(
        "tell application \"System Events\" to tell (first process whose unix id is {pid})\n\
         set frontmost to true\n\
         set position of window 1 to {{{x}, {y}}}\n\
         set size of window 1 to {{{w}, {h}}}\n\
         end tell",
        pid = target.pid,
        x = frame.x.round() as i64,
        y = frame.y.round() as i64,
        w = frame.width.round() as i64,
        h = frame.height.round() as i64,
    );
    run_applescript(&script)?;
    let display_name =
        to.name.clone().unwrap_or_else(|| if to.is_main { "main display".into() } else { "display".into() });
    Ok(format!("moved {} to {display_name} ({placement:?})", target.name))
}

/// Media and volume commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Media {
    PlayPause,
    Play,
    Pause,
    Next,
    Previous,
    VolumeUp,
    VolumeDown,
    Mute,
    Unmute,
}

impl Media {
    /// Parse model/spoken forms such as "play_pause", "next track", "volume up".
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_lowercase().replace(['_', '-'], " ");
        Some(match text.as_str() {
            "play pause" | "toggle" | "playpause" => Self::PlayPause,
            "play" | "resume" => Self::Play,
            "pause" | "stop" => Self::Pause,
            "next" | "next track" | "next song" | "skip" => Self::Next,
            "previous" | "previous track" | "previous song" | "back" => Self::Previous,
            "volume up" | "louder" => Self::VolumeUp,
            "volume down" | "quieter" | "softer" => Self::VolumeDown,
            "mute" => Self::Mute,
            "unmute" => Self::Unmute,
            _ => return None,
        })
    }
}

/// Control the running music player (Spotify, then Music) or the system volume.
pub fn media(command: Media) -> Result<String> {
    ensure_enabled()?;
    let volume = |script: &str| run_applescript(script).map(|_| ());
    match command {
        Media::VolumeUp => {
            volume("set volume output volume ((output volume of (get volume settings)) + 12)")?;
            return Ok("volume up".into());
        }
        Media::VolumeDown => {
            volume("set volume output volume ((output volume of (get volume settings)) - 12)")?;
            return Ok("volume down".into());
        }
        Media::Mute => {
            volume("set volume with output muted")?;
            return Ok("muted".into());
        }
        Media::Unmute => {
            volume("set volume without output muted")?;
            return Ok("unmuted".into());
        }
        _ => {}
    }
    let verb = match command {
        Media::PlayPause => "playpause",
        Media::Play => "play",
        Media::Pause => "pause",
        Media::Next => "next track",
        Media::Previous => "previous track",
        _ => unreachable!("volume commands returned above"),
    };
    let script = format!(
        "if application \"Spotify\" is running then\n\
         tell application \"Spotify\" to {verb}\n\
         return \"Spotify\"\n\
         else\n\
         tell application \"Music\" to {verb}\n\
         return \"Music\"\n\
         end if"
    );
    let player = run_applescript(&script)?;
    Ok(format!("{verb} in {}", player.trim()))
}

/// Set the clipboard to `text`.
pub fn set_clipboard(text: &str) -> Result<()> {
    ensure_enabled()?;
    let mut child = Command::new("/usr/bin/pbcopy")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Other(format!("pbcopy failed: {e}")))?;
    child
        .stdin
        .take()
        .ok_or_else(|| Error::Other("pbcopy has no stdin".into()))?
        .write_all(text.as_bytes())
        .map_err(|e| Error::Other(format!("pbcopy failed: {e}")))?;
    child.wait().map_err(|e| Error::Other(format!("pbcopy failed: {e}")))?;
    Ok(())
}

/// Read the clipboard as text, truncated to `max_chars`.
pub fn read_clipboard(max_chars: usize) -> Result<String> {
    ensure_enabled()?;
    let output = Command::new("/usr/bin/pbpaste")
        .output()
        .map_err(|e| Error::Other(format!("pbpaste failed: {e}")))?;
    Ok(String::from_utf8_lossy(&output.stdout).chars().take(max_chars).collect())
}

/// Reject scripts that escape AppleScript's app-automation sandbox into a shell.
pub fn check_script(script: &str) -> Result<()> {
    let lowered = script.to_lowercase();
    for forbidden in
        ["do shell script", "run script", "administrator privileges", "load script", "store script"]
    {
        if lowered.contains(forbidden) {
            return Err(Error::Blocked(format!("AppleScript may not use {forbidden:?}")));
        }
    }
    if script.len() > 8 * 1024 {
        return Err(Error::InvalidArgument("AppleScript exceeds 8 KiB".into()));
    }
    Ok(())
}

/// Run AppleScript through `osascript` with a timeout, returning stdout.
pub fn run_applescript(script: &str) -> Result<String> {
    ensure_enabled()?;
    check_script(script)?;
    if !cfg!(target_os = "macos") {
        return Err(Error::Unsupported("AppleScript requires macOS".into()));
    }
    let mut child = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Other(format!("osascript failed: {e}")))?;
    let deadline = Instant::now() + SCRIPT_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Timeout(SCRIPT_TIMEOUT, "AppleScript".into()));
            }
            Err(e) => return Err(Error::Other(format!("osascript failed: {e}"))),
        }
    }
    let output = child.wait_with_output().map_err(|e| Error::Other(format!("osascript failed: {e}")))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).chars().take(4_000).collect())
    } else {
        let message = String::from_utf8_lossy(&output.stderr);
        Err(Error::Other(format!(
            "AppleScript error: {}",
            message.trim().chars().take(400).collect::<String>()
        )))
    }
}

#[cfg(test)]
mod tests {
    use cu_core::DisplayId;

    use super::*;

    fn displays() -> Vec<DisplayInfo> {
        vec![
            DisplayInfo {
                id: DisplayId(1),
                bounds: Rect::new(0.0, 0.0, 1512.0, 982.0),
                scale: 2.0,
                is_main: true,
                name: Some("Built-in".into()),
            },
            DisplayInfo {
                id: DisplayId(2),
                bounds: Rect::new(1512.0, -200.0, 2560.0, 1440.0),
                scale: 1.0,
                is_main: false,
                name: Some("Studio".into()),
            },
        ]
    }

    #[test]
    fn picks_displays_by_spoken_selector() {
        let displays = displays();
        let on_external = Some(Rect::new(2000.0, 100.0, 800.0, 600.0));
        assert_eq!(pick_display(&displays, "main monitor", on_external).unwrap().id, DisplayId(1));
        assert_eq!(pick_display(&displays, "right", None).unwrap().id, DisplayId(2));
        assert_eq!(pick_display(&displays, "other", on_external).unwrap().id, DisplayId(1));
        assert_eq!(pick_display(&displays, "current", on_external).unwrap().id, DisplayId(2));
        assert_eq!(pick_display(&displays, "2", None).unwrap().id, DisplayId(2));
        assert!(pick_display(&displays, "7", None).is_none());
        assert!(describe_displays(&displays).contains("1: Built-in (main)"));
    }

    #[test]
    fn placements_tile_below_the_menu_bar() {
        let display = Rect::new(1512.0, -200.0, 2560.0, 1440.0);
        let window = Rect::new(0.0, 100.0, 800.0, 600.0);
        assert_eq!(Placement::Fill.frame(display, window, None), Rect::new(1512.0, -175.0, 2560.0, 1415.0));
        assert_eq!(Placement::Left.frame(display, window, None).width, 1280.0);
        assert_eq!(Placement::Right.frame(display, window, None).x, 2792.0);
        let center = Placement::Center.frame(display, window, None);
        assert_eq!((center.width, center.height), (800.0, 600.0));
        let kept = Placement::Keep.frame(display, window, Some(Rect::new(0.0, 0.0, 1512.0, 982.0)));
        assert_eq!((kept.x, kept.y), (1512.0, -75.0));
        assert_eq!(Placement::parse("left half"), Some(Placement::Left));
        assert_eq!(Placement::parse("maximize"), Some(Placement::Fill));
    }

    #[test]
    fn scripts_cannot_reach_the_shell() {
        assert!(check_script("tell application \"Music\" to play").is_ok());
        assert!(check_script("do shell script \"rm -rf ~\"").is_err());
        assert!(check_script("DO SHELL SCRIPT \"x\"").is_err());
        assert!(check_script(&"a".repeat(9_000)).is_err());
    }

    #[test]
    fn automation_is_off_until_enabled() {
        assert!(matches!(run_applescript("return 1"), Err(Error::Blocked(_))));
        assert!(matches!(read_clipboard(10), Err(Error::Blocked(_))));
    }

    #[test]
    fn media_commands_parse() {
        assert_eq!(Media::parse("play_pause"), Some(Media::PlayPause));
        assert_eq!(Media::parse("next song"), Some(Media::Next));
        assert_eq!(Media::parse("volume-up"), Some(Media::VolumeUp));
        assert_eq!(Media::parse("dance"), None);
    }
}
