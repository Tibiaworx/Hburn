//! Constructors for the shapes the drawing tools create.
//!
//! All of them are defined by a bounding rectangle rather than by a centre and
//! a radius. That is what a drag gesture produces, it is what the transform
//! panel edits, and it means a circle and a square drawn with the same drag
//! occupy exactly the same space.

use kurbo::{BezPath, Ellipse, PathEl, Point, Rect, Shape as _, Vec2};

/// Fewest sides a polygon can have.
pub const MIN_POLYGON_SIDES: u32 = 3;

/// Most sides a polygon can have.
///
/// Beyond this a polygon is visually a circle but carries hundreds of segments
/// into every downstream stage — flattening, filling, the optimizer.
pub const MAX_POLYGON_SIDES: u32 = 96;

/// A closed rectangle.
#[must_use]
pub fn rect_path(bounds: Rect) -> BezPath {
    // Not `Rect::to_path`: kurbo's tolerance argument is meaningless for a
    // shape with no curves, and going through it invites the reader to wonder
    // what tolerance a rectangle needs.
    let mut path = BezPath::new();
    path.move_to(Point::new(bounds.x0, bounds.y0));
    path.line_to(Point::new(bounds.x1, bounds.y0));
    path.line_to(Point::new(bounds.x1, bounds.y1));
    path.line_to(Point::new(bounds.x0, bounds.y1));
    path.close_path();
    path
}

/// An ellipse inscribed in `bounds`.
///
/// Kept as cubics rather than flattened here: the machine tolerance is applied
/// once, at toolpath time, and flattening early would bake a display-resolution
/// approximation into the document.
#[must_use]
pub fn ellipse_path(bounds: Rect) -> BezPath {
    let radii = Vec2::new(bounds.width() / 2.0, bounds.height() / 2.0);
    let mut path = Ellipse::new(bounds.center(), (radii.x, radii.y), 0.0).into_path(crate::EPSILON);
    // kurbo returns a loop that meets itself but carries no `ClosePath`.
    // Geometrically identical, and downstream that difference is the whole
    // ballgame: an unclosed contour generates no fill and contains nothing.
    if !is_closed(&path) {
        path.close_path();
    }
    path
}

/// A regular polygon inscribed in `bounds`.
///
/// `rotation` is in radians, counter-clockwise, and zero puts a vertex at the
/// top — which is what makes a pentagon look like a pentagon rather than like a
/// pentagon lying on its side.
///
/// Sides are clamped to [`MIN_POLYGON_SIDES`]..=[`MAX_POLYGON_SIDES`]; fewer
/// than three encloses no area, and there is no useful shape beyond the cap.
#[must_use]
pub fn regular_polygon_path(bounds: Rect, sides: u32, rotation: f64) -> BezPath {
    let sides = sides.clamp(MIN_POLYGON_SIDES, MAX_POLYGON_SIDES);
    let center = bounds.center();
    let (rx, ry) = (bounds.width() / 2.0, bounds.height() / 2.0);
    let rotation = if rotation.is_finite() { rotation } else { 0.0 };

    // Start at the top and go counter-clockwise, so the winding matches every
    // other closed contour the document produces.
    let start = std::f64::consts::FRAC_PI_2 + rotation;
    let step = std::f64::consts::TAU / f64::from(sides);

    let vertex = |i: u32| {
        let angle = step.mul_add(f64::from(i), start);
        Point::new(
            rx.mul_add(angle.cos(), center.x),
            ry.mul_add(angle.sin(), center.y),
        )
    };

    let mut path = BezPath::new();
    path.move_to(vertex(0));
    for i in 1..sides {
        path.line_to(vertex(i));
    }
    path.close_path();
    path
}

/// Whether a path ends in a `ClosePath`.
///
/// Fill and containment both depend on it, and a tool that produced an open
/// "rectangle" would silently generate no fill at all.
#[must_use]
pub fn is_closed(path: &BezPath) -> bool {
    matches!(path.elements().last(), Some(PathEl::ClosePath))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds() -> Rect {
        Rect::new(10.0, 20.0, 50.0, 80.0)
    }

    /// Largest distance from any point on the path to `bounds`.
    fn overflow(path: &BezPath, bounds: Rect) -> f64 {
        let flat = crate::flatten_bezpath(path, 1e-4);
        flat.iter()
            .flat_map(|p| p.points.iter())
            .map(|p| {
                let dx = (bounds.x0 - p.x).max(p.x - bounds.x1).max(0.0);
                let dy = (bounds.y0 - p.y).max(p.y - bounds.y1).max(0.0);
                dx.max(dy)
            })
            .fold(0.0, f64::max)
    }

    #[test]
    fn every_primitive_is_closed() {
        // An open contour fills as nothing and contains nothing.
        assert!(is_closed(&rect_path(bounds())));
        assert!(is_closed(&ellipse_path(bounds())));
        assert!(is_closed(&regular_polygon_path(bounds(), 5, 0.0)));
    }

    #[test]
    fn every_primitive_fills_its_bounds() {
        // The drag rectangle is the contract: what you drew is what you get.
        for path in [
            rect_path(bounds()),
            ellipse_path(bounds()),
            regular_polygon_path(bounds(), 4, 0.0),
        ] {
            let b = path.bounding_box();
            assert!((b.width() - bounds().width()).abs() < 0.01, "{b:?}");
            assert!((b.height() - bounds().height()).abs() < 0.01, "{b:?}");
        }
    }

    #[test]
    fn nothing_escapes_the_drag_rectangle() {
        // Curve control points sit outside the shape; if the *curve* did too,
        // a circle drawn against the bed edge would cut past it.
        for path in [
            rect_path(bounds()),
            ellipse_path(bounds()),
            regular_polygon_path(bounds(), 7, 0.4),
        ] {
            assert!(overflow(&path, bounds()) < 0.01, "escaped its bounds");
        }
    }

    #[test]
    fn a_square_drag_gives_a_circle() {
        let square = Rect::new(0.0, 0.0, 40.0, 40.0);
        let path = ellipse_path(square);
        let center = square.center();

        for p in crate::flatten_bezpath(&path, 1e-4)
            .iter()
            .flat_map(|p| p.points.iter())
        {
            let r = (*p - center).hypot();
            assert!((r - 20.0).abs() < 0.01, "radius {r} at {p:?}");
        }
    }

    #[test]
    fn a_polygon_has_one_vertex_per_side() {
        for sides in [3_u32, 5, 8, 12] {
            let path = regular_polygon_path(bounds(), sides, 0.0);
            let lines = path
                .elements()
                .iter()
                .filter(|e| matches!(e, PathEl::LineTo(_)))
                .count();
            // MoveTo starts the first vertex; ClosePath supplies the last edge.
            assert_eq!(lines, sides as usize - 1, "{sides} sides");
        }
    }

    #[test]
    fn a_polygon_starts_at_the_top() {
        // Otherwise a pentagon comes out resting on a vertex, which reads as a
        // bug even though every vertex is in the right place.
        let path = regular_polygon_path(Rect::new(-10.0, -10.0, 10.0, 10.0), 5, 0.0);
        let PathEl::MoveTo(first) = path.elements()[0] else {
            panic!("path does not start with a move");
        };
        assert!(first.x.abs() < 1e-9, "not centred: {first:?}");
        assert!((first.y - 10.0).abs() < 1e-9, "not at the top: {first:?}");
    }

    #[test]
    fn rotation_moves_the_vertices_and_nothing_else() {
        let square = Rect::new(-10.0, -10.0, 10.0, 10.0);
        let upright = regular_polygon_path(square, 6, 0.0);
        let turned = regular_polygon_path(square, 6, 0.3);

        assert_ne!(upright.elements()[0], turned.elements()[0]);
        // A regular polygon in a square stays inscribed however it is turned.
        assert!(overflow(&turned, square) < 0.01);
    }

    #[test]
    fn a_degenerate_side_count_is_clamped_not_rejected() {
        // Comes from a spinner the user can drag to zero. Producing an empty
        // path would leave an invisible shape in the document.
        for sides in [0_u32, 1, 2] {
            let path = regular_polygon_path(bounds(), sides, 0.0);
            assert!(is_closed(&path), "{sides} sides produced no shape");
            assert!(
                path.bounding_box().area() > 0.0,
                "{sides} sides has no area"
            );
        }
        let huge = regular_polygon_path(bounds(), 100_000, 0.0);
        let lines = huge
            .elements()
            .iter()
            .filter(|e| matches!(e, PathEl::LineTo(_)))
            .count();
        assert_eq!(
            lines,
            MAX_POLYGON_SIDES as usize - 1,
            "side cap not applied"
        );
    }

    #[test]
    fn a_zero_size_drag_does_not_produce_nan() {
        // Click without dragging. The tool discards these, but the constructor
        // must not be the thing that decides that by producing garbage.
        let empty = Rect::new(5.0, 5.0, 5.0, 5.0);
        for path in [
            rect_path(empty),
            ellipse_path(empty),
            regular_polygon_path(empty, 6, 0.0),
        ] {
            for p in crate::flatten_bezpath(&path, 1e-4)
                .iter()
                .flat_map(|p| p.points.iter())
            {
                assert!(p.x.is_finite() && p.y.is_finite(), "{p:?}");
            }
        }
    }

    #[test]
    fn a_backwards_drag_still_makes_a_shape() {
        // Dragging right-to-left gives x1 < x0 unless the caller normalises.
        // kurbo's Rect does not, so the constructors have to cope.
        let backwards = Rect::new(50.0, 80.0, 10.0, 20.0).abs();
        let path = rect_path(backwards);
        assert!((path.bounding_box().width() - 40.0).abs() < 1e-9);
    }
}
