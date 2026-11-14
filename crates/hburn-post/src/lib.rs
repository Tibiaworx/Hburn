//! G-code post-processors for Hburn.
//!
//! Turns the [`hburn_toolpath`] IR into text for a specific firmware dialect.
//!
//! This crate owns, and is the *only* place that owns:
//!
//! - G20/G21 units and G90/G91 distance mode
//! - M3 constant vs M4 dynamic laser power
//! - Scaling normalized `0.0..=1.0` power to the machine's `$30` max-S value
//! - Arc emission versus flattening to line segments
//! - M8/M9 air assist and per-device custom start/end G-code
//! - Number formatting precision
//!
//! Keeping all of it here is what lets the geometry above stay portable between
//! machines, and what makes adding a firmware dialect a single-crate change.

pub mod arcfit;
pub mod frame;
pub mod grbl;
pub mod origin;

pub use frame::{
    FrameError, FrameOptions, FrameShape, MAX_FRAME_POWER, frame_outline, frame_program,
};
pub use grbl::GrblPost;
pub use origin::{JobOrigin, StartFrom, offset_for};

use hburn_toolpath::Toolpath;
use serde::{Deserialize, Serialize};

/// Everything about a machine that changes the G-code produced for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceProfile {
    pub name: String,
    /// Bed width in millimetres.
    pub bed_width: f64,
    /// Bed height in millimetres.
    pub bed_height: f64,
    /// The machine's `$30` setting: the S value meaning full power.
    ///
    /// Getting this wrong is the single most common cause of "my laser barely
    /// marks" — a job posted for `$30=1000` sent to a board configured for 255
    /// runs everything at full power and clips.
    pub max_spindle_value: f64,
    /// Emit inches and `G20` rather than millimetres and `G21`.
    pub use_inches: bool,
    /// Decimal places for coordinates.
    pub decimals: usize,
    pub air_assist_supported: bool,
    pub has_z_axis: bool,
    /// Return to X0 Y0 when the job finishes.
    pub return_to_origin: bool,
    /// Raw G-code injected after the preamble.
    pub start_gcode: String,
    /// Raw G-code injected at the very end.
    pub end_gcode: String,
    /// Nominal rapid speed, mm/min. Used only for time estimation.
    pub rapid_rate: f64,
    /// What the job's coordinates are measured from.
    ///
    /// A machine property rather than a document one: whether coordinates can
    /// be trusted absolutely depends on whether the machine has limit switches,
    /// not on what is being cut.
    #[serde(default = "default_start_from")]
    pub start_from: origin::StartFrom,
    /// Which point of the job lands on zero, when the mode is relative.
    #[serde(default)]
    pub job_origin: origin::JobOrigin,
    /// Write curves as `G2`/`G3` arcs instead of many short lines.
    ///
    /// On by default: short lines starve the controller's planner on fast cuts
    /// and the head hesitates. Off is for controllers with broken arc support.
    #[serde(default = "default_fit_arcs")]
    pub fit_arcs: bool,
}

fn default_fit_arcs() -> bool {
    true
}

/// Absolute, matching how the canvas has always behaved.
fn default_start_from() -> origin::StartFrom {
    origin::StartFrom::Absolute
}

impl DeviceProfile {
    /// Conservative defaults for an unknown GRBL 1.1 board.
    ///
    /// `$30=1000` is the GRBL default and by far the most common. Three decimal
    /// places is one micron — finer than any machine this targets can position,
    /// and the formatter trims trailing zeros anyway.
    #[must_use]
    pub fn grbl_default() -> Self {
        Self {
            name: "Generic GRBL".into(),
            bed_width: 400.0,
            bed_height: 300.0,
            max_spindle_value: 1000.0,
            use_inches: false,
            decimals: 3,
            air_assist_supported: true,
            has_z_axis: false,
            return_to_origin: false,
            start_gcode: String::new(),
            end_gcode: String::new(),
            rapid_rate: 3000.0,
            // Absolute by default. It is the mode that matches the canvas, and
            // the one that fails safely: a machine without homing refuses to
            // move rather than running the job in the wrong place.
            start_from: origin::StartFrom::Absolute,
            job_origin: origin::JobOrigin::default(),
            fit_arcs: true,
        }
    }
}

impl Default for DeviceProfile {
    fn default() -> Self {
        Self::grbl_default()
    }
}

/// Converts a toolpath into G-code for one firmware family.
pub trait PostProcessor {
    /// Human-readable name, for the UI.
    fn name(&self) -> &'static str;

    /// Produce the complete G-code program.
    fn post(&self, toolpath: &Toolpath, profile: &DeviceProfile) -> String;
}
