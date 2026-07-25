//! Where the job sits, and what its coordinates are measured from.
//!
//! Two separate questions that are easy to conflate:
//!
//! - [`StartFrom`] is *what zero means to the machine* — bed coordinates from a
//!   homing switch, wherever the head happens to be right now, or a zero the
//!   operator set earlier.
//! - [`JobOrigin`] is *which part of the artwork lands on that zero* — its
//!   centre, a corner, the middle of an edge.
//!
//! Absolute coordinates need a homed machine. Most small diode lasers have no
//! limit switches at all, and their operator's workflow is: jog the head to the
//! corner of the material, press go. That is [`StartFrom::CurrentPosition`],
//! and getting it wrong sends the head off toward coordinates that mean nothing.

use hburn_geom::{Point, Rect, Vec2};
use serde::{Deserialize, Serialize};

/// What the job's coordinates are measured from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartFrom {
    /// Bed coordinates, exactly as drawn on the canvas.
    ///
    /// Needs a homed machine: the controller has to agree with the canvas about
    /// where X0 Y0 is, and only homing establishes that.
    Absolute,
    /// Wherever the head is when the job starts.
    ///
    /// The job is emitted around zero and a temporary offset makes the current
    /// position zero, so no homing is required. Jog to the material, press Run.
    CurrentPosition,
    /// A zero the operator set earlier and the controller remembers.
    ///
    /// Same coordinates as [`Self::CurrentPosition`] but without the temporary
    /// offset — the machine's own work coordinate system already holds the zero,
    /// so the head can be moved between jobs and every job still lands in the
    /// same place. This is what repeat cuts on a jig want.
    UserOrigin,
}

impl StartFrom {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Absolute => "Absolute coords",
            Self::CurrentPosition => "Current position",
            Self::UserOrigin => "User origin",
        }
    }

    #[must_use]
    pub const fn hint(self) -> &'static str {
        match self {
            Self::Absolute => {
                "Bed coordinates, as drawn. Requires a homed machine — without \
                 limit switches the controller does not know where the bed is."
            }
            Self::CurrentPosition => {
                "Relative to wherever the head is when the job starts. Jog to \
                 the material and press Run. No homing needed."
            }
            Self::UserOrigin => {
                "Relative to a zero you set earlier with Set origin. Survives \
                 jogging between jobs, so repeat cuts land in the same place."
            }
        }
    }

    /// Whether the artwork is repositioned relative to a zero point.
    ///
    /// False only for [`Self::Absolute`], where the canvas position *is* the
    /// machine position and moving it would defeat the point.
    #[must_use]
    pub const fn is_relative(self) -> bool {
        matches!(self, Self::CurrentPosition | Self::UserOrigin)
    }

    #[must_use]
    pub const fn all() -> [Self; 3] {
        [Self::Absolute, Self::CurrentPosition, Self::UserOrigin]
    }
}

/// Which point of the job's bounding box sits on the zero point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobOrigin {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl JobOrigin {
    /// Row-major from the top, matching how the 3x3 selector is drawn.
    #[must_use]
    pub const fn all() -> [Self; 9] {
        [
            Self::TopLeft,
            Self::TopCenter,
            Self::TopRight,
            Self::MiddleLeft,
            Self::Center,
            Self::MiddleRight,
            Self::BottomLeft,
            Self::BottomCenter,
            Self::BottomRight,
        ]
    }

    /// Position in the grid as `(column, row)`, both `0..=2`, row 0 at the top.
    #[must_use]
    pub const fn cell(self) -> (usize, usize) {
        match self {
            Self::TopLeft => (0, 0),
            Self::TopCenter => (1, 0),
            Self::TopRight => (2, 0),
            Self::MiddleLeft => (0, 1),
            Self::Center => (1, 1),
            Self::MiddleRight => (2, 1),
            Self::BottomLeft => (0, 2),
            Self::BottomCenter => (1, 2),
            Self::BottomRight => (2, 2),
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::TopLeft => "Top left",
            Self::TopCenter => "Top centre",
            Self::TopRight => "Top right",
            Self::MiddleLeft => "Middle left",
            Self::Center => "Centre",
            Self::MiddleRight => "Middle right",
            Self::BottomLeft => "Bottom left",
            Self::BottomCenter => "Bottom centre",
            Self::BottomRight => "Bottom right",
        }
    }

    /// The anchor point on `bounds`.
    ///
    /// "Top" is the larger Y: the world is Y-up, however the grid is drawn.
    #[must_use]
    pub fn point(self, bounds: Rect) -> Point {
        let (column, row) = self.cell();
        let x = match column {
            0 => bounds.x0,
            1 => bounds.center().x,
            _ => bounds.x1,
        };
        let y = match row {
            0 => bounds.y1,
            1 => bounds.center().y,
            _ => bounds.y0,
        };
        Point::new(x, y)
    }
}

impl Default for JobOrigin {
    /// Bottom left, matching the bed's own origin.
    ///
    /// The least surprising choice: it is the only anchor for which absolute
    /// and relative modes agree about where a job placed at X0 Y0 will run.
    fn default() -> Self {
        Self::BottomLeft
    }
}

/// How far to shift a job so its anchor lands on zero.
///
/// Returns zero for absolute mode and for an empty job, so the caller can
/// subtract it unconditionally.
#[must_use]
pub fn offset_for(start_from: StartFrom, origin: JobOrigin, bounds: Option<Rect>) -> Vec2 {
    match (start_from.is_relative(), bounds) {
        (true, Some(bounds)) => {
            let anchor = origin.point(bounds);
            Vec2::new(anchor.x, anchor.y)
        }
        _ => Vec2::new(0.0, 0.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds() -> Rect {
        Rect::new(10.0, 20.0, 50.0, 80.0)
    }

    #[test]
    fn corners_are_where_they_say_they_are() {
        // Y-up: "top" is the larger Y even though the selector draws it upmost.
        assert_eq!(
            JobOrigin::BottomLeft.point(bounds()),
            Point::new(10.0, 20.0)
        );
        assert_eq!(JobOrigin::TopLeft.point(bounds()), Point::new(10.0, 80.0));
        assert_eq!(JobOrigin::TopRight.point(bounds()), Point::new(50.0, 80.0));
        assert_eq!(
            JobOrigin::BottomRight.point(bounds()),
            Point::new(50.0, 20.0)
        );
        assert_eq!(JobOrigin::Center.point(bounds()), Point::new(30.0, 50.0));
    }

    #[test]
    fn edge_midpoints_sit_on_their_edge() {
        assert_eq!(JobOrigin::TopCenter.point(bounds()), Point::new(30.0, 80.0));
        assert_eq!(
            JobOrigin::BottomCenter.point(bounds()),
            Point::new(30.0, 20.0)
        );
        assert_eq!(
            JobOrigin::MiddleLeft.point(bounds()),
            Point::new(10.0, 50.0)
        );
        assert_eq!(
            JobOrigin::MiddleRight.point(bounds()),
            Point::new(50.0, 50.0)
        );
    }

    #[test]
    fn every_origin_has_a_distinct_cell() {
        let mut cells: Vec<(usize, usize)> = JobOrigin::all().iter().map(|o| o.cell()).collect();
        cells.sort_unstable();
        cells.dedup();
        assert_eq!(cells.len(), 9, "two origins share a cell in the selector");
    }

    #[test]
    fn absolute_mode_never_moves_the_job() {
        // The canvas position *is* the machine position; shifting it would
        // defeat the entire point of absolute coordinates.
        for origin in JobOrigin::all() {
            let offset = offset_for(StartFrom::Absolute, origin, Some(bounds()));
            assert_eq!(offset, Vec2::new(0.0, 0.0), "{origin:?} moved the job");
        }
    }

    #[test]
    fn relative_modes_put_the_anchor_on_zero() {
        for start in [StartFrom::CurrentPosition, StartFrom::UserOrigin] {
            let offset = offset_for(start, JobOrigin::Center, Some(bounds()));
            assert_eq!(offset, Vec2::new(30.0, 50.0), "{start:?}");
        }
    }

    #[test]
    fn an_empty_job_has_no_offset() {
        // Nothing to anchor. Must not be NaN or a panic.
        let offset = offset_for(StartFrom::CurrentPosition, JobOrigin::Center, None);
        assert_eq!(offset, Vec2::new(0.0, 0.0));
    }

    #[test]
    fn bottom_left_at_the_bed_origin_is_the_same_in_every_mode() {
        // Why BottomLeft is the default: it is the one anchor where switching
        // modes does not silently move a job that was already placed at X0 Y0.
        let at_origin = Rect::new(0.0, 0.0, 40.0, 60.0);
        for start in StartFrom::all() {
            assert_eq!(
                offset_for(start, JobOrigin::BottomLeft, Some(at_origin)),
                Vec2::new(0.0, 0.0),
                "{start:?}"
            );
        }
    }
}
