//! Core types and backend traits for the computer-use toolkit.
//!
//! This crate has no platform dependencies. It defines:
//!
//! * the coordinate system — global logical **points**, origin top-left of the main display
//!   ([`Point`], [`Rect`]);
//! * the action vocabulary ([`Action`], [`Key`], [`KeyChord`]);
//! * observations ([`Frame`], [`Element`], [`Tree`], [`TextRegion`]);
//! * the backend traits ([`ScreenCapture`], [`InputDriver`], [`Accessibility`], [`AppControl`],
//!   [`TextRecognizer`]) and the [`Backend`] bundle frontends are written against;
//! * [`Interrupt`], which stops a long input operation (a timed drag) part way;
//! * in-memory mocks ([`mock`], behind the default `mock` feature).

mod action;
mod element;
mod error;
mod frame;
mod geometry;
mod input;
mod interrupt;
#[cfg(feature = "mock")]
pub mod mock;
mod traits;

pub use action::Action;
pub use element::{
    AppInfo, DisplayId, DisplayInfo, Element, ElementId, ElementIter, Pid, TextRegion, Tree, TreeOptions,
    TreeTarget, WindowId, WindowInfo,
};
pub use error::{Error, Permission, Result};
pub use frame::{CaptureOptions, CaptureTarget, Frame, PixelFormat};
pub use geometry::{Point, Rect, Size};
pub use input::{Key, KeyChord, Modifiers, MouseButton};
pub use interrupt::Interrupt;
pub use traits::{Accessibility, AppControl, Backend, InputDriver, ScreenCapture, TextRecognizer};
