//! Adapters between LLM providers' computer-use tool schemas and this toolkit.
//!
//! See `PROVIDERS.md` next to this crate for the documentation each adapter was written against.

pub mod image;
pub mod keys;
pub mod scale;

pub use image::{EncodedImage, ImageEncoder, PngEncoder, RgbImage};
pub use keys::KeyOptions;
pub use scale::{CoordMap, ImageSize, ScalePolicy};
