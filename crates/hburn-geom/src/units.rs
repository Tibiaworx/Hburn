//! Units and tolerances.
//!
//! Hburn stores everything in millimetres. Inches are a presentation concern:
//! convert at the edge of the UI, never in the document or toolpath.

use serde::{Deserialize, Serialize};

/// Millimetres per inch.
pub const MM_PER_INCH: f64 = 25.4;

/// The display unit a user has selected. Affects rendering of numbers only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Unit {
    #[default]
    Millimeters,
    Inches,
}

impl Unit {
    /// Convert a millimetre value into this unit, for display.
    #[inline]
    #[must_use]
    pub fn from_mm(self, mm: f64) -> f64 {
        match self {
            Self::Millimeters => mm,
            Self::Inches => mm / MM_PER_INCH,
        }
    }

    /// Convert a value expressed in this unit back into millimetres.
    #[inline]
    #[must_use]
    pub fn to_mm(self, value: f64) -> f64 {
        match self {
            Self::Millimeters => value,
            Self::Inches => value * MM_PER_INCH,
        }
    }

    /// Short suffix for labels and spinners.
    #[inline]
    #[must_use]
    pub fn suffix(self) -> &'static str {
        match self {
            Self::Millimeters => "mm",
            Self::Inches => "in",
        }
    }
}

/// Curve flattening error budget for the machine, in millimetres.
///
/// Ten microns: an order of magnitude finer than the kerf of any laser this
/// application targets, so flattening never becomes the limiting factor in part
/// accuracy, while keeping segment counts (and therefore G-code size, which is
/// the real bottleneck over serial) reasonable.
pub const MACHINE_TOLERANCE_MM: f64 = 0.01;

/// Curve flattening error budget for the screen, in device pixels.
///
/// Sub-pixel, so curves look smooth without tessellating detail the display
/// cannot resolve.
pub const RENDER_TOLERANCE_PX: f64 = 0.2;

/// Flattening tolerance in millimetres appropriate for rendering at the given
/// zoom level.
///
/// This is deliberately separate from [`MACHINE_TOLERANCE_MM`]. Rendering wants
/// a tolerance that scales with zoom — a circle viewed at 10% zoom needs far
/// fewer segments than the same circle filling the screen — whereas toolpath
/// output wants a fixed physical accuracy regardless of what the user happens
/// to be looking at. Conflating the two either wastes GPU time when zoomed out
/// or, much worse, emits inaccurate G-code when zoomed in.
///
/// `scale_px_per_mm` must be positive; a non-positive or non-finite scale falls
/// back to [`MACHINE_TOLERANCE_MM`].
#[inline]
#[must_use]
pub fn render_tolerance(scale_px_per_mm: f64) -> f64 {
    if scale_px_per_mm.is_finite() && scale_px_per_mm > 0.0 {
        RENDER_TOLERANCE_PX / scale_px_per_mm
    } else {
        MACHINE_TOLERANCE_MM
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inch_round_trip() {
        let u = Unit::Inches;
        assert!((u.to_mm(u.from_mm(100.0)) - 100.0).abs() < 1e-12);
        assert!((u.from_mm(25.4) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn render_tolerance_tightens_as_we_zoom_in() {
        let zoomed_out = render_tolerance(0.5);
        let zoomed_in = render_tolerance(50.0);
        assert!(zoomed_in < zoomed_out);
    }

    #[test]
    fn render_tolerance_rejects_degenerate_scale() {
        assert_eq!(render_tolerance(0.0), MACHINE_TOLERANCE_MM);
        assert_eq!(render_tolerance(-3.0), MACHINE_TOLERANCE_MM);
        assert_eq!(render_tolerance(f64::NAN), MACHINE_TOLERANCE_MM);
    }
}
