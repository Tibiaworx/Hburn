//! Scanline fill: clearing the interior of closed contours.
//!
//! The laser sweeps back and forth across the shape, burning only where the
//! material is inside it. That is a scanline rasterisation problem, and the
//! interesting parts are the edge cases rather than the sweep itself.

use hburn_geom::{Affine, EPSILON, Point, Polyline, Rect};
use serde::{Deserialize, Serialize};

/// How to fill a region.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FillOptions {
    /// Distance between scan lines, in millimetres.
    ///
    /// The ideal value produces lines that just touch without overlapping. Too
    /// large leaves visible banding; too small wastes time and over-burns.
    pub interval: f64,
    /// Fill direction in radians, counter-clockwise from the X axis.
    pub angle: f64,
    /// Extra travel added at each end of a scan line, in millimetres.
    ///
    /// The head accelerates through this distance with the laser off, so the
    /// beam is already at full speed when it reaches the material. Without it,
    /// the slow-moving head over-burns both edges and the fill comes out with
    /// dark bands down each side.
    pub overscan: f64,
    /// Cut on both the forward and return sweep.
    ///
    /// Roughly halves the time. Any backlash in the machine shows up as a
    /// characteristic comb pattern, which is why it can be turned off.
    pub bidirectional: bool,
    /// Run a second pass rotated 90 degrees for more even coverage.
    pub cross_hatch: bool,
}

impl Default for FillOptions {
    fn default() -> Self {
        Self {
            // 0.1mm is a reasonable starting point for a diode laser's spot.
            interval: 0.1,
            angle: 0.0,
            overscan: 2.0,
            bidirectional: true,
            cross_hatch: false,
        }
    }
}

impl FillOptions {
    /// Clamp to values that will produce a finite, sane number of scan lines.
    pub fn sanitize(&mut self) {
        if !self.interval.is_finite() || self.interval <= 0.0 {
            self.interval = 0.1;
        }
        // Below ~5 microns the line count explodes without any physical
        // benefit — no laser this targets has a spot that fine.
        self.interval = self.interval.max(0.005);
        if !self.angle.is_finite() {
            self.angle = 0.0;
        }
        if !self.overscan.is_finite() || self.overscan < 0.0 {
            self.overscan = 0.0;
        }
    }
}

/// One span of material to burn, in world coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span {
    pub start: Point,
    pub end: Point,
    /// Where the head should begin moving, `overscan` before `start`.
    pub lead_in: Point,
    /// Where the head may stop, `overscan` past `end`.
    pub lead_out: Point,
}

impl Span {
    /// Length of the burned portion.
    #[must_use]
    pub fn length(&self) -> f64 {
        (self.end - self.start).hypot()
    }
}

/// Upper bound on scan lines per pass.
///
/// A pathological interval against a large shape would otherwise try to
/// allocate hundreds of millions of spans and take the application down. This
/// is far above any real job: a 300mm shape at 0.05mm is 6,000 lines.
const MAX_SCANLINES: usize = 200_000;

/// Generate fill spans for a set of closed contours.
///
/// Contours are interpreted with the even-odd rule, so nested contours
/// alternate between material and hole. That matches how SVG and DXF describe
/// shapes with holes, and it means a ring fills as a ring rather than as a
/// solid disc.
///
/// Open contours are ignored: they enclose no area, and treating their implicit
/// closure as material would burn regions the user never drew.
#[must_use]
pub fn generate_fill(contours: &[Polyline], options: &FillOptions) -> Vec<Span> {
    let mut options = options.clone();
    options.sanitize();

    let mut spans = sweep(contours, &options, options.angle);

    if options.cross_hatch {
        spans.extend(sweep(
            contours,
            &options,
            options.angle + std::f64::consts::FRAC_PI_2,
        ));
    }

    spans
}

/// Sweep one direction, at `angle`.
fn sweep(contours: &[Polyline], options: &FillOptions, angle: f64) -> Vec<Span> {
    // Rotate the world so scan lines are horizontal, sweep, then rotate the
    // resulting spans back. Far simpler than intersecting against arbitrary
    // oriented lines, and the rotation is exact enough at f64.
    let to_scan = Affine::rotate(-angle);
    let from_scan = Affine::rotate(angle);

    let rotated: Vec<Polyline> = contours
        .iter()
        .filter(|c| c.closed && c.len() >= 3)
        .map(|c| Polyline {
            points: c.points.iter().map(|p| to_scan * *p).collect(),
            closed: true,
        })
        .collect();

    if rotated.is_empty() {
        return Vec::new();
    }

    let Some(bounds) = union_bounds(&rotated) else {
        return Vec::new();
    };

    let height = bounds.y1 - bounds.y0;
    let count = (height / options.interval).ceil();
    if !count.is_finite() || count as usize > MAX_SCANLINES {
        log::warn!(
            "fill interval {}mm over {height}mm would need {count} scan lines; skipping",
            options.interval
        );
        return Vec::new();
    }

    let mut spans = Vec::new();
    let mut crossings: Vec<f64> = Vec::new();
    let mut line_index = 0usize;

    // Start half an interval in, so the first and last lines sit inside the
    // shape rather than exactly on its boundary where crossings are ambiguous.
    let mut y = bounds.y0 + options.interval / 2.0;
    while y < bounds.y1 {
        crossings.clear();
        for contour in &rotated {
            collect_crossings(contour, y, &mut crossings);
        }
        crossings.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

        // Even-odd: interior spans are the pairs.
        let mut row: Vec<Span> = Vec::new();
        for pair in crossings.chunks_exact(2) {
            let (x0, x1) = (pair[0], pair[1]);
            if x1 - x0 <= EPSILON {
                continue;
            }
            row.push(Span {
                start: from_scan * Point::new(x0, y),
                end: from_scan * Point::new(x1, y),
                lead_in: from_scan * Point::new(x0 - options.overscan, y),
                lead_out: from_scan * Point::new(x1 + options.overscan, y),
            });
        }

        // Alternate sweep direction so the head does not fly back to the left
        // edge after every line.
        if options.bidirectional && line_index % 2 == 1 {
            row.reverse();
            for span in &mut row {
                *span = Span {
                    start: span.end,
                    end: span.start,
                    lead_in: span.lead_out,
                    lead_out: span.lead_in,
                };
            }
        }

        spans.append(&mut row);
        line_index += 1;
        y += options.interval;
    }

    spans
}

/// X positions where the horizontal line at `y` crosses this contour.
///
/// Uses the half-open rule `(a.y > y) != (b.y > y)`, which is what makes
/// vertices lying exactly on a scan line behave. Counting both segments meeting
/// at such a vertex would produce a doubled crossing and invert inside/outside
/// for the rest of the line — the classic scanline artefact where a fill
/// suddenly stops halfway across a shape.
fn collect_crossings(contour: &Polyline, y: f64, out: &mut Vec<f64>) {
    for (a, b) in contour.segments() {
        if (a.y > y) != (b.y > y) {
            let dy = b.y - a.y;
            if dy.abs() > EPSILON {
                let t = (y - a.y) / dy;
                out.push((b.x - a.x).mul_add(t, a.x));
            }
        }
    }
}

/// Bounding box covering every contour.
fn union_bounds(contours: &[Polyline]) -> Option<Rect> {
    contours
        .iter()
        .filter_map(Polyline::bounds)
        .reduce(|a, b| a.union(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::FRAC_PI_2;

    fn square(x: f64, y: f64, size: f64) -> Polyline {
        Polyline::from_points(
            [
                Point::new(x, y),
                Point::new(x + size, y),
                Point::new(x + size, y + size),
                Point::new(x, y + size),
            ],
            true,
        )
    }

    fn options(interval: f64) -> FillOptions {
        FillOptions {
            interval,
            overscan: 0.0,
            bidirectional: false,
            ..Default::default()
        }
    }

    #[test]
    fn fills_a_square_with_the_expected_line_count_and_length() {
        // 10mm square at 1mm interval, starting half an interval in: lines at
        // y = 0.5, 1.5 ... 9.5, so 10 lines each 10mm long.
        let spans = generate_fill(&[square(0.0, 0.0, 10.0)], &options(1.0));
        assert_eq!(spans.len(), 10);
        for span in &spans {
            assert!((span.length() - 10.0).abs() < 1e-9, "span {span:?}");
        }
    }

    #[test]
    fn interval_controls_density() {
        let coarse = generate_fill(&[square(0.0, 0.0, 10.0)], &options(1.0));
        let fine = generate_fill(&[square(0.0, 0.0, 10.0)], &options(0.1));
        assert_eq!(fine.len(), 100);
        assert!(fine.len() > coarse.len());
    }

    #[test]
    fn a_hole_splits_each_scan_line_into_two_spans() {
        // The load-bearing property: a ring must fill as a ring. Filling
        // straight across the hole would burn away the middle of the part.
        let contours = vec![square(0.0, 0.0, 20.0), square(5.0, 5.0, 10.0)];
        let spans = generate_fill(&contours, &options(1.0));

        // Lines at y = 5.5 .. 14.5 pass through the hole: 10 of the 20 lines.
        let through_hole = spans
            .iter()
            .filter(|s| s.start.y > 5.0 && s.start.y < 15.0)
            .count();
        assert_eq!(through_hole, 20, "10 lines x 2 spans each");

        // Nothing may cross the hole's interior.
        for span in &spans {
            let inside_y = span.start.y > 5.0 && span.start.y < 15.0;
            if inside_y {
                let crosses = span.start.x < 5.0 && span.end.x > 15.0;
                assert!(!crosses, "span {span:?} burns straight through the hole");
            }
        }
    }

    #[test]
    fn nested_islands_alternate_material_and_hole() {
        // outer 30, hole 20, island 10 — the island is material again.
        let contours = vec![
            square(0.0, 0.0, 30.0),
            square(5.0, 5.0, 20.0),
            square(10.0, 10.0, 10.0),
        ];
        let spans = generate_fill(&contours, &options(1.0));

        // A line through the middle crosses 6 boundaries at x = 0, 5, 10, 20,
        // 25, 30 → three spans of material: the ring on the left, the island
        // itself, and the ring on the right. The island is material again, not
        // a hole inside a hole.
        let mid: Vec<&Span> = spans
            .iter()
            .filter(|s| (s.start.y - 15.5).abs() < 1e-9)
            .collect();
        assert_eq!(mid.len(), 3, "left ring, island, right ring");

        let xs: Vec<(f64, f64)> = mid.iter().map(|s| (s.start.x, s.end.x)).collect();
        assert!(
            (xs[0].0 - 0.0).abs() < 1e-9 && (xs[0].1 - 5.0).abs() < 1e-9,
            "{xs:?}"
        );
        assert!(
            (xs[1].0 - 10.0).abs() < 1e-9 && (xs[1].1 - 20.0).abs() < 1e-9,
            "{xs:?}"
        );
        assert!(
            (xs[2].0 - 25.0).abs() < 1e-9 && (xs[2].1 - 30.0).abs() < 1e-9,
            "{xs:?}"
        );
    }

    #[test]
    fn vertices_exactly_on_a_scan_line_do_not_corrupt_the_fill() {
        // A diamond has its left and right vertices exactly on the mid-line.
        // Counting both adjoining segments there would double the crossing and
        // invert inside/outside for the rest of the line.
        let diamond = Polyline::from_points(
            [
                Point::new(10.0, 0.0),
                Point::new(20.0, 10.0),
                Point::new(10.0, 20.0),
                Point::new(0.0, 10.0),
            ],
            true,
        );
        // Interval 1.0 puts scan lines at y = 0.5, 1.5, ... 19.5 — never
        // exactly on 10.0 — so force the issue with an interval that does.
        let spans = generate_fill(&[diamond], &options(20.0 / 3.0));

        for span in &spans {
            assert!(span.length() > 0.0);
            assert!(
                span.start.x >= -1e-9 && span.end.x <= 20.0 + 1e-9,
                "{span:?}"
            );
        }
        assert!(!spans.is_empty());
    }

    #[test]
    fn overscan_extends_the_leads_without_changing_the_burn() {
        let mut opts = options(2.0);
        opts.overscan = 3.0;
        let spans = generate_fill(&[square(0.0, 0.0, 10.0)], &opts);

        for span in &spans {
            assert!((span.length() - 10.0).abs() < 1e-9, "burn length changed");
            assert!(
                (span.lead_in.x - (span.start.x - 3.0)).abs() < 1e-9,
                "lead-in {span:?}"
            );
            assert!(
                (span.lead_out.x - (span.end.x + 3.0)).abs() < 1e-9,
                "lead-out {span:?}"
            );
        }
    }

    #[test]
    fn bidirectional_alternates_sweep_direction() {
        let mut opts = options(1.0);
        opts.bidirectional = true;
        let spans = generate_fill(&[square(0.0, 0.0, 10.0)], &opts);

        // Row 0 sweeps left to right, row 1 right to left.
        assert!(spans[0].start.x < spans[0].end.x, "first row should go +X");
        assert!(spans[1].start.x > spans[1].end.x, "second row should go -X");
        // Both still burn the same length.
        assert!((spans[1].length() - 10.0).abs() < 1e-9);
    }

    #[test]
    fn unidirectional_always_sweeps_the_same_way() {
        let spans = generate_fill(&[square(0.0, 0.0, 10.0)], &options(1.0));
        assert!(spans.iter().all(|s| s.start.x < s.end.x));
    }

    #[test]
    fn fill_angle_rotates_the_scan_direction() {
        let mut opts = options(1.0);
        opts.angle = FRAC_PI_2; // vertical scan lines
        let spans = generate_fill(&[square(0.0, 0.0, 10.0)], &opts);

        assert_eq!(spans.len(), 10);
        for span in &spans {
            // A vertical sweep means constant X along each span.
            assert!(
                (span.start.x - span.end.x).abs() < 1e-6,
                "span should be vertical: {span:?}"
            );
            assert!((span.length() - 10.0).abs() < 1e-6);
        }
    }

    #[test]
    fn a_45_degree_fill_stays_inside_the_shape() {
        let mut opts = options(1.0);
        opts.angle = std::f64::consts::FRAC_PI_4;
        let spans = generate_fill(&[square(0.0, 0.0, 10.0)], &opts);

        assert!(!spans.is_empty());
        for span in &spans {
            for p in [span.start, span.end] {
                assert!(
                    p.x >= -1e-6 && p.x <= 10.0 + 1e-6 && p.y >= -1e-6 && p.y <= 10.0 + 1e-6,
                    "point {p:?} escaped the square"
                );
            }
        }
    }

    #[test]
    fn cross_hatch_adds_a_perpendicular_pass() {
        let mut opts = options(1.0);
        let plain = generate_fill(&[square(0.0, 0.0, 10.0)], &opts);
        opts.cross_hatch = true;
        let hatched = generate_fill(&[square(0.0, 0.0, 10.0)], &opts);

        assert_eq!(hatched.len(), plain.len() * 2);
        // The second half runs perpendicular to the first.
        let first = &hatched[0];
        let second = &hatched[plain.len()];
        assert!(
            (first.start.y - first.end.y).abs() < 1e-6,
            "first pass horizontal"
        );
        assert!(
            (second.start.x - second.end.x).abs() < 1e-6,
            "second pass vertical"
        );
    }

    #[test]
    fn open_contours_are_ignored() {
        // An open path encloses nothing; filling its implicit closure would
        // burn a region the user never drew.
        let open = Polyline::from_points(
            [
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
            ],
            false,
        );
        assert!(generate_fill(&[open], &options(1.0)).is_empty());
    }

    #[test]
    fn degenerate_input_produces_no_spans() {
        assert!(generate_fill(&[], &options(1.0)).is_empty());
        // Zero-area contour.
        let flat = Polyline::from_points(
            [
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(5.0, 0.0),
            ],
            true,
        );
        assert!(generate_fill(&[flat], &options(1.0)).is_empty());
    }

    #[test]
    fn a_pathological_interval_is_bounded_rather_than_hanging() {
        // Two guards work together. `sanitize` floors the interval at 5
        // microns, which is already finer than any spot this targets; the
        // MAX_SCANLINES check then catches whatever the floor still allows over
        // a large shape. Neither may hang or exhaust memory.
        let mut opts = options(1.0);
        opts.interval = 1e-9;

        // 1000mm at the 5-micron floor is exactly at the limit: bounded output.
        let spans = generate_fill(&[square(0.0, 0.0, 1000.0)], &opts);
        assert!(
            spans.len() <= MAX_SCANLINES,
            "{} spans exceeds the cap",
            spans.len()
        );

        // Twice the size is past the limit and must be refused outright rather
        // than allocating for hours of a job nobody wants.
        let refused = generate_fill(&[square(0.0, 0.0, 2000.0)], &opts);
        assert!(
            refused.is_empty(),
            "should have declined, got {}",
            refused.len()
        );
    }

    #[test]
    fn sanitize_rejects_nonsense_settings() {
        let mut opts = FillOptions {
            interval: -1.0,
            angle: f64::NAN,
            overscan: f64::NEG_INFINITY,
            ..Default::default()
        };
        opts.sanitize();
        assert!(opts.interval > 0.0);
        assert_eq!(opts.angle, 0.0);
        assert_eq!(opts.overscan, 0.0);
    }

    #[test]
    fn total_burned_length_approximates_the_area() {
        // Sum of span lengths times interval should approach the area. This is
        // the integral check: it catches whole classes of off-by-one and
        // inside/outside errors that per-span assertions miss.
        let interval = 0.05;
        let spans = generate_fill(&[square(0.0, 0.0, 20.0)], &options(interval));
        let swept: f64 = spans.iter().map(Span::length).sum::<f64>() * interval;
        let area = 400.0;
        assert!(
            (swept - area).abs() / area < 0.01,
            "swept {swept} vs area {area}"
        );
    }

    #[test]
    fn ring_area_excludes_the_hole() {
        let interval = 0.05;
        let contours = vec![square(0.0, 0.0, 20.0), square(5.0, 5.0, 10.0)];
        let spans = generate_fill(&contours, &options(interval));
        let swept: f64 = spans.iter().map(Span::length).sum::<f64>() * interval;
        let expected = 400.0 - 100.0;
        assert!(
            (swept - expected).abs() / expected < 0.01,
            "swept {swept} vs expected {expected}"
        );
    }
}
