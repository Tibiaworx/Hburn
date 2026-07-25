//! Image processing and scanline generation for Hburn.
//!
//! The pipeline, in order:
//!
//! 1. [`GrayImage::from_dynamic`] — any source image to 8-bit greyscale
//! 2. [`adjust::apply`] — brightness, contrast, gamma, invert
//! 3. [`dither::to_power_map`] — greyscale to per-pixel laser power
//! 4. [`scan::generate_scanlines`] — power map to burnable spans
//!
//! Steps 1-3 are kept separate from the shape that owns the image, so
//! adjustments stay live and re-tunable rather than baked into the pixels on
//! import.
//!
//! # The real constraint
//!
//! Not CPU — serial bandwidth. At 115200 baud a controller receives roughly
//! 11.5 KB/s. A 100mm engrave at 0.1mm interval is a thousand scan lines, and
//! emitting one G-code move per pixel would produce a file the link cannot
//! deliver fast enough to keep the motion planner fed. The head then stutters,
//! and every hesitation leaves a mark.
//!
//! [`scan`] therefore run-length merges equal-power runs before anything
//! reaches the toolpath, which is where the bulk of the reduction comes from.
//! The remaining savings — short number formatting, modal word suppression —
//! belong to the post-processor and are applied there.

pub mod adjust;
pub mod dither;
pub mod scan;

pub use adjust::{Adjustments, GrayImage, apply};
pub use dither::{PowerMap, to_power_map};
pub use scan::{ScanOptions, ScanSegment, generate_scanlines};

/// Errors from image processing.
#[derive(Debug, thiserror::Error)]
pub enum RasterError {
    #[error("could not decode image: {0}")]
    Decode(String),
    #[error("image is empty")]
    Empty,
}
