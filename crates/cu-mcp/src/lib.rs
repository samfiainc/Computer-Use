//! Model Context Protocol server exposing computer-use tools.

pub mod base64;
pub mod config;
pub mod coords;
pub mod image;
pub mod jsonrpc;
pub mod log;
pub mod protocol;

pub use config::{Config, CoordinateSpace, ToolProfile};
pub use image::{DefaultEncoder, EncodeOptions, EncodedImage, ImageEncoder, ImageFormat};
pub use log::LogLevel;
pub use protocol::Version;
