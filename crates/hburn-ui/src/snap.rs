//! Snapping during drags.
//!
//! Alignment by eye at 50% zoom is alignment to within a millimetre or two,
//! which is the difference between a box that closes and one that does not.
//! Snapping makes the common intentions — flush to the bed edge, level with
//! another part, on a round number — land exactly.
//!
//! Everything here works on the selection's *bounding box* rather than its
//! geometry. Snapping a curve's control points would be unpredictable; snapping
//! the edges and centre of the box is what the user can see and therefore what
//! they are aiming at.

use hburn_doc::{Document, Selection};
use hburn_geom::{Point, Rect, Vec2};

/// What to snap to.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapSettings {
    pub enabled: bool,
    /// Snap to round multiples.
    pub to_grid: bool,
    /// Grid spacing in millimetres.
    pub grid_mm: f64,
    /// Snap to the bed's edges and centre.
    pub to_bed: bool,
    /// Snap to the edges and centres of shapes that are not selected.
    pub to_shapes: bool,
    /// How close, in *screen* pixels, before a snap takes hold.
    ///
    /// Screen-relative rather than millimetres: at 10% zoom a 2mm snap radius
    /// is invisible, and at 800% it would fight every small adjustment.
    pub threshold_px: f64,
}

impl Default for SnapSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            to_grid: true,
            grid_mm: 1.0,
            to_bed: true,
            to_shapes: true,
            threshold_px: 8.0,
        }
    }
}

/// Candidate coordinates to snap onto, per axis.
#[derive(Debug, Clone, Default)]
pub struct SnapTargets {
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
}

impl SnapTargets {
    /// Collect targets from the bed and from every unselected shape.
    ///
    /// The selection is excluded deliberately: a shape that snapped to its own
    /// edges could never be moved off them.
    #[must_use]
    pub fn build(
        doc: &Document,
        selection: &Selection,
        bed: Rect,
        settings: &SnapSettings,
    ) -> Self {
        let mut targets = Self::default();

        if settings.to_bed {
            targets.xs.extend([bed.x0, bed.center().x, bed.x1]);
            targets.ys.extend([bed.y0, bed.center().y, bed.y1]);
        }

        if settings.to_shapes {
            for (id, shape) in doc.iter() {
                if selection.contains(id) || !shape.visible {
                    continue;
                }
                if !doc.layer(shape.layer).is_some_and(|l| l.visible) {
                    continue;
                }
                if let Some(b) = shape.bounds() {
                    targets.xs.extend([b.x0, b.center().x, b.x1]);
                    targets.ys.extend([b.y0, b.center().y, b.y1]);
                }
            }
        }

        targets
    }
}

/// Adjust a proposed translation so the selection lands on a snap target.
///
/// Returns the adjusted delta. The probe points are the box's two edges and its
/// centre on each axis, so a shape can align by either side or by the middle —
/// whichever the user brought closest.
#[must_use]
pub fn snap_translation(
    bounds: Rect,
    delta: Vec2,
    targets: &SnapTargets,
    settings: &SnapSettings,
    px_per_mm: f64,
) -> Vec2 {
    if !settings.enabled || px_per_mm <= 0.0 {
        return delta;
    }
    let threshold = settings.threshold_px / px_per_mm;

    let moved = Rect::new(
        bounds.x0 + delta.x,
        bounds.y0 + delta.y,
        bounds.x1 + delta.x,
        bounds.y1 + delta.y,
    );

    let dx = best_adjustment(
        &[moved.x0, moved.center().x, moved.x1],
        &targets.xs,
        settings,
        threshold,
    );
    let dy = best_adjustment(
        &[moved.y0, moved.center().y, moved.y1],
        &targets.ys,
        settings,
        threshold,
    );

    Vec2::new(delta.x + dx, delta.y + dy)
}

/// Snap a single coordinate, for resize handles.
#[must_use]
pub fn snap_coordinate(
    value: f64,
    candidates: &[f64],
    settings: &SnapSettings,
    px_per_mm: f64,
) -> f64 {
    if !settings.enabled || px_per_mm <= 0.0 {
        return value;
    }
    let threshold = settings.threshold_px / px_per_mm;
    value + best_adjustment(&[value], candidates, settings, threshold)
}

/// Smallest movement that puts one of `probes` onto a target.
///
/// Returns zero when nothing is within reach, so the caller can add it
/// unconditionally.
fn best_adjustment(
    probes: &[f64],
    candidates: &[f64],
    settings: &SnapSettings,
    threshold: f64,
) -> f64 {
    let mut best = 0.0;
    let mut best_distance = threshold;

    for &probe in probes {
        if settings.to_shapes || settings.to_bed {
            for &candidate in candidates {
                let adjustment = candidate - probe;
                if adjustment.abs() < best_distance {
                    best_distance = adjustment.abs();
                    best = adjustment;
                }
            }
        }

        // The grid is computed rather than enumerated: it is unbounded, and the
        // nearest multiple is a rounding away.
        if settings.to_grid && settings.grid_mm > 0.0 && settings.grid_mm.is_finite() {
            let nearest = (probe / settings.grid_mm).round() * settings.grid_mm;
            let adjustment = nearest - probe;
            if adjustment.abs() < best_distance {
                best_distance = adjustment.abs();
                best = adjustment;
            }
        }
    }

    best
}

/// Lines to draw showing which targets a drag has latched onto.
///
/// Without feedback a snap is indistinguishable from a jerky mouse — the user
/// needs to see *why* the shape stopped where it did.
///
/// `tolerance` is how close counts as latched — small, since a snapped edge sits
/// exactly on its target and only floating-point dust separates them.
/// `overhang` is how far the line extends past the box, which is a matter of
/// legibility and unrelated to the match: a guide that stopped at the box edge
/// would be invisible against the selection outline.
#[must_use]
pub fn active_guides(
    bounds: Rect,
    targets: &SnapTargets,
    tolerance: f64,
    overhang: f64,
) -> Vec<(Point, Point)> {
    let mut guides = Vec::new();
    let probes_x = [bounds.x0, bounds.center().x, bounds.x1];
    let probes_y = [bounds.y0, bounds.center().y, bounds.y1];

    for &x in &targets.xs {
        if probes_x.iter().any(|p| (p - x).abs() <= tolerance) {
            guides.push((
                Point::new(x, bounds.y0 - overhang),
                Point::new(x, bounds.y1 + overhang),
            ));
        }
    }
    for &y in &targets.ys {
        if probes_y.iter().any(|p| (p - y).abs() <= tolerance) {
            guides.push((
                Point::new(bounds.x0 - overhang, y),
                Point::new(bounds.x1 + overhang, y),
            ));
        }
    }

    guides
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_doc::Shape;
    use hburn_geom::Shape as _;

    fn settings() -> SnapSettings {
        SnapSettings {
            to_grid: false,
            ..Default::default()
        }
    }

    /// 2 px/mm, so an 8px threshold is 4mm.
    const ZOOM: f64 = 2.0;

    fn bed() -> Rect {
        Rect::new(0.0, 0.0, 400.0, 300.0)
    }

    #[test]
    fn a_near_miss_snaps_flush_to_the_bed_edge() {
        let targets = SnapTargets::build(&Document::new(), &Selection::new(), bed(), &settings());
        let bounds = Rect::new(10.0, 10.0, 30.0, 30.0);

        // Aiming for the left edge but landing 1.5mm short.
        let delta = snap_translation(bounds, Vec2::new(-8.5, 0.0), &targets, &settings(), ZOOM);
        assert!((delta.x - -10.0).abs() < 1e-9, "got {delta:?}");
    }

    #[test]
    fn a_wide_miss_is_left_alone() {
        let targets = SnapTargets::build(&Document::new(), &Selection::new(), bed(), &settings());
        let bounds = Rect::new(10.0, 10.0, 30.0, 30.0);

        // 20mm from any target, far outside the 4mm threshold.
        let delta = snap_translation(bounds, Vec2::new(20.0, 0.0), &targets, &settings(), ZOOM);
        assert!((delta.x - 20.0).abs() < 1e-9, "got {delta:?}");
    }

    #[test]
    fn the_threshold_follows_zoom() {
        // Screen-relative, or a snap radius that feels right at one zoom is
        // invisible at another and overbearing at a third.
        let targets = SnapTargets::build(&Document::new(), &Selection::new(), bed(), &settings());
        let bounds = Rect::new(10.0, 10.0, 30.0, 30.0);
        let nudge = Vec2::new(-8.5, 0.0);

        // Zoomed out: 8px is 16mm, so 1.5mm is well within reach.
        let far = snap_translation(bounds, nudge, &targets, &settings(), 0.5);
        assert!((far.x - -10.0).abs() < 1e-9, "should snap when zoomed out");

        // Zoomed in: 8px is 0.16mm, so the same gap is deliberate.
        let near = snap_translation(bounds, nudge, &targets, &settings(), 50.0);
        assert!(
            (near.x - -8.5).abs() < 1e-9,
            "should not snap when zoomed in"
        );
    }

    #[test]
    fn any_of_the_three_probes_can_take_the_snap() {
        let targets = SnapTargets::build(&Document::new(), &Selection::new(), bed(), &settings());
        let bounds = Rect::new(100.0, 10.0, 140.0, 30.0);

        // Bring the box's *centre* near the bed centre at x=200.
        let delta = snap_translation(bounds, Vec2::new(78.5, 0.0), &targets, &settings(), ZOOM);
        let landed = bounds.center().x + delta.x;
        assert!((landed - 200.0).abs() < 1e-9, "centre landed at {landed}");

        // And the right edge near the bed's right edge at x=400.
        let delta = snap_translation(bounds, Vec2::new(258.5, 0.0), &targets, &settings(), ZOOM);
        assert!((bounds.x1 + delta.x - 400.0).abs() < 1e-9);
    }

    #[test]
    fn shapes_snap_to_each_other() {
        let mut doc = Document::new();
        doc.add(Shape::path(
            Rect::new(100.0, 100.0, 150.0, 150.0).to_path(0.01),
        ));
        let mover = doc.add(Shape::path(Rect::new(0.0, 0.0, 20.0, 20.0).to_path(0.01)));

        let mut selection = Selection::new();
        selection.set(vec![mover]);
        let targets = SnapTargets::build(&doc, &selection, bed(), &settings());

        // Bring the moving box's left edge near the other's left edge at 100.
        let bounds = Rect::new(0.0, 0.0, 20.0, 20.0);
        let delta = snap_translation(bounds, Vec2::new(98.0, 0.0), &targets, &settings(), ZOOM);
        assert!((delta.x - 100.0).abs() < 1e-9, "got {delta:?}");
    }

    #[test]
    fn a_shape_never_snaps_to_itself() {
        // Otherwise it could never be dragged off its own edges.
        let mut doc = Document::new();
        let only = doc.add(Shape::path(Rect::new(50.0, 50.0, 70.0, 70.0).to_path(0.01)));
        let mut selection = Selection::new();
        selection.set(vec![only]);

        let mut opts = settings();
        opts.to_bed = false;
        let targets = SnapTargets::build(&doc, &selection, bed(), &opts);

        assert!(targets.xs.is_empty(), "selected shape contributed targets");

        let bounds = Rect::new(50.0, 50.0, 70.0, 70.0);
        let delta = snap_translation(bounds, Vec2::new(0.3, 0.0), &targets, &opts, ZOOM);
        assert!((delta.x - 0.3).abs() < 1e-9, "snapped back to itself");
    }

    #[test]
    fn the_grid_snaps_to_round_numbers() {
        let opts = SnapSettings {
            to_grid: true,
            grid_mm: 5.0,
            to_bed: false,
            to_shapes: false,
            ..Default::default()
        };
        let targets = SnapTargets::default();
        let bounds = Rect::new(0.0, 0.0, 20.0, 20.0);

        let delta = snap_translation(bounds, Vec2::new(11.3, 0.0), &targets, &opts, ZOOM);
        assert!((bounds.x0 + delta.x - 10.0).abs() < 1e-9, "got {delta:?}");
    }

    #[test]
    fn a_degenerate_grid_does_not_divide_by_zero() {
        let opts = SnapSettings {
            to_grid: true,
            grid_mm: 0.0,
            to_bed: false,
            to_shapes: false,
            ..Default::default()
        };
        let bounds = Rect::new(0.0, 0.0, 20.0, 20.0);
        let delta = snap_translation(
            bounds,
            Vec2::new(3.3, 0.0),
            &SnapTargets::default(),
            &opts,
            ZOOM,
        );
        assert!(delta.x.is_finite() && (delta.x - 3.3).abs() < 1e-9);
    }

    #[test]
    fn disabling_snapping_passes_the_delta_straight_through() {
        let mut opts = settings();
        opts.enabled = false;
        let targets = SnapTargets::build(&Document::new(), &Selection::new(), bed(), &opts);
        let bounds = Rect::new(10.0, 10.0, 30.0, 30.0);

        let delta = snap_translation(bounds, Vec2::new(-9.9, 0.1), &targets, &opts, ZOOM);
        assert!((delta.x - -9.9).abs() < 1e-9 && (delta.y - 0.1).abs() < 1e-9);
    }

    #[test]
    fn axes_snap_independently() {
        // Snapping X must not drag Y along with it, or aligning one edge would
        // quietly move the shape sideways.
        let targets = SnapTargets::build(&Document::new(), &Selection::new(), bed(), &settings());
        let bounds = Rect::new(10.0, 10.0, 30.0, 30.0);

        let delta = snap_translation(bounds, Vec2::new(-8.5, 37.0), &targets, &settings(), ZOOM);
        assert!((delta.x - -10.0).abs() < 1e-9, "x should snap");
        assert!((delta.y - 37.0).abs() < 1e-9, "y should not have moved");
    }

    #[test]
    fn guides_are_produced_for_whatever_is_latched() {
        let targets = SnapTargets::build(&Document::new(), &Selection::new(), bed(), &settings());
        // Flush against the bed's left edge.
        let bounds = Rect::new(0.0, 10.0, 20.0, 30.0);
        let guides = active_guides(bounds, &targets, 0.01, 5.0);

        assert!(!guides.is_empty(), "no guide for a flush edge");
        assert!(
            guides
                .iter()
                .any(|(a, b)| (a.x - 0.0).abs() < 1e-9 && (b.x - 0.0).abs() < 1e-9),
            "expected a vertical guide at x=0"
        );
    }

    #[test]
    fn nothing_latched_means_no_guides() {
        let targets = SnapTargets::build(&Document::new(), &Selection::new(), bed(), &settings());
        let bounds = Rect::new(133.0, 77.0, 153.0, 97.0);
        assert!(active_guides(bounds, &targets, 0.01, 5.0).is_empty());
    }

    #[test]
    fn a_guide_extends_past_the_box_it_belongs_to() {
        // A guide that stopped at the selection's own edge would be hidden
        // under the selection outline and communicate nothing.
        let targets = SnapTargets::build(&Document::new(), &Selection::new(), bed(), &settings());
        let bounds = Rect::new(0.0, 10.0, 20.0, 30.0);
        let overhang = 5.0;

        let vertical = active_guides(bounds, &targets, 0.01, overhang)
            .into_iter()
            .find(|(a, b)| (a.x - 0.0).abs() < 1e-9 && (b.x - 0.0).abs() < 1e-9)
            .expect("vertical guide at x=0");

        let (low, high) = (
            vertical.0.y.min(vertical.1.y),
            vertical.0.y.max(vertical.1.y),
        );
        assert!((low - (bounds.y0 - overhang)).abs() < 1e-9, "{low}");
        assert!((high - (bounds.y1 + overhang)).abs() < 1e-9, "{high}");
    }
}
