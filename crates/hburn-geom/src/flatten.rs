//! Curve flattening: [`BezPath`] to [`Polyline`].
//!
//! Always pass a tolerance chosen for the task at hand — [`render_tolerance`]
//! for the screen, [`MACHINE_TOLERANCE_MM`] for anything that will reach the
//! machine. See [`crate::units`] for why these must not be conflated.
//!
//! [`render_tolerance`]: crate::units::render_tolerance
//! [`MACHINE_TOLERANCE_MM`]: crate::units::MACHINE_TOLERANCE_MM

use crate::{BezPath, PathEl, Polyline};

/// Flatten a path into polylines, one per subpath.
///
/// Subpaths that flatten to fewer than two distinct points are dropped: they
/// carry no cuttable geometry and would only confuse downstream winding and
/// offsetting code.
#[must_use]
pub fn flatten_bezpath(path: &BezPath, tolerance: f64) -> Vec<Polyline> {
    let mut out = Vec::new();
    flatten_bezpath_into(path, tolerance, &mut out);
    out
}

/// Flatten into an existing buffer, appending. Lets callers processing a whole
/// document reuse one allocation across thousands of shapes.
pub fn flatten_bezpath_into(path: &BezPath, tolerance: f64, out: &mut Vec<Polyline>) {
    let tolerance = if tolerance.is_finite() && tolerance > 0.0 {
        tolerance
    } else {
        crate::units::MACHINE_TOLERANCE_MM
    };

    let mut current: Option<Polyline> = None;

    // Flush whatever subpath is in progress, keeping only usable geometry.
    fn flush(current: &mut Option<Polyline>, out: &mut Vec<Polyline>) {
        if let Some(poly) = current.take() {
            let min_points = if poly.closed { 3 } else { 2 };
            if poly.len() >= min_points {
                out.push(poly);
            }
        }
    }

    kurbo::flatten(path.elements().iter().copied(), tolerance, |el| match el {
        PathEl::MoveTo(p) => {
            flush(&mut current, out);
            let mut poly = Polyline::new(false);
            poly.push(p);
            current = Some(poly);
        }
        PathEl::LineTo(p) => {
            if let Some(poly) = current.as_mut() {
                poly.push(p);
            }
        }
        PathEl::ClosePath => {
            if let Some(poly) = current.as_mut() {
                poly.closed = true;
                // `flatten` emits an explicit line back to the subpath start
                // before ClosePath in some cases; our closed representation
                // does not repeat the start vertex.
                if poly.len() > 1
                    && let (Some(first), Some(last)) = (poly.points.first(), poly.points.last())
                    && crate::points_coincide(*first, *last)
                {
                    poly.points.pop();
                }
            }
            flush(&mut current, out);
        }
        // `kurbo::flatten` only ever emits MoveTo/LineTo/ClosePath.
        PathEl::QuadTo(..) | PathEl::CurveTo(..) => {
            unreachable!("flatten emits only line segments")
        }
    });

    flush(&mut current, out);
}

/// Convert a polyline back into a [`BezPath`], for rendering or SVG export.
#[must_use]
pub fn polyline_to_bezpath(poly: &Polyline) -> BezPath {
    let mut path = BezPath::new();
    let mut points = poly.points.iter().copied();
    if let Some(first) = points.next() {
        path.move_to(first);
        for p in points {
            path.line_to(p);
        }
        if poly.closed {
            path.close_path();
        }
    }
    path
}

/// Convert several polylines into one [`BezPath`] with a subpath each.
#[must_use]
pub fn polylines_to_bezpath(polys: &[Polyline]) -> BezPath {
    let mut path = BezPath::new();
    for poly in polys {
        let mut points = poly.points.iter().copied();
        if let Some(first) = points.next() {
            path.move_to(first);
            for p in points {
                path.line_to(p);
            }
            if poly.closed {
                path.close_path();
            }
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Circle, Point, Rect, Shape, units::MACHINE_TOLERANCE_MM};

    #[test]
    fn rectangle_flattens_to_one_closed_quad() {
        let path = Rect::new(0.0, 0.0, 10.0, 20.0).to_path(MACHINE_TOLERANCE_MM);
        let polys = flatten_bezpath(&path, MACHINE_TOLERANCE_MM);
        assert_eq!(polys.len(), 1);
        assert!(polys[0].closed);
        assert_eq!(
            polys[0].len(),
            4,
            "closed square stores 4 distinct vertices"
        );
        assert!((polys[0].area() - 200.0).abs() < 1e-6);
    }

    #[test]
    fn circle_vertices_stay_within_tolerance_of_true_radius() {
        // Radial deviation is the quantity that decides whether a cut part
        // comes out the right size, so assert on that rather than on area.
        // Two flattening steps compound here (Circle -> beziers, then beziers
        // -> lines), so the budget is 2x tolerance.
        let r = 25.0;
        let centre = Point::new(0.0, 0.0);
        let path = Circle::new(centre, r).to_path(MACHINE_TOLERANCE_MM);
        let polys = flatten_bezpath(&path, MACHINE_TOLERANCE_MM);
        assert_eq!(polys.len(), 1);
        assert!(polys[0].closed);

        let budget = 2.0 * MACHINE_TOLERANCE_MM;
        for p in &polys[0].points {
            let deviation = ((*p - centre).hypot() - r).abs();
            assert!(
                deviation <= budget,
                "vertex {p:?} deviates by {deviation}mm"
            );
        }
    }

    #[test]
    fn circle_area_error_is_bounded_by_the_flattening_tolerance() {
        // An inscribed polygon always under-reports area. The bound below is
        // derived from the sagitta relation rather than picked by hand: for a
        // regular n-gon whose sagitta equals `tol`, the relative area error
        // approaches 2*tol/r. Allow 2x headroom for the bezier approximation
        // step that precedes line flattening.
        let r = 25.0;
        let path = Circle::new(Point::new(0.0, 0.0), r).to_path(MACHINE_TOLERANCE_MM);
        let polys = flatten_bezpath(&path, MACHINE_TOLERANCE_MM);

        let exact = std::f64::consts::PI * r * r;
        let err = (exact - polys[0].area()) / exact;
        let bound = 4.0 * MACHINE_TOLERANCE_MM / r;

        assert!(err >= 0.0, "inscribed polygon cannot exceed true area");
        assert!(
            err < bound,
            "relative area error {err} exceeds bound {bound}"
        );
    }

    #[test]
    fn tighter_tolerance_yields_more_segments() {
        let path = Circle::new(Point::new(0.0, 0.0), 25.0).to_path(1e-3);
        let coarse = flatten_bezpath(&path, 0.5);
        let fine = flatten_bezpath(&path, 0.001);
        assert!(fine[0].len() > coarse[0].len());
    }

    #[test]
    fn multiple_subpaths_are_separate_polylines() {
        let mut path = Rect::new(0.0, 0.0, 10.0, 10.0).to_path(MACHINE_TOLERANCE_MM);
        path.extend(Rect::new(20.0, 20.0, 30.0, 30.0).to_path(MACHINE_TOLERANCE_MM));
        let polys = flatten_bezpath(&path, MACHINE_TOLERANCE_MM);
        assert_eq!(polys.len(), 2);
        assert!(polys.iter().all(|p| p.closed));
    }

    #[test]
    fn round_trips_through_bezpath() {
        let original = Rect::new(0.0, 0.0, 10.0, 20.0).to_path(MACHINE_TOLERANCE_MM);
        let polys = flatten_bezpath(&original, MACHINE_TOLERANCE_MM);
        let rebuilt = polylines_to_bezpath(&polys);
        let again = flatten_bezpath(&rebuilt, MACHINE_TOLERANCE_MM);
        assert_eq!(polys, again);
    }

    #[test]
    fn degenerate_subpaths_are_dropped() {
        let mut path = BezPath::new();
        path.move_to(Point::new(5.0, 5.0)); // lone MoveTo, no geometry
        path.move_to(Point::new(0.0, 0.0));
        path.line_to(Point::new(10.0, 0.0));
        let polys = flatten_bezpath(&path, MACHINE_TOLERANCE_MM);
        assert_eq!(polys.len(), 1);
        assert!(!polys[0].closed);
    }

    #[test]
    fn non_finite_tolerance_falls_back_instead_of_hanging() {
        let path = Circle::new(Point::new(0.0, 0.0), 10.0).to_path(MACHINE_TOLERANCE_MM);
        for bad in [0.0, -1.0, f64::NAN] {
            let polys = flatten_bezpath(&path, bad);
            assert_eq!(polys.len(), 1);
            assert!(polys[0].len() > 3);
        }
    }
}
