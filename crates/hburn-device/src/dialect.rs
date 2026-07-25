//! Firmware dialects.
//!
//! Everything that differs between GRBL 1.1, grblHAL and FluidNC is confined to
//! implementations of [`Dialect`]. The streaming layer above is written once
//! against this trait.

use crate::status::{MachineState, MachineStatus, Position};

/// A single line received from the firmware, classified.
#[derive(Debug, Clone, PartialEq)]
pub enum Response {
    /// `ok` — the previous command was accepted.
    Ok,
    /// `error:N` — the previous command was rejected.
    Error { code: u32, message: &'static str },
    /// `ALARM:N` — the machine has entered an alarm state.
    Alarm { code: u32, message: &'static str },
    /// `<...>` — a status report.
    Status(Box<MachineStatus>),
    /// `$N=value` — a firmware setting.
    Setting { number: u32, value: String },
    /// `[MSG:...]`, `[GC:...]`, `[VER:...]` and friends.
    Message(String),
    /// The startup banner, e.g. `Grbl 1.1f ['$' for help]`.
    Welcome { firmware: String },
    /// A line this dialect does not recognise. Shown in the console verbatim.
    Unknown(String),
}

/// Firmware-specific parsing and capabilities.
pub trait Dialect: Send + Sync {
    /// Human-readable dialect name, for the UI.
    fn name(&self) -> &'static str;

    /// Classify one line received from the firmware.
    fn parse_line(&self, line: &str) -> Response;

    /// Size of the firmware's serial receive buffer, in bytes.
    ///
    /// The character-counting streaming protocol tracks how much of this is
    /// in flight. Under-reporting costs throughput; over-reporting overflows
    /// the buffer and corrupts the job, so err low when unsure.
    fn rx_buffer_size(&self) -> usize;

    /// Real-time byte that requests a status report.
    fn status_query_byte(&self) -> u8 {
        b'?'
    }

    /// Real-time byte for feed hold.
    fn feed_hold_byte(&self) -> u8 {
        b'!'
    }

    /// Real-time byte for cycle start / resume.
    fn resume_byte(&self) -> u8 {
        b'~'
    }

    /// Real-time byte for soft reset (Ctrl-X).
    fn soft_reset_byte(&self) -> u8 {
        0x18
    }

    /// Real-time byte that cancels an in-progress jog.
    fn jog_cancel_byte(&self) -> u8 {
        0x85
    }
}

/// Classic GRBL 1.1 (`gnea/grbl`).
#[derive(Debug, Clone, Copy, Default)]
pub struct Grbl11;

impl Dialect for Grbl11 {
    fn name(&self) -> &'static str {
        "GRBL 1.1"
    }

    fn rx_buffer_size(&self) -> usize {
        // RX_BUFFER_SIZE in grbl/serial.h. One byte is reserved by the
        // ring-buffer implementation, so 128 is the safe accounting figure.
        128
    }

    fn parse_line(&self, line: &str) -> Response {
        let line = line.trim();

        if line.is_empty() {
            return Response::Unknown(String::new());
        }
        if line.eq_ignore_ascii_case("ok") {
            return Response::Ok;
        }
        if let Some(rest) = line.strip_prefix("error:") {
            let code = rest.trim().parse().unwrap_or(0);
            return Response::Error {
                code,
                message: error_message(code),
            };
        }
        if let Some(rest) = line.strip_prefix("ALARM:") {
            let code = rest.trim().parse().unwrap_or(0);
            return Response::Alarm {
                code,
                message: alarm_message(code),
            };
        }
        if line.starts_with('<') && line.ends_with('>') {
            return match parse_status_report(&line[1..line.len() - 1]) {
                Some(status) => Response::Status(Box::new(status)),
                None => Response::Unknown(line.to_string()),
            };
        }
        if let Some(rest) = line.strip_prefix('$')
            && let Some((num, value)) = rest.split_once('=')
            && let Ok(number) = num.trim().parse::<u32>()
        {
            return Response::Setting {
                number,
                value: value.trim().to_string(),
            };
        }
        if line.starts_with('[') && line.ends_with(']') {
            return Response::Message(line[1..line.len() - 1].to_string());
        }
        if line.starts_with("Grbl ") || line.starts_with("GrblHAL ") {
            return Response::Welcome {
                firmware: line.to_string(),
            };
        }

        Response::Unknown(line.to_string())
    }
}

/// Parse the inside of a `<...>` status report.
fn parse_status_report(body: &str) -> Option<MachineStatus> {
    let mut fields = body.split('|');
    let state = MachineState::parse(fields.next()?);

    let mut status = MachineStatus {
        state,
        ..Default::default()
    };

    // GRBL reports either MPos or WPos. If it gave us WPos, we need WCO to
    // recover machine position — but WCO may appear *after* WPos in the same
    // report, so defer the conversion until every field is read.
    let mut work_position: Option<Position> = None;

    for field in fields {
        let Some((key, value)) = field.split_once(':') else {
            continue;
        };
        match key {
            "MPos" => status.machine_position = parse_position(value)?,
            "WPos" => work_position = Some(parse_position(value)?),
            "WCO" => status.work_offset = Some(parse_position(value)?),
            "Bf" => {
                let mut parts = value.split(',');
                status.planner_free = parts.next().and_then(|v| v.trim().parse().ok());
                status.rx_free = parts.next().and_then(|v| v.trim().parse().ok());
            }
            "FS" => {
                let mut parts = value.split(',');
                status.feed_rate = parts.next().and_then(|v| v.trim().parse().ok());
                status.spindle_speed = parts.next().and_then(|v| v.trim().parse().ok());
            }
            "F" => status.feed_rate = value.trim().parse().ok(),
            "Ov" => {
                let mut parts = value.split(',');
                status.feed_override = parts.next().and_then(|v| v.trim().parse().ok());
                status.rapid_override = parts.next().and_then(|v| v.trim().parse().ok());
                status.spindle_override = parts.next().and_then(|v| v.trim().parse().ok());
            }
            "Pn" => status.pins = Some(value.trim().to_string()),
            _ => {}
        }
    }

    if let Some(wpos) = work_position {
        let offset = status.work_offset.unwrap_or_default();
        status.machine_position =
            Position::new(wpos.x + offset.x, wpos.y + offset.y, wpos.z + offset.z);
    }

    Some(status)
}

/// Parse `"1.000,2.000,3.000"`. A missing Z is treated as zero, which happens
/// on 2-axis builds.
fn parse_position(value: &str) -> Option<Position> {
    let mut parts = value.split(',');
    let x = parts.next()?.trim().parse().ok()?;
    let y = parts.next()?.trim().parse().ok()?;
    let z = parts
        .next()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0.0);
    Some(Position::new(x, y, z))
}

/// Human-readable text for a GRBL 1.1 `error:N` code.
///
/// A bare code number is useless to someone standing at a machine wondering why
/// their job stopped.
#[must_use]
pub fn error_message(code: u32) -> &'static str {
    match code {
        1 => "G-code words consist of a letter and a value; letter was not found",
        2 => "Numeric value format is not valid or missing an expected value",
        3 => "Grbl '$' system command was not recognized or supported",
        4 => "Negative value received for an expected positive value",
        5 => "Homing cycle is not enabled via settings",
        6 => "Minimum step pulse time must be greater than 3usec",
        7 => "EEPROM read failed; default values were used",
        8 => "Grbl '$' command only valid when idle",
        9 => "G-code locked out during alarm or jog state",
        10 => "Soft limits cannot be enabled without homing also enabled",
        11 => "Max characters per line exceeded; line was not executed",
        12 => "Grbl '$' setting value exceeds the maximum step rate",
        13 => "Safety door detected as opened and door state initiated",
        14 => "Build info or startup line exceeded EEPROM line length limit",
        15 => "Jog target exceeds machine travel; command ignored",
        16 => "Jog command with no '=' or contains prohibited g-code",
        17 => "Laser mode requires PWM output",
        20 => "Unsupported or invalid g-code command found in block",
        21 => "More than one g-code command from the same modal group in block",
        22 => "Feed rate has not yet been set or is undefined",
        23 => "G-code command requires an integer value",
        24 => "More than one g-code command requiring axis words found in block",
        25 => "Repeated g-code word found in block",
        26 => "No axis words found in block for g-code command requiring them",
        27 => "Line number value is not within the valid range of 1 - 9,999,999",
        28 => "G-code command is missing a required value word",
        29 => "G59.x work coordinate systems are not supported",
        30 => "G53 only allowed with G0 and G1 motion modes",
        31 => "Axis words found in block when no command uses them",
        32 => "G2/G3 arcs require at least one in-plane axis word",
        33 => "Motion command target is invalid",
        34 => "Arc radius value is invalid",
        35 => "G2/G3 arcs require at least one in-plane offset word",
        36 => "Unused value words found in block",
        37 => "G43.1 dynamic tool length offset is not assigned to configured tool length axis",
        38 => "Tool number greater than max supported value",
        _ => "Unrecognized error code",
    }
}

/// Human-readable text for a GRBL 1.1 `ALARM:N` code.
#[must_use]
pub fn alarm_message(code: u32) -> &'static str {
    match code {
        1 => {
            "Hard limit triggered. Machine position is likely lost due to sudden halt. Re-homing is highly recommended"
        }
        2 => {
            "G-code motion target exceeds machine travel. Machine position retained. Alarm may be safely unlocked"
        }
        3 => {
            "Reset while in motion. Machine position is likely lost. Re-homing is highly recommended"
        }
        4 => "Probe fail. Probe is not in the expected initial state before starting probe cycle",
        5 => "Probe fail. Probe did not contact the workpiece within the programmed travel",
        6 => "Homing fail. Reset during active homing cycle",
        7 => "Homing fail. Safety door was opened during homing cycle",
        8 => {
            "Homing fail. Cycle failed to clear limit switch when pulling off. Try increasing pull-off setting or check wiring"
        }
        9 => "Homing fail. Could not find limit switch within search distance",
        _ => "Unrecognized alarm code",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Response {
        Grbl11.parse_line(line)
    }

    #[test]
    fn ok_and_errors() {
        assert_eq!(parse("ok"), Response::Ok);
        assert_eq!(parse("ok\r\n"), Response::Ok);
        match parse("error:9") {
            Response::Error { code, message } => {
                assert_eq!(code, 9);
                assert!(message.contains("alarm"));
            }
            other => panic!("expected error, got {other:?}"),
        }
    }

    #[test]
    fn alarm_carries_actionable_text() {
        match parse("ALARM:1") {
            Response::Alarm { code, message } => {
                assert_eq!(code, 1);
                assert!(message.contains("Hard limit"));
            }
            other => panic!("expected alarm, got {other:?}"),
        }
    }

    #[test]
    fn minimal_status_report() {
        let Response::Status(s) = parse("<Idle|MPos:0.000,0.000,0.000|FS:0,0>") else {
            panic!("expected status");
        };
        assert_eq!(s.state, MachineState::Idle);
        assert_eq!(s.machine_position, Position::new(0.0, 0.0, 0.0));
        assert_eq!(s.feed_rate, Some(0.0));
    }

    #[test]
    fn full_status_report() {
        let Response::Status(s) = parse(
            "<Run|MPos:23.036,1.020,-5.500|Bf:14,120|FS:500,1000|Ov:110,100,90|Pn:XY|WCO:1.0,2.0,3.0>",
        ) else {
            panic!("expected status");
        };
        assert_eq!(s.state, MachineState::Run);
        assert_eq!(s.machine_position, Position::new(23.036, 1.020, -5.5));
        assert_eq!(s.planner_free, Some(14));
        assert_eq!(s.rx_free, Some(120));
        assert_eq!(s.feed_rate, Some(500.0));
        assert_eq!(s.spindle_speed, Some(1000.0));
        assert_eq!(s.feed_override, Some(110));
        assert_eq!(s.rapid_override, Some(100));
        assert_eq!(s.spindle_override, Some(90));
        assert_eq!(s.pins.as_deref(), Some("XY"));
        assert_eq!(s.work_position(), Position::new(22.036, -0.98, -8.5));
    }

    #[test]
    fn wpos_is_converted_even_when_wco_comes_later() {
        // Field order matters: WCO appears after WPos here, so a naive
        // single-pass conversion would apply a zero offset.
        let Response::Status(s) = parse("<Idle|WPos:10.000,20.000,0.000|WCO:5.000,5.000,0.000>")
        else {
            panic!("expected status");
        };
        assert_eq!(s.machine_position, Position::new(15.0, 25.0, 0.0));
        assert_eq!(s.work_position(), Position::new(10.0, 20.0, 0.0));
    }

    #[test]
    fn two_axis_report_defaults_z_to_zero() {
        let Response::Status(s) = parse("<Idle|MPos:1.5,2.5>") else {
            panic!("expected status");
        };
        assert_eq!(s.machine_position, Position::new(1.5, 2.5, 0.0));
    }

    #[test]
    fn hold_substate_is_recognised() {
        let Response::Status(s) = parse("<Hold:0|MPos:0.000,0.000,0.000>") else {
            panic!("expected status");
        };
        assert_eq!(s.state, MachineState::Hold);
    }

    #[test]
    fn settings_and_messages() {
        assert_eq!(
            parse("$30=1000"),
            Response::Setting {
                number: 30,
                value: "1000".into()
            }
        );
        assert_eq!(
            parse("[MSG:Caution: Unlocked]"),
            Response::Message("MSG:Caution: Unlocked".into())
        );
    }

    #[test]
    fn welcome_banner() {
        match parse("Grbl 1.1f ['$' for help]") {
            Response::Welcome { firmware } => assert!(firmware.starts_with("Grbl 1.1f")),
            other => panic!("expected welcome, got {other:?}"),
        }
    }

    #[test]
    fn malformed_status_does_not_panic() {
        for bad in ["<>", "<Idle|MPos:>", "<Idle|MPos:a,b,c>", "<|||>"] {
            let _ = parse(bad);
        }
    }
}
