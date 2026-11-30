//! A [`cu_core::Backend`] over an [OSWorld](https://github.com/xlang-ai/OSWorld) guest.
//!
//! OSWorld runs its tasks in an Ubuntu VM that exposes an HTTP control server (screenshot,
//! command execution, file access). This crate implements the toolkit's backend traits on top
//! of that server, so everything written against `cu_core::Backend` — in particular the MCP
//! server with its indexed tree observations, click-by-mark, batching and settling — drives
//! the Linux guest unchanged:
//!
//! * [`GuestScreen`] — `GET /screenshot`, decoded with cu-image; one pixel per point.
//! * [`GuestInput`] — pyautogui through `POST /execute`, several events per round trip.
//! * [`GuestAccessibility`] — the AT-SPI tree with AX-style role names ([`atspi`]), stable
//!   `pid:path` element ids, and press / set-value / focus through AT-SPI.
//! * [`GuestApps`] — windows and applications from X11, launching by desktop entry.
//!
//! There is no OCR backend. Coordinates are the guest's screen pixels, which are also its
//! points (scale 1).
//!
//! ```no_run
//! let backend = cu_osworld::connect("http://127.0.0.1:15000")?;
//! let frame = backend.screenshot()?;
//! assert_eq!((frame.width, frame.height), (1920, 1080));
//! # Ok::<(), cu_core::Error>(())
//! ```
//!
//! The `cu-osworld-mcp` binary serves this backend over MCP stdio; [`StepGate`] counts and
//! caps the actions it performs, for the benchmark's step budget.

pub mod a11y;
pub mod apps;
pub mod atspi;
pub mod guest;
pub mod input;
pub mod keys;
pub mod linux_keys;
pub mod screen;
pub mod steps;

use std::sync::Arc;

pub use a11y::GuestAccessibility;
pub use apps::GuestApps;
pub use guest::Guest;
pub use input::GuestInput;
pub use screen::GuestScreen;
pub use steps::StepGate;

use cu_core::{Backend, Result};
use serde_json::json;

/// A backend for the guest whose control server is at `url`, without contacting it.
pub fn backend(url: &str) -> Backend {
    let guest = Arc::new(Guest::new(url));
    Backend {
        screen: Arc::new(GuestScreen::new(guest.clone())),
        input: Arc::new(GuestInput::new(guest.clone())),
        accessibility: Arc::new(GuestAccessibility::new(guest.clone())),
        apps: Arc::new(GuestApps::new(guest)),
        ocr: None,
    }
}

/// Like [`backend`], but first checks that the control server answers and the in-guest helper
/// runs, so a wrong URL fails here rather than on the first tool call.
pub fn connect(url: &str) -> Result<Backend> {
    Guest::new(url).call_one(json!({ "op": "ping" }))?;
    Ok(backend(url))
}
