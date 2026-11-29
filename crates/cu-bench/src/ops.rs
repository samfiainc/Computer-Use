//! Named, read-only operations shared by every tier: run warm in-process (T0), as the first
//! call of a fresh child process (cold), and as a whole process per call (T2, `cu-bench __once`).
//!
//! Keeping one implementation per operation means the three tiers measure exactly the same
//! work, differing only in how it is invoked.

use std::sync::OnceLock;
use std::time::Instant;

use cu_core::{Backend, CaptureOptions, Frame, Permission, TreeOptions};
use serde::{Deserialize, Serialize};

use crate::runner::Outcome;

/// What an operation needs before it can run on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Need {
    /// Nothing: pure computation or a permission-free OS query.
    Nothing,
    /// The macOS system backend (macOS only).
    System,
    /// The system backend plus a TCC permission for this process.
    Permission(Permission),
}

/// A named operation.
#[derive(Debug, Clone, Copy)]
pub struct OpSpec {
    pub name: &'static str,
    /// Spec bench id it reports under.
    pub bench: &'static str,
    pub title: &'static str,
    pub need: Need,
    /// What data it runs on, for the report.
    pub source: &'static str,
}

/// Every operation `cu-bench __once` and the cold / T2 cases understand.
pub const OPS: &[OpSpec] = &[
    OpSpec {
        name: "noop",
        bench: "X1",
        title: "no-op (process start + exit only)",
        need: Need::Nothing,
        source: "none",
    },
    OpSpec {
        name: "backend",
        bench: "X1",
        title: "construct computer_use::system_backend()",
        need: Need::System,
        source: "live OS",
    },
    OpSpec {
        name: "displays",
        bench: "C1",
        title: "list displays (bytes column = items returned)",
        need: Need::System,
        source: "live OS (read-only)",
    },
    OpSpec {
        name: "running-apps",
        bench: "P1",
        title: "list running apps (bytes column = items returned)",
        need: Need::System,
        source: "live OS (read-only)",
    },
    OpSpec {
        name: "frontmost",
        bench: "P1",
        title: "frontmost app",
        need: Need::System,
        source: "live OS (read-only)",
    },
    OpSpec {
        name: "windows",
        bench: "P1",
        title: "list windows, front to back (bytes column = items returned)",
        need: Need::System,
        source: "live OS (read-only)",
    },
    OpSpec {
        name: "cursor",
        bench: "I1",
        title: "read cursor position",
        need: Need::System,
        source: "live OS (read-only)",
    },
    OpSpec {
        name: "is-trusted",
        bench: "A1",
        title: "Accessibility is_trusted()",
        need: Need::System,
        source: "live OS (read-only)",
    },
    OpSpec {
        name: "permissions",
        bench: "A1",
        title: "uncached Screen Recording preflight",
        need: Need::System,
        source: "live OS (read-only)",
    },
    OpSpec {
        name: "ocr-fast",
        bench: "O1",
        title: "Vision OCR, fast level, full synthetic 2560x1600 frame",
        need: Need::System,
        source: "synthetic desktop frame (no capture)",
    },
    OpSpec {
        name: "ocr-accurate",
        bench: "O1",
        title: "Vision OCR, accurate level, full synthetic 2560x1600 frame",
        need: Need::System,
        source: "synthetic desktop frame (no capture)",
    },
    OpSpec {
        name: "ocr-fast-region",
        bench: "O2",
        title: "Vision OCR, fast level, 800x600 px region",
        need: Need::System,
        source: "synthetic desktop frame (no capture)",
    },
    OpSpec {
        name: "ocr-accurate-region",
        bench: "O2",
        title: "Vision OCR, accurate level, 800x600 px region",
        need: Need::System,
        source: "synthetic desktop frame (no capture)",
    },
    OpSpec {
        name: "capture-fresh",
        bench: "C2",
        title: "main display capture, fresh (max_age 0)",
        need: Need::Permission(Permission::ScreenRecording),
        source: "live screen (in memory only)",
    },
    OpSpec {
        name: "capture-cached",
        bench: "C2",
        title: "main display capture, cached (max_age 50 ms)",
        need: Need::Permission(Permission::ScreenRecording),
        source: "live screen (in memory only)",
    },
    OpSpec {
        name: "ax-tree-frontmost",
        bench: "A4",
        title: "AX tree of the frontmost app (visible only)",
        need: Need::Permission(Permission::Accessibility),
        source: "live OS (read-only)",
    },
    OpSpec {
        name: "encode-jpeg-claude",
        bench: "C6",
        title: "JPEG q80 at Fit::CLAUDE + base64 of a synthetic frame",
        need: Need::Nothing,
        source: "synthetic 2560x1600 desktop",
    },
    OpSpec {
        name: "observe-mock",
        bench: "F1",
        title: "observe() + outline render of the Finder fixture",
        need: Need::Nothing,
        source: "cu-observe Finder fixture on MockComputer",
    },
];

/// Look up an operation by name.
pub fn spec(name: &str) -> Option<&'static OpSpec> {
    OPS.iter().find(|o| o.name == name)
}

/// The deterministic synthetic Retina desktop used for encode and OCR cases, built once.
pub fn synthetic_frame() -> Frame {
    static FRAME: OnceLock<Frame> = OnceLock::new();
    FRAME.get_or_init(|| cu_image::synth::desktop(2560, 1600)).clone()
}

/// The 800x600 px (400x300 pt) region of [`synthetic_frame`] used by region cases.
pub fn synthetic_region() -> Frame {
    static FRAME: OnceLock<Frame> = OnceLock::new();
    FRAME
        .get_or_init(|| {
            cu_image::crop_pixels(
                &synthetic_frame(),
                cu_image::PixelRect { x: 400, y: 300, width: 800, height: 600 },
            )
            .expect("region inside the synthetic frame")
        })
        .clone()
}

/// State reused across calls of the same operation (encoders, recognizers, fixtures).
#[derive(Default)]
pub struct OpCtx {
    encoder: Option<cu_image::Encoder>,
    ocr_fast: Option<cu_ocr::VisionOcr>,
    ocr_accurate: Option<cu_ocr::VisionOcr>,
    finder: Option<Backend>,
}

impl OpCtx {
    fn ocr(&mut self, accurate: bool) -> &cu_ocr::VisionOcr {
        let slot = if accurate { &mut self.ocr_accurate } else { &mut self.ocr_fast };
        slot.get_or_insert_with(|| {
            cu_ocr::VisionOcr::with_options(if accurate {
                cu_ocr::OcrOptions::accurate()
            } else {
                cu_ocr::OcrOptions::fast()
            })
        })
    }
}

/// Success with the number of items returned in the `bytes` field, or the error.
pub fn count<T>(r: cu_core::Result<Vec<T>>) -> Outcome {
    match r {
        Ok(v) => Outcome::bytes(v.len()),
        Err(e) => Outcome::err(e),
    }
}

/// Run one call of `name` against `backend` (which may be `None` for operations that need no
/// system backend). Returns an [`Outcome`]; never panics on OS errors.
pub fn call(name: &str, backend: Option<&Backend>, ctx: &mut OpCtx) -> Outcome {
    let need_backend = || backend.ok_or_else(|| "no system backend".to_string());
    let res: Result<Outcome, String> = (|| {
        Ok(match name {
            "noop" => Outcome::ok(),
            "backend" => Outcome::from_result(crate::safe::system_read_only()),
            "displays" => match need_backend()?.screen.displays() {
                // Every Mac running this has a display: an empty list is a wrong answer.
                Ok(v) if v.is_empty() => Outcome::err("returned no displays"),
                r => count(r),
            },
            "running-apps" => count(need_backend()?.apps.running_apps()),
            "frontmost" => Outcome::from_result(need_backend()?.apps.frontmost_app()),
            "windows" => count(need_backend()?.apps.windows()),
            "cursor" => Outcome::from_result(need_backend()?.input.cursor_position()),
            "is-trusted" => {
                std::hint::black_box(need_backend()?.accessibility.is_trusted());
                Outcome::ok()
            }
            "permissions" => {
                std::hint::black_box(cu_apps::permissions::check_uncached(Permission::ScreenRecording));
                Outcome::ok()
            }
            "ocr-fast" | "ocr-accurate" | "ocr-fast-region" | "ocr-accurate-region" => {
                let accurate = name.contains("accurate");
                let frame = if name.ends_with("region") { synthetic_region() } else { synthetic_frame() };
                let ocr = ctx.ocr(accurate);
                let opts = ocr.options().clone();
                match ocr.recognize_uncached(&frame, &opts) {
                    Ok(r) => Outcome { bytes: Some(r.text().len() as u64), ..Outcome::ok() },
                    Err(e) => Outcome::err(e),
                }
            }
            "capture-fresh" | "capture-cached" => {
                let opts = CaptureOptions {
                    max_age_ms: if name == "capture-fresh" { 0 } else { 50 },
                    ..CaptureOptions::default()
                };
                match need_backend()?.screen.capture(&opts) {
                    Ok(f) => Outcome { bytes: Some(f.data.len() as u64), ..Outcome::ok() },
                    Err(e) => Outcome::err(e),
                }
            }
            "ax-tree-frontmost" => match need_backend()?.accessibility.tree(&TreeOptions::default()) {
                Ok(t) => Outcome { bytes: Some(t.root.count() as u64), ..Outcome::ok() },
                Err(e) => Outcome::err(e),
            },
            "encode-jpeg-claude" => {
                let frame = synthetic_frame();
                let enc = ctx.encoder.get_or_insert_with(cu_image::Encoder::new);
                let opts = cu_image::EncodeOptions::jpeg(80).with_fit(cu_image::Fit::CLAUDE);
                match enc.encode_base64(&frame, &opts) {
                    Ok(t) => Outcome::bytes(t.text.len()),
                    Err(e) => Outcome::err(e),
                }
            }
            "observe-mock" => {
                let b = ctx.finder.get_or_insert_with(|| cu_observe::fixtures::finder().mock().backend());
                let obs = cu_observe::observe(b, &cu_observe::ObserveOptions::default());
                let r = obs.render(&cu_observe::RenderOptions::new(cu_observe::Format::Outline));
                Outcome { bytes: Some(r.text.len() as u64), tokens: Some(r.tokens as u64), ..Outcome::ok() }
            }
            other => return Err(format!("unknown op {other:?}")),
        })
    })();
    res.unwrap_or_else(Outcome::err)
}

/// What `cu-bench __once <op>` prints on stdout (one JSON line).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OnceReport {
    pub op: String,
    pub ok: bool,
    /// Time to construct the system backend in this process, if the op needs one.
    pub backend_ns: Option<u64>,
    /// The first call of the op in this process: the cold number.
    pub first_ns: u64,
    /// An immediate second call, for reference.
    pub second_ns: Option<u64>,
    pub bytes: Option<u64>,
    pub tokens: Option<u64>,
    pub error: Option<String>,
}

/// Body of `cu-bench __once <op>`: construct what the op needs, time the first and second
/// call, and report. Synthetic inputs are built before timing starts.
pub fn run_once(name: &str, second: bool) -> OnceReport {
    let Some(spec) = spec(name) else {
        return OnceReport {
            op: name.into(),
            ok: false,
            backend_ns: None,
            first_ns: 0,
            second_ns: None,
            bytes: None,
            tokens: None,
            error: Some(format!("unknown op {name:?}")),
        };
    };
    if name.starts_with("ocr") || name.starts_with("encode") {
        std::hint::black_box(synthetic_frame());
        std::hint::black_box(synthetic_region());
    }
    let mut backend_ns = None;
    let backend = if spec.need != Need::Nothing && name != "backend" {
        let t = Instant::now();
        let b = crate::safe::system_read_only();
        backend_ns = Some(t.elapsed().as_nanos() as u64);
        b.ok()
    } else {
        None
    };
    let mut ctx = OpCtx::default();
    let t = Instant::now();
    let out = call(name, backend.as_ref(), &mut ctx);
    let first_ns = t.elapsed().as_nanos() as u64;
    let second_ns = second.then(|| {
        let t = Instant::now();
        std::hint::black_box(call(name, backend.as_ref(), &mut ctx));
        t.elapsed().as_nanos() as u64
    });
    OnceReport {
        op: name.into(),
        ok: out.ok,
        backend_ns,
        first_ns,
        second_ns,
        bytes: out.bytes,
        tokens: out.tokens,
        error: out.error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn op_table_is_consistent() {
        let mut names: Vec<_> = OPS.iter().map(|o| o.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), OPS.len(), "duplicate op names");
        for o in OPS {
            assert!(!o.bench.is_empty() && !o.title.is_empty());
            assert!(spec(o.name).is_some());
        }
        assert!(spec("click").is_none(), "no input ops in the read-only table");
    }

    #[test]
    fn pure_ops_run_without_a_backend() {
        let mut ctx = OpCtx::default();
        assert!(call("noop", None, &mut ctx).ok);
        let enc = call("encode-jpeg-claude", None, &mut ctx);
        assert!(enc.ok && enc.bytes.unwrap() > 10_000, "{enc:?}");
        let obs = call("observe-mock", None, &mut ctx);
        assert!(obs.ok && obs.tokens.unwrap() > 50, "{obs:?}");
        assert!(!call("displays", None, &mut ctx).ok);
        assert!(!call("bogus", None, &mut ctx).ok);
        let rep = run_once("noop", true);
        assert!(rep.ok && rep.second_ns.is_some() && rep.backend_ns.is_none());
        assert!(!run_once("bogus", false).ok);
    }

    #[test]
    fn ops_against_mock_backend() {
        let b = cu_core::mock::MockComputer::new().backend();
        let mut ctx = OpCtx::default();
        for op in [
            "displays",
            "running-apps",
            "frontmost",
            "windows",
            "cursor",
            "is-trusted",
            "capture-fresh",
            "ax-tree-frontmost",
        ] {
            let o = call(op, Some(&b), &mut ctx);
            assert!(o.ok, "{op}: {o:?}");
        }
    }
}
