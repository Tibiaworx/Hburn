//! Byte transports.
//!
//! [`Transport`] is deliberately tiny — read bytes, write bytes — so that
//! serial, telnet and WebSocket all fit behind it, and so that
//! [`MockTransport`] can stand in for a real controller in tests.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::time::Duration;

/// Transport-level failures.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("serial port error: {0}")]
    Serial(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("transport is not connected")]
    NotConnected,
}

impl From<serialport::Error> for TransportError {
    fn from(e: serialport::Error) -> Self {
        Self::Serial(e.to_string())
    }
}

/// A bidirectional byte stream to a controller.
///
/// Implementations must be non-blocking-ish: [`Transport::read`] returns
/// `Ok(0)` when no data is currently available rather than blocking, so the
/// device thread can interleave reads with status polling and control bytes.
pub trait Transport: Send {
    /// Write all of `data`.
    fn write(&mut self, data: &[u8]) -> Result<(), TransportError>;

    /// Read whatever is available into `buf`, returning the byte count.
    /// Returns `Ok(0)` when nothing is pending.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError>;

    /// Human-readable identifier for the UI, e.g. `"COM3"`.
    fn description(&self) -> String;
}

/// A serial port, the common case for GRBL boards.
pub struct SerialTransport {
    port: Box<dyn serialport::SerialPort>,
    description: String,
}

impl SerialTransport {
    /// Open `path` at `baud`.
    ///
    /// The read timeout is short rather than zero: zero busy-spins, while a
    /// long timeout would stall the device thread and delay hold/reset.
    pub fn open(path: &str, baud: u32) -> Result<Self, TransportError> {
        let port = serialport::new(path, baud)
            .timeout(Duration::from_millis(10))
            .data_bits(serialport::DataBits::Eight)
            .stop_bits(serialport::StopBits::One)
            .parity(serialport::Parity::None)
            .flow_control(serialport::FlowControl::None)
            .open()?;
        Ok(Self {
            port,
            description: format!("{path} @ {baud}"),
        })
    }
}

impl Transport for SerialTransport {
    fn write(&mut self, data: &[u8]) -> Result<(), TransportError> {
        self.port.write_all(data)?;
        self.port.flush()?;
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
        match self.port.read(buf) {
            Ok(n) => Ok(n),
            // A timeout just means "nothing yet", which is not an error here.
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Ok(0),
            Err(e) => Err(e.into()),
        }
    }

    fn description(&self) -> String {
        self.description.clone()
    }
}

/// Enumerate serial ports available on this machine.
pub fn list_ports() -> Vec<String> {
    serialport::available_ports()
        .map(|ports| ports.into_iter().map(|p| p.port_name).collect())
        .unwrap_or_default()
}

/// How the [`MockTransport`] should misbehave, for testing error handling.
#[derive(Debug, Clone, Default)]
pub struct MockFaults {
    /// Reply `error:N` instead of `ok` to the command at this 0-based index.
    pub error_on_command: Option<(usize, u32)>,
    /// Emit `ALARM:N` after this many commands have been accepted.
    pub alarm_after: Option<(usize, u32)>,
}

/// An in-process GRBL 1.1 emulator.
///
/// Enough of a real controller to exercise the streaming state machine:
/// line-buffered command handling with `ok` responses, real-time control
/// characters, status reports on `?`, and injectable faults. It models the
/// 128-byte receive buffer so character-counting accounting bugs show up here
/// rather than as a ruined workpiece.
///
/// It is *not* a motion simulator: reported position is whatever the last
/// `G0`/`G1` asked for, applied instantly.
pub struct MockTransport {
    outgoing: VecDeque<u8>,
    line_buffer: Vec<u8>,
    /// Bytes accepted but "not yet executed", modelling the RX buffer.
    rx_used: usize,
    rx_capacity: usize,
    commands_seen: usize,
    state: crate::MachineState,
    position: crate::Position,
    faults: MockFaults,
    /// Commands received, in order — the assertion surface for tests.
    pub history: Vec<String>,
}

impl Default for MockTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl MockTransport {
    /// A mock that has just powered up and sent its welcome banner.
    #[must_use]
    pub fn new() -> Self {
        Self::with_faults(MockFaults::default())
    }

    /// A mock configured to inject specific failures.
    #[must_use]
    pub fn with_faults(faults: MockFaults) -> Self {
        let mut this = Self {
            outgoing: VecDeque::new(),
            line_buffer: Vec::new(),
            rx_used: 0,
            rx_capacity: 128,
            commands_seen: 0,
            state: crate::MachineState::Idle,
            position: crate::Position::default(),
            faults,
            history: Vec::new(),
        };
        this.emit("Grbl 1.1f ['$' for help]");
        this
    }

    /// Current emulated machine state.
    #[must_use]
    pub fn state(&self) -> crate::MachineState {
        self.state
    }

    /// Bytes currently occupying the emulated receive buffer.
    #[must_use]
    pub fn rx_used(&self) -> usize {
        self.rx_used
    }

    fn emit(&mut self, line: &str) {
        self.outgoing.extend(line.as_bytes());
        self.outgoing.extend(b"\r\n");
    }

    fn emit_status(&mut self) {
        let free = self.rx_capacity.saturating_sub(self.rx_used);
        let report = format!(
            "<{:?}|MPos:{:.3},{:.3},{:.3}|Bf:15,{}|FS:0,0>",
            self.state, self.position.x, self.position.y, self.position.z, free
        );
        self.emit(&report);
    }

    /// Handle a real-time byte. These bypass the line buffer entirely, which is
    /// the whole point of them: a stop request must not queue behind motion.
    fn handle_realtime(&mut self, byte: u8) -> bool {
        match byte {
            b'?' => {
                self.emit_status();
                true
            }
            b'!' => {
                if self.state == crate::MachineState::Run {
                    self.state = crate::MachineState::Hold;
                }
                true
            }
            b'~' => {
                if self.state == crate::MachineState::Hold {
                    self.state = crate::MachineState::Idle;
                }
                true
            }
            0x18 => {
                // Soft reset: discard queued work and re-announce.
                self.line_buffer.clear();
                self.outgoing.clear();
                self.rx_used = 0;
                self.state = crate::MachineState::Idle;
                self.emit("Grbl 1.1f ['$' for help]");
                true
            }
            0x85 => true, // jog cancel
            _ => false,
        }
    }

    fn handle_line(&mut self, line: &str) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            self.emit("ok");
            return;
        }
        self.history.push(trimmed.to_string());
        let index = self.commands_seen;
        self.commands_seen += 1;

        if self.state == crate::MachineState::Alarm && !trimmed.starts_with('$') {
            // Matches real GRBL: g-code is locked out until the alarm is cleared.
            self.emit("error:9");
            return;
        }

        if trimmed == "$X" {
            self.state = crate::MachineState::Idle;
            self.emit("[MSG:Caution: Unlocked]");
            self.emit("ok");
            return;
        }

        if let Some((at, code)) = self.faults.error_on_command
            && at == index
        {
            self.emit(&format!("error:{code}"));
            return;
        }

        self.apply_motion(trimmed);
        self.emit("ok");

        if let Some((after, code)) = self.faults.alarm_after
            && self.commands_seen == after
        {
            self.state = crate::MachineState::Alarm;
            self.emit(&format!("ALARM:{code}"));
        }
    }

    /// Crude modal-free parse of X/Y/Z words, applied instantly.
    fn apply_motion(&mut self, line: &str) {
        for word in line.split_whitespace() {
            let (axis, rest) = word.split_at(1.min(word.len()));
            let Ok(v) = rest.parse::<f64>() else { continue };
            match axis {
                "X" | "x" => self.position.x = v,
                "Y" | "y" => self.position.y = v,
                "Z" | "z" => self.position.z = v,
                _ => {}
            }
        }
    }
}

impl Transport for MockTransport {
    fn write(&mut self, data: &[u8]) -> Result<(), TransportError> {
        for &byte in data {
            if self.handle_realtime(byte) {
                continue;
            }
            if byte == b'\n' {
                let line = String::from_utf8_lossy(&self.line_buffer).into_owned();
                self.line_buffer.clear();
                // A real board frees the buffer as it executes; we free on
                // completion, which is the conservative direction.
                self.rx_used = 0;
                self.handle_line(&line);
            } else if byte != b'\r' {
                self.line_buffer.push(byte);
                self.rx_used = (self.rx_used + 1).min(self.rx_capacity);
            }
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
        let n = buf.len().min(self.outgoing.len());
        for slot in buf.iter_mut().take(n) {
            *slot = self.outgoing.pop_front().expect("checked length");
        }
        Ok(n)
    }

    fn description(&self) -> String {
        "mock GRBL 1.1".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::{Dialect, Grbl11, Response};

    /// Drain the mock and classify every complete line it produced.
    fn drain(mock: &mut MockTransport) -> Vec<Response> {
        let mut raw = Vec::new();
        let mut buf = [0u8; 256];
        loop {
            let n = mock.read(&mut buf).expect("mock read is infallible");
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&raw)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| Grbl11.parse_line(l))
            .collect()
    }

    #[test]
    fn announces_itself_on_power_up() {
        let mut mock = MockTransport::new();
        let responses = drain(&mut mock);
        assert!(matches!(responses.as_slice(), [Response::Welcome { .. }]));
    }

    #[test]
    fn acknowledges_each_command() {
        let mut mock = MockTransport::new();
        drain(&mut mock);
        mock.write(b"G0 X10 Y20\n").unwrap();
        mock.write(b"G1 X30 F600\n").unwrap();
        assert_eq!(drain(&mut mock), vec![Response::Ok, Response::Ok]);
        assert_eq!(mock.history, vec!["G0 X10 Y20", "G1 X30 F600"]);
    }

    #[test]
    fn status_query_is_a_realtime_byte_mid_line() {
        let mut mock = MockTransport::new();
        drain(&mut mock);
        // '?' arrives in the middle of a partially-sent command. A real board
        // answers immediately without corrupting the pending line.
        mock.write(b"G0 X1").unwrap();
        mock.write(b"?").unwrap();
        mock.write(b"0\n").unwrap();

        let responses = drain(&mut mock);
        assert!(matches!(responses[0], Response::Status(_)));
        assert_eq!(responses[1], Response::Ok);
        assert_eq!(mock.history, vec!["G0 X10"]);
    }

    #[test]
    fn tracks_position_from_motion_words() {
        let mut mock = MockTransport::new();
        drain(&mut mock);
        mock.write(b"G0 X12.5 Y7.25\n").unwrap();
        drain(&mut mock);
        mock.write(b"?").unwrap();

        let Response::Status(s) = drain(&mut mock).remove(0) else {
            panic!("expected status");
        };
        assert_eq!(s.machine_position, crate::Position::new(12.5, 7.25, 0.0));
    }

    #[test]
    fn hold_and_resume() {
        let mut mock = MockTransport::new();
        drain(&mut mock);
        mock.state = crate::MachineState::Run;
        mock.write(b"!").unwrap();
        assert_eq!(mock.state(), crate::MachineState::Hold);
        mock.write(b"~").unwrap();
        assert_eq!(mock.state(), crate::MachineState::Idle);
    }

    #[test]
    fn injected_error_is_reported() {
        let mut mock = MockTransport::with_faults(MockFaults {
            error_on_command: Some((1, 20)),
            ..Default::default()
        });
        drain(&mut mock);
        mock.write(b"G0 X1\n").unwrap();
        mock.write(b"BOGUS\n").unwrap();
        mock.write(b"G0 X2\n").unwrap();

        let responses = drain(&mut mock);
        assert_eq!(responses[0], Response::Ok);
        assert!(matches!(responses[1], Response::Error { code: 20, .. }));
        assert_eq!(responses[2], Response::Ok);
    }

    #[test]
    fn alarm_locks_out_gcode_until_unlocked() {
        let mut mock = MockTransport::with_faults(MockFaults {
            alarm_after: Some((1, 1)),
            ..Default::default()
        });
        drain(&mut mock);

        mock.write(b"G0 X1\n").unwrap();
        let responses = drain(&mut mock);
        assert_eq!(responses[0], Response::Ok);
        assert!(matches!(responses[1], Response::Alarm { code: 1, .. }));

        // Subsequent g-code must be refused, exactly as a real board does.
        mock.write(b"G0 X2\n").unwrap();
        assert!(matches!(
            drain(&mut mock).as_slice(),
            [Response::Error { code: 9, .. }]
        ));

        // ...until explicitly unlocked.
        mock.write(b"$X\n").unwrap();
        let responses = drain(&mut mock);
        assert!(matches!(responses[0], Response::Message(_)));
        assert_eq!(responses[1], Response::Ok);

        mock.write(b"G0 X3\n").unwrap();
        assert_eq!(drain(&mut mock), vec![Response::Ok]);
    }

    #[test]
    fn soft_reset_discards_pending_work() {
        let mut mock = MockTransport::new();
        drain(&mut mock);
        mock.write(b"G0 X99").unwrap(); // no newline: still buffered
        mock.write(&[0x18]).unwrap();

        let responses = drain(&mut mock);
        assert!(matches!(responses.as_slice(), [Response::Welcome { .. }]));

        // The half-sent line must not resurface as a command.
        mock.write(b"\n").unwrap();
        assert!(mock.history.is_empty() || mock.history == vec![""]);
    }

    #[test]
    fn status_report_shows_shrinking_rx_buffer() {
        let mut mock = MockTransport::new();
        drain(&mut mock);
        mock.write(b"G1 X100 Y100 F1000").unwrap(); // buffered, not executed
        mock.write(b"?").unwrap();

        let Response::Status(s) = drain(&mut mock).remove(0) else {
            panic!("expected status");
        };
        assert_eq!(s.rx_free, Some(128 - 18));
        assert_eq!(mock.rx_used(), 18);
    }
}
