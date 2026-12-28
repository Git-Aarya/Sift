//! A small CPU renderer for flat interfaces.
//!
//! Loading a GPU driver costs a process 30 to 60 MB before anything is drawn. A file list is
//! rectangles, text and a few small pictures, which a CPU fills in about a millisecond, so this
//! crate does that instead. Drawing goes through a [`Canvas`], which records a display list.
//! [`Screen`] compares it with the previous frame tile by tile and repaints only what changed.

mod canvas;
mod color;
mod geom;
mod hash;
mod image;
mod path;
mod raster;
mod screen;
mod text;

pub use canvas::{Align, Canvas, Corners};
pub use color::Color;
pub use geom::{PxRect, Rect};
pub use hash::{hash_of, FxHasher, FxMap, FxSet};
pub use image::Bitmap;
pub use path::{Layer, Paint, Shape};
pub use raster::over;
pub use screen::Screen;
pub use text::{Family, Fonts, Style};
