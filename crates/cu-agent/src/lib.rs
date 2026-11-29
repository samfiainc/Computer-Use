//! Adapters between LLM providers' computer-use tool schemas and this toolkit.
//!
//! See `PROVIDERS.md` next to this crate for the documentation each adapter was written against.

pub mod exec;
pub mod image;
pub mod keys;
pub mod ops;
pub mod scale;

pub use exec::{Executor, ExecutorConfig, Observation, Produced, Settle};
pub use image::{EncodedImage, ImageEncoder, PngEncoder, RgbImage};
pub use keys::KeyOptions;
pub use ops::{InputTuning, Op};
pub use scale::{CoordMap, ImageSize, ScalePolicy};
