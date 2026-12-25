//! Re-fitting flattened curves as `G2`/`G3` arcs.
//!
//! # Why
//!
//! Curves reach the post as runs of short line segments — a 4 mm circle is
//! about forty of them at the machine tolerance. Each is a line of G-code and a
//! block in the controller's planner. On a fast, light cut (paper, card) the
//! head covers a segment quicker than GRBL can receive and plan the next one:
//! the planner runs dry, the head slows to keep a safe stopping distance, and
//! the hesitation shows up as wobble and darker spots along the curve.
//!
//! An arc is one line however long it is. GRBL subdivides it on the controller
//! (`$12`), straight into the planner, so the serial link is no longer in the
//! way. Runs that are straight to within tolerance are merged into one line for
//! the same reason.
//!
//! # How
//!
//! Greedy: from each point, take the longest following run that a single line
//! or a single arc reproduces within tolerance, whichever covers more points.
//! An arc must
//!
//! - pass within tolerance of every point it replaces,
//! - stray less than tolerance from every chord it replaces — otherwise
//!   a long straight lead-in followed by a curve would be swept into one arc
//!   that cuts well wide of the straight part,
//! - turn the same way the whole time, and sweep at most a half turn. A sweep
//!   near a full turn would put the end near the start, which the firmware can
//!   read as a full circle.
//!
//! Vertices of a flattened curve lie *on* the curve, so an arc through them
//! stays within the flattening error plus `tolerance` of the original.

use hburn_geom::{Point, distance_to_segment};

/// Merged lines and fitted arcs may stray this far from the points they
/// replace, in millimetres.
///
/// Twenty microns, on top of the 10 µm flattening budget: still several times
/// finer than a laser kerf.
pub const ARC_TOLERANCE_MM: f64 = 0.02;

/// Longest run considered for one line or arc. Fitting is quadratic in the run
/// length; a half-turn arc of 500 mm radius flattens to well under this.
const MAX_RUN: usize = 400;

/// Arcs flatter than this are numerically fragile and gain nothing over a line.
const MAX_RADIUS_MM: f64 = 5_000.0;

/// One emitted move. The start is always the previous move's end.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Segment {
    Line(Point),
    Arc {
        to: Point,
        center: Point,
        clockwise: bool,
    },
}

/// Fit lines and arcs to the path `start → points[0] → points[1] → …`.
///
/// The result ends exactly at the last point, and every segment's end is one of
/// the input points, so nothing drifts.
#[must_use]
pub fn fit(start: Point, points: &[Point], tolerance: f64) -> Vec<Segment> {
    // Coincident points would make degenerate chords and circles.
    let mut pts = Vec::with_capacity(points.len() + 1);
    pts.push(start);
    for &p in points {
        if !p.x.is_finite() || !p.y.is_finite() {
            continue;
        }
        if pts.last().is_some_and(|q: &Point| q.distance(p) <= 1e-9) {
            continue;
        }
        pts.push(p);
    }

    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < pts.len() {
        let limit = (i + MAX_RUN).min(pts.len() - 1);

        let mut line_end = i + 1;
        while line_end < limit && line_fits(&pts[i..=line_end + 1], tolerance) {
            line_end += 1;
        }

        let mut arc = None;
        let mut j = i + 2;
        while j <= limit {
            match arc_fit(&pts[i..=j], tolerance) {
                Some(found) => arc = Some((j, found)),
                None => break,
            }
            j += 1;
        }

        match arc {
            Some((end, (center, clockwise))) if end > line_end => {
                out.push(Segment::Arc {
                    to: pts[end],
                    center,
                    clockwise,
                });
                i = end;
            }
            _ => {
                out.push(Segment::Line(pts[line_end]));
                i = line_end;
            }
        }
    }
    out
}

/// Whether one straight line from the first point to the last reproduces the
/// whole run: every point within tolerance of it and moving steadily forward,
/// so an out-and-back spike is never flattened away.
fn line_fits(run: &[Point], tolerance: f64) -> bool {
    let (a, b) = (run[0], run[run.len() - 1]);
    let dir = b - a;
    let len = dir.hypot();
    if len <= 1e-9 {
        return false;
    }
    let unit = dir / len;
    let mut last_along = 0.0;
    for &p in &run[1..run.len() - 1] {
        let v = p - a;
        let along = v.dot(unit);
        let across = v.cross(unit).abs();
        if across > tolerance || along < last_along - 1e-9 || along > len + 1e-9 {
            return false;
        }
        last_along = along;
    }
    true
}

/// Fit one arc through the first, middle and last points of the run, and keep
/// it only if it reproduces the whole run. Returns the centre and direction.
fn arc_fit(run: &[Point], tolerance: f64) -> Option<(Point, bool)> {
    let (a, m, b) = (run[0], run[run.len() / 2], run[run.len() - 1]);
    let center = circumcenter(a, m, b)?;
    let radius = center.distance(a);
    if !(radius.is_finite() && radius <= MAX_RADIUS_MM) {
        return None;
    }
    // Counter-clockwise when the path turns left.
    let ccw = (m - a).cross(b - m) > 0.0;

    let mut sweep = 0.0;
    for pair in run.windows(2) {
        let (p, q) = (pair[0], pair[1]);
        if (center.distance(q) - radius).abs() > tolerance {
            return None;
        }
        let (u, v) = (p - center, q - center);
        let step = v.cross(u).atan2(u.dot(v));
        // `step` is the clockwise angle from u to v; the counter-clockwise
        // angle is its negation.
        let step = if ccw { -step } else { step };
        if step <= 0.0 {
            return None;
        }
        // How far the arc strays from this chord, measured at its middle.
        // Not the textbook sagitta: the ends sit up to `tolerance` off the
        // circle, and that adds to the bulge.
        let mid = (u / u.hypot() + v / v.hypot()).normalize() * radius;
        if !mid.is_finite() || distance_to_segment(center + mid, p, q) > tolerance {
            return None;
        }
        sweep += step;
    }
    (sweep <= std::f64::consts::PI).then_some((center, !ccw))
}

/// Centre of the circle through three points, or `None` if they are
/// (nearly) collinear.
fn circumcenter(a: Point, b: Point, c: Point) -> Option<Point> {
    let (ab, ac) = (b - a, c - a);
    let d = 2.0 * ab.cross(ac);
    let scale = ab.hypot2().max(ac.hypot2());
    if d.abs() <= 1e-12 * scale.max(1e-12) {
        return None;
    }
    let (ab2, ac2) = (ab.hypot2(), ac.hypot2());
    let ux = (ac.y * ab2 - ab.y * ac2) / d;
    let uy = (ab.x * ac2 - ac.x * ab2) / d;
    Some(Point::new(a.x + ux, a.y + uy))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_geom::{BezPath, MACHINE_TOLERANCE_MM, flatten_bezpath};
    use kurbo::Shape as _;
    use std::f64::consts::{PI, TAU};

    /// Flatten a closed shape the way the toolpath generator does.
    fn flattened(path: &BezPath) -> Vec<Point> {
        let mut poly = flatten_bezpath(path, MACHINE_TOLERANCE_MM).remove(0);
        if poly.closed {
            let first = poly.points[0];
            poly.points.push(first);
        }
        poly.points
    }

    fn circle(center: Point, radius: f64) -> Vec<Point> {
        flattened(&kurbo::Circle::new(center, radius).to_path(1e-6))
    }

    /// Walk the fitted segments densely, for checking how far they stray.
    fn sample(start: Point, segments: &[Segment]) -> Vec<Point> {
        let mut out = vec![start];
        let mut at = start;
        for seg in segments {
            match *seg {
                Segment::Line(to) => {
                    for k in 1..=20 {
                        out.push(at.lerp(to, f64::from(k) / 20.0));
                    }
                    at = to;
                }
                Segment::Arc {
                    to,
                    center,
                    clockwise,
                } => {
                    let r = center.distance(at);
                    let a0 = (at - center).atan2();
                    let mut a1 = (to - center).atan2();
                    if clockwise {
                        while a1 >= a0 {
                            a1 -= TAU;
                        }
                    } else {
                        while a1 <= a0 {
                            a1 += TAU;
                        }
                    }
                    for k in 1..=50 {
                        let t = a0 + (a1 - a0) * f64::from(k) / 50.0;
                        out.push(center + kurbo::Vec2::new(t.cos(), t.sin()) * r);
                    }
                    at = to;
                }
            }
        }
        out
    }

    fn end_of(segments: &[Segment]) -> Point {
        match *segments.last().unwrap() {
            Segment::Line(to) | Segment::Arc { to, .. } => to,
        }
    }

    #[test]
    fn a_circle_becomes_a_handful_of_arcs() {
        let pts = circle(Point::new(50.0, 50.0), 2.0);
        assert!(pts.len() > 20, "premise: flattened into many segments");
        let segs = fit(pts[0], &pts[1..], ARC_TOLERANCE_MM);
        // Half a turn at most per arc, so a full circle is two or three.
        assert!(segs.len() <= 3, "{} segments: {segs:?}", segs.len());
        assert!(segs.iter().all(|s| matches!(s, Segment::Arc { .. })));
        for s in &segs {
            if let Segment::Arc { center, .. } = s {
                assert!(center.distance(Point::new(50.0, 50.0)) < 0.01);
            }
        }
    }

    #[test]
    fn fitted_arcs_stay_on_the_circle() {
        let c = Point::new(10.0, -5.0);
        for r in [0.5, 3.0, 40.0, 300.0] {
            let pts = circle(c, r);
            let segs = fit(pts[0], &pts[1..], ARC_TOLERANCE_MM);
            for p in sample(pts[0], &segs) {
                let err = (p.distance(c) - r).abs();
                assert!(
                    err <= ARC_TOLERANCE_MM + MACHINE_TOLERANCE_MM,
                    "r={r}: off by {err}"
                );
            }
        }
    }

    #[test]
    fn direction_matches_the_path() {
        // Counter-clockwise quarter: left turn.
        let ccw: Vec<Point> = (0..=20)
            .map(|k| {
                let t = PI / 2.0 * f64::from(k) / 20.0;
                Point::new(t.cos() * 10.0, t.sin() * 10.0)
            })
            .collect();
        let segs = fit(ccw[0], &ccw[1..], ARC_TOLERANCE_MM);
        assert!(
            matches!(
                segs[..],
                [Segment::Arc {
                    clockwise: false,
                    ..
                }]
            ),
            "{segs:?}"
        );

        let cw: Vec<Point> = ccw.iter().rev().copied().collect();
        let segs = fit(cw[0], &cw[1..], ARC_TOLERANCE_MM);
        assert!(
            matches!(
                segs[..],
                [Segment::Arc {
                    clockwise: true,
                    ..
                }]
            ),
            "{segs:?}"
        );
    }

    #[test]
    fn corners_are_kept_sharp() {
        // A rectangle has no curves: four lines, and every corner exact.
        let pts = [
            Point::new(10.0, 0.0),
            Point::new(10.0, 5.0),
            Point::new(0.0, 5.0),
            Point::new(0.0, 0.0),
        ];
        let segs = fit(Point::ORIGIN, &pts, ARC_TOLERANCE_MM);
        assert_eq!(segs, pts.map(Segment::Line).to_vec());
    }

    #[test]
    fn collinear_runs_merge_into_one_line() {
        let pts: Vec<Point> = (1..=50).map(|k| Point::new(f64::from(k), 0.0)).collect();
        let segs = fit(Point::ORIGIN, &pts, ARC_TOLERANCE_MM);
        assert_eq!(segs, vec![Segment::Line(Point::new(50.0, 0.0))]);
    }

    #[test]
    fn an_out_and_back_spike_is_not_merged_away() {
        // Collinear, but doubling back: one line from start to end would skip
        // the excursion to x=10 entirely.
        let pts = [Point::new(10.0, 0.0), Point::new(5.0, 0.0)];
        let segs = fit(Point::ORIGIN, &pts, ARC_TOLERANCE_MM);
        assert_eq!(segs, pts.map(Segment::Line).to_vec());
    }

    #[test]
    fn a_straight_lead_in_is_not_swept_into_the_arc() {
        // A long line followed by a curve. Three points on it always define a
        // circle; the chord check is what stops the line being bowed out.
        let mut pts = vec![Point::new(20.0, 0.0)];
        pts.extend((1..=20).map(|k| {
            let t = PI / 2.0 * f64::from(k) / 20.0;
            Point::new(20.0 + t.sin() * 5.0, 5.0 - t.cos() * 5.0)
        }));
        let segs = fit(Point::ORIGIN, &pts, ARC_TOLERANCE_MM);
        assert!(matches!(segs[0], Segment::Line(_)), "{segs:?}");
        for p in sample(Point::ORIGIN, &segs) {
            if p.x <= 20.0 {
                assert!(p.y.abs() <= ARC_TOLERANCE_MM, "lead-in bowed out to {p:?}");
            }
        }
        assert!(segs[1..].iter().all(|s| matches!(s, Segment::Arc { .. })));
    }

    #[test]
    fn an_s_curve_splits_where_it_changes_direction() {
        let path = {
            let mut p = BezPath::new();
            p.move_to((0.0, 0.0));
            p.curve_to((10.0, 0.0), (0.0, 10.0), (10.0, 10.0));
            p
        };
        let pts = flatten_bezpath(&path, MACHINE_TOLERANCE_MM)
            .remove(0)
            .points;
        let segs = fit(pts[0], &pts[1..], ARC_TOLERANCE_MM);
        assert!(
            segs.len() < pts.len() / 2,
            "{} of {}",
            segs.len(),
            pts.len()
        );
        let dirs: Vec<bool> = segs
            .iter()
            .filter_map(|s| match s {
                Segment::Arc { clockwise, .. } => Some(*clockwise),
                Segment::Line(_) => None,
            })
            .collect();
        assert!(dirs.contains(&true) && dirs.contains(&false), "{dirs:?}");
    }

    #[test]
    fn always_ends_exactly_on_the_last_point() {
        let pts = circle(Point::new(3.0, 4.0), 7.0);
        let segs = fit(pts[0], &pts[1..], ARC_TOLERANCE_MM);
        assert_eq!(end_of(&segs), *pts.last().unwrap());
    }

    #[test]
    fn no_arc_sweeps_more_than_half_a_turn() {
        let c = Point::new(0.0, 0.0);
        let pts = circle(c, 25.0);
        let segs = fit(pts[0], &pts[1..], ARC_TOLERANCE_MM);
        assert!(segs.len() >= 2);
        let mut at = pts[0];
        for s in &segs {
            if let Segment::Arc {
                to,
                center,
                clockwise,
            } = *s
            {
                let (u, v) = (at - center, to - center);
                // Angle travelled in the arc's own direction, 0..TAU.
                let mut sweep = v.cross(u).atan2(u.dot(v));
                if !clockwise {
                    sweep = -sweep;
                }
                if sweep < 0.0 {
                    sweep += TAU;
                }
                assert!(sweep <= PI + 1e-9, "sweep {sweep}");
            }
            at = end_of(std::slice::from_ref(s));
        }
    }

    #[test]
    fn degenerate_input_is_harmless() {
        assert!(fit(Point::ORIGIN, &[], ARC_TOLERANCE_MM).is_empty());
        assert!(
            fit(
                Point::ORIGIN,
                &[Point::ORIGIN, Point::ORIGIN],
                ARC_TOLERANCE_MM
            )
            .is_empty()
        );
        let segs = fit(
            Point::ORIGIN,
            &[Point::new(f64::NAN, 1.0), Point::new(1.0, 1.0)],
            0.02,
        );
        assert_eq!(segs, vec![Segment::Line(Point::new(1.0, 1.0))]);
    }
}
