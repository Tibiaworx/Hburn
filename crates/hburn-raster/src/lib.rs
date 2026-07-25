//! Image processing and scanline generation for Hburn.
//!
//! Planned for milestone M4. Responsibilities:
//!
//! - Adjustments: brightness, contrast, gamma, invert, sharpen, edge-enhance
//! - Dithering: threshold, ordered/Bayer, Floyd-Steinberg, Jarvis, Stucki,
//!   Atkinson, and newsprint-style halftone (angle + LPI)
//! - Grayscale power mapping for 3D/grayscale engraving
//! - Scanline generation: interval/DPI to rows, run-length merged into cut
//!   segments with per-segment power, plus overscan, bidirectional alternation
//!   and optional cross-hatch
//!
//! Runs on a `rayon` pool; a large engrave must never block the UI thread.
//!
//! The binding constraint here is serial bandwidth, not CPU. Run-length merging
//! of equal-power runs happens in this crate; G-code size reduction (number
//! formatting, M4 dynamic power) is deliberately left to `hburn-post`.
