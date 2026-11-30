//! Windows input planning that needs no Windows: key tables, coordinate conversion, and the
//! translation of [`SynthEvent`](crate::SynthEvent)s into `SendInput` records and background
//! window messages. The Windows sink (compiled only on Windows) is a thin layer over these, so
//! they are unit-tested on every OS.
//!
//! See [`keys`] for the modifier table (`cmd` is Ctrl on Windows).

pub mod coords;
pub mod keys;
pub mod post;
pub mod translate;
