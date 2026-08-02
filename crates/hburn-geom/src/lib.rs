//! 2D geometry foundation for Hburn.
//!
//! This crate deliberately re-exports [`kurbo`]'s primitives rather than
//! defining parallel `Point`/`Affine`/`Rect` types. Kurbo's curve maths is
//! mature and well tested; duplicating it would only create conversion noise at
//! every crate boundary. What this crate adds is the laser-specific layer:
//! polylines, flattening at task-appropriate tolerances, and containment
//! analysis.
//!
//! # Conventions
//!
//! These hold everywhere in Hburn and are not negotiable per-module:
//!
//! - **Units** are millimetres, as [`f64`]. Inches exist only in the display
//!   layer — see [`units`].
//! - **Axes** are Y-up with the origin at the bed's front-left corner. Machines
//!   configured differently are handled by the post-processor, not here.
//! - **Angles** are radians, counter-clockwise positive.
//! - **Winding**: counter-clockwise is a positive signed area and denotes an
//!   outer contour; clockwise denotes a hole.

pub mod containment;
pub mod flatten;
pub mod hull;
pub mod polyline;
pub mod primitives;
pub mod units;

pub use kurbo::{
    Affine, Arc, BezPath, Circle, CubicBez, Ellipse, Line, ParamCurve, ParamCurveArclen, PathEl,
    PathSeg, Point, QuadBez, Rect, Shape, Size, Vec2,
};

pub use containment::{ContainmentTree, NodeId};
pub use flatten::{flatten_bezpath, flatten_bezpath_into};
pub use hull::convex_hull;
pub use polyline::{Polyline, distance_to_segment};
pub use primitives::{
    MAX_POLYGON_SIDES, MIN_POLYGON_SIDES, ellipse_path, is_closed, rect_path, regular_polygon_path,
};
pub use units::{MACHINE_TOLERANCE_MM, Unit, render_tolerance};

/// Absolute tolerance below which two coordinates are considered the same point.
///
/// One micron. Comfortably finer than any laser's positioning resolution, but
/// coarse enough to absorb `f64` accumulation across a long transform chain.
pub const EPSILON: f64 = 1e-6;

/// Whether two coordinates are equal within [`EPSILON`].
#[inline]
#[must_use]
pub fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() <= EPSILON
}

/// Whether two points coincide within [`EPSILON`].
#[inline]
#[must_use]
pub fn points_coincide(a: Point, b: Point) -> bool {
    approx_eq(a.x, b.x) && approx_eq(a.y, b.y)
}
