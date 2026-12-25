//! The machine bed: outline, adaptive grid and origin marker.

use crate::{Camera, LineBatch};
use hburn_geom::{Point, Rect, Vec2};

/// Canvas colours, linear RGBA with straight alpha.
#[derive(Debug, Clone, Copy)]
pub struct CanvasTheme {
    pub bed_outline: [f32; 4],
    pub grid_minor: [f32; 4],
    pub grid_major: [f32; 4],
    pub origin: [f32; 4],
    pub out_of_bounds: [f32; 4],
    /// What the canvas is drawn on top of.
    ///
    /// Not painted by this crate — the UI fills the bed — but needed to
    /// decide whether a layer colour would come out invisible against it. Layer
    /// 0 defaults to black, which on the dark theme is black on near-black.
    pub background: [f32; 4],
}

impl CanvasTheme {
    /// Palette for a dark UI.
    #[must_use]
    pub const fn dark() -> Self {
        Self {
            bed_outline: [0.26, 0.30, 0.37, 1.00],
            grid_minor: [1.00, 1.00, 1.00, 0.035],
            grid_major: [1.00, 1.00, 1.00, 0.10],
            origin: [0.03, 0.79, 0.13, 0.90],
            out_of_bounds: [0.79, 0.07, 0.07, 0.50],
            background: [0.013, 0.015, 0.019, 1.00],
        }
    }

    /// Palette for a light UI.
    #[must_use]
    pub const fn light() -> Self {
        Self {
            bed_outline: [0.10, 0.11, 0.14, 1.00],
            grid_minor: [0.00, 0.00, 0.00, 0.07],
            grid_major: [0.00, 0.00, 0.00, 0.18],
            origin: [0.00, 0.26, 0.03, 0.90],
            out_of_bounds: [0.60, 0.01, 0.01, 0.45],
            background: [0.98, 0.98, 0.98, 1.00],
        }
    }
}

impl Default for CanvasTheme {
    fn default() -> Self {
        Self::dark()
    }
}

/// Minimum on-screen spacing, in pixels, before the grid is subdivided further.
///
/// Below roughly this density a grid stops reading as a grid and starts reading
/// as a wash of colour, so [`nice_grid_spacing`] steps up to a coarser interval.
const MIN_GRID_PX: f64 = 7.0;

/// Round `px_per_mm` to a human-friendly grid interval in millimetres.
///
/// Walks the 1-2-5-10 sequence, which keeps intervals mentally divisible
/// (1, 2, 5, 10, 20, 50...) instead of landing on values like 3.7mm.
#[must_use]
pub fn nice_grid_spacing(px_per_mm: f64) -> f64 {
    if !(px_per_mm.is_finite() && px_per_mm > 0.0) {
        return 10.0;
    }
    let raw = MIN_GRID_PX / px_per_mm;
    let decade = 10f64.powf(raw.log10().floor());
    let normalized = raw / decade;
    let step = if normalized <= 1.0 {
        1.0
    } else if normalized <= 2.0 {
        2.0
    } else if normalized <= 5.0 {
        5.0
    } else {
        10.0
    };
    step * decade
}

/// Build the bed, grid and origin marker for the current view.
///
/// The grid is clipped to the visible region rather than drawn across the whole
/// bed: at high zoom on a large bed the difference is millions of vertices
/// versus a few thousand.
pub fn build_bed(
    batch: &mut LineBatch,
    bed: Rect,
    camera: &Camera,
    viewport_px: Vec2,
    theme: &CanvasTheme,
) {
    let visible = camera.visible_rect(viewport_px);

    // Only grid the part of the bed we can actually see.
    let Some(area) = intersect(bed, visible) else {
        // Bed entirely off-screen; still draw its outline so the user can find
        // their way back.
        batch.rect(bed, theme.bed_outline);
        return;
    };

    let minor = nice_grid_spacing(camera.px_per_mm);
    let major = minor * 5.0;

    batch.grid(area, minor, theme.grid_minor);
    batch.grid(area, major, theme.grid_major);

    batch.rect(bed, theme.bed_outline);

    // Origin marker, sized in screen pixels so it stays legible at any zoom.
    let arm = 10.0 / camera.px_per_mm;
    batch.cross(Point::new(bed.x0, bed.y0), arm, theme.origin);
}

/// Overlap of two rectangles, or `None` when they are disjoint.
fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let r = Rect::new(
        a.x0.max(b.x0),
        a.y0.max(b.y0),
        a.x1.min(b.x1),
        a.y1.min(b.y1),
    );
    (r.x1 > r.x0 && r.y1 > r.y0).then_some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_spacing_walks_the_1_2_5_sequence() {
        for px_per_mm in [0.01, 0.1, 0.5, 1.0, 2.0, 5.0, 20.0, 100.0] {
            let s = nice_grid_spacing(px_per_mm);
            let mantissa = s / 10f64.powf(s.log10().floor());
            assert!(
                [1.0, 2.0, 5.0, 10.0]
                    .iter()
                    .any(|m| (mantissa - m).abs() < 1e-9),
                "spacing {s} at {px_per_mm}px/mm has mantissa {mantissa}"
            );
        }
    }

    #[test]
    fn grid_stays_legible_at_every_zoom() {
        // The chosen spacing must never render denser than MIN_GRID_PX.
        for px_per_mm in [0.05, 0.3, 1.0, 3.7, 12.0, 60.0, 400.0] {
            let on_screen = nice_grid_spacing(px_per_mm) * px_per_mm;
            assert!(
                on_screen >= MIN_GRID_PX - 1e-9,
                "{on_screen}px spacing at {px_per_mm}px/mm is too dense"
            );
        }
    }

    #[test]
    fn zooming_in_reveals_a_finer_grid() {
        assert!(nice_grid_spacing(50.0) < nice_grid_spacing(1.0));
    }

    #[test]
    fn degenerate_zoom_does_not_produce_nonsense() {
        assert_eq!(nice_grid_spacing(0.0), 10.0);
        assert_eq!(nice_grid_spacing(-1.0), 10.0);
        assert_eq!(nice_grid_spacing(f64::NAN), 10.0);
    }

    #[test]
    fn grid_is_clipped_to_the_visible_region() {
        let bed = Rect::new(0.0, 0.0, 400.0, 300.0);
        let theme = CanvasTheme::dark();
        let viewport = Vec2::new(800.0, 600.0);

        // Zoomed right in on a corner: most of the bed is off-screen.
        let zoomed = Camera {
            center: Point::new(10.0, 10.0),
            px_per_mm: 40.0,
        };
        let mut a = LineBatch::new();
        build_bed(&mut a, bed, &zoomed, viewport, &theme);

        // Whole bed in view.
        let wide = Camera {
            center: Point::new(200.0, 150.0),
            px_per_mm: 1.5,
        };
        let mut b = LineBatch::new();
        build_bed(&mut b, bed, &wide, viewport, &theme);

        // Both are bounded and comparable; neither explodes.
        assert!(
            a.len() < 20_000,
            "zoomed-in grid emitted {} vertices",
            a.len()
        );
        assert!(
            b.len() < 20_000,
            "zoomed-out grid emitted {} vertices",
            b.len()
        );
        assert!(!a.is_empty() && !b.is_empty());
    }

    #[test]
    fn bed_outline_is_drawn_even_when_scrolled_away() {
        let bed = Rect::new(0.0, 0.0, 400.0, 300.0);
        let lost = Camera {
            center: Point::new(50_000.0, 50_000.0),
            px_per_mm: 2.0,
        };
        let mut batch = LineBatch::new();
        build_bed(
            &mut batch,
            bed,
            &lost,
            Vec2::new(800.0, 600.0),
            &CanvasTheme::dark(),
        );
        assert_eq!(batch.len(), 8, "just the four outline segments");
    }

    #[test]
    fn rect_intersection() {
        let a = Rect::new(0.0, 0.0, 10.0, 10.0);
        assert_eq!(
            intersect(a, Rect::new(5.0, 5.0, 20.0, 20.0)),
            Some(Rect::new(5.0, 5.0, 10.0, 10.0))
        );
        assert_eq!(intersect(a, Rect::new(20.0, 20.0, 30.0, 30.0)), None);
        assert_eq!(
            intersect(a, Rect::new(10.0, 0.0, 20.0, 10.0)),
            None,
            "touching edges do not overlap"
        );
    }
}
