//! The device-neutral toolpath intermediate representation.
//!
//! This is the pivot of the whole application. Upstream of it everything is
//! geometry and intent — shapes, layers, "300mm/min at 60% power". Downstream
//! everything is machine-specific — `G1 X10.5 Y3 F300 S600`, whether this
//! firmware wants `M3` or `M4`, what its maximum S value is.
//!
//! Two things follow from putting a hard boundary here:
//!
//! - Adding a firmware dialect touches only [`crate`]'s consumers, never the
//!   geometry that produced the path.
//! - The preview is trustworthy, because it renders the *same* ops the
//!   post-processor consumes rather than a parallel approximation that can
//!   drift out of sync. When the feedback loop is a scorched workpiece, that
//!   distinction is worth the indirection.

use hburn_geom::{Point, Rect};
use serde::{Deserialize, Serialize};

/// How the laser is modulated during motion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LaserMode {
    /// `M3` — constant power regardless of feed rate.
    ///
    /// The laser keeps burning at the programmed power even while the head is
    /// accelerating or stopped, which scorches corners. Correct for galvo work
    /// and for firmware without dynamic power support.
    Constant,
    /// `M4` — power scaled by current speed against programmed speed.
    ///
    /// The firmware handles accel/decel compensation, which is what makes
    /// corners and line ends burn evenly. The right default for diode and CO2
    /// cutters running GRBL 1.1+ with `$32=1`.
    #[default]
    Dynamic,
}

/// One machine-neutral operation.
///
/// Power is normalized `0.0..=1.0` throughout. Scaling to the machine's `$30`
/// maximum-S value is strictly the post-processor's job — putting it here would
/// bake one machine's configuration into geometry that should be portable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Op {
    /// Traverse with the laser off (`G0`).
    Rapid { to: Point },
    /// Cut in a straight line (`G1`).
    Cut { to: Point, feed: f64, power: f64 },
    /// Cut along a circular arc (`G2`/`G3`).
    ///
    /// `center` is absolute; the post-processor converts to the `I`/`J`
    /// relative offsets GRBL expects.
    Arc {
        to: Point,
        center: Point,
        clockwise: bool,
        feed: f64,
        power: f64,
    },
    /// Enable or disable the laser, selecting the modulation mode.
    SetLaser { on: bool, mode: LaserMode },
    /// Pause in place (`G4`).
    Dwell { millis: u32 },
    /// Move the Z axis, for focus or per-pass step-down.
    ZMove { z: f64 },
    /// Air assist on/off (`M8`/`M9`).
    AirAssist { on: bool },
    /// Marks the start of a layer's output.
    ///
    /// Carries no machine meaning. It exists so the preview can colour by layer
    /// and the job runner can report "cutting layer 2 of 5" rather than a bare
    /// line count.
    LayerMark { layer: u8, name: String },
}

impl Op {
    /// Destination of this op, if it moves the head.
    #[must_use]
    pub fn end_point(&self) -> Option<Point> {
        match self {
            Self::Rapid { to } | Self::Cut { to, .. } | Self::Arc { to, .. } => Some(*to),
            _ => None,
        }
    }

    /// Whether this op removes material.
    #[must_use]
    pub fn is_cut(&self) -> bool {
        matches!(self, Self::Cut { .. } | Self::Arc { .. })
    }
}

/// A complete generated job.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Toolpath {
    pub ops: Vec<Op>,
    /// Where the job starts and ends. Set by the generator so the UI can frame
    /// the job and warn when it exceeds the bed.
    pub origin: Option<Point>,
}

impl Toolpath {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ops: Vec::new(),
            origin: None,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    pub fn push(&mut self, op: Op) {
        self.ops.push(op);
    }

    /// Extents of everything the head visits, cuts and travels alike.
    ///
    /// Includes rapids deliberately: a travel move outside the bed will still
    /// crash the gantry, so the bounds check the UI performs must see them.
    #[must_use]
    pub fn bounds(&self) -> Option<Rect> {
        let mut bounds: Option<Rect> = None;
        for point in self.ops.iter().filter_map(Op::end_point) {
            bounds = Some(match bounds {
                None => Rect::new(point.x, point.y, point.x, point.y),
                Some(r) => Rect::new(
                    r.x0.min(point.x),
                    r.y0.min(point.y),
                    r.x1.max(point.x),
                    r.y1.max(point.y),
                ),
            });
        }
        bounds
    }

    /// Total distance cut, in millimetres. Arcs are measured along the chord,
    /// which understates them slightly.
    #[must_use]
    pub fn cut_distance(&self) -> f64 {
        self.traverse()
            .filter(|(_, _, cut)| *cut)
            .map(|(a, b, _)| (b - a).hypot())
            .sum()
    }

    /// Total distance travelled with the laser off, in millimetres.
    ///
    /// This is what the travel optimizer exists to reduce, so it doubles as the
    /// optimizer's objective function.
    #[must_use]
    pub fn rapid_distance(&self) -> f64 {
        self.traverse()
            .filter(|(_, _, cut)| !*cut)
            .map(|(a, b, _)| (b - a).hypot())
            .sum()
    }

    /// Yield `(from, to, is_cut)` for every move, tracking head position.
    fn traverse(&self) -> impl Iterator<Item = (Point, Point, bool)> + '_ {
        let mut head = Point::new(0.0, 0.0);
        self.ops.iter().filter_map(move |op| {
            let to = op.end_point()?;
            let from = head;
            head = to;
            Some((from, to, op.is_cut()))
        })
    }

    /// Rough job duration in seconds.
    ///
    /// Deliberately naive: distance over feed rate, with rapids at a nominal
    /// speed. It ignores acceleration, so it *understates* short-segment work —
    /// exactly the raster case where the planner never reaches programmed speed.
    /// Good enough to rank two orderings against each other, which is what the
    /// optimizer needs; not good enough to promise a user a finish time. An
    /// acceleration model lands with the optimizer in M5.
    #[must_use]
    pub fn estimated_seconds(&self, rapid_mm_per_min: f64) -> f64 {
        let mut head = Point::new(0.0, 0.0);
        let mut seconds = 0.0;

        for op in &self.ops {
            match op {
                Op::Dwell { millis } => seconds += f64::from(*millis) / 1000.0,
                _ => {
                    let Some(to) = op.end_point() else { continue };
                    let distance = (to - head).hypot();
                    head = to;
                    let rate = match op {
                        Op::Cut { feed, .. } | Op::Arc { feed, .. } => *feed,
                        _ => rapid_mm_per_min,
                    };
                    if rate > 0.0 {
                        seconds += distance / rate * 60.0;
                    }
                }
            }
        }
        seconds
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(x: f64, y: f64) -> Op {
        Op::Cut {
            to: Point::new(x, y),
            feed: 600.0,
            power: 0.8,
        }
    }

    #[test]
    fn bounds_cover_travels_as_well_as_cuts() {
        let mut tp = Toolpath::new();
        tp.push(Op::Rapid {
            to: Point::new(-5.0, 0.0),
        });
        tp.push(cut(10.0, 20.0));
        // A rapid outside the cut extents still crashes the gantry, so it must
        // be inside the reported bounds.
        assert_eq!(tp.bounds(), Some(Rect::new(-5.0, 0.0, 10.0, 20.0)));
    }

    #[test]
    fn bounds_of_empty_path_is_none() {
        assert_eq!(Toolpath::new().bounds(), None);
        assert_eq!(Toolpath::new().cut_distance(), 0.0);
    }

    #[test]
    fn distances_separate_cutting_from_travel() {
        let mut tp = Toolpath::new();
        tp.push(Op::Rapid {
            to: Point::new(10.0, 0.0),
        }); // 10mm travel from origin
        tp.push(cut(10.0, 5.0)); // 5mm cut
        tp.push(Op::Rapid {
            to: Point::new(0.0, 5.0),
        }); // 10mm travel

        assert!((tp.cut_distance() - 5.0).abs() < 1e-9);
        assert!((tp.rapid_distance() - 20.0).abs() < 1e-9);
    }

    #[test]
    fn non_motion_ops_do_not_disturb_head_tracking() {
        let mut tp = Toolpath::new();
        tp.push(Op::Rapid {
            to: Point::new(10.0, 0.0),
        });
        tp.push(Op::SetLaser {
            on: true,
            mode: LaserMode::Dynamic,
        });
        tp.push(Op::AirAssist { on: true });
        tp.push(cut(20.0, 0.0));

        assert!(
            (tp.cut_distance() - 10.0).abs() < 1e-9,
            "laser/air ops must not count as motion"
        );
    }

    #[test]
    fn estimate_accounts_for_feed_rate_and_dwell() {
        let mut tp = Toolpath::new();
        // 600mm at 600mm/min = exactly 60s
        tp.push(Op::Cut {
            to: Point::new(600.0, 0.0),
            feed: 600.0,
            power: 1.0,
        });
        tp.push(Op::Dwell { millis: 500 });
        let seconds = tp.estimated_seconds(3000.0);
        assert!((seconds - 60.5).abs() < 1e-6, "got {seconds}");
    }

    #[test]
    fn estimate_survives_a_zero_feed_rate() {
        // A misconfigured layer must not produce infinity or NaN in the UI.
        let mut tp = Toolpath::new();
        tp.push(Op::Cut {
            to: Point::new(10.0, 0.0),
            feed: 0.0,
            power: 1.0,
        });
        assert!(tp.estimated_seconds(3000.0).is_finite());
    }

    #[test]
    fn dynamic_power_is_the_default_mode() {
        // M4 compensates for accel/decel in firmware, which is what keeps
        // corners from over-burning on a moving-gantry machine.
        assert_eq!(LaserMode::default(), LaserMode::Dynamic);
    }
}
