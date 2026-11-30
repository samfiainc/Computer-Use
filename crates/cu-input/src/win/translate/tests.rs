//! The Windows translation end to end: the real [`Driver`] planning into a sink that runs the
//! [`Translator`] against a [`FixedEnv`]. Nothing here touches the OS.

use std::sync::Mutex;
use std::time::Duration;

use cu_core::{InputDriver, Key, KeyChord, Modifiers, MouseButton, Point};

use super::*;
use crate::config::{InputConfig, Timing};
use crate::driver::Driver;
use crate::keycode::{us_ansi_lookup, KeyStroke};
use crate::pasteboard::MemoryPasteboard;
use crate::sink::EventSink;
use crate::win::keys::{vk, windows_key, WIN_VK_BASE};

/// Records what would be passed to `SendInput`, one batch per event.
struct WinSink {
    env: FixedEnv,
    tr: Mutex<Translator>,
    batches: Mutex<Vec<Vec<WinInput>>>,
    waits: Mutex<Vec<Duration>>,
    cursor: Mutex<Point>,
}

impl WinSink {
    fn new(env: FixedEnv) -> Self {
        Self {
            env,
            tr: Mutex::new(Translator::default()),
            batches: Mutex::new(Vec::new()),
            waits: Mutex::new(Vec::new()),
            cursor: Mutex::new(Point::ZERO),
        }
    }

    fn take(&self) -> Vec<WinInput> {
        std::mem::take(&mut *self.batches.lock().unwrap()).into_iter().flatten().collect()
    }

    fn take_shown(&self) -> Vec<String> {
        self.take().iter().map(show).collect()
    }
}

impl EventSink for WinSink {
    fn post(&self, event: &SynthEvent) -> Result<()> {
        let mut out = Vec::new();
        let wait = self.tr.lock().unwrap().translate(event, &self.env, &mut out)?;
        if !wait.is_zero() {
            self.waits.lock().unwrap().push(wait);
            self.env.advance(wait.as_millis() as u64);
        }
        if let SynthEvent::Mouse(m) = event {
            *self.cursor.lock().unwrap() = m.at;
        }
        self.batches.lock().unwrap().push(out);
        Ok(())
    }

    fn sleep(&self, duration: Duration) {
        self.env.advance(duration.as_millis() as u64);
    }

    fn cursor_position(&self) -> Result<Point> {
        Ok(*self.cursor.lock().unwrap())
    }

    /// What `VkKeyScanEx` returns on the US layout, as the Windows sink converts it.
    fn layout_lookup(&self, c: char) -> Option<KeyStroke> {
        let ks = us_ansi_lookup(c)?;
        let wk = keys::from_keycode(ks.code)?;
        Some(KeyStroke::new(WIN_VK_BASE | wk.vk, ks.mods))
    }
}

fn driver() -> Driver<WinSink> {
    Driver::with_sink(
        WinSink::new(FixedEnv::default()),
        InputConfig { timing: Timing::ZERO, ..InputConfig::default() },
    )
}

/// Compact rendering: `vk:down`, `vk:up` (hex), `U+xxxx:down`, `mouse <flags> x,y data`.
fn show(i: &WinInput) -> String {
    match *i {
        WinInput::Key { vk, scan, flags } => {
            let dir = if flags & KEYEVENTF_KEYUP != 0 { "up" } else { "down" };
            let ext = if flags & KEYEVENTF_EXTENDEDKEY != 0 { "+e" } else { "" };
            if flags & KEYEVENTF_UNICODE != 0 {
                format!("U+{scan:04X}:{dir}")
            } else {
                format!("{vk:#04x}{ext}:{dir}")
            }
        }
        WinInput::Mouse { dx, dy, data, flags } => {
            let mut names = Vec::new();
            for (bit, name) in [
                (MOUSEEVENTF_MOVE, "move"),
                (MOUSEEVENTF_LEFTDOWN, "ldown"),
                (MOUSEEVENTF_LEFTUP, "lup"),
                (MOUSEEVENTF_RIGHTDOWN, "rdown"),
                (MOUSEEVENTF_RIGHTUP, "rup"),
                (MOUSEEVENTF_MIDDLEDOWN, "mdown"),
                (MOUSEEVENTF_MIDDLEUP, "mup"),
                (MOUSEEVENTF_XDOWN, "xdown"),
                (MOUSEEVENTF_XUP, "xup"),
                (MOUSEEVENTF_WHEEL, "wheel"),
                (MOUSEEVENTF_HWHEEL, "hwheel"),
            ] {
                if flags & bit != 0 {
                    names.push(name);
                }
            }
            if flags & MOUSEEVENTF_ABSOLUTE != 0 {
                assert_ne!(flags & MOUSEEVENTF_VIRTUALDESK, 0, "absolute input must span the virtual desk");
                format!("{} {dx},{dy} {data}", names.join("|"))
            } else {
                format!("{} {data}", names.join("|"))
            }
        }
    }
}

fn abs(x: i32, y: i32) -> String {
    let m = super::super::coords::ScreenMap::single(1920, 1080, 96);
    let (nx, ny) = m.normalize(x, y);
    format!("{nx},{ny}")
}

#[test]
fn cmd_s_is_ctrl_s() {
    let d = driver();
    d.key_chord("cmd+s".parse().unwrap()).unwrap();
    assert_eq!(d.sink().take_shown(), ["0x11:down", "0x53:down", "0x53:up", "0x11:up"]);
    d.key_chord("ctrl+shift+t".parse().unwrap()).unwrap();
    assert_eq!(
        d.sink().take_shown(),
        ["0x11:down", "0x10:down", "0x54:down", "0x54:up", "0x10:up", "0x11:up"]
    );
    d.key_chord("alt+f4".parse().unwrap()).unwrap();
    assert_eq!(d.sink().take_shown(), ["0x12:down", "0x73:down", "0x73:up", "0x12:up"]);
}

#[test]
fn cmd_and_ctrl_share_one_ctrl_press() {
    let d = driver();
    d.key_chord("cmd+ctrl+a".parse().unwrap()).unwrap();
    assert_eq!(d.sink().take_shown(), ["0x11:down", "0x41:down", "0x41:up", "0x11:up"]);
    // Held separately: Ctrl goes up only after both are released.
    d.key_down(Key::Control, Modifiers::NONE).unwrap();
    d.key_down(Key::Command, Modifiers::NONE).unwrap();
    d.key_up(Key::Control, Modifiers::NONE).unwrap();
    assert_eq!(d.sink().take_shown(), ["0x11:down"]);
    d.key_up(Key::Command, Modifiers::NONE).unwrap();
    assert_eq!(d.sink().take_shown(), ["0x11:up"]);
    assert_eq!(d.sink().tr.lock().unwrap().held_roles(), 0);
}

#[test]
fn windows_key_chord() {
    let d = driver();
    d.key_down(windows_key(), Modifiers::NONE).unwrap();
    d.key_chord(KeyChord::from(Key::Char('r'))).unwrap();
    d.key_up(windows_key(), Modifiers::NONE).unwrap();
    assert_eq!(d.sink().take_shown(), ["0x5b+e:down", "0x52:down", "0x52:up", "0x5b+e:up"]);
}

#[test]
fn navigation_keys_are_extended() {
    let d = driver();
    for k in ["left", "home", "page_down", "forward_delete", "insert"] {
        d.key_chord(k.parse().unwrap()).unwrap();
    }
    assert_eq!(
        d.sink().take_shown(),
        [
            "0x25+e:down",
            "0x25+e:up",
            "0x24+e:down",
            "0x24+e:up",
            "0x22+e:down",
            "0x22+e:up",
            "0x2e+e:down",
            "0x2e+e:up",
            "0x2d+e:down",
            "0x2d+e:up"
        ]
    );
    d.key_chord(crate::keycode::parse_chord("kp_enter").unwrap()).unwrap();
    d.key_chord(crate::keycode::parse_chord("kp_5").unwrap()).unwrap();
    assert_eq!(d.sink().take_shown(), ["0x0d+e:down", "0x0d+e:up", "0x65:down", "0x65:up"]);
}

#[test]
fn shifted_characters_press_shift() {
    let d = driver();
    d.key_chord(KeyChord::from(Key::Char('A'))).unwrap();
    d.key_chord("cmd+?".parse().unwrap()).unwrap();
    assert_eq!(
        d.sink().take_shown(),
        [
            "0x10:down",
            "0x41:down",
            "0x41:up",
            "0x10:up",
            "0x10:down",
            "0x11:down",
            "0xbf:down",
            "0xbf:up",
            "0x11:up",
            "0x10:up"
        ]
    );
}

#[test]
fn characters_off_the_layout_go_out_as_unicode() {
    let d = driver();
    d.key_chord(KeyChord::from(Key::Char('é'))).unwrap();
    assert_eq!(d.sink().take_shown(), ["U+00E9:down", "U+00E9:up"]);
}

#[test]
fn text_is_unicode_with_real_return_and_tab() {
    let d = driver();
    d.type_text("hi😀\n\tx").unwrap();
    assert_eq!(
        d.sink().take_shown(),
        [
            "U+0068:down",
            "U+0068:up",
            "U+0069:down",
            "U+0069:up",
            "U+D83D:down",
            "U+D83D:up",
            "U+DE00:down",
            "U+DE00:up",
            "0x0d:down",
            "0x0d:up",
            "0x09:down",
            "0x09:up",
            "U+0078:down",
            "U+0078:up"
        ]
    );
}

#[test]
fn text_batches_follow_the_chunker() {
    let d = driver();
    let text = "a".repeat(45);
    d.type_text(&text).unwrap();
    let batches = std::mem::take(&mut *d.sink().batches.lock().unwrap());
    let sizes: Vec<usize> = batches.iter().filter(|b| !b.is_empty()).map(Vec::len).collect();
    assert_eq!(sizes, [40, 40, 10], "20 units per event, a down/up pair per unit");
}

#[test]
fn layout_keycode_typing_uses_real_keys() {
    let d = driver();
    d.update_config(|c| c.text.layout_keycodes = true);
    d.type_text("aB").unwrap();
    assert_eq!(
        d.sink().take_shown(),
        ["0x41:down", "0x41:up", "0x10:down", "0x42:down", "0x10:up", "0x10:down", "0x42:up", "0x10:up"],
        "Shift is pressed around each flags-only key event"
    );
}

#[test]
fn positional_raw_keys_follow_the_layout() {
    // AZERTY: the key at the US 'Q' position is 'A' and vice versa.
    let env = FixedEnv { layout: vec![(0x10, 0x41), (0x1E, 0x51)], ..FixedEnv::default() };
    let d =
        Driver::with_sink(WinSink::new(env), InputConfig { timing: Timing::ZERO, ..InputConfig::default() });
    d.key_chord(KeyChord::from(Key::Raw(crate::keycode::kvk::ANSI_Q))).unwrap();
    assert_eq!(d.sink().take_shown(), ["0x41:down", "0x41:up"]);
}

#[test]
fn click_carries_position_on_every_record() {
    let d = driver();
    d.click(Point::new(100.0, 50.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    let a = abs(100, 50);
    assert_eq!(
        d.sink().take_shown(),
        [format!("move {a} 0"), format!("move|ldown {a} 0"), format!("move|lup {a} 0")]
    );
}

#[test]
fn double_click_needs_no_wait_but_two_single_clicks_do() {
    let d = driver();
    d.click(Point::new(10.0, 10.0), MouseButton::Left, 2, Modifiers::NONE).unwrap();
    assert!(d.sink().waits.lock().unwrap().is_empty());
    // A separate single click on the same spot right away would join into a triple click.
    d.click(Point::new(11.0, 10.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    assert_eq!(*d.sink().waits.lock().unwrap(), [Duration::from_millis(501 + TICK_SLACK_MS)]);
    // Far enough away, or after the double-click time: no wait.
    d.sink().waits.lock().unwrap().clear();
    d.click(Point::new(300.0, 10.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    d.sink().env.advance(600);
    d.click(Point::new(300.0, 10.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    d.click(Point::new(300.0, 10.0), MouseButton::Right, 1, Modifiers::NONE).unwrap();
    assert!(d.sink().waits.lock().unwrap().is_empty());
    // Opting out.
    d.sink().tr.lock().unwrap().options.separate_single_clicks = false;
    d.click(Point::new(300.0, 10.0), MouseButton::Right, 1, Modifiers::NONE).unwrap();
    assert!(d.sink().waits.lock().unwrap().is_empty());
}

#[test]
fn buttons_and_swapped_buttons() {
    let d = driver();
    for (b, down, up) in [
        (MouseButton::Right, "rdown", "rup"),
        (MouseButton::Middle, "mdown", "mup"),
        (MouseButton::Other(3), "xdown", "xup"),
    ] {
        d.click(Point::new(5.0, 5.0), b, 1, Modifiers::NONE).unwrap();
        let shown = d.sink().take_shown();
        assert!(shown[1].starts_with(&format!("move|{down} ")), "{shown:?}");
        assert!(shown[2].starts_with(&format!("move|{up} ")), "{shown:?}");
    }
    d.mouse_down(Point::new(5.0, 5.0), MouseButton::Other(4), 1, Modifiers::NONE).unwrap();
    assert!(d.sink().take_shown()[0].ends_with(" 2"), "XBUTTON2");
    d.mouse_up(Point::new(5.0, 5.0), MouseButton::Other(4), 1, Modifiers::NONE).unwrap();
    d.sink().take();
    assert!(matches!(
        d.mouse_down(Point::new(5.0, 5.0), MouseButton::Other(5), 1, Modifiers::NONE),
        Err(Error::Unsupported(_))
    ));
    assert!(d.held().buttons.is_empty());

    let env = FixedEnv { swapped: true, ..FixedEnv::default() };
    let d =
        Driver::with_sink(WinSink::new(env), InputConfig { timing: Timing::ZERO, ..InputConfig::default() });
    d.click(Point::new(5.0, 5.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    assert!(d.sink().take_shown()[1].starts_with("move|rdown"), "left means primary");
}

#[test]
fn click_modifiers_are_pressed_around_the_click() {
    let d = driver();
    d.click(Point::new(1.0, 1.0), MouseButton::Left, 1, Modifiers::SHIFT).unwrap();
    let shown = d.sink().take_shown();
    assert_eq!(shown.len(), 7, "{shown:?}");
    assert_eq!(
        &shown[1..4].iter().map(|s| s.split(' ').next().unwrap()).collect::<Vec<_>>(),
        &["0x10:down", "move|ldown", "0x10:up"]
    );
    // With click_modifier_keys the driver holds Shift itself: no per-event wrapping.
    d.update_config(|c| c.click_modifier_keys = true);
    d.click(Point::new(1.0, 1.0), MouseButton::Left, 1, Modifiers::CMD).unwrap();
    let shown: Vec<String> =
        d.sink().take_shown().iter().map(|s| s.split(' ').next().unwrap().to_string()).collect();
    assert_eq!(shown, ["move", "0x11:down", "move|ldown", "move|lup", "0x11:up"]);
}

#[test]
fn drags_move_with_the_button_held() {
    let d = driver();
    d.drag(
        &[Point::new(0.0, 0.0), Point::new(50.0, 0.0), Point::new(100.0, 0.0)],
        MouseButton::Left,
        Duration::ZERO,
    )
    .unwrap();
    let shown: Vec<String> =
        d.sink().take_shown().iter().map(|s| s.split(' ').next().unwrap().to_string()).collect();
    assert_eq!(shown, ["move", "move|ldown", "move", "move", "move|lup"]);
    let raw = d.sink().take();
    assert!(raw.is_empty());
    d.mouse_move(Point::new(3.0, 4.0)).unwrap();
    let WinInput::Mouse { flags, .. } = d.sink().take()[0] else { panic!() };
    assert_ne!(flags & MOUSEEVENTF_MOVE_NOCOALESCE, 0);
}

#[test]
fn scroll_converts_points_to_wheel_units() {
    let d = driver();
    // Positive dy reveals content below: the wheel turns toward the user (negative).
    d.scroll(None, 0.0, 100.0).unwrap();
    assert_eq!(d.sink().take_shown(), ["wheel -120"]);
    d.scroll(None, 50.0, -10.0).unwrap();
    assert_eq!(d.sink().take_shown(), ["wheel 12", "hwheel 60"]);
    // Fractions carry over.
    for _ in 0..5 {
        d.scroll(None, 0.0, 0.25).unwrap();
    }
    let total: i32 = d
        .sink()
        .take()
        .iter()
        .map(|i| match i {
            WinInput::Mouse { data, .. } => *data,
            _ => 0,
        })
        .sum();
    assert_eq!(total, -1, "1.25 points = 1.5 units, 1 whole so far");
}

#[test]
fn whole_notch_mode_and_accumulator() {
    let opts = TranslateOptions { whole_notches: true, ..TranslateOptions::default() };
    let mut acc = WheelAccumulator::default();
    assert_eq!(acc.take(-60, 0, &opts), (0, 0));
    assert_eq!(acc.take(-60, 0, &opts), (-120, 0));
    assert_eq!(acc.take(250, 0, &opts), (240, 0));
    assert_eq!(acc.take(0, 100, &opts), (0, -120), "positive wheel_x reveals the left: HWHEEL negative");
    acc.reset();
    assert_eq!(acc, WheelAccumulator::default());
}

#[test]
fn media_and_caps_lock() {
    let d = driver();
    d.key_chord(KeyChord::from(Key::VolumeUp)).unwrap();
    d.key_chord(KeyChord::from(Key::CapsLock)).unwrap();
    assert_eq!(d.sink().take_shown(), ["0xaf+e:down", "0xaf+e:up", "0x14:down", "0x14:up"]);
    assert!(matches!(d.key_chord(KeyChord::from(Key::BrightnessUp)), Err(Error::Unsupported(_))));
    assert!(d.held().is_empty());
    // Fn is accepted and sends nothing.
    d.key_chord("fn+left".parse().unwrap()).unwrap();
    assert_eq!(d.sink().take_shown(), ["0x25+e:down", "0x25+e:up"]);
}

#[test]
fn native_virtual_keys_pass_through() {
    let d = driver();
    d.key_chord(KeyChord::from(keys::win_vk_key(vk::APPS as u8))).unwrap();
    assert_eq!(d.sink().take_shown(), ["0x5d+e:down", "0x5d+e:up"]);
}

#[test]
fn release_all_releases_every_role() {
    let d = driver();
    d.key_down(Key::Char('x'), Modifiers { cmd: true, alt: true, shift: true, ..Modifiers::NONE }).unwrap();
    d.mouse_down(Point::new(1.0, 1.0), MouseButton::Right, 1, Modifiers::NONE).unwrap();
    d.sink().take();
    d.release_all().unwrap();
    let shown: Vec<String> =
        d.sink().take_shown().iter().map(|s| s.split(' ').next().unwrap().to_string()).collect();
    assert_eq!(shown, ["0x58:up", "0x11:up", "0x10:up", "0x12:up", "move|rup"]);
    assert_eq!(d.sink().tr.lock().unwrap().held_roles(), 0);
}

#[test]
fn paste_presses_ctrl_v() {
    let d = driver();
    d.set_pasteboard(Some(std::sync::Arc::new(MemoryPasteboard::with_text("theirs"))));
    d.update_config(|c| {
        c.text.strategy = crate::config::TextStrategy::Paste(crate::config::PasteOptions {
            min_chars: 1,
            ..Default::default()
        })
    });
    d.type_text("hello").unwrap();
    assert_eq!(d.sink().take_shown(), ["0x11:down", "0x56:down", "0x56:up", "0x11:up"]);
}

#[test]
fn translator_reset_forgets_held_roles() {
    let env = FixedEnv::default();
    let mut tr = Translator::default();
    let mut out = Vec::new();
    let down = SynthEvent::Key(KeyEvent {
        kind: EventType::FlagsChanged,
        keycode: kvk::SHIFT,
        down: true,
        flags: crate::event::Flags::SHIFT,
        unicode: None,
    });
    tr.translate(&down, &env, &mut out).unwrap();
    assert_eq!(tr.held_roles(), Role::Shift.bit());
    tr.reset();
    assert_eq!(tr.held_roles(), 0);
    // An untracked release still goes out.
    out.clear();
    let up = SynthEvent::Key(KeyEvent {
        down: false,
        ..match down {
            SynthEvent::Key(k) => k,
            _ => unreachable!(),
        }
    });
    tr.translate(&up, &env, &mut out).unwrap();
    assert_eq!(out.len(), 1);
}
