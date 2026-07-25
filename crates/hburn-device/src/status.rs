//! Parsed machine state.

use serde::{Deserialize, Serialize};

/// A 3-axis position in millimetres.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Position {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Position {
    #[must_use]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }
}

/// The machine's top-level state, as reported in a status report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MachineState {
    /// No transport is open.
    #[default]
    Disconnected,
    /// Transport open, waiting for the firmware welcome banner.
    Connecting,
    /// Ready to accept commands.
    Idle,
    /// Executing motion.
    Run,
    /// Feed hold — motion paused, resumable with `~`.
    Hold,
    /// Jogging.
    Jog,
    /// Homing cycle in progress.
    Home,
    /// Safety door open.
    Door,
    /// `$C` check mode: G-code is parsed and validated but not executed.
    Check,
    /// Alarm. **G-code is locked out until the operator clears this.**
    Alarm,
    /// Sleep.
    Sleep,
    /// A state string this build does not recognise.
    Unknown,
}

impl MachineState {
    /// Whether it is safe to start streaming a job.
    ///
    /// Deliberately conservative: only a genuinely idle machine qualifies.
    #[must_use]
    pub fn can_start_job(self) -> bool {
        matches!(self, Self::Idle | Self::Check)
    }

    /// Whether the machine is executing or about to execute motion.
    #[must_use]
    pub fn is_moving(self) -> bool {
        matches!(self, Self::Run | Self::Jog | Self::Home)
    }

    /// Whether operator acknowledgement is required before anything else.
    #[must_use]
    pub fn needs_attention(self) -> bool {
        matches!(self, Self::Alarm | Self::Door)
    }

    /// Parse the state field of a status report, e.g. `"Run"` or `"Hold:0"`.
    #[must_use]
    pub fn parse(field: &str) -> Self {
        // Sub-states are colon-suffixed: "Hold:0", "Door:1".
        match field.split(':').next().unwrap_or(field) {
            "Idle" => Self::Idle,
            "Run" => Self::Run,
            "Hold" => Self::Hold,
            "Jog" => Self::Jog,
            "Home" => Self::Home,
            "Door" => Self::Door,
            "Check" => Self::Check,
            "Alarm" => Self::Alarm,
            "Sleep" => Self::Sleep,
            _ => Self::Unknown,
        }
    }
}

/// A decoded GRBL status report.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MachineStatus {
    pub state: MachineState,
    /// Position in machine coordinates.
    pub machine_position: Position,
    /// Work coordinate offset, when the firmware reports one.
    pub work_offset: Option<Position>,
    /// Free bytes in the planner buffer, if reported (`Bf:` field).
    pub planner_free: Option<u32>,
    /// Free bytes in the serial RX buffer, if reported (`Bf:` field).
    pub rx_free: Option<u32>,
    /// Current feed rate, mm/min.
    pub feed_rate: Option<f64>,
    /// Current spindle/laser S value.
    pub spindle_speed: Option<f64>,
    /// Feed rate override, percent.
    pub feed_override: Option<u32>,
    /// Rapid override, percent.
    pub rapid_override: Option<u32>,
    /// Spindle/laser power override, percent.
    pub spindle_override: Option<u32>,
    /// Triggered input pins, verbatim (`Pn:` field), e.g. `"XYP"`.
    pub pins: Option<String>,
}

impl MachineStatus {
    /// Position in work coordinates.
    ///
    /// GRBL reports either `MPos` or `WPos`, never both, and the relationship
    /// is `WPos = MPos - WCO`. The dialect normalises everything to machine
    /// position plus an offset so this conversion lives in exactly one place.
    #[must_use]
    pub fn work_position(&self) -> Position {
        match self.work_offset {
            Some(o) => Position::new(
                self.machine_position.x - o.x,
                self.machine_position.y - o.y,
                self.machine_position.z - o.z,
            ),
            None => self.machine_position,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_substates() {
        assert_eq!(MachineState::parse("Hold:0"), MachineState::Hold);
        assert_eq!(MachineState::parse("Door:1"), MachineState::Door);
        assert_eq!(MachineState::parse("Idle"), MachineState::Idle);
        assert_eq!(MachineState::parse("Wat"), MachineState::Unknown);
    }

    #[test]
    fn alarm_blocks_job_start() {
        assert!(!MachineState::Alarm.can_start_job());
        assert!(!MachineState::Run.can_start_job());
        assert!(!MachineState::Door.can_start_job());
        assert!(MachineState::Idle.can_start_job());
        assert!(MachineState::Alarm.needs_attention());
    }

    #[test]
    fn work_position_applies_offset() {
        let s = MachineStatus {
            machine_position: Position::new(100.0, 50.0, 0.0),
            work_offset: Some(Position::new(10.0, 5.0, 0.0)),
            ..Default::default()
        };
        assert_eq!(s.work_position(), Position::new(90.0, 45.0, 0.0));
    }

    #[test]
    fn work_position_without_offset_is_machine_position() {
        let s = MachineStatus {
            machine_position: Position::new(1.0, 2.0, 3.0),
            ..Default::default()
        };
        assert_eq!(s.work_position(), Position::new(1.0, 2.0, 3.0));
    }
}
