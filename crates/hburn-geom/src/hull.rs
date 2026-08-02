//! Convex hull of a point set.
//!
//! Used by the frame preview: a bounding box is the right thing for squaring
//! stock up, but on an offcut it claims material the job never touches. The
//! hull is the tightest convex outline the head can trace and still be certain
//! everything falls inside it.

use crate::Point;

/// Convex hull in counter-clockwise order, by Andrew's monotone chain.
///
/// The result does not repeat its first point, matching [`crate::Polyline`]'s
/// convention for a closed ring.
///
/// Collinear points are dropped rather than kept: they add vertices the head
/// would decelerate for while tracing exactly the same path.
///
/// Returns fewer than three points only when the input genuinely has no area —
/// a single point, or several along one line. Callers that need a closed
/// outline should fall back to the bounding box for those.
#[must_use]
pub fn convex_hull(points: &[Point]) -> Vec<Point> {
    let mut sorted: Vec<Point> = points
        .iter()
        .copied()
        .filter(|p| p.x.is_finite() && p.y.is_finite())
        .collect();

    // Lexicographic by x then y. `total_cmp` rather than `partial_cmp`: NaN is
    // already filtered, and this avoids an unwrap that would be a panic on a
    // path someone later feeds unfiltered input to.
    sorted.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    sorted.dedup_by(|a, b| (a.x - b.x).abs() < EPSILON && (a.y - b.y).abs() < EPSILON);

    if sorted.len() < 3 {
        return sorted;
    }

    let mut lower: Vec<Point> = Vec::with_capacity(sorted.len());
    for &p in &sorted {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }

    let mut upper: Vec<Point> = Vec::with_capacity(sorted.len());
    for &p in sorted.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }

    // Each chain repeats the other's endpoint.
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

/// Points closer than this in both axes are the same point.
///
/// Well below `MACHINE_TOLERANCE_MM`: this only exists to keep duplicate
/// vertices from breaking the turn test, not to simplify geometry.
const EPSILON: f64 = 1e-9;

/// Z of the cross product of `ab` and `ac`. Positive means a left turn.
fn cross(a: Point, b: Point, c: Point) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pts(raw: &[(f64, f64)]) -> Vec<Point> {
        raw.iter().map(|&(x, y)| Point::new(x, y)).collect()
    }

    /// Area by the shoelace formula. Positive for counter-clockwise winding.
    fn signed_area(ring: &[Point]) -> f64 {
        let mut sum = 0.0;
        for i in 0..ring.len() {
            let a = ring[i];
            let b = ring[(i + 1) % ring.len()];
            sum += a.x * b.y - b.x * a.y;
        }
        sum / 2.0
    }

    #[test]
    fn a_square_hulls_to_its_four_corners() {
        let hull = convex_hull(&pts(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)]));
        assert_eq!(hull.len(), 4);
    }

    #[test]
    fn interior_points_are_discarded() {
        let hull = convex_hull(&pts(&[
            (0.0, 0.0),
            (10.0, 0.0),
            (10.0, 10.0),
            (0.0, 10.0),
            (5.0, 5.0),
            (3.0, 7.0),
        ]));
        assert_eq!(hull.len(), 4, "an interior point reached the hull");
    }

    #[test]
    fn the_winding_is_counter_clockwise() {
        // The crate's convention throughout, and the frame program relies on it
        // to trace in a predictable direction.
        let hull = convex_hull(&pts(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)]));
        assert!(signed_area(&hull) > 0.0, "hull wound clockwise: {hull:?}");
    }

    #[test]
    fn collinear_points_do_not_become_vertices() {
        // Three points along one edge of a square. Keeping the middle one would
        // make the head decelerate for a corner that is not there.
        let hull = convex_hull(&pts(&[
            (0.0, 0.0),
            (5.0, 0.0),
            (10.0, 0.0),
            (10.0, 10.0),
            (0.0, 10.0),
        ]));
        assert_eq!(hull.len(), 4, "got {hull:?}");
    }

    #[test]
    fn a_triangle_survives_intact() {
        let hull = convex_hull(&pts(&[(0.0, 0.0), (10.0, 0.0), (5.0, 8.0)]));
        assert_eq!(hull.len(), 3);
    }

    #[test]
    fn duplicate_points_collapse() {
        let hull = convex_hull(&pts(&[
            (0.0, 0.0),
            (0.0, 0.0),
            (10.0, 0.0),
            (10.0, 0.0),
            (5.0, 8.0),
        ]));
        assert_eq!(hull.len(), 3);
    }

    #[test]
    fn degenerate_input_returns_what_it_can() {
        // Callers fall back to the bounding box for these; the important thing
        // is that none of them panics or loops.
        assert!(convex_hull(&[]).is_empty());
        assert_eq!(convex_hull(&pts(&[(1.0, 1.0)])).len(), 1);
        assert_eq!(convex_hull(&pts(&[(1.0, 1.0), (1.0, 1.0)])).len(), 1);

        // Every point on one line encloses no area.
        let line = convex_hull(&pts(&[(0.0, 0.0), (5.0, 5.0), (10.0, 10.0)]));
        assert!(line.len() < 3, "a straight line is not a hull: {line:?}");
    }

    #[test]
    fn non_finite_coordinates_are_ignored() {
        // A NaN reaching the sort would make the ordering inconsistent, which
        // is a panic in newer sort implementations rather than a wrong answer.
        let hull = convex_hull(&pts(&[
            (0.0, 0.0),
            (10.0, 0.0),
            (5.0, 8.0),
            (f64::NAN, 2.0),
            (3.0, f64::INFINITY),
        ]));
        assert_eq!(hull.len(), 3);
    }

    #[test]
    fn every_input_point_lies_inside_the_hull() {
        // The property that makes framing trustworthy: nothing the job touches
        // may fall outside the outline the head traced.
        let input = pts(&[
            (0.0, 0.0),
            (10.0, 1.0),
            (12.0, 9.0),
            (4.0, 11.0),
            (-2.0, 6.0),
            (5.0, 5.0),
            (7.0, 3.0),
        ]);
        let hull = convex_hull(&input);

        for p in &input {
            let inside = hull.iter().enumerate().all(|(i, &a)| {
                let b = hull[(i + 1) % hull.len()];
                cross(a, b, *p) >= -1e-9
            });
            assert!(inside, "{p:?} fell outside the hull {hull:?}");
        }
    }
}
