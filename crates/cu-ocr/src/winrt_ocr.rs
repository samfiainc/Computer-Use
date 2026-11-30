//! `Windows.Media.Ocr` FFI: engine selection and caching, frame pixels → `SoftwareBitmap` (one
//! copy, straight into the bitmap's own buffer), and the engine's lines → [`RawLine`]s.
//!
//! Everything `unsafe` on Windows lives here. WinRT is initialised implicitly: when the calling
//! thread has not initialised COM, `windows-core` joins the process MTA on first activation.
//! The async recognition is waited on synchronously with `IAsyncOperation::join`, so no
//! runtime is needed; do not call it on a UI (STA) thread that must keep pumping messages.

use std::borrow::Cow;
use std::sync::{Mutex, OnceLock};

use cu_core::{Error, Frame, Result};
use windows::core::{Interface, HSTRING};
use windows::Globalization::Language;
use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapBufferAccessMode, BitmapPixelFormat, SoftwareBitmap,
};
use windows::Media::Ocr::OcrEngine;
use windows::Win32::System::WinRT::IMemoryBufferByteAccess;

use crate::geometry::{Mapper, PixelRect};
use crate::scale::downscale;
use crate::types::{OcrOptions, TextLine};
use crate::winocr::{assemble, copy_bgra_padded, padded_size, plan_for_engine, RawLine, RawWord};

fn win_err(context: &str, e: windows::core::Error) -> Error {
    Error::platform(e.code().0 as i64, format!("Windows.Media.Ocr {context}: {}", e.message()))
}

fn no_language_pack() -> Error {
    Error::Unsupported(
        "Windows OCR has no recognition language installed: add a language with optical character \
         recognition in Settings > Time & language > Language & region, or run (as administrator) \
         `Add-WindowsCapability -Online -Name Language.OCR~~~en-US~0.0.1.0`"
            .into(),
    )
}

/// `OcrEngine.MaxImageDimension`: the largest width or height the engine accepts (cached).
pub(crate) fn max_image_dimension() -> u32 {
    static MAX: OnceLock<u32> = OnceLock::new();
    // 0 when the call fails means "unknown", which the planner treats as unlimited.
    *MAX.get_or_init(|| OcrEngine::MaxImageDimension().unwrap_or(0))
}

/// BCP-47 tags of the installed OCR languages (`OcrEngine.AvailableRecognizerLanguages`), in
/// the system's order. `Unsupported` when none is installed.
pub(crate) fn supported_languages() -> Result<Vec<String>> {
    let langs = OcrEngine::AvailableRecognizerLanguages().map_err(|e| win_err("languages", e))?;
    let tags: Vec<String> =
        langs.into_iter().filter_map(|l| l.LanguageTag().ok()).map(|t| t.to_string()).collect();
    if tags.is_empty() {
        return Err(no_language_pack());
    }
    Ok(tags)
}

/// An engine for the first of `languages` that is installed; else for the user's profile
/// languages; else for en-US. Unknown or uninstalled tags are skipped, as Vision ignores them.
fn create_engine(languages: &[String]) -> Result<OcrEngine> {
    let for_tag = |tag: &str| -> Option<OcrEngine> {
        let lang = Language::CreateLanguage(&HSTRING::from(tag)).ok()?;
        if !OcrEngine::IsLanguageSupported(&lang).unwrap_or(false) {
            return None;
        }
        OcrEngine::TryCreateFromLanguage(&lang).ok()
    };
    languages
        .iter()
        .find_map(|t| for_tag(t))
        .or_else(|| OcrEngine::TryCreateFromUserProfileLanguages().ok())
        .or_else(|| for_tag("en-US"))
        .ok_or_else(no_language_pack)
}

/// Recogniser state: idle engines keyed by requested languages, and reusable bitmaps.
///
/// An `OcrEngine` runs one recognition at a time ("Another RecognizeAsync operation is already
/// running!", seen on CI), so each call checks an engine out of the idle pool, creating one
/// when none is free, and returns it afterwards.
pub(crate) struct WinOcr {
    engines: Mutex<Vec<(Vec<String>, OcrEngine)>>,
    bitmaps: Mutex<Vec<SoftwareBitmap>>,
}

/// Idle engines kept per recogniser (across all language lists).
const IDLE_ENGINES: usize = 8;

impl WinOcr {
    pub(crate) fn new() -> Self {
        Self { engines: Mutex::new(Vec::new()), bitmaps: Mutex::new(Vec::new()) }
    }

    fn take_engine(&self, languages: &[String]) -> Result<OcrEngine> {
        let mut idle = self.engines.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = idle.iter().position(|(l, _)| l.as_slice() == languages) {
            return Ok(idle.swap_remove(i).1);
        }
        drop(idle);
        create_engine(languages)
    }

    fn give_engine(&self, languages: &[String], engine: OcrEngine) {
        let mut idle = self.engines.lock().unwrap_or_else(|e| e.into_inner());
        if idle.len() >= IDLE_ENGINES {
            idle.remove(0);
        }
        idle.push((languages.to_vec(), engine));
    }

    /// Recognise `crop` of `frame`; lines in global points (unsorted). Crops larger than
    /// `MaxImageDimension` are scaled (too wide) and banded (too tall) to fit.
    pub(crate) fn recognize(
        &self,
        frame: &Frame,
        crop: PixelRect,
        opts: &OcrOptions,
    ) -> Result<Vec<TextLine>> {
        if crop.is_empty() || crop.right() > frame.width || crop.bottom() > frame.height {
            return Err(Error::InvalidArgument(format!(
                "crop {crop:?} outside {}x{} frame",
                frame.width, frame.height
            )));
        }
        let engine = self.take_engine(&opts.languages)?;
        let out = self.recognize_with(&engine, frame, crop, opts);
        self.give_engine(&opts.languages, engine);
        out
    }

    fn recognize_with(
        &self,
        engine: &OcrEngine,
        frame: &Frame,
        crop: PixelRect,
        opts: &OcrOptions,
    ) -> Result<Vec<TextLine>> {
        let plan = plan_for_engine(crop.width, crop.height, max_image_dimension());
        let (src, base): (Cow<'_, Frame>, PixelRect) = match plan.scaled_to {
            Some((w, h)) => {
                let small = downscale(frame, crop, w, h);
                let all = PixelRect::new(0, 0, small.width, small.height);
                (Cow::Owned(small), all)
            }
            None => (Cow::Borrowed(frame), crop),
        };
        let banded = plan.bands.len() > 1;
        let mut out = Vec::new();
        for (band, (top, bottom)) in plan.bands {
            let piece = PixelRect::new(base.x + band.x, base.y + band.y, band.width, band.height);
            let raw = self.run(engine, &src, piece)?;
            let mapper = Mapper::new(src.bounds, src.width, src.height, piece);
            let core = banded.then_some((base.y + top, base.y + bottom));
            out.extend(assemble(raw, &mapper, core, opts));
        }
        Ok(out)
    }

    /// A `width` x `height` BGRA bitmap: a pooled one of that size, or a new one.
    fn bitmap(&self, width: u32, height: u32) -> Result<SoftwareBitmap> {
        let mut pool = self.bitmaps.lock().unwrap_or_else(|e| e.into_inner());
        let fits = |b: &SoftwareBitmap| {
            b.PixelWidth().ok() == Some(width as i32) && b.PixelHeight().ok() == Some(height as i32)
        };
        if let Some(i) = pool.iter().position(fits) {
            return Ok(pool.swap_remove(i));
        }
        drop(pool);
        // Alpha is ignored: GDI-based captures leave it 0, which as premultiplied (the default
        // mode) would read as fully transparent.
        SoftwareBitmap::CreateWithAlpha(
            BitmapPixelFormat::Bgra8,
            width as i32,
            height as i32,
            BitmapAlphaMode::Ignore,
        )
        .map_err(|e| win_err("bitmap", e))
    }

    fn give(&self, bitmap: SoftwareBitmap) {
        let mut pool = self.bitmaps.lock().unwrap_or_else(|e| e.into_inner());
        if pool.len() >= 2 {
            pool.remove(0);
        }
        pool.push(bitmap);
    }

    /// Copy `piece` of `frame` into a bitmap and run the engine on it.
    fn run(&self, engine: &OcrEngine, frame: &Frame, piece: PixelRect) -> Result<Vec<RawLine>> {
        let (size, at) = padded_size(piece.width, piece.height);
        let bitmap = self.bitmap(size.0, size.1)?;
        fill(&bitmap, frame, piece, size, at)?;
        let (dx, dy) = (at.0 as f32, at.1 as f32);
        let result =
            engine.RecognizeAsync(&bitmap).and_then(|op| op.join()).map_err(|e| win_err("recognition", e))?;
        self.give(bitmap);
        let lines = result.Lines().map_err(|e| win_err("result", e))?;
        let mut out = Vec::with_capacity(lines.Size().unwrap_or(0) as usize);
        for line in &lines {
            let text = line.Text().map(|t| t.to_string()).unwrap_or_default();
            let mut words = Vec::new();
            if let Ok(ws) = line.Words() {
                for w in &ws {
                    let (Ok(t), Ok(r)) = (w.Text(), w.BoundingRect()) else { continue };
                    words
                        .push(RawWord { text: t.to_string(), rect: [r.X - dx, r.Y - dy, r.Width, r.Height] });
                }
            }
            out.push(RawLine { text, words });
        }
        Ok(out)
    }
}

/// Write `piece` of `frame` into `bitmap` (BGRA, `size`) at `at` through its locked buffer,
/// padding around it (see [`padded_size`]).
fn fill(
    bitmap: &SoftwareBitmap,
    frame: &Frame,
    piece: PixelRect,
    size: (u32, u32),
    at: (u32, u32),
) -> Result<()> {
    let err = |e| win_err("bitmap buffer", e);
    let buffer = bitmap.LockBuffer(BitmapBufferAccessMode::Write).map_err(err)?;
    let plane = buffer.GetPlaneDescription(0).map_err(err)?;
    let reference = buffer.CreateReference().map_err(err)?;
    let access: IMemoryBufferByteAccess = reference.cast().map_err(err)?;
    let (mut ptr, mut capacity) = (std::ptr::null_mut::<u8>(), 0u32);
    // SAFETY: plain out-parameter call on a live reference; the pointer stays valid until the
    // reference is closed, below.
    unsafe { access.GetBuffer(&mut ptr, &mut capacity) }.map_err(err)?;
    let ok = !ptr.is_null() && plane.StartIndex >= 0 && plane.Stride > 0 && {
        // SAFETY: the buffer reports `capacity` writable bytes at `ptr`, exclusively ours while
        // the write lock (`buffer`) and `reference` are alive; nothing else aliases it here.
        let all = unsafe { std::slice::from_raw_parts_mut(ptr, capacity as usize) };
        all.get_mut(plane.StartIndex as usize..)
            .is_some_and(|dst| copy_bgra_padded(frame, piece, dst, plane.Stride as usize, size, at))
    };
    drop(access);
    let closed = reference.Close().and_then(|()| buffer.Close());
    if !ok {
        return Err(Error::other(format!(
            "SoftwareBitmap buffer ({capacity} bytes, plane {plane:?}) does not fit a {}x{} crop",
            piece.width, piece.height
        )));
    }
    closed.map_err(err)
}
