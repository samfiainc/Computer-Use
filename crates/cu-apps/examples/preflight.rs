//! Read-only preflight for live validation: session state, displays, permissions and which
//! process macOS attributes them to. Never prompts, never acts on anything.
//!
//! ```sh
//! cargo run -p cu-apps --example preflight
//! ```
//!
//! Step 1 of `crates/cu-apps/VALIDATION.md`.

use cu_apps::{permissions, system, PermissionState};
use cu_core::Permission;

fn main() {
    match system::os_version() {
        Ok(v) => println!("macOS {}.{}.{}", v.major, v.minor, v.patch),
        Err(e) => println!("macOS version: {e}"),
    }

    let mut ready = true;
    match system::session() {
        Ok(s) => {
            println!("session: on console = {}, screen locked = {:?}", s.on_console, s.screen_locked);
            if !s.on_console || s.screen_locked == Some(true) {
                println!("  -> unlock the screen and use the console session before the live steps");
                ready = false;
            }
        }
        Err(e) => {
            println!("session: {e}");
            ready = false;
        }
    }

    match system::displays() {
        Ok(displays) => {
            for d in displays {
                println!(
                    "display {}: {:?} at {}x scale{}",
                    d.id.0,
                    d.bounds,
                    d.scale,
                    if d.is_main { " (main)" } else { "" }
                );
            }
        }
        Err(e) => {
            println!("displays: {e}");
            ready = false;
        }
    }

    let status = permissions::status();
    let show = |name: &str, state: PermissionState| println!("{name:<18} {state:?}");
    show("Screen Recording", status.screen_recording);
    show("Accessibility", status.accessibility);
    show("Post events", status.post_events);
    show("Input Monitoring", status.input_monitoring);

    let attribution = permissions::attribution();
    println!(
        "permissions are attributed to: {} (pid {}, {:?})",
        attribution.responsible.display_name(),
        attribution.responsible.pid,
        attribution.host
    );
    for permission in [Permission::ScreenRecording, Permission::Accessibility] {
        if !permissions::check(permission).is_granted() {
            ready = false;
            println!("  -> {}", attribution.explain(permission));
        }
    }
    // Input Monitoring is not needed by any validation step; it is listed for completeness.

    println!(
        "{}",
        if ready {
            "ready for the live steps"
        } else {
            "NOT ready: fix the items marked -> and run this again (restart the terminal after granting)"
        }
    );
}
