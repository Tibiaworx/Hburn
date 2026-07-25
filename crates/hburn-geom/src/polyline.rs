//! Flattened contours.
//!
//! A [`Polyline`] is what curves become once flattened, and it is the currency
//! of the whole toolpath pipeline: offsetting, boolean operations, fill
//! scanlines, travel optimization and G-code emission all operate on polylines
//! rather than on beziers.

use crate::{EPSILON, Point, Rect, Vec2, points_coincide};
use serde::{Deserialize, Serialize};

/// A sequence of points joined by straight segments.
///
/// A closed polyline has an implicit final segment from the last point back to
/// the first; that closing point is **not** stored, so `points` never repeats
/// the start. [`Polyline::from_points`] enforces this on construction.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Polyline {
    /// Vertices in order. For a closed polyline the start point is not repeated.
    pub points: Vec<Point>,
    /// Whether a segment implicitly joins the last point back to the first.
    pub closed: bool,
}

impl Polyline {
    /// An empty polyline.
    #[must_use]
    pub const fn new(closed: bool) -> Self {
        Self {
            points: Vec::new(),
            closed,
        }
    }

    /// Build from points, normalizing the representation.
    ///
    /// Consecutive duplicate points are dropped, and for a closed polyline a
    /// trailing point coinciding with the start is removed. Downstream code —
    /// notably offsetting and winding calculation — misbehaves on zero-length
    /// segments, so this normalization is not cosmetic.
    #[must_use]
    pub fn from_points(points: impl IntoIterator<Item = Point>, closed: bool) -> Self {
        let mut out: Vec<Point> = Vec::new();
        for p in points {
            if out.last().is_none_or(|last| !points_coincide(*last, p)) {
                out.push(p);
            }
        }
        if closed && out.len() > 1 {
            while out.len() > 1 && points_coincide(out[0], *out.last().expect("non-empty")) {
                out.pop();
            }
        }
        Self {
            points: out,
            closed,
        }
    }

    /// Append a point, skipping it if it coincides with the current end.
    pub fn push(&mut self, p: Point) {
        if self
            .points
            .last()
            .is_none_or(|last| !points_coincide(*last, p))
        {
            self.points.push(p);
        }
    }

    /// Number of vertices.
    #[must_use]
    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// Whether the polyline has no vertices.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Number of segments, accounting for the implicit closing segment.
    #[must_use]
    pub fn segment_count(&self) -> usize {
        match self.points.len() {
            0 | 1 => 0,
            n if self.closed => n,
            n => n - 1,
        }
    }

    /// First vertex, if any.
    #[must_use]
    pub fn start(&self) -> Option<Point> {
        self.points.first().copied()
    }

    /// Last vertex, if any. For a closed polyline the head is the effective end.
    #[must_use]
    pub fn end(&self) -> Option<Point> {
        if self.closed {
            self.points.first().copied()
        } else {
            self.points.last().copied()
        }
    }

    /// Iterate over segments as `(from, to)` pairs, including the closing one.
    pub fn segments(&self) -> impl Iterator<Item = (Point, Point)> + '_ {
        let n = self.points.len();
        let last = if self.closed { n } else { n.saturating_sub(1) };
        (0..last).map(move |i| (self.points[i], self.points[(i + 1) % n]))
    }

    /// Total path length in millimetres.
    #[must_use]
    pub fn length(&self) -> f64 {
        self.segments().map(|(a, b)| (b - a).hypot()).sum()
    }

    /// Axis-aligned bounding box, or `None` when empty.
    #[must_use]
    pub fn bounds(&self) -> Option<Rect> {
        let mut it = self.points.iter();
        let first = it.next()?;
        let mut rect = Rect::new(first.x, first.y, first.x, first.y);
        for p in it {
            rect.x0 = rect.x0.min(p.x);
            rect.y0 = rect.y0.min(p.y);
            rect.x1 = rect.x1.max(p.x);
            rect.y1 = rect.y1.max(p.y);
        }
        Some(rect)
    }

    /// Signed area via the shoelace formula. Positive is counter-clockwise.
    ///
    /// Computed as though the polyline were closed, so an open polyline yields
    /// the area of its implicit closure. Callers that care should check
    /// [`Polyline::closed`] first.
    #[must_use]
    pub fn signed_area(&self) -> f64 {
        let n = self.points.len();
        if n < 3 {
            return 0.0;
        }
        let mut sum = 0.0;
        for i in 0..n {
            let a = self.points[i];
            let b = self.points[(i + 1) % n];
            sum += a.x.mul_add(b.y, -(b.x * a.y));
        }
        sum / 2.0
    }

    /// Absolute enclosed area.
    #[must_use]
    pub fn area(&self) -> f64 {
        self.signed_area().abs()
    }

    /// Whether the winding is counter-clockwise (an outer contour).
    #[must_use]
    pub fn is_ccw(&self) -> bool {
        self.signed_area() > 0.0
    }

    /// Reverse the traversal direction, flipping the winding.
    pub fn reverse(&mut self) {
        self.points.reverse();
        // Reversing a closed ring rotates which vertex is "first"; restore the
        // original start so callers that track start points see a stable value.
        if self.closed && self.points.len() > 1 {
            self.points.rotate_right(1);
        }
    }

    /// Force counter-clockwise winding, reversing in place if needed.
    pub fn make_ccw(&mut self) {
        if !self.is_ccw() {
            self.reverse();
        }
    }

    /// Rotate a closed polyline so that `index` becomes the start vertex.
    ///
    /// Used by the "choose best starting point" optimization, which hides the
    /// start/stop burn mark of a closed cut in an inconspicuous place.
    pub fn set_start_index(&mut self, index: usize) {
        if self.closed && index < self.points.len() {
            self.points.rotate_left(index);
        }
    }

    /// Whether `p` lies inside, using an even-odd ray cast.
    ///
    /// Meaningful only for closed polylines; always `false` for open ones.
    /// Points exactly on the boundary are not classified reliably — that is
    /// inherent to ray casting, and callers needing boundary semantics should
    /// inset or outset by a tolerance first.
    #[must_use]
    pub fn contains_point(&self, p: Point) -> bool {
        if !self.closed || self.points.len() < 3 {
            return false;
        }
        let mut inside = false;
        for (a, b) in self.segments() {
            // Does the horizontal ray at p.y cross this segment?
            if (a.y > p.y) != (b.y > p.y) {
                let dy = b.y - a.y;
                if dy.abs() > EPSILON {
                    let t = (p.y - a.y) / dy;
                    let x = (b.x - a.x).mul_add(t, a.x);
                    if x > p.x {
                        inside = !inside;
                    }
                }
            }
        }
        inside
    }

    /// A point guaranteed to lie inside a closed polyline, for containment
    /// testing of one contour against another.
    ///
    /// The centroid is not usable here: for a concave shape such as a crescent
    /// or a `U`, the centroid can fall outside the shape entirely, which would
    /// make the nesting tree wrong and in turn make "inner shapes first" cut the
    /// outline before the holes — scrapping the part. Instead this casts a
    /// horizontal ray through the vertical midpoint and takes the midpoint of
    /// the first genuinely interior span.
    #[must_use]
    pub fn representative_interior_point(&self) -> Option<Point> {
        if !self.closed || self.points.len() < 3 {
            return None;
        }
        let bounds = self.bounds()?;
        let y = (bounds.y0 + bounds.y1) / 2.0;

        let mut crossings: Vec<f64> = Vec::new();
        for (a, b) in self.segments() {
            if (a.y > y) != (b.y > y) {
                let dy = b.y - a.y;
                if dy.abs() > EPSILON {
                    let t = (y - a.y) / dy;
                    crossings.push((b.x - a.x).mul_add(t, a.x));
                }
            }
        }
        crossings.sort_by(|a, b| a.partial_cmp(b).expect("finite crossings"));

        // Interior spans are the odd-indexed gaps under the even-odd rule.
        for pair in crossings.chunks_exact(2) {
            let mid = (pair[0] + pair[1]) / 2.0;
            if (pair[1] - pair[0]).abs() > EPSILON {
                return Some(Point::new(mid, y));
            }
        }
        None
    }

    /// Translate every vertex by `delta`.
    pub fn translate(&mut self, delta: Vec2) {
        for p in &mut self.points {
            *p += delta;
        }
    }

    /// Shortest distance from `p` to this polyline's outline.
    ///
    /// Measures to the *outline*, never the interior: clicking inside an
    /// unfilled rectangle should not select it, because on a laser canvas an
    /// unfilled shape is a path to cut, not a region. Returns infinity for an
    /// empty polyline.
    #[must_use]
    pub fn distance_to_point(&self, p: Point) -> f64 {
        match self.points.len() {
            0 => f64::INFINITY,
            1 => (self.points[0] - p).hypot(),
            _ => self
                .segments()
                .map(|(a, b)| distance_to_segment(p, a, b))
                .fold(f64::INFINITY, f64::min),
        }
    }
}

/// Shortest distance from `p` to the segment `a`-`b`.
#[must_use]
pub fn distance_to_segment(p: Point, a: Point, b: Point) -> f64 {
    let ab = b - a;
    let length_squared = ab.hypot2();
    if length_squared <= EPSILON {
        return (p - a).hypot();
    }
    // Project onto the segment and clamp, so the nearest point is an endpoint
    // when the projection falls outside.
    let t = ((p - a).dot(ab) / length_squared).clamp(0.0, 1.0);
    let closest = a + ab * t;
    (p - closest).hypot()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit_square_ccw() -> Polyline {
        Polyline::from_points(
            [
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
                Point::new(0.0, 10.0),
            ],
            true,
        )
    }

    #[test]
    fn drops_duplicate_and_closing_points() {
        let p = Polyline::from_points(
            [
                Point::new(0.0, 0.0),
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
                Point::new(0.0, 0.0), // explicit closing point
            ],
            true,
        );
        assert_eq!(p.len(), 3);
    }

    #[test]
    fn square_area_and_winding() {
        let sq = unit_square_ccw();
        assert!((sq.area() - 100.0).abs() < 1e-9);
        assert!(sq.is_ccw());
        assert_eq!(sq.segment_count(), 4);
        assert!((sq.length() - 40.0).abs() < 1e-9);
    }

    #[test]
    fn reverse_flips_winding_and_preserves_start() {
        let mut sq = unit_square_ccw();
        let start = sq.start();
        sq.reverse();
        assert!(!sq.is_ccw());
        assert_eq!(sq.start(), start);
        assert!((sq.area() - 100.0).abs() < 1e-9);
    }

    #[test]
    fn make_ccw_is_idempotent() {
        let mut sq = unit_square_ccw();
        sq.reverse();
        sq.make_ccw();
        assert!(sq.is_ccw());
        sq.make_ccw();
        assert!(sq.is_ccw());
    }

    #[test]
    fn containment() {
        let sq = unit_square_ccw();
        assert!(sq.contains_point(Point::new(5.0, 5.0)));
        assert!(!sq.contains_point(Point::new(15.0, 5.0)));
        assert!(!sq.contains_point(Point::new(-1.0, 5.0)));
    }

    #[test]
    fn open_polyline_never_contains() {
        let open = Polyline::from_points(
            [
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
            ],
            false,
        );
        assert!(!open.contains_point(Point::new(5.0, 2.0)));
        assert_eq!(open.segment_count(), 2);
    }

    #[test]
    fn interior_point_of_concave_shape_is_actually_inside() {
        // A "U": its centroid falls in the notch, outside the material.
        let u = Polyline::from_points(
            [
                Point::new(0.0, 0.0),
                Point::new(30.0, 0.0),
                Point::new(30.0, 30.0),
                Point::new(20.0, 30.0),
                Point::new(20.0, 10.0),
                Point::new(10.0, 10.0),
                Point::new(10.0, 30.0),
                Point::new(0.0, 30.0),
            ],
            true,
        );
        let p = u.representative_interior_point().expect("has interior");
        assert!(u.contains_point(p), "{p:?} should be inside the U");

        // Demonstrate why the centroid would have been the wrong choice.
        let n = u.points.len() as f64;
        let cx = u.points.iter().map(|p| p.x).sum::<f64>() / n;
        let cy = u.points.iter().map(|p| p.y).sum::<f64>() / n;
        assert!(!u.contains_point(Point::new(cx, cy)));
    }

    #[test]
    fn distance_measures_to_the_outline_not_the_interior() {
        // Clicking the middle of an unfilled rectangle must not count as a hit:
        // on a laser canvas an unfilled shape is a path to cut, not a region.
        let sq = unit_square_ccw();
        assert!((sq.distance_to_point(Point::new(5.0, 5.0)) - 5.0).abs() < 1e-9);
        assert!(
            sq.distance_to_point(Point::new(5.0, 0.0)) < 1e-9,
            "on the edge"
        );
        assert!((sq.distance_to_point(Point::new(-3.0, 5.0)) - 3.0).abs() < 1e-9);
    }

    #[test]
    fn distance_clamps_to_segment_endpoints() {
        // A point beyond a segment's end is nearest that endpoint, not the
        // infinite line the segment lies on.
        let line = Polyline::from_points([Point::new(0.0, 0.0), Point::new(10.0, 0.0)], false);
        assert!((line.distance_to_point(Point::new(20.0, 0.0)) - 10.0).abs() < 1e-9);
        assert!((line.distance_to_point(Point::new(-5.0, 0.0)) - 5.0).abs() < 1e-9);
        // A diagonal offset from the far endpoint.
        let d = line.distance_to_point(Point::new(13.0, 4.0));
        assert!((d - 5.0).abs() < 1e-9, "got {d}");
    }

    #[test]
    fn distance_handles_degenerate_polylines() {
        assert_eq!(
            Polyline::new(false).distance_to_point(Point::new(1.0, 1.0)),
            f64::INFINITY
        );
        let dot = Polyline::from_points([Point::new(3.0, 4.0)], false);
        assert!((dot.distance_to_point(Point::new(0.0, 0.0)) - 5.0).abs() < 1e-9);

        // A zero-length segment must not divide by zero.
        let doubled = Polyline {
            points: vec![Point::new(1.0, 1.0), Point::new(1.0, 1.0)],
            closed: false,
        };
        assert!(doubled.distance_to_point(Point::new(1.0, 5.0)).is_finite());
    }

    #[test]
    fn set_start_index_rotates_closed_ring() {
        let mut sq = unit_square_ccw();
        sq.set_start_index(2);
        assert_eq!(sq.start(), Some(Point::new(10.0, 10.0)));
        assert!((sq.area() - 100.0).abs() < 1e-9);
        assert!(sq.is_ccw());
    }
}
