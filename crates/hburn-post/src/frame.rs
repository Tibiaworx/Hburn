//! Tracing the outline of a job so material can be positioned under it.
//!
//! The head walks the edge of what is about to be cut, at speed, so the
//! operator can see whether the stock is in the right place before committing
//! to a burn. LightBurn calls this framing.
//!
//! # The laser stays off unless asked
//!
//! A frame is a positioning aid, so it runs as travel moves with the laser off.
//! That is useless on a diode with no red-dot pointer — you cannot see where
//! the head is aimed — so [`FrameOptions::power`] can turn it on at low power.
//!
//! Firing while framing is a deliberate choice each time rather than a default,
//! and the power is clamped to [`MAX_FRAME_POWER`]. The clamp is not a
//! suggestion: a frame runs with the operator leaning over the machine lining
//! up material, which is exactly when their eyes are closest to the beam and
//! least likely to be behind the lid.
//!
//! `M4` rather than `M3`, even at low power, because dynamic mode drops power
//! as the head slows and takes it to zero when stopped. `M3` would sit burning
//! a hole at whatever corner the frame paused on.

use crate::DeviceProfile;
use crate::grbl::format_number;
use hburn_geom::{Point, Rect, convex_hull};
use hburn_toolpath::Toolpath;
use std::fmt::Write;

/// What outline to trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FrameShape {
    /// The rectangle enclosing the job. What you want for squaring up stock.
    #[default]
    BoundingBox,
    /// The tightest convex outline around the job.
    ///
    /// Worth having because on an offcut the bounding box claims material the
    /// job never touches, and the difference decides whether a piece fits.
    Hull,
}

/// Highest power a frame may fire at, as a fraction of full.
///
/// Two percent is visible on a diode against most materials without marking
/// them in the time a frame takes. Deliberately not configurable: the point of
/// the ceiling is that no combination of settings turns a positioning aid into
/// a cut.
pub const MAX_FRAME_POWER: f64 = 0.02;

/// How to run the frame.
#[derive(Debug, Clone)]
pub struct FrameOptions {
    pub shape: FrameShape,
    /// Traverse speed, mm/min.
    pub feed: f64,
    /// Laser power `0.0..=MAX_FRAME_POWER`, or `None` to keep it off.
    pub power: Option<f64>,
    /// Times round the outline. Repeats help when lining stock up by hand.
    pub repeats: u32,
    /// Where to send the head afterwards, if anywhere.
    ///
    /// An explicit coordinate rather than a "return to start" flag, because
    /// there is no portable G-code for "go back where you were". grblHAL has
    /// `G60`/`G61`, but plain GRBL 1.1 answers an unsupported command with
    /// `error:20` — which would abort the frame partway round, leaving the head
    /// somewhere arbitrary. The caller knows the machine position from its
    /// status reports and passes it in.
    pub return_to: Option<Point>,
}

impl Default for FrameOptions {
    fn default() -> Self {
        Self {
            shape: FrameShape::default(),
            feed: 3000.0,
            power: None,
            repeats: 1,
            return_to: None,
        }
    }
}

/// Why a frame could not be produced.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error("there is nothing to frame")]
    Empty,
    #[error("the job is a single point, so there is no outline to trace")]
    Degenerate,
    #[error("the frame would leave the bed")]
    OffBed,
}

/// The outline the head would trace, in bed millimetres.
///
/// Counter-clockwise and not repeating its first point.
///
/// # Errors
///
/// [`FrameError::Empty`] when the toolpath has no moves, and
/// [`FrameError::Degenerate`] when everything sits at one point — there is no
/// outline to walk, and emitting a zero-length frame would look like a machine
/// that ignored the button.
pub fn frame_outline(toolpath: &Toolpath, shape: FrameShape) -> Result<Vec<Point>, FrameError> {
    let points: Vec<Point> = toolpath
        .ops
        .iter()
        .filter_map(hburn_toolpath::Op::end_point)
        .collect();
    if points.is_empty() {
        return Err(FrameError::Empty);
    }

    let bounds = toolpath.bounds().ok_or(FrameError::Empty)?;
    if bounds.width() < MIN_EXTENT_MM && bounds.height() < MIN_EXTENT_MM {
        return Err(FrameError::Degenerate);
    }

    let outline = match shape {
        FrameShape::BoundingBox => rect_ring(bounds),
        FrameShape::Hull => {
            let hull = convex_hull(&points);
            // A job along a single line has no hull with area. The bounding box
            // of that is a thin rectangle, which is still traceable and still
            // tells the operator where the job sits.
            if hull.len() < 3 {
                rect_ring(bounds)
            } else {
                hull
            }
        }
    };
    Ok(outline)
}

/// Smallest extent that counts as having an outline, in millimetres.
///
/// Below this the head would trace something too small to see anyway.
const MIN_EXTENT_MM: f64 = 0.1;

fn rect_ring(r: Rect) -> Vec<Point> {
    // Counter-clockwise from the lower-left, matching the crate's winding rule.
    vec![
        Point::new(r.x0, r.y0),
        Point::new(r.x1, r.y0),
        Point::new(r.x1, r.y1),
        Point::new(r.x0, r.y1),
    ]
}

/// Build a standalone G-code program that traces the job's outline.
///
/// Self-contained: it sets its own modal state and restores the laser to off,
/// so it can be sent between jobs without assuming what came before.
///
/// # Errors
///
/// Propagates [`frame_outline`], and returns [`FrameError::OffBed`] when the
/// outline leaves the machine's travel — better to refuse than to drive the
/// gantry into a stop while the operator is leaning over it.
pub fn frame_program(
    toolpath: &Toolpath,
    options: &FrameOptions,
    profile: &DeviceProfile,
) -> Result<String, FrameError> {
    let raw = frame_outline(toolpath, options.shape)?;

    // The same shift the post-processor applies to the job itself. Without it
    // the frame traces where the artwork sits on the canvas while the cut runs
    // around the machine's zero — so the frame would show the operator a
    // completely different piece of the bed from the one about to be burned,
    // which is worse than having no frame at all.
    let offset =
        crate::origin::offset_for(profile.start_from, profile.job_origin, toolpath.bounds());
    let outline: Vec<Point> = raw
        .into_iter()
        .map(|p| Point::new(p.x - offset.x, p.y - offset.y))
        .collect();

    // Only meaningful against a machine whose coordinates are absolute. When
    // the job runs from wherever the head happens to be, the bed extents say
    // nothing about where the frame will actually go.
    if profile.start_from == crate::origin::StartFrom::Absolute {
        let off_bed = outline.iter().any(|p| {
            p.x < -BED_EPSILON
                || p.y < -BED_EPSILON
                || p.x > profile.bed_width + BED_EPSILON
                || p.y > profile.bed_height + BED_EPSILON
        });
        if off_bed {
            return Err(FrameError::OffBed);
        }
    }

    let power = options.power.map(|p| p.clamp(0.0, MAX_FRAME_POWER));
    let feed = if options.feed.is_finite() && options.feed > 0.0 {
        options.feed
    } else {
        FrameOptions::default().feed
    };
    let repeats = options.repeats.clamp(1, MAX_REPEATS);

    let coord = |mm: f64| {
        let value = if profile.use_inches { mm / 25.4 } else { mm };
        format_number(value, profile.decimals)
    };

    let mut out = String::new();
    out.push_str("; Hburn frame — outline only, not a cut\n");
    let _ = writeln!(
        out,
        "; shape: {}",
        match options.shape {
            FrameShape::BoundingBox => "bounding box",
            FrameShape::Hull => "convex hull",
        }
    );

    // Same reasoning as the job preamble: never inherit modal state. A frame
    // that arrived after someone jogged in G91 would run as a relative move.
    out.push_str("G90\n");
    out.push_str(if profile.use_inches { "G20\n" } else { "G21\n" });
    out.push_str("M5\n");

    let start = outline[0];
    let _ = writeln!(out, "G0 X{} Y{}", coord(start.x), coord(start.y));

    match power {
        Some(p) if p > 0.0 => {
            let s = (p * profile.max_spindle_value).round();
            let _ = writeln!(out, "; framing at {:.1}% power", p * 100.0);
            out.push_str("M4\n");
            let _ = writeln!(out, "S{}", format_number(s, 0));
        }
        _ => {
            out.push_str("; laser off for this frame\n");
            out.push_str("M5\n");
        }
    }

    let moving = if power.is_some_and(|p| p > 0.0) {
        "G1"
    } else {
        "G0"
    };
    for _ in 0..repeats {
        for point in outline.iter().skip(1) {
            let _ = writeln!(
                out,
                "{moving} X{} Y{} F{}",
                coord(point.x),
                coord(point.y),
                format_number(feed, 0)
            );
        }
        // Close the ring.
        let _ = writeln!(
            out,
            "{moving} X{} Y{} F{}",
            coord(start.x),
            coord(start.y),
            format_number(feed, 0)
        );
    }

    // Before the return move, not after: the head must not travel back across
    // the work still emitting.
    out.push_str("M5\n");
    out.push_str("S0\n");

    if let Some(home) = options.return_to
        && home.x.is_finite()
        && home.y.is_finite()
    {
        let _ = writeln!(out, "G0 X{} Y{}", coord(home.x), coord(home.y));
    }

    Ok(out)
}

/// Repeats beyond this are almost certainly a typo in a spin box.
const MAX_REPEATS: u32 = 100;

/// Slack allowed at the bed edge, in millimetres.
///
/// Artwork placed exactly at the limit is normal and should not be refused for
/// a rounding difference.
const BED_EPSILON: f64 = 0.001;

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_toolpath::Op;

    fn profile() -> DeviceProfile {
        DeviceProfile::grbl_default()
    }

    /// A toolpath cutting a square between the given corners.
    fn square_job(x0: f64, y0: f64, x1: f64, y1: f64) -> Toolpath {
        let mut tp = Toolpath::new();
        for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)] {
            tp.ops.push(Op::Cut {
                to: Point::new(x, y),
                feed: 1000.0,
                power: 0.5,
            });
        }
        tp
    }

    fn lines(program: &str) -> Vec<&str> {
        program
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with(';'))
            .collect()
    }

    #[test]
    fn the_outline_encloses_the_job() {
        let tp = square_job(10.0, 20.0, 60.0, 80.0);
        let outline = frame_outline(&tp, FrameShape::BoundingBox).expect("frames");

        let xs: Vec<f64> = outline.iter().map(|p| p.x).collect();
        let ys: Vec<f64> = outline.iter().map(|p| p.y).collect();
        assert!((xs.iter().cloned().fold(f64::MAX, f64::min) - 10.0).abs() < 1e-9);
        assert!((xs.iter().cloned().fold(f64::MIN, f64::max) - 60.0).abs() < 1e-9);
        assert!((ys.iter().cloned().fold(f64::MAX, f64::min) - 20.0).abs() < 1e-9);
        assert!((ys.iter().cloned().fold(f64::MIN, f64::max) - 80.0).abs() < 1e-9);
    }

    #[test]
    fn a_frame_defaults_to_the_laser_off() {
        // The safety default. If this ever flips, a positioning aid starts
        // firing without anyone asking it to.
        let program = frame_program(
            &square_job(0.0, 0.0, 50.0, 50.0),
            &FrameOptions::default(),
            &profile(),
        )
        .expect("frames");

        assert!(!program.contains("M4"), "laser was enabled: {program}");
        assert!(
            !lines(&program).iter().any(|l| l.starts_with("G1")),
            "moves should be rapids with the laser off: {program}"
        );
    }

    #[test]
    fn framing_ends_with_the_laser_off_even_when_it_fired() {
        let options = FrameOptions {
            power: Some(0.01),
            ..Default::default()
        };
        let program =
            frame_program(&square_job(0.0, 0.0, 50.0, 50.0), &options, &profile()).expect("frames");

        let body = lines(&program);
        assert_eq!(
            body[body.len() - 2],
            "M5",
            "the program must end with the laser off: {program}"
        );
        assert_eq!(body[body.len() - 1], "S0");
    }

    #[test]
    fn the_return_move_happens_after_the_laser_is_off() {
        // Travelling back across the work still emitting would draw a line
        // through whatever was just framed.
        let options = FrameOptions {
            power: Some(0.01),
            return_to: Some(Point::new(0.0, 0.0)),
            ..Default::default()
        };
        let program = frame_program(&square_job(10.0, 10.0, 50.0, 50.0), &options, &profile())
            .expect("frames");

        let body = lines(&program);
        let last_move = body.len() - 1;
        assert!(
            body[last_move].starts_with("G0 X"),
            "got {:?}",
            body[last_move]
        );
        assert_eq!(body[last_move - 1], "S0");
        assert_eq!(body[last_move - 2], "M5");
    }

    #[test]
    fn no_unsupported_commands_reach_a_grbl_1_1_controller() {
        // G60/G61 are grblHAL. Plain GRBL answers error:20 and aborts the
        // program partway round, leaving the head somewhere arbitrary.
        let options = FrameOptions {
            power: Some(0.01),
            return_to: Some(Point::new(0.0, 0.0)),
            repeats: 2,
            shape: FrameShape::Hull,
            ..Default::default()
        };
        let program =
            frame_program(&square_job(0.0, 0.0, 50.0, 50.0), &options, &profile()).expect("frames");

        const SUPPORTED: [&str; 8] = ["G90", "G91", "G20", "G21", "G0", "G1", "M4", "M5"];
        for line in lines(&program) {
            let word = line.split_whitespace().next().unwrap_or_default();
            assert!(
                SUPPORTED.contains(&word) || word.starts_with('S'),
                "{line:?} is not something GRBL 1.1 accepts"
            );
        }
    }

    #[test]
    fn frame_power_is_clamped_however_it_is_asked_for() {
        // The ceiling is the whole reason firing is allowed at all.
        let options = FrameOptions {
            power: Some(1.0),
            ..Default::default()
        };
        let program =
            frame_program(&square_job(0.0, 0.0, 50.0, 50.0), &options, &profile()).expect("frames");

        let s: f64 = lines(&program)
            .iter()
            .find_map(|l| l.strip_prefix('S'))
            .and_then(|v| v.parse().ok())
            .expect("an S word");
        let ceiling = MAX_FRAME_POWER * profile().max_spindle_value;
        assert!(s <= ceiling, "S{s} exceeds the {ceiling} ceiling");
    }

    #[test]
    fn a_firing_frame_uses_dynamic_power_mode() {
        // M3 would keep burning while the head is stopped at a corner.
        let options = FrameOptions {
            power: Some(0.01),
            ..Default::default()
        };
        let program =
            frame_program(&square_job(0.0, 0.0, 50.0, 50.0), &options, &profile()).expect("frames");
        assert!(program.contains("M4"));
        assert!(!program.contains("M3"), "constant power while framing");
    }

    #[test]
    fn the_program_establishes_its_own_modal_state() {
        // Sent between jobs, so it cannot assume G90 is still in force.
        let program = frame_program(
            &square_job(0.0, 0.0, 50.0, 50.0),
            &FrameOptions::default(),
            &profile(),
        )
        .expect("frames");
        let body = lines(&program);
        assert_eq!(body[0], "G90");
        assert_eq!(body[1], "G21");
    }

    #[test]
    fn the_hull_is_tighter_than_the_box_on_a_diagonal_job() {
        // A triangle: the bounding box claims a corner the job never reaches.
        let mut tp = Toolpath::new();
        for (x, y) in [(0.0, 0.0), (100.0, 0.0), (50.0, 60.0), (0.0, 0.0)] {
            tp.ops.push(Op::Cut {
                to: Point::new(x, y),
                feed: 1000.0,
                power: 0.5,
            });
        }

        let box_ring = frame_outline(&tp, FrameShape::BoundingBox).expect("frames");
        let hull = frame_outline(&tp, FrameShape::Hull).expect("frames");

        let area = |ring: &[Point]| {
            let mut sum = 0.0;
            for i in 0..ring.len() {
                let a = ring[i];
                let b = ring[(i + 1) % ring.len()];
                sum += a.x * b.y - b.x * a.y;
            }
            (sum / 2.0).abs()
        };
        assert!(
            area(&hull) < area(&box_ring),
            "hull {} should be tighter than box {}",
            area(&hull),
            area(&box_ring)
        );
    }

    #[test]
    fn a_job_off_the_bed_is_refused_rather_than_driven_into_a_stop() {
        let tp = square_job(10.0, 10.0, 5000.0, 10.0);
        assert_eq!(
            frame_program(&tp, &FrameOptions::default(), &profile()),
            Err(FrameError::OffBed)
        );
    }

    #[test]
    fn bed_limits_are_not_checked_when_coordinates_are_relative() {
        // Running from the current position, the bed extents say nothing about
        // where the frame lands, so refusing on them would block a valid job.
        let mut p = profile();
        p.start_from = crate::origin::StartFrom::CurrentPosition;
        let tp = square_job(10.0, 10.0, 5000.0, 10.0);
        assert!(frame_program(&tp, &FrameOptions::default(), &p).is_ok());
    }

    /// Every X and Y word in a program, including modal continuation lines.
    fn coordinates(program: &str) -> (Vec<f64>, Vec<f64>) {
        let (mut xs, mut ys) = (Vec::new(), Vec::new());
        for line in lines(program) {
            for word in line.split_whitespace() {
                if let Some(v) = word.strip_prefix('X').and_then(|v| v.parse::<f64>().ok()) {
                    xs.push(v);
                }
                if let Some(v) = word.strip_prefix('Y').and_then(|v| v.parse::<f64>().ok()) {
                    ys.push(v);
                }
            }
        }
        (xs, ys)
    }

    #[test]
    fn the_frame_lands_where_the_cut_will_land() {
        // The whole point of framing. The post-processor shifts the job so the
        // chosen anchor sits on zero; a frame that skipped that shift would
        // trace the artwork's canvas position instead — over 100mm away here —
        // and the operator would line their material up against the wrong part
        // of the bed entirely.
        let mut p = profile();
        p.start_from = crate::origin::StartFrom::UserOrigin;
        p.job_origin = crate::origin::JobOrigin::Center;

        // A 40x60 job whose centre sits at (120, 130) on the canvas.
        let tp = square_job(100.0, 100.0, 140.0, 160.0);

        use crate::PostProcessor as _;
        let job = crate::grbl::GrblPost.post(&tp, &p);
        let frame = frame_program(&tp, &FrameOptions::default(), &p).expect("frames");

        let span = |v: &[f64]| {
            (
                v.iter().cloned().fold(f64::MAX, f64::min),
                v.iter().cloned().fold(f64::MIN, f64::max),
            )
        };
        let (job_x, job_y) = coordinates(&job);
        let (frame_x, frame_y) = coordinates(&frame);

        assert_eq!(span(&job_x), span(&frame_x), "X span differs:\n{frame}");
        assert_eq!(span(&job_y), span(&frame_y), "Y span differs");
        // And specifically: centred on zero, not sitting out at 100..140.
        assert_eq!(span(&frame_x), (-20.0, 20.0));
        assert_eq!(span(&frame_y), (-30.0, 30.0));
    }

    #[test]
    fn absolute_mode_frames_the_canvas_position_unchanged() {
        // The complement: with no relative origin there is no shift to apply,
        // and moving the frame would be the bug in the other direction.
        let tp = square_job(100.0, 100.0, 140.0, 160.0);
        let frame = frame_program(&tp, &FrameOptions::default(), &profile()).expect("frames");

        let (xs, ys) = coordinates(&frame);
        assert_eq!(xs.iter().cloned().fold(f64::MAX, f64::min), 100.0);
        assert_eq!(ys.iter().cloned().fold(f64::MIN, f64::max), 160.0);
    }

    #[test]
    fn an_empty_job_says_so() {
        assert_eq!(
            frame_outline(&Toolpath::new(), FrameShape::BoundingBox),
            Err(FrameError::Empty)
        );
    }

    #[test]
    fn a_single_point_job_is_degenerate_not_a_zero_sized_frame() {
        // Emitting a frame that goes nowhere looks like the button did nothing.
        let mut tp = Toolpath::new();
        tp.ops.push(Op::Cut {
            to: Point::new(10.0, 10.0),
            feed: 1000.0,
            power: 0.5,
        });
        assert_eq!(
            frame_outline(&tp, FrameShape::BoundingBox),
            Err(FrameError::Degenerate)
        );
    }

    #[test]
    fn a_job_along_one_line_still_frames() {
        // The hull has no area, but the operator still wants to see where it is.
        let mut tp = Toolpath::new();
        for x in [0.0, 25.0, 50.0] {
            tp.ops.push(Op::Cut {
                to: Point::new(x, 10.0),
                feed: 1000.0,
                power: 0.5,
            });
        }
        let outline = frame_outline(&tp, FrameShape::Hull).expect("frames");
        assert!(outline.len() >= 3, "fell back to the bounding box");
    }

    #[test]
    fn repeats_multiply_the_traversal() {
        let one = frame_program(
            &square_job(0.0, 0.0, 50.0, 50.0),
            &FrameOptions::default(),
            &profile(),
        )
        .expect("frames");
        let three = frame_program(
            &square_job(0.0, 0.0, 50.0, 50.0),
            &FrameOptions {
                repeats: 3,
                ..Default::default()
            },
            &profile(),
        )
        .expect("frames");

        let moves = |p: &str| p.lines().filter(|l| l.starts_with("G0 X")).count();
        assert!(moves(&three) > moves(&one));
    }

    #[test]
    fn an_absurd_repeat_count_is_clamped() {
        let program = frame_program(
            &square_job(0.0, 0.0, 50.0, 50.0),
            &FrameOptions {
                repeats: u32::MAX,
                ..Default::default()
            },
            &profile(),
        )
        .expect("frames");
        assert!(program.lines().count() < 1000, "would run for hours");
    }
}
