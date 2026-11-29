//! Where the encoders read pixel rows from: a frame as it is, or a frame halved on the fly.
//!
//! The halved source is the fused fast path for the dominant case — a Retina capture sent at
//! point resolution. Instead of box-filtering the whole frame into a scratch image and then
//! encoding that, each encoder strip averages the two source rows it needs into one small
//! row buffer (which stays in L1) right before converting and compressing it. The output is
//! bit-identical to [`crate::scale::downscale_2x`] followed by an encode; it just skips
//! writing and re-reading the intermediate image and one fork-join on the thread pool.

use cu_core::PixelFormat;

use crate::util::{set_len, View};

/// A row-addressable image for the encoders: `view` itself, or `view` with every 2×2 block
/// averaged (`half`), which drops a trailing odd row/column exactly like `downscale_2x`.
#[derive(Clone, Copy)]
pub(crate) struct Source<'a> {
    view: View<'a>,
    half: bool,
    /// Output width in pixels.
    pub width: usize,
    /// Output height in pixels.
    pub height: usize,
    pub format: PixelFormat,
}

impl<'a> Source<'a> {
    pub fn direct(view: View<'a>) -> Self {
        Self { view, half: false, width: view.width, height: view.height, format: view.format }
    }

    pub fn half(view: View<'a>) -> Self {
        Self { view, half: true, width: view.width / 2, height: view.height / 2, format: view.format }
    }

    #[inline]
    pub fn pixels(&self) -> usize {
        self.width * self.height
    }

    /// Output rows `y0..y1` as their own source.
    pub fn rows(&self, y0: usize, y1: usize) -> Source<'a> {
        debug_assert!(y0 <= y1 && y1 <= self.height);
        let view = if self.half { self.view.rows(2 * y0, 2 * y1) } else { self.view.rows(y0, y1) };
        Source { view, height: y1 - y0, ..*self }
    }

    /// Output row `y` (unpadded, 4 bytes per pixel in `format`). A halved source computes it
    /// into `tmp`; a direct one borrows it from the frame and leaves `tmp` alone.
    #[inline]
    pub fn row<'s>(&'s self, y: usize, tmp: &'s mut Vec<u8>) -> &'s [u8] {
        if !self.half {
            return self.view.row(y);
        }
        set_len(tmp, self.width * 4);
        crate::scale::box2_row(self.view.row(2 * y), self.view.row(2 * y + 1), tmp);
        tmp
    }
}
