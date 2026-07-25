//! Power map to burnable scan lines.

use crate::dither::PowerMap;
use hburn_geom::{Point, Rect};

/// How to sweep an image.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanOptions {
    /// Distance between scan lines, in millimetres. Also the horizontal sample
    /// spacing, so dots come out square.
    pub interval: f64,
    /// Extra travel at each end of a row, run with the laser off so the head is
    /// already at speed when it reaches the image.
    pub overscan: f64,
    /// Sweep alternate rows in the opposite direction.
    pub bidirectional: bool,
    /// Power below this is treated as zero and not burned.
    ///
    /// Real lasers have a firing threshold; commanding 2% typically does
    /// nothing but still costs a G-code line. Dropping those runs shortens the
    /// program without changing the result.
    pub min_power: f32,
    /// Power values are rounded to this step before run-length merging.
    ///
    /// The merge is what keeps a raster job within serial bandwidth, and it
    /// only fires on *exactly* equal neighbours. Quantising first turns a
    /// gradient's imperceptible pixel-to-pixel differences into long runs.
    pub power_quantum: f32,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            interval: 0.1,
            overscan: 2.0,
            bidirectional: true,
            min_power: 0.02,
            // 1/64. Finer than any material's visible response, and far finer
            // than the eye can see in a burn, but coarse enough that smooth
            // gradients merge into runs instead of one move per pixel.
            power_quantum: 1.0 / 64.0,
        }
    }
}

impl ScanOptions {
    pub fn sanitize(&mut self) {
        if !self.interval.is_finite() || self.interval <= 0.0 {
            self.interval = 0.1;
        }
        self.interval = self.interval.max(0.005);
        if !self.overscan.is_finite() || self.overscan < 0.0 {
            self.overscan = 0.0;
        }
        self.min_power = if self.min_power.is_finite() {
            self.min_power.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.power_quantum = if self.power_quantum.is_finite() && self.power_quantum > 0.0 {
            self.power_quantum.clamp(1.0 / 1024.0, 1.0)
        } else {
            1.0 / 64.0
        };
    }
}

/// One run of constant power along a scan line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScanSegment {
    pub start: Point,
    pub end: Point,
    pub power: f32,
}

impl ScanSegment {
    #[must_use]
    pub fn length(&self) -> f64 {
        (self.end - self.start).hypot()
    }
}

/// One sweep across the image.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanRow {
    /// Where the head starts moving, before the first burn.
    pub lead_in: Point,
    /// Where the head may stop, after the last burn.
    pub lead_out: Point,
    /// Runs to burn, in traversal order. Never empty — blank rows are dropped.
    pub segments: Vec<ScanSegment>,
}

/// Upper bound on scan rows, matching the vector filler's guard.
const MAX_ROWS: usize = 200_000;

/// Sweep a power map placed at `area` in world coordinates.
///
/// Rows are emitted top-down, matching image order, and rows with nothing to
/// burn are skipped entirely rather than emitted as empty travel.
#[must_use]
pub fn generate_scanlines(map: &PowerMap, area: Rect, options: &ScanOptions) -> Vec<ScanRow> {
    let mut options = options.clone();
    options.sanitize();

    if map.is_empty() || area.width() <= 0.0 || area.height() <= 0.0 {
        return Vec::new();
    }

    let row_count = (area.height() / options.interval).ceil();
    let sample_count = (area.width() / options.interval).ceil();
    if !row_count.is_finite() || !sample_count.is_finite() {
        return Vec::new();
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (row_count, sample_count) = (row_count as usize, sample_count as usize);

    if row_count > MAX_ROWS {
        log::warn!(
            "raster interval {}mm over {}mm would need {row_count} rows; skipping",
            options.interval,
            area.height()
        );
        return Vec::new();
    }

    let mut rows = Vec::new();
    let mut run: Vec<f32> = vec![0.0; sample_count];

    for row in 0..row_count {
        // Image row 0 is the top of the picture; world Y grows upward, so the
        // first row sits at the top edge of the placement rectangle.
        #[allow(clippy::cast_precision_loss)]
        let y = area.y1 - (row as f64 + 0.5) * options.interval;
        if y < area.y0 {
            break;
        }

        sample_row(map, area, y, &mut run, &options);

        let mut segments = merge_runs(&run, area, y, &options);
        if segments.is_empty() {
            continue;
        }

        // Alternate direction so the head does not fly back across the whole
        // image after every row.
        let reversed = options.bidirectional && row % 2 == 1;
        if reversed {
            segments.reverse();
            for s in &mut segments {
                std::mem::swap(&mut s.start, &mut s.end);
            }
        }

        let first = segments.first().expect("non-empty").start;
        let last = segments.last().expect("non-empty").end;
        let lead = if reversed {
            options.overscan
        } else {
            -options.overscan
        };

        rows.push(ScanRow {
            lead_in: Point::new(first.x + lead, y),
            lead_out: Point::new(last.x - lead, y),
            segments,
        });
    }

    rows
}

/// Sample one row of the power map into `out`, quantised and thresholded.
fn sample_row(map: &PowerMap, area: Rect, y: f64, out: &mut [f32], options: &ScanOptions) {
    // Map world Y to image row. The image's top edge is area.y1.
    let v = ((area.y1 - y) / area.height() * f64::from(map.height)).floor();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let v = (v.max(0.0) as u32).min(map.height.saturating_sub(1));

    for (i, slot) in out.iter_mut().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let x = area.x0 + (i as f64 + 0.5) * options.interval;
        let u = ((x - area.x0) / area.width() * f64::from(map.width)).floor();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let u = (u.max(0.0) as u32).min(map.width.saturating_sub(1));

        let raw = map.get(u, v);
        let quantised = (raw / options.power_quantum).round() * options.power_quantum;
        *slot = if quantised < options.min_power {
            0.0
        } else {
            quantised.clamp(0.0, 1.0)
        };
    }
}

/// Collapse a sampled row into runs of equal power, dropping the zeros.
///
/// This is the step that makes raster engraving feasible over serial: a
/// thousand samples across a row typically collapse to a few dozen runs.
fn merge_runs(run: &[f32], area: Rect, y: f64, options: &ScanOptions) -> Vec<ScanSegment> {
    let mut segments = Vec::new();
    let mut index = 0usize;

    while index < run.len() {
        let power = run[index];
        let start = index;
        while index < run.len() && run[index] == power {
            index += 1;
        }
        if power <= 0.0 {
            continue;
        }

        #[allow(clippy::cast_precision_loss)]
        let x0 = area.x0 + start as f64 * options.interval;
        #[allow(clippy::cast_precision_loss)]
        let x1 = area.x0 + index as f64 * options.interval;

        segments.push(ScanSegment {
            start: Point::new(x0.min(area.x1), y),
            end: Point::new(x1.min(area.x1), y),
            power,
        });
    }

    segments
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adjust::GrayImage;
    use crate::dither::to_power_map;
    use hburn_doc::DitherMode;

    fn options(interval: f64) -> ScanOptions {
        ScanOptions {
            interval,
            overscan: 0.0,
            bidirectional: false,
            ..Default::default()
        }
    }

    fn area() -> Rect {
        Rect::new(0.0, 0.0, 10.0, 10.0)
    }

    /// A fully black image: every pixel burns.
    fn solid_black(w: u32, h: u32) -> PowerMap {
        to_power_map(&GrayImage::filled(w, h, 0), DitherMode::Grayscale)
    }

    #[test]
    fn a_solid_image_sweeps_every_row_edge_to_edge() {
        let map = solid_black(10, 10);
        let rows = generate_scanlines(&map, area(), &options(1.0));

        assert_eq!(rows.len(), 10);
        for row in &rows {
            assert_eq!(row.segments.len(), 1, "solid row should merge to one run");
            let s = row.segments[0];
            assert!((s.length() - 10.0).abs() < 1e-9, "{s:?}");
            assert!((s.power - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn a_blank_image_produces_no_rows() {
        // White burns nothing, and emitting empty rows would be pure travel.
        let map = to_power_map(&GrayImage::filled(10, 10, 255), DitherMode::Grayscale);
        assert!(generate_scanlines(&map, area(), &options(1.0)).is_empty());
    }

    #[test]
    fn rows_run_top_down_matching_image_order() {
        let map = solid_black(4, 4);
        let rows = generate_scanlines(&map, area(), &options(2.5));
        let ys: Vec<f64> = rows.iter().map(|r| r.segments[0].start.y).collect();

        assert!(ys[0] > ys[1], "first row should be at the top: {ys:?}");
        assert!(ys[0] < 10.0 && *ys.last().expect("rows") > 0.0);
    }

    #[test]
    fn blank_regions_split_a_row_into_separate_runs() {
        // Left quarter black, middle white, right quarter black.
        let mut pixels = vec![255u8; 8];
        pixels[0] = 0;
        pixels[1] = 0;
        pixels[6] = 0;
        pixels[7] = 0;
        let img = GrayImage::new(8, 1, pixels).expect("valid");
        let map = to_power_map(&img, DitherMode::Grayscale);

        let rows = generate_scanlines(&map, Rect::new(0.0, 0.0, 8.0, 1.0), &options(1.0));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].segments.len(), 2, "white gap should split the row");
        assert!(rows[0].segments[0].start.x < rows[0].segments[1].start.x);
    }

    #[test]
    fn run_length_merging_keeps_a_photo_within_serial_bandwidth() {
        // The constraint that shapes this whole crate. A 100mm smooth gradient
        // at 0.1mm interval is 1000 rows of 1000 samples. Emitting one move per
        // sample is a million moves, which 115200 baud cannot deliver fast
        // enough to keep the planner fed.
        let width = 400u32;
        let height = 400u32;
        let mut pixels = Vec::with_capacity((width * height) as usize);
        for _ in 0..height {
            for x in 0..width {
                #[allow(clippy::cast_possible_truncation)]
                pixels.push((x * 255 / (width - 1)) as u8);
            }
        }
        let img = GrayImage::new(width, height, pixels).expect("valid");
        let map = to_power_map(&img, DitherMode::Grayscale);

        let rows = generate_scanlines(
            &map,
            Rect::new(0.0, 0.0, 40.0, 40.0),
            &ScanOptions {
                interval: 0.1,
                ..Default::default()
            },
        );

        let samples_per_row = 400;
        let total: usize = rows.iter().map(|r| r.segments.len()).sum();
        let naive = rows.len() * samples_per_row;

        assert!(
            total * 4 < naive,
            "merging saved too little: {total} segments vs {naive} samples"
        );
        // A 64-level quantum over a smooth ramp should land near 64 runs a row.
        let per_row = total / rows.len().max(1);
        assert!(
            per_row <= 80,
            "{per_row} runs per row is more than expected"
        );
    }

    #[test]
    fn dithered_input_still_merges_solid_areas() {
        // Dithered output is binary, so black regions become one long run.
        let img = GrayImage::filled(200, 4, 0);
        let map = to_power_map(&img, DitherMode::FloydSteinberg);
        let rows = generate_scanlines(&map, Rect::new(0.0, 0.0, 20.0, 0.4), &options(0.1));
        for row in &rows {
            assert_eq!(row.segments.len(), 1, "solid black should be one run");
        }
    }

    #[test]
    fn min_power_drops_runs_the_laser_would_not_fire_anyway() {
        // A very light grey: real hardware would not mark, but it still costs a
        // G-code line.
        let img = GrayImage::filled(10, 1, 250);
        let map = to_power_map(&img, DitherMode::Grayscale);

        let mut opts = options(1.0);
        opts.min_power = 0.0;
        assert!(!generate_scanlines(&map, Rect::new(0.0, 0.0, 10.0, 1.0), &opts).is_empty());

        opts.min_power = 0.1;
        assert!(
            generate_scanlines(&map, Rect::new(0.0, 0.0, 10.0, 1.0), &opts).is_empty(),
            "faint runs should be dropped"
        );
    }

    #[test]
    fn bidirectional_alternates_direction_and_leads() {
        let map = solid_black(4, 4);
        let mut opts = options(2.5);
        opts.bidirectional = true;
        opts.overscan = 3.0;
        let rows = generate_scanlines(&map, area(), &opts);

        assert!(
            rows[0].segments[0].start.x < rows[0].segments[0].end.x,
            "row 0 +X"
        );
        assert!(
            rows[1].segments[0].start.x > rows[1].segments[0].end.x,
            "row 1 -X"
        );

        // Leads extend outward from the burn in the direction of travel.
        assert!(rows[0].lead_in.x < rows[0].segments[0].start.x);
        assert!(rows[1].lead_in.x > rows[1].segments[0].start.x);
    }

    #[test]
    fn overscan_does_not_change_what_is_burned() {
        let map = solid_black(4, 4);
        let mut opts = options(2.5);
        let plain: f64 = generate_scanlines(&map, area(), &opts)
            .iter()
            .flat_map(|r| &r.segments)
            .map(ScanSegment::length)
            .sum();

        opts.overscan = 5.0;
        let with_overscan: f64 = generate_scanlines(&map, area(), &opts)
            .iter()
            .flat_map(|r| &r.segments)
            .map(ScanSegment::length)
            .sum();

        assert!((plain - with_overscan).abs() < 1e-9, "burn length changed");
    }

    #[test]
    fn segments_stay_inside_the_placement_rectangle() {
        let map = solid_black(7, 7);
        // An area whose width is not a whole number of intervals.
        let rect = Rect::new(5.0, 5.0, 12.3, 12.3);
        let rows = generate_scanlines(&map, rect, &options(1.0));

        for row in &rows {
            for s in &row.segments {
                for p in [s.start, s.end] {
                    assert!(
                        p.x >= rect.x0 - 1e-9 && p.x <= rect.x1 + 1e-9,
                        "segment {s:?} escaped {rect:?}"
                    );
                    assert!(p.y >= rect.y0 - 1e-9 && p.y <= rect.y1 + 1e-9);
                }
            }
        }
    }

    #[test]
    fn power_is_always_in_range() {
        let img = GrayImage::new(4, 1, vec![0, 80, 170, 255]).expect("valid");
        let map = to_power_map(&img, DitherMode::Grayscale);
        let rows = generate_scanlines(&map, Rect::new(0.0, 0.0, 4.0, 1.0), &options(1.0));

        for row in &rows {
            for s in &row.segments {
                assert!(
                    (0.0..=1.0).contains(&s.power),
                    "power {} out of range",
                    s.power
                );
            }
        }
    }

    #[test]
    fn degenerate_placement_produces_nothing() {
        let map = solid_black(4, 4);
        assert!(generate_scanlines(&map, Rect::new(0.0, 0.0, 0.0, 10.0), &options(1.0)).is_empty());
        assert!(generate_scanlines(&map, Rect::new(0.0, 0.0, 10.0, 0.0), &options(1.0)).is_empty());
    }

    #[test]
    fn a_pathological_interval_is_refused() {
        let map = solid_black(4, 4);
        let mut opts = options(1.0);
        opts.interval = 1e-9; // floored to 0.005 by sanitize
        // 2000mm at 5 microns is 400,000 rows, past the cap.
        let rows = generate_scanlines(&map, Rect::new(0.0, 0.0, 10.0, 2000.0), &opts);
        assert!(rows.is_empty());
    }

    #[test]
    fn sanitize_rejects_nonsense() {
        let mut o = ScanOptions {
            interval: -1.0,
            overscan: f64::NAN,
            min_power: 5.0,
            power_quantum: 0.0,
            bidirectional: true,
        };
        o.sanitize();
        assert!(o.interval >= 0.005);
        assert_eq!(o.overscan, 0.0);
        assert_eq!(o.min_power, 1.0);
        assert!(o.power_quantum > 0.0);
    }
}
