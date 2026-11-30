//! Measurements of the VNC path against a live guest. Sends real input INTO THE GUEST.
//!
//! ```text
//! CU_OSWORLD_URL=http://127.0.0.1:25000 CU_OSWORLD_VNC=127.0.0.1:25900 \
//!     cargo run -p cu-osworld --release --example vnc_live -- <command>
//! ```
//!
//! Commands: `capture`, `idle [seconds]`, `keys`, `pointer`, `latency`, `a11y`, `all`, and the
//! narrower experiments `raw`, `probe`, `wheel`, `mix`, plus `shot <path>` and `escape`.
//! `docs/vnc.md` records what they printed on the development machine. The key and pointer
//! commands start a small recorder window in the guest (`recorder.py`, nothing is installed).

use std::sync::Arc;
use std::time::{Duration, Instant};

use cu_core::{
    Backend, CaptureOptions, InputDriver, Key, KeyChord, Modifiers, MouseButton, Point, Rect, TreeOptions,
};
use cu_osworld::vnc::proto::{self, button};
use cu_osworld::vnc::{Pacing, VncClient, VncInput};
use cu_osworld::Guest;
use serde_json::Value;

const RECORDER: &str = include_str!("recorder.py");

type Res<T> = Result<T, Box<dyn std::error::Error>>;

struct Live {
    url: String,
    guest: Arc<Guest>,
    vnc: Arc<VncClient>,
    http: Backend,
    fast: Backend,
}

/// The default pacing with both buckets set to `burst` events, then one per `micros`.
fn pace(burst: u32, micros: u64) -> Pacing {
    let interval = Duration::from_micros(micros);
    Pacing {
        key_burst: burst,
        key_interval: interval,
        pointer_burst: burst,
        pointer_interval: interval,
        // Never hand text to the HTTP helper: these runs measure the VNC keyboard.
        http_type_start: Duration::from_secs(3600),
        ..Pacing::default()
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// min / median / p90 / max of a set of durations, in milliseconds.
fn stats(mut samples: Vec<Duration>) -> String {
    if samples.is_empty() {
        return "no samples".into();
    }
    samples.sort();
    let at = |q: f64| ms(samples[((samples.len() - 1) as f64 * q).round() as usize]);
    format!(
        "min {:.3}  median {:.3}  p90 {:.3}  max {:.3} ms  (n={})",
        at(0.0),
        at(0.5),
        at(0.9),
        at(1.0),
        samples.len()
    )
}

impl Live {
    fn sh(&self, script: &str) -> Res<String> {
        let out = self.guest.execute(&["bash", "-c", script])?;
        if out.returncode != 0 {
            return Err(format!("guest command failed ({}): {}", out.returncode, out.stderr.trim()).into());
        }
        Ok(out.stdout)
    }

    fn input(&self, pacing: Pacing) -> VncInput {
        VncInput::new(self.vnc.clone(), self.guest.clone()).with_pacing(pacing)
    }

    /// Lines the recorder has logged so far.
    fn log(&self) -> Res<Vec<Value>> {
        let text = self.sh("cat /tmp/cu_rec.log 2>/dev/null || true")?;
        Ok(text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
    }

    fn typed(&self) -> Res<String> {
        self.sh("cat /tmp/cu_rec.txt 2>/dev/null || true")
    }

    /// (Re)start the recorder window; returns the text view's and the event area's bounds.
    fn recorder(&self) -> Res<(Rect, Rect)> {
        let encoded = cu_image::base64::encode(RECORDER.as_bytes());
        self.sh(&format!(
            "kill $(cat /tmp/cu_rec.pid 2>/dev/null) 2>/dev/null; sleep 0.3; rm -f /tmp/cu_rec.log /tmp/cu_rec.txt; \
             echo {encoded} | base64 -d > /tmp/cu_rec_window.py; \
             (nohup python3 /tmp/cu_rec_window.py >/tmp/cu_rec.out 2>&1 & echo $! > /tmp/cu_rec.pid); \
             for i in $(seq 50); do grep -q area /tmp/cu_rec.log 2>/dev/null && break; sleep 0.2; done; \
             wmctrl -a cu-recorder; sleep 0.5"
        ))?;
        let mut text = None;
        let mut area = None;
        for line in self.log()? {
            if line["kind"] == "geom" {
                let f = |k: &str| line[k].as_f64().unwrap_or(0.0);
                let rect = Rect::new(f("x"), f("y"), f("w"), f("h"));
                if line["widget"] == "text" {
                    text = Some(rect);
                } else {
                    area = Some(rect);
                }
            }
        }
        Ok((text.ok_or("recorder did not start")?, area.ok_or("recorder did not start")?))
    }

    /// Press and release, slowly, every key the tests use: a key whose release was dropped
    /// by a full HID queue stays down in the guest until it is pressed again.
    fn unstick(&self) -> Res<()> {
        let keys = "abcdefghijklmnopqrstuvwxyz0123456789`-=[]\\;',./ ".chars().map(|c| c as u32);
        for keysym in keys.chain([0xffe1, 0xffe3, 0xffe9, 0xff0d, 0xff08]) {
            self.vnc.send(&proto::key_event(keysym, true))?;
            std::thread::sleep(Duration::from_millis(4));
            self.vnc.send(&proto::key_event(keysym, false))?;
            std::thread::sleep(Duration::from_millis(4));
        }
        std::thread::sleep(Duration::from_millis(500));
        Ok(())
    }

    fn clear_text(&self, input: &VncInput, text: Rect) -> Res<()> {
        input.click(text.center(), MouseButton::Left, 1, Modifiers::NONE)?;
        input.key_chord(KeyChord::new(Key::Char('a'), Modifiers::CTRL))?;
        input.key_chord(Key::Delete.into())?;
        self.vnc.wait_stable(Duration::from_millis(150), Duration::from_secs(2));
        Ok(())
    }
}

fn capture(live: &Live) -> Res<()> {
    println!("## capture");
    let started = Instant::now();
    let fresh = VncClient::connect(live.vnc.addr(), Duration::from_secs(10))?;
    println!("connect + first full frame (raw, 1920x1080): {:.1} ms", ms(started.elapsed()));
    drop(fresh);

    let options = CaptureOptions::default();
    // Hot: polling as a settle loop does.
    let mut hot = Vec::new();
    for _ in 0..2000 {
        let t = Instant::now();
        let frame = live.fast.screen.capture(&options)?;
        hot.push(t.elapsed());
        std::hint::black_box(frame);
        std::thread::sleep(Duration::from_millis(2));
    }
    println!("VNC capture, polled every 2 ms:        {}", stats(hot));
    // Cold: nothing has talked to the server for a while, QEMU's refresh timer has backed off.
    let mut cold = Vec::new();
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(2500));
        let t = Instant::now();
        std::hint::black_box(live.fast.screen.capture(&options)?);
        cold.push(t.elapsed());
    }
    println!("VNC capture after 2.5 s of silence:    {}", stats(cold));
    // Changed screen: the copy of a new framebuffer.
    let input = live.input(Pacing::default());
    let mut changed = Vec::new();
    for i in 0..20 {
        let before = live.vnc.sequence();
        input.mouse_move(Point::new(300.0 + f64::from(i) * 40.0, 12.0))?;
        input.click(Point::new(960.0, 12.0), MouseButton::Left, 1, Modifiers::NONE)?;
        live.vnc.wait_change(before, Duration::from_millis(1500));
        let t = Instant::now();
        std::hint::black_box(live.fast.screen.capture(&options)?);
        changed.push(t.elapsed());
        live.vnc.wait_stable(Duration::from_millis(200), Duration::from_secs(2));
    }
    input.key_chord(Key::Escape.into())?;
    println!("VNC capture of a changed screen:       {}", stats(changed));
    let scaled = CaptureOptions { max_dimension: Some(1280), ..Default::default() };
    let mut s = Vec::new();
    for _ in 0..20 {
        let t = Instant::now();
        std::hint::black_box(live.fast.screen.capture(&scaled)?);
        s.push(t.elapsed());
    }
    println!("VNC capture, max_dimension 1280 (cached when unchanged): {}", stats(s));

    let mut http = Vec::new();
    for _ in 0..8 {
        let t = Instant::now();
        std::hint::black_box(live.http.screen.capture(&options)?);
        http.push(t.elapsed());
    }
    println!("HTTP capture (GET /screenshot + PNG decode): {}", stats(http));
    Ok(())
}

fn idle(live: &Live, seconds: u64) -> Res<()> {
    println!("## idle screen for {seconds} s: every change the server reports");
    let started = Instant::now();
    let mut sequence = live.vnc.sequence();
    let mut count = 0;
    while started.elapsed() < Duration::from_secs(seconds) {
        if !live.vnc.is_connected() {
            println!("  +{:8.1} ms  connection down", ms(started.elapsed()));
            live.vnc.wait_connected(Duration::from_secs(30));
            println!("  +{:8.1} ms  connection up again", ms(started.elapsed()));
        }
        if let Some(d) = live.vnc.wait_change(sequence, Duration::from_millis(500)) {
            count += 1;
            if count <= 40 {
                println!("  +{:8.1} ms  seq {}  {:?}", ms(started.elapsed()), d.sequence, d.rect);
            }
            sequence = d.sequence;
        }
    }
    println!("{count} changes in {seconds} s; connections made: {}", live.vnc.connections());
    Ok(())
}

fn common_prefix(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

fn printable() -> String {
    (' '..='~').collect()
}

fn keys(live: &Live) -> Res<()> {
    println!("## keyboard");
    let (text, area) = live.recorder()?;
    println!("recorder: text {text:?} area {area:?}");
    let default = live.input(Pacing::default());
    default.click(text.center(), MouseButton::Left, 1, Modifiers::NONE)?;
    live.unstick()?;

    // Every printable ASCII character.
    live.clear_text(&default, text)?;
    default.type_text(&printable())?;
    live.vnc.wait_stable(Duration::from_millis(200), Duration::from_secs(3));
    let got = live.typed()?;
    println!(
        "printable ASCII (95 chars): {}",
        if got == printable() { "exact".into() } else { format!("MISMATCH {got:?}") }
    );

    // How fast can keys go? 600 characters, mixed case, at various pacings.
    let sample: String =
        "The quick brown fox jumps over the lazy dog 0123456789 (A-Z)! ".chars().cycle().take(300).collect();
    for (burst, gap_us) in
        [(8u32, 15_000u64), (8, 12_000), (12, 12_000), (8, 11_000), (8, 10_000), (8, 8_000)]
    {
        let input = live.input(pace(burst, gap_us));
        live.clear_text(&default, text)?;
        let t = Instant::now();
        input.type_text(&sample)?;
        let sent = t.elapsed();
        let settle = live.vnc.wait_stable(Duration::from_millis(400), Duration::from_secs(20));
        let got = live.typed()?;
        let verdict = if got == sample {
            "exact".to_string()
        } else {
            format!("WRONG after {} chars ({} arrived)", common_prefix(&got, &sample), got.chars().count())
        };
        println!(
            "300 chars (646 scancodes), burst {burst} then one per {:5.2} ms: sent in {:7.1} ms, screen quiet after {:7.1} ms  -> {verdict}",
            gap_us as f64 / 1000.0,
            ms(sent),
            ms(sent + settle.waited) - 400.0,
        );
        if got != sample {
            // A lost key release leaves the key held in the guest; tap everything once.
            live.unstick()?;
        }
    }

    // Does anything beyond ASCII arrive when sent as a keysym?
    live.clear_text(&default, text)?;
    for (name, keysym) in [
        ("eacute (Latin-1 keysym)", 0xe9u32),
        ("EuroSign", 0x20ac),
        ("U+00E9 as Unicode keysym", 0x0100_00e9),
        ("U+4F60 as Unicode keysym", 0x0100_4f60),
    ] {
        let mut wire = proto::key_event(keysym, true).to_vec();
        wire.extend_from_slice(&proto::key_event(keysym, false));
        live.vnc.send(&wire)?;
        std::thread::sleep(Duration::from_millis(300));
        println!("keysym {name}: text is now {:?}", live.typed()?);
    }
    // ... and through type_text, which hands those characters to the HTTP helper.
    live.clear_text(&default, text)?;
    let mixed = "naïve café — 你好 €5 ok";
    let t = Instant::now();
    default.type_text(mixed)?;
    let took = t.elapsed();
    live.vnc.wait_stable(Duration::from_millis(300), Duration::from_secs(5));
    let got = live.typed()?;
    println!(
        "type_text({mixed:?}) in {:.0} ms -> {}",
        ms(took),
        if got == mixed { "exact".into() } else { format!("MISMATCH {got:?}") }
    );

    // Named keys and chords, as seen by GTK.
    default.click(area.center(), MouseButton::Left, 1, Modifiers::NONE)?;
    std::thread::sleep(Duration::from_millis(200));
    let mark = live.log()?.len();
    let chords = [
        "Return",
        "Tab",
        "space",
        "backspace",
        "forward_delete",
        "Escape",
        "left",
        "right",
        "up",
        "down",
        "home",
        "end",
        "page_up",
        "page_down",
        "insert",
        "F1",
        "F5",
        "F12",
        "ctrl+a",
        "ctrl+shift+t",
        "alt+x",
        "shift+tab",
        "ctrl+plus",
        "ctrl+minus",
        "shift+left",
        "alt+shift+x",
    ];
    for chord in chords {
        default.key_chord(chord.parse::<KeyChord>()?)?;
        std::thread::sleep(Duration::from_millis(60));
    }
    std::thread::sleep(Duration::from_millis(300));
    let seen: Vec<String> = live.log()?[mark..]
        .iter()
        .filter(|e| e["kind"] == "key")
        .map(|e| {
            format!("{}/{:x}", e["name"].as_str().unwrap_or("?"), e["state"].as_u64().unwrap_or(0) & 0x4d)
        })
        .collect();
    println!("chords sent: {chords:?}");
    println!("key presses GTK saw (name/modifier state: 1 shift, 4 ctrl, 8 alt, 40 super): {seen:?}");
    default.release_all()?;
    Ok(())
}

fn count(log: &[Value], kind: &str) -> usize {
    log.iter().filter(|e| e["kind"] == kind).count()
}

fn pointer(live: &Live) -> Res<()> {
    println!("## pointer");
    let (_text, area) = live.recorder()?;
    let default = live.input(Pacing::default());
    let c = area.center();

    // Clicks: position, button, multi-click recognition.
    for gap_ms in [0u64, 10, 20, 26, 30, 40] {
        let input = live.input(Pacing { repress_gap: Duration::from_millis(gap_ms), ..Pacing::default() });
        let mark = live.log()?.len();
        for i in 0..10 {
            input.click(
                Point::new(c.x - 300.0 + f64::from(i) * 60.0, c.y),
                MouseButton::Left,
                2,
                Modifiers::NONE,
            )?;
            std::thread::sleep(Duration::from_millis(600)); // past the double-click time
        }
        std::thread::sleep(Duration::from_millis(300));
        let log = live.log()?;
        let presses: Vec<&Value> = log[mark..].iter().filter(|e| e["kind"] == "press").collect();
        let singles = presses.iter().filter(|e| e["type"] == 4).count();
        let doubles = presses.iter().filter(|e| e["type"] == 5).count();
        let right_place =
            presses.iter().filter(|e| e["y"].as_f64().map(f64::round) == Some(c.y.round())).count();
        println!("10 double clicks, {gap_ms:2} ms between the two: {singles} presses, {doubles} recognised as double, {right_place} at the right y, {} releases", count(&log[mark..], "release"));
    }

    // Rapid single clicks at different places: does every one arrive, where it was aimed?
    for gap_ms in [0u64, 26, 30, 40] {
        let input = live.input(Pacing { repress_gap: Duration::from_millis(gap_ms), ..Pacing::default() });
        let mark = live.log()?.len();
        let t = Instant::now();
        for i in 0..40 {
            input.click(
                Point::new(c.x - 400.0 + f64::from(i) * 20.0, c.y + 50.0),
                MouseButton::Right,
                1,
                Modifiers::NONE,
            )?;
        }
        let sent = t.elapsed();
        std::thread::sleep(Duration::from_millis(800));
        let log = live.log()?;
        let presses: Vec<&Value> = log[mark..].iter().filter(|e| e["kind"] == "press").collect();
        let placed = presses
            .iter()
            .enumerate()
            .filter(|(i, e)| {
                e["x"].as_f64().map(f64::round) == Some((c.x - 400.0 + *i as f64 * 20.0).round())
                    && e["button"] == 3
            })
            .count();
        println!("40 right clicks back to back, {gap_ms:2} ms from release to the next press, sent in {:.1} ms: {} presses, {placed} in order at the aimed x, {} releases", ms(sent), presses.len(), count(&log[mark..], "release"));
    }

    // Wheel: ten times five notches down, then the same up, with nothing in between.
    for (burst, gap_us) in [(8u32, 0u64), (8, 250), (8, 1000), (8, 2000), (8, 4000), (2, 4000)] {
        let input = live.input(pace(burst, gap_us));
        let mark = live.log()?.len();
        let t = Instant::now();
        for _ in 0..10 {
            input.scroll(Some(c), 0.0, 40.0 * 5.0)?;
        }
        for _ in 0..10 {
            input.scroll(Some(c), 0.0, -40.0 * 5.0)?;
        }
        let sent = t.elapsed();
        std::thread::sleep(Duration::from_millis(800));
        let log = live.log()?;
        let scrolls: Vec<&Value> = log[mark..].iter().filter(|e| e["kind"] == "scroll").collect();
        // Discrete events carry a direction (0 up, 1 down); smooth ones (4) a delta.
        let total = |direction: i64, sign: f64| -> f64 {
            scrolls
                .iter()
                .map(|e| match e["direction"].as_i64() {
                    Some(d) if d == direction => 1.0,
                    Some(4) => (e["dy"].as_f64().unwrap_or(0.0) * sign).max(0.0),
                    _ => 0.0,
                })
                .sum()
        };
        println!(
            "50 notches down + 50 up (burst {burst}, then one per {:.2} ms) sent in {:.0} ms: GTK saw {} down, {} up in {} events",
            gap_us as f64 / 1000.0,
            ms(sent),
            total(1, 1.0),
            total(0, -1.0),
            scrolls.len()
        );
    }
    // Horizontal wheel buttons straight over RFB (buttons 6 and 7).
    let mark = live.log()?.len();
    for bit in [button::WHEEL_LEFT, button::WHEEL_RIGHT] {
        for _ in 0..3 {
            live.vnc.send(&proto::pointer_event(bit, c.x as u16, c.y as u16))?;
            live.vnc.send(&proto::pointer_event(0, c.x as u16, c.y as u16))?;
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    std::thread::sleep(Duration::from_millis(500));
    let log = live.log()?;
    println!(
        "RFB buttons 6/7 (horizontal wheel), 3 each: GTK saw {} scroll events",
        count(&log[mark..], "scroll")
    );
    let mark = live.log()?.len();
    let t = Instant::now();
    default.scroll(Some(c), 80.0, 0.0)?;
    let took = t.elapsed();
    std::thread::sleep(Duration::from_millis(300));
    let log = live.log()?;
    println!(
        "scroll(dx=80) through the driver (HTTP fallback) in {:.0} ms: {} scroll events",
        ms(took),
        count(&log[mark..], "scroll")
    );

    // Motion: how many of a burst of moves survive?
    for (burst, gap_us) in [(8u32, 0u64), (8, 250), (8, 1000)] {
        let input = live.input(pace(burst, gap_us));
        let mark = live.log()?.len();
        for i in 0..100 {
            input.mouse_move(Point::new(c.x - 250.0 + f64::from(i) * 5.0, c.y - 100.0))?;
        }
        std::thread::sleep(Duration::from_millis(500));
        let log = live.log()?;
        let last =
            log[mark..].iter().rfind(|e| e["kind"] == "motion").map(|e| e["x"].as_f64().unwrap_or(0.0));
        println!(
            "100 moves, one per call (burst {burst}, then one per {:.2} ms): GTK saw {} motion events, last x {:?} (aimed {})",
            gap_us as f64 / 1000.0,
            count(&log[mark..], "motion"),
            last,
            c.x - 250.0 + 495.0
        );
    }

    // Drag: press, interpolated moves, release.
    for (hold, step, min) in [(60u64, 8u64, 200u64), (20, 4, 60), (0, 0, 0)] {
        let input = live.input(Pacing {
            drag_hold: Duration::from_millis(hold),
            drag_step: Duration::from_millis(step),
            drag_min: Duration::from_millis(min),
            ..Pacing::default()
        });
        let mark = live.log()?.len();
        let t = Instant::now();
        input.drag(
            &[Point::new(c.x - 200.0, c.y + 100.0), Point::new(c.x + 200.0, c.y + 150.0)],
            MouseButton::Left,
            Duration::ZERO,
        )?;
        let took = t.elapsed();
        std::thread::sleep(Duration::from_millis(400));
        let log = live.log()?;
        let held_moves = log[mark..]
            .iter()
            .filter(|e| e["kind"] == "motion" && e["state"].as_u64().unwrap_or(0) & 0x100 != 0)
            .count();
        let release = log[mark..]
            .iter()
            .find(|e| e["kind"] == "release")
            .map(|e| (e["x"].as_f64().unwrap_or(0.0), e["y"].as_f64().unwrap_or(0.0)));
        println!("drag 400 px (hold {hold} ms, step {step} ms) in {:.0} ms: {} press, {held_moves} moves with the button held, released at {release:?}", ms(took), count(&log[mark..], "press"));
    }
    default.release_all()?;
    Ok(())
}

/// Time `f`, then how long until the screen first changed and until it went quiet for 100 ms,
/// all counted from just before `f`.
fn act(live: &Live, f: impl FnOnce() -> cu_core::Result<()>) -> Res<(Duration, Option<Duration>, Duration)> {
    live.vnc.wait_stable(Duration::from_millis(150), Duration::from_secs(3));
    let before = live.vnc.sequence();
    let t = Instant::now();
    f()?;
    let call = t.elapsed();
    let first = live.vnc.wait_change(before, Duration::from_secs(3)).map(|_| t.elapsed());
    let settle = live.vnc.wait_stable(Duration::from_millis(100), Duration::from_secs(5));
    let _ = settle;
    Ok((call, first, t.elapsed().saturating_sub(Duration::from_millis(100))))
}

fn row(name: &str, samples: &[(Duration, Option<Duration>, Duration)]) {
    let median = |mut v: Vec<Duration>| {
        v.sort();
        v.get(v.len() / 2).map_or("     -".to_string(), |d| format!("{:6.0}", ms(*d)))
    };
    println!(
        "{name:<44} call {} ms   first damage {} ms   quiet (last change) {} ms   (n={})",
        median(samples.iter().map(|s| s.0).collect()),
        median(samples.iter().filter_map(|s| s.1).collect()),
        median(samples.iter().map(|s| s.2).collect()),
        samples.len()
    );
}

fn latency(live: &Live) -> Res<()> {
    println!("## latency: the same action over VNC and over HTTP, both observed through VNC damage");
    println!(
        "(\"quiet\" is when the screen last changed: the wait_stable return minus its 100 ms quiet period)"
    );
    let (text, area) = live.recorder()?;
    let vnc = live.input(Pacing::default());
    let http = &live.http.input;
    let c = area.center();
    let n = 12;

    // A click that repaints a large area.
    let mut a = Vec::new();
    let mut b = Vec::new();
    for i in 0..n {
        let p = Point::new(c.x + f64::from(i), c.y);
        a.push(act(live, || vnc.click(p, MouseButton::Left, 1, Modifiers::NONE))?);
        b.push(act(live, || http.click(p, MouseButton::Left, 1, Modifiers::NONE))?);
    }
    row("click (repaints the window)        VNC", &a);
    row("                                   HTTP", &b);

    // A key press that changes the text view.
    vnc.click(text.center(), MouseButton::Left, 1, Modifiers::NONE)?;
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for _ in 0..n {
        a.push(act(live, || vnc.key_chord(Key::Char('x').into()))?);
        b.push(act(live, || http.key_chord(Key::Char('x').into()))?);
    }
    row("key press (one character)          VNC", &a);
    row("                                   HTTP", &b);
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for _ in 0..n {
        a.push(act(live, || vnc.key_chord(KeyChord::new(Key::Char('a'), Modifiers::CTRL)))?);
        b.push(act(live, || http.key_chord(KeyChord::new(Key::Char('a'), Modifiers::CTRL)))?);
        vnc.key_chord(Key::Right.into())?;
    }
    row("chord ctrl+a (select all)          VNC", &a);
    row("                                   HTTP", &b);

    // Typing: time until the last character is on screen.
    for chars in [5usize, 12, 25, 50, 100] {
        let sample: String = "hello, world; this is typed text. ".chars().cycle().take(chars).collect();
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for _ in 0..4 {
            live.clear_text(&vnc, text)?;
            a.push(act(live, || vnc.type_text(&sample))?);
            let ok_a = live.typed()? == sample;
            live.clear_text(&vnc, text)?;
            b.push(act(live, || http.type_text(&sample))?);
            let ok_b = live.typed()? == sample;
            if !(ok_a && ok_b) {
                println!("  !! {chars} chars: VNC exact {ok_a}, HTTP exact {ok_b}");
            }
        }
        row(&format!("type {chars:3} chars                     VNC"), &a);
        row("                                   HTTP", &b);
    }

    // Scrolling in the recorder does not repaint; use the wheel over the text view instead.
    live.clear_text(&vnc, text)?;
    vnc.type_text(&"line\n".repeat(40))?;
    live.vnc.wait_stable(Duration::from_millis(300), Duration::from_secs(20));
    let (mut a, mut b) = (Vec::new(), Vec::new());
    // The view is at its end: scroll up, then down, alternately, each path on its own.
    for i in 0..n {
        let dy = if i % 2 == 0 { -120.0 } else { 120.0 };
        a.push(act(live, || vnc.scroll(Some(text.center()), 0.0, dy))?);
    }
    for i in 0..n {
        let dy = if i % 2 == 0 { -120.0 } else { 120.0 };
        b.push(act(live, || http.scroll(Some(text.center()), 0.0, dy))?);
    }
    row("scroll 3 notches                   VNC", &a);
    row("                                   HTTP", &b);

    // Whole steps as an agent takes them: act, wait for the result, look.
    println!("\n## one agent step: click, wait until the screen is quiet, take a screenshot");
    let options = CaptureOptions::default();
    let (mut fast, mut slow, mut slow_blind) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..8 {
        let p = Point::new(c.x + f64::from(i), c.y + 40.0);
        live.vnc.wait_stable(Duration::from_millis(150), Duration::from_secs(3));
        let t = Instant::now();
        vnc.click(p, MouseButton::Left, 1, Modifiers::NONE)?;
        live.vnc.wait_stable(Duration::from_millis(100), Duration::from_secs(5));
        std::hint::black_box(live.fast.screen.capture(&options)?);
        fast.push(t.elapsed());

        // HTTP as cu-mcp settles today: act, then screenshots until two in a row are equal.
        live.vnc.wait_stable(Duration::from_millis(150), Duration::from_secs(3));
        let t = Instant::now();
        http.click(p, MouseButton::Left, 1, Modifiers::NONE)?;
        let mut last = live.http.screen.capture(&options)?;
        loop {
            let next = live.http.screen.capture(&options)?;
            let same = next.data == last.data;
            last = next;
            if same || t.elapsed() > Duration::from_secs(10) {
                break;
            }
        }
        slow.push(t.elapsed());

        // HTTP with no settling at all: act, one screenshot.
        live.vnc.wait_stable(Duration::from_millis(150), Duration::from_secs(3));
        let t = Instant::now();
        http.click(p, MouseButton::Left, 1, Modifiers::NONE)?;
        std::hint::black_box(live.http.screen.capture(&options)?);
        slow_blind.push(t.elapsed());
    }
    println!("VNC  click + wait_stable(100 ms) + capture:            {}", stats(fast));
    println!("HTTP click + screenshots until two agree:              {}", stats(slow));
    println!("HTTP click + one screenshot (no settling):             {}", stats(slow_blind));

    // A few real UI operations, VNC input, timed by damage.
    println!("\n## click -> settled for desktop operations (VNC input; quiet period 200 ms, subtracted)");
    live.sh("kill $(cat /tmp/cu_rec.pid 2>/dev/null) 2>/dev/null; true")?;
    std::thread::sleep(Duration::from_millis(800));
    let settle = |name: &str, f: &dyn Fn() -> cu_core::Result<()>| -> Res<()> {
        let mut first = Vec::new();
        let mut done = Vec::new();
        for _ in 0..5 {
            live.vnc.wait_stable(Duration::from_millis(300), Duration::from_secs(5));
            let before = live.vnc.sequence();
            let t = Instant::now();
            f()?;
            if live.vnc.wait_change(before, Duration::from_secs(3)).is_some() {
                first.push(t.elapsed());
            }
            let s = live.vnc.wait_stable(Duration::from_millis(200), Duration::from_secs(8));
            done.push(t.elapsed().saturating_sub(Duration::from_millis(200)));
            let _ = s;
        }
        println!("{name:<40} first damage: {}", stats(first));
        println!("{:<40} settled:      {}", "", stats(done));
        Ok(())
    };
    settle("toggle the Activities overview (Super)", &|| vnc.key_chord(Key::Command.into()))?;
    live.vnc.wait_stable(Duration::from_millis(300), Duration::from_secs(5));
    // Make sure the overview is closed (five toggles leave it open).
    vnc.key_chord(Key::Command.into())?;
    settle("open / close the system menu (click)", &|| {
        vnc.click(Point::new(1865.0, 12.0), MouseButton::Left, 1, Modifiers::NONE)
    })?;
    vnc.click(Point::new(1865.0, 12.0), MouseButton::Left, 1, Modifiers::NONE)?;
    vnc.key_chord(Key::Escape.into())?;
    settle("desktop context menu (right click) + Esc", &|| {
        vnc.click(Point::new(900.0, 500.0), MouseButton::Right, 1, Modifiers::NONE)?;
        std::thread::sleep(Duration::from_millis(400));
        vnc.key_chord(Key::Escape.into())
    })?;
    vnc.release_all()?;
    Ok(())
}

fn a11y(live: &Live) -> Res<()> {
    println!("## accessibility tree (HTTP helper; VNC does not change this path)");
    let ax = cu_osworld::GuestAccessibility::new(live.guest.clone()).with_ttl(Duration::ZERO);
    let time = |f: &dyn Fn() -> Res<String>| -> Res<(Vec<Duration>, String)> {
        let mut samples = Vec::new();
        let mut note = String::new();
        for _ in 0..4 {
            let t = Instant::now();
            note = f()?;
            samples.push(t.elapsed());
        }
        Ok((samples, note))
    };
    let (ping, _) = time(&|| {
        live.guest.call_one(serde_json::json!({ "op": "ping" }))?;
        Ok(String::new())
    })?;
    println!("helper round trip with nothing to do (ping):   {}", stats(ping));
    let (exec, _) = time(&|| live.sh("true"))?;
    println!("POST /execute running `true`:                   {}", stats(exec));
    println!("in-guest imports: {}", live.sh(
        "python3 -c 'import time; t=time.time(); import json, os, subprocess, sys; a=time.time(); import pyatspi; b=time.time(); import lxml.etree; c=time.time(); import Xlib.display; d=time.time(); print(\"python start+stdlib %.0f ms (wall, from interpreter start not included), pyatspi %.0f ms, lxml %.0f ms, Xlib %.0f ms\" % ((a-t)*1e3, (b-a)*1e3, (c-b)*1e3, (d-c)*1e3))'; \
         /usr/bin/time -f 'bare python3 -c pass: %e s wall' python3 -c pass 2>&1")?.trim());

    for (app, wait) in [("chromium", 12u64), ("calc", 12), ("writer", 10)] {
        let pid = live.fast.apps.launch(app)?;
        std::thread::sleep(Duration::from_secs(wait));
        // The same screen through both capture paths.
        let capture = CaptureOptions::default();
        let (samples, note) = time(&|| {
            let png = live.guest.screenshot_png()?;
            let frame = cu_osworld::screen::frame_from_png(&png)?;
            Ok(format!("{} kB of PNG, {}x{}", png.len() / 1024, frame.width, frame.height))
        })?;
        println!("{app:<9} HTTP screenshot + decode:            {}  [{note}]", stats(samples));
        let mut vnc = Vec::new();
        for _ in 0..4 {
            std::thread::sleep(Duration::from_millis(300));
            let t = Instant::now();
            std::hint::black_box(live.fast.screen.capture(&capture)?);
            vnc.push(t.elapsed());
        }
        println!("{app:<9} VNC capture (300 ms after the last):  {}", stats(vnc));
        let options = TreeOptions::default();
        let (samples, note) = time(&|| {
            let tree = cu_core::Accessibility::tree(&ax, &options)?;
            Ok(format!("{} elements", tree.root.iter().count()))
        })?;
        println!("{app:<9} (pid {pid}) tree, visible only:       {}  [{note}]", stats(samples));
        let all = TreeOptions { visible_only: false, ..TreeOptions::default() };
        let (samples, note) = time(&|| {
            let tree = cu_core::Accessibility::tree(&ax, &all)?;
            Ok(format!("{} elements", tree.root.iter().count()))
        })?;
        println!("{app:<9} tree, everything:                    {}  [{note}]", stats(samples));
        // Where the helper spends its time, from inside the guest.
        let profile = live.sh(
            "f=$(ls -t /tmp/cu_guest_*.py | head -1); python3 - \"$f\" <<'PY'\n\
import cProfile, importlib.util, io, pstats, sys, time\n\
t0 = time.time()\n\
spec = importlib.util.spec_from_file_location('cu_guest', sys.argv[1]); m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)\n\
import pyatspi, lxml.etree\n\
t1 = time.time()\n\
app, pid = m._target_app('active')\n\
t2 = time.time()\n\
pr = cProfile.Profile(); pr.enable()\n\
xml = m.op_tree({'op': 'tree', 'target': 'active', 'visible_only': True})\n\
pr.disable()\n\
t3 = time.time()\n\
print('imports %.0f ms; find active app %.0f ms; op_tree %.0f ms; %d nodes; %d bytes of XML' % ((t1-t0)*1e3, (t2-t1)*1e3, (t3-t2)*1e3, xml.count('<') // 2 + 1, len(xml)))\n\
s = io.StringIO(); pstats.Stats(pr, stream=s).sort_stats('tottime').print_stats(8)\n\
print('\\n'.join(l for l in s.getvalue().splitlines() if l.strip())[:2400])\n\
PY",
        )?;
        println!("  in-guest profile of one read:\n    {}", profile.trim().replace('\n', "\n    "));
        let t = Instant::now();
        let official =
            live.sh("curl -s -o /dev/null -w '%{size_download} bytes' http://127.0.0.1:5000/accessibility")?;
        println!(
            "{app:<9} official GET /accessibility:          {:.0} ms ({})",
            ms(t.elapsed()),
            official.trim()
        );
        let _ = live.fast.apps.quit(pid);
        std::thread::sleep(Duration::from_secs(2));
        let input = live.input(Pacing::default());
        // LibreOffice may ask about saving; nothing was changed, but dismiss any dialog.
        let _ = input.key_chord(Key::Escape.into());
    }
    Ok(())
}

fn main() -> Res<()> {
    let url = std::env::var("CU_OSWORLD_URL").map_err(|_| "set CU_OSWORLD_URL")?;
    let addr = std::env::var("CU_OSWORLD_VNC").map_err(|_| "set CU_OSWORLD_VNC")?;
    let (fast, vnc) = cu_osworld::connect_vnc(&url, &addr)?;
    let live = Live { guest: Arc::new(Guest::new(&url)), http: cu_osworld::backend(&url), fast, vnc, url };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map(String::as_str).unwrap_or("capture");
    println!("guest {} / VNC {} ({:?})", live.url, addr, live.vnc.size());
    match command {
        "capture" => capture(&live)?,
        "idle" => idle(&live, args.get(1).and_then(|s| s.parse().ok()).unwrap_or(20))?,
        "keys" => keys(&live)?,
        "pointer" => pointer(&live)?,
        "latency" => latency(&live)?,
        "a11y" => a11y(&live)?,
        "all" => {
            capture(&live)?;
            keys(&live)?;
            pointer(&live)?;
            latency(&live)?;
            a11y(&live)?;
        }
        "mix" => {
            // Scratch experiment: short texts over VNC, alone and alternating with the HTTP helper.
            let (text, _area) = live.recorder()?;
            let vnc = live.input(Pacing::default());
            let http = &live.http.input;
            let mut bad = 0;
            for i in 0..30 {
                live.clear_text(&vnc, text)?;
                vnc.type_text("hello")?;
                live.vnc.wait_stable(Duration::from_millis(250), Duration::from_secs(3));
                let got = live.typed()?;
                if got != "hello" {
                    bad += 1;
                    println!("  VNC only, round {i}: {got:?}");
                }
            }
            println!("VNC 'hello' x30 after clear (click, ctrl+a, backspace): {bad} wrong");
            let mut bad = 0;
            for i in 0..20 {
                live.clear_text(&vnc, text)?;
                vnc.type_text("abc")?;
                http.type_text("DEF")?;
                vnc.type_text("ghi")?;
                http.key_chord(Key::Char('j').into())?;
                vnc.key_chord(Key::Char('k').into())?;
                live.vnc.wait_stable(Duration::from_millis(250), Duration::from_secs(3));
                let got = live.typed()?;
                if got != "abcDEFghijk" {
                    bad += 1;
                    println!("  alternating, round {i}: {got:?}");
                }
            }
            println!("alternating VNC / HTTP typing x20: {bad} wrong");
            let mut bad = 0;
            for i in 0..20 {
                live.clear_text(&vnc, text)?;
                vnc.type_text("ab é cd")?;
                vnc.type_text("xy")?;
                live.vnc.wait_stable(Duration::from_millis(250), Duration::from_secs(3));
                let got = live.typed()?;
                if got != "ab é cdxy" {
                    bad += 1;
                    println!("  driver, round {i}: {got:?}");
                }
            }
            println!("driver: type_text(\"ab é cd\") then type_text(\"xy\") x20: {bad} wrong");
        }
        "wheel" => {
            // Scratch experiment: when does a wheel notch arrive, relative to a move sent with it?
            let (_text, area) = live.recorder()?;
            let input = live.input(Pacing::default());
            let c = area.center();
            input.mouse_move(c)?;
            std::thread::sleep(Duration::from_millis(500));
            for notches in [1.0, 1.0, 3.0, 1.0] {
                let mark = live.log()?.len();
                input.mouse_move(Point::new(c.x + 10.0, c.y))?;
                input.scroll(None, 0.0, 40.0 * notches)?;
                input.mouse_move(Point::new(c.x + 20.0, c.y))?;
                std::thread::sleep(Duration::from_millis(1500));
                let log = live.log()?;
                let t0 = log[mark..].first().and_then(|e| e["t"].as_f64()).unwrap_or(0.0);
                let line: Vec<String> = log[mark..]
                    .iter()
                    .map(|e| {
                        format!(
                            "{}@{:.0}ms(dy={})",
                            e["kind"].as_str().unwrap_or("?"),
                            (e["t"].as_f64().unwrap_or(0.0) - t0) * 1000.0,
                            e["dy"]
                        )
                    })
                    .collect();
                println!("{notches} notch(es): {line:?}");
            }
        }
        "escape" => {
            let input = live.input(Pacing::default());
            for _ in 0..2 {
                input.key_chord(Key::Escape.into())?;
                std::thread::sleep(Duration::from_millis(300));
            }
        }
        "shot" => {
            let path = args.get(1).ok_or("shot needs a path (under target/ or a temp dir)")?;
            let frame = live.fast.screen.capture(&CaptureOptions::default())?;
            let png = cu_image::encode::encode(&frame, &cu_image::encode::EncodeOptions::png())?;
            std::fs::write(path, png)?;
            println!("wrote {path} (sequence {})", frame.sequence);
        }
        "raw" => {
            // Scratch experiment: N taps of 'a' with a fixed gap between events, counted by
            // `xinput test-xi2 --root` in the guest.
            let n: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(100);
            let gap: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1000);
            let chunk: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1);
            let (text, _area) = live.recorder()?;
            let input = live.input(Pacing::default());
            input.click(text.center(), MouseButton::Left, 1, Modifiers::NONE)?;
            live.sh("(nohup timeout 30 xinput test-xi2 --root > /tmp/xi.log 2>&1 &); sleep 1")?;
            let t = Instant::now();
            let mut wire = Vec::new();
            for i in 0..n * 2 {
                wire.extend_from_slice(&proto::key_event(0x61, i % 2 == 0));
                if (i + 1) % chunk == 0 {
                    live.vnc.send(&wire)?;
                    wire.clear();
                    std::thread::sleep(Duration::from_micros(gap));
                }
            }
            live.vnc.send(&wire)?;
            println!("sent {n} taps ({} events) in {:.0} ms", n * 2, ms(t.elapsed()));
            for _ in 0..8 {
                std::thread::sleep(Duration::from_millis(1000));
                let counts =
                    live.sh("grep -c 'RawKeyPress' /tmp/xi.log; grep -c 'RawKeyRelease' /tmp/xi.log; true")?;
                println!(
                    "  +{:6.0} ms: raw presses/releases {:?}, text {} chars",
                    ms(t.elapsed()),
                    counts.split_whitespace().collect::<Vec<_>>(),
                    live.typed()?.chars().count()
                );
            }
            live.unstick()?;
        }
        "probe" => {
            // Scratch experiment: type N characters at a pacing, report what has arrived over time.
            let n: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(600);
            let interval: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1000);
            let (text, _area) = live.recorder()?;
            let input = live.input(pace(8, interval));
            live.clear_text(&input, text)?;
            let sample: String = "abcdefghij".chars().cycle().take(n).collect();
            let t = Instant::now();
            input.type_text(&sample)?;
            println!("sent {n} chars in {:.0} ms", ms(t.elapsed()));
            for _ in 0..12 {
                std::thread::sleep(Duration::from_millis(1000));
                let got = live.typed()?;
                println!(
                    "  +{:6.0} ms: {} chars, prefix ok: {}",
                    ms(t.elapsed()),
                    got.chars().count(),
                    sample.starts_with(&got)
                );
            }
        }
        other => return Err(format!("unknown command {other:?}").into()),
    }
    Ok(())
}
