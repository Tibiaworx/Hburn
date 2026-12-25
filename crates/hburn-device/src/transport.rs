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

/// Turn a failure to open a port into something the operator can act on.
///
/// On Linux the serial nodes are owned by a group — `dialout` on Debian and
/// Ubuntu, `uucp` on Arch and Fedora — and a fresh install leaves the user out
/// of it. The resulting `Permission denied` is otherwise a dead end, and the
/// usual next step is `sudo`, which is the wrong fix: it runs a laser
/// controller as root to work around a group membership.
fn explain_open_failure(path: &str, e: serialport::Error) -> TransportError {
    #[cfg(target_os = "linux")]
    if e.kind() == serialport::ErrorKind::Io(std::io::ErrorKind::PermissionDenied) {
        return TransportError::Serial(format!(
            "permission denied opening {path}. Add yourself to the group that owns \
             it — `sudo usermod -aG dialout $USER` on Debian/Ubuntu, `uucp` on \
             Arch/Fedora — then log out and back in. Do not run Hburn as root."
        ));
    }
    let _ = path;
    e.into()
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
            .open()
            .map_err(|e| explain_open_failure(path, e))?;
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

/// Whether a `/dev/ttyS*` node is backed by a real UART.
///
/// Linux registers 32 legacy 8250 nodes whether or not the hardware exists, so
/// an unfiltered enumeration buries the one port the operator wants under three
/// dozen that can never answer. `/sys/class/tty/<name>/type` is the UART type
/// from the kernel: `0` is `PORT_UNKNOWN`, i.e. nothing probed there. Anything
/// else is a real chip and stays in the list.
///
/// Only `ttyS*` is judged this way. USB adapters get their node created on plug,
/// so their existence is already evidence.
#[cfg(target_os = "linux")]
fn is_real_uart(port_name: &str) -> bool {
    let Some(node) = port_name.strip_prefix("/dev/") else {
        return true;
    };
    if !node.starts_with("ttyS") {
        return true;
    }
    // Unreadable sysfs means we cannot prove it is phantom, so keep it: hiding
    // a port the operator can see is worse than showing one that cannot open.
    match std::fs::read_to_string(format!("/sys/class/tty/{node}/type")) {
        Ok(t) => t.trim() != "0",
        Err(_) => true,
    }
}

/// Sort key that orders `ttyS2` before `ttyS19`.
///
/// Port names are letters followed by an index, and a plain lexical sort
/// scatters the numbers. Splitting the trailing digits off puts them in the
/// order the operator expects to read them in.
fn port_sort_key(port_name: &str) -> (String, u32) {
    let digits = port_name.len()
        - port_name
            .trim_end_matches(|c: char| c.is_ascii_digit())
            .len();
    let (stem, index) = port_name.split_at(port_name.len() - digits);
    (stem.to_string(), index.parse().unwrap_or(0))
}

/// Enumerate serial ports available on this machine.
///
/// USB adapters come first. A GRBL board is almost always a CH340, FTDI or
/// native-CDC device, so the port most likely to be the machine is the one
/// already selected when the console opens.
pub fn list_ports() -> Vec<String> {
    let Ok(ports) = serialport::available_ports() else {
        return Vec::new();
    };

    let mut ports: Vec<_> = ports
        .into_iter()
        .filter(|p| {
            #[cfg(target_os = "linux")]
            {
                is_real_uart(&p.port_name)
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = p;
                true
            }
        })
        .map(|p| {
            let is_usb = matches!(p.port_type, serialport::SerialPortType::UsbPort(_));
            (!is_usb, port_sort_key(&p.port_name), p.port_name)
        })
        .collect();

    ports.sort();
    ports.into_iter().map(|(_, _, name)| name).collect()
}

/// How the [`MockTransport`] should misbehave, for testing error handling.
#[derive(Debug, Clone, Default)]
pub struct MockFaults {
    /// Reply `error:N` instead of `ok` to the command at this 0-based index.
    pub error_on_command: Option<(usize, u32)>,
    /// Emit `ALARM:N` after this many commands have been accepted.
    pub alarm_after: Option<(usize, u32)>,
}

/// Modal parser state, mirroring what a real GRBL board carries between lines.
///
/// Tracking this properly is what makes the mock usable as a correctness
/// oracle. A mock that applied every coordinate absolutely would report the
/// right position for an absolute-mode job and quietly wrong positions for a
/// relative one — hiding exactly the class of bug that ruins a workpiece.
#[derive(Debug, Clone, Copy)]
struct Modal {
    /// `G90` absolute (true) or `G91` incremental (false).
    absolute: bool,
    /// `G21` millimetres (true) or `G20` inches (false).
    metric: bool,
    feed: f64,
    spindle: f64,
    laser_on: bool,
}

impl Default for Modal {
    fn default() -> Self {
        // GRBL powers up in absolute millimetres with the laser off.
        Self {
            absolute: true,
            metric: true,
            feed: 0.0,
            spindle: 0.0,
            laser_on: false,
        }
    }
}

/// An in-process GRBL 1.1 emulator.
///
/// Enough of a real controller to serve as the correctness oracle for the whole
/// streaming layer: line-buffered commands with `ok` responses, real-time
/// control characters, status reports, modal G90/G91 and G20/G21 handling,
/// `$J=` jogging, alarm lockout, and injectable faults. It models the 128-byte
/// receive buffer so character-counting accounting bugs surface here rather
/// than as a ruined workpiece.
///
/// What it is **not** is a motion simulator. Moves are applied instantly with
/// no acceleration, no travel time and no soft limits, so it cannot answer
/// "how long will this take" or "will this crash the gantry". It answers
/// "did the right bytes arrive, in the right order, and would a real parser
/// end up where we think it did".
pub struct MockTransport {
    outgoing: VecDeque<u8>,
    line_buffer: Vec<u8>,
    /// Bytes accepted but "not yet executed", modelling the RX buffer.
    rx_used: usize,
    rx_capacity: usize,
    commands_seen: usize,
    state: crate::MachineState,
    position: crate::Position,
    modal: Modal,
    /// The `$32` setting.
    laser_mode: bool,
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
            modal: Modal::default(),
            laser_mode: true,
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
            "<{:?}|MPos:{:.3},{:.3},{:.3}|Bf:15,{}|FS:{},{}>",
            self.state,
            self.position.x,
            self.position.y,
            self.position.z,
            free,
            self.modal.feed.round(),
            self.modal.spindle.round(),
        );
        self.emit(&report);
    }

    /// Current modal position, for assertions.
    #[must_use]
    pub fn position(&self) -> crate::Position {
        self.position
    }

    /// Whether the parser is in absolute (`G90`) mode.
    #[must_use]
    pub fn is_absolute(&self) -> bool {
        self.modal.absolute
    }

    /// Whether the laser is currently enabled (`M3`/`M4` without `M5`).
    #[must_use]
    pub fn laser_on(&self) -> bool {
        self.modal.laser_on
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

        if trimmed == "$$" {
            self.emit("$30=1000");
            self.emit(&format!("$32={}", u8::from(self.laser_mode)));
            self.emit("ok");
            return;
        }

        if let Some(value) = trimmed.strip_prefix("$32=") {
            self.laser_mode = value != "0";
            self.emit("ok");
            return;
        }

        if let Some((at, code)) = self.faults.error_on_command
            && at == index
        {
            self.emit(&format!("error:{code}"));
            return;
        }

        self.apply_block(trimmed);
        self.emit("ok");

        if let Some((after, code)) = self.faults.alarm_after
            && self.commands_seen == after
        {
            self.state = crate::MachineState::Alarm;
            self.emit(&format!("ALARM:{code}"));
        }
    }

    /// Execute one G-code block against the modal state.
    ///
    /// Motion is applied instantly — there is no acceleration model — but the
    /// *interpretation* of each word matches a real parser: `G91` makes
    /// coordinates incremental, `G20` makes them inches, and unspecified axes
    /// hold their previous value rather than snapping to zero.
    fn apply_block(&mut self, line: &str) {
        // `$J=` jogs run outside the modal G-code state. GRBL parses their
        // G90/G91 and units locally and discards them afterwards, which is the
        // whole reason jogging uses `$J=` rather than a bare `G91 G0`: a jog
        // must not be able to leave the parser in relative mode and corrupt the
        // coordinates of the next job.
        if let Some(jog) = line.strip_prefix("$J=") {
            let mut scratch = self.modal;
            // GRBL defaults a jog to incremental unless the line says otherwise.
            scratch.absolute = false;
            self.execute_words(jog, &mut scratch);
            return;
        }

        let mut modal = self.modal;
        self.execute_words(line, &mut modal);
        self.modal = modal;
    }

    /// Apply every word in a block against `modal`, moving the head.
    fn execute_words(&mut self, line: &str, modal: &mut Modal) {
        // Collect axis words first: a block sets modes and coordinates in one
        // line, and the modes apply to the coordinates in the same block.
        let mut target: [Option<f64>; 3] = [None; 3];

        for word in line.split_whitespace() {
            let mut chars = word.chars();
            let Some(letter) = chars.next() else { continue };
            let rest: String = chars.collect();
            let value = rest.trim().parse::<f64>().ok();

            match letter.to_ascii_uppercase() {
                'G' => match value {
                    Some(v) if (v - 20.0).abs() < f64::EPSILON => modal.metric = false,
                    Some(v) if (v - 21.0).abs() < f64::EPSILON => modal.metric = true,
                    Some(v) if (v - 90.0).abs() < f64::EPSILON => modal.absolute = true,
                    Some(v) if (v - 91.0).abs() < f64::EPSILON => modal.absolute = false,
                    _ => {}
                },
                'M' => match value {
                    Some(v) if (v - 3.0).abs() < f64::EPSILON || (v - 4.0).abs() < f64::EPSILON => {
                        modal.laser_on = true;
                    }
                    Some(v) if (v - 5.0).abs() < f64::EPSILON => modal.laser_on = false,
                    _ => {}
                },
                'F' => {
                    if let Some(v) = value {
                        modal.feed = v;
                    }
                }
                'S' => {
                    if let Some(v) = value {
                        modal.spindle = v;
                    }
                }
                'X' => target[0] = value,
                'Y' => target[1] = value,
                'Z' => target[2] = value,
                _ => {}
            }
        }

        let scale = if modal.metric { 1.0 } else { 25.4 };
        let current = [self.position.x, self.position.y, self.position.z];
        let mut next = current;

        for axis in 0..3 {
            if let Some(v) = target[axis] {
                let v = v * scale;
                next[axis] = if modal.absolute { v } else { current[axis] + v };
            }
        }

        self.position = crate::Position::new(next[0], next[1], next[2]);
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
    fn g91_makes_coordinates_incremental() {
        // The gap that made this mock unusable as an oracle: two relative
        // X10 moves must land at 20, not both at 10.
        let mut mock = MockTransport::new();
        drain(&mut mock);
        mock.write(b"G91\n").unwrap();
        mock.write(b"G1 X10\n").unwrap();
        mock.write(b"G1 X10\n").unwrap();
        drain(&mut mock);

        assert!(!mock.is_absolute());
        assert!(
            (mock.position().x - 20.0).abs() < 1e-9,
            "got {:?}",
            mock.position()
        );
    }

    #[test]
    fn g90_restores_absolute_coordinates() {
        let mut mock = MockTransport::new();
        drain(&mut mock);
        mock.write(b"G91\nG1 X10\nG90\nG1 X10\n").unwrap();
        drain(&mut mock);
        assert!(
            (mock.position().x - 10.0).abs() < 1e-9,
            "got {:?}",
            mock.position()
        );
    }

    #[test]
    fn modal_state_persists_between_lines() {
        // A bare "X20 Y5" with no G word must reuse the previous motion mode,
        // which is what makes the post-processor's modal suppression safe.
        let mut mock = MockTransport::new();
        drain(&mut mock);
        mock.write(b"G1 X10 Y10 F600\n").unwrap();
        mock.write(b"X20 Y5\n").unwrap();
        drain(&mut mock);

        let p = mock.position();
        assert!(
            (p.x - 20.0).abs() < 1e-9 && (p.y - 5.0).abs() < 1e-9,
            "got {p:?}"
        );
    }

    #[test]
    fn unspecified_axes_hold_their_value() {
        let mut mock = MockTransport::new();
        drain(&mut mock);
        mock.write(b"G0 X10 Y20\n").unwrap();
        mock.write(b"G0 X30\n").unwrap(); // Y omitted
        drain(&mut mock);

        let p = mock.position();
        assert!((p.y - 20.0).abs() < 1e-9, "Y snapped to zero: {p:?}");
    }

    #[test]
    fn g20_switches_to_inches() {
        let mut mock = MockTransport::new();
        drain(&mut mock);
        mock.write(b"G20\nG0 X1\n").unwrap();
        drain(&mut mock);
        assert!(
            (mock.position().x - 25.4).abs() < 1e-9,
            "1 inch should be 25.4mm, got {:?}",
            mock.position()
        );
    }

    #[test]
    fn jog_does_not_leak_relative_mode_into_the_next_job() {
        // This is why jogging uses $J= rather than "G91 G0". If a jog could
        // leave the parser in G91, the first move of the next job would be
        // interpreted as an offset and land somewhere unpredictable.
        let mut mock = MockTransport::new();
        drain(&mut mock);
        mock.write(b"G0 X50 Y50\n").unwrap();
        mock.write(b"$J=G91 G21 X10 F1000\n").unwrap();
        drain(&mut mock);

        assert!(mock.is_absolute(), "jog leaked G91 into the modal state");
        let p = mock.position();
        assert!((p.x - 60.0).abs() < 1e-9, "jog should be relative: {p:?}");

        // The next absolute move must be interpreted absolutely.
        mock.write(b"G0 X10\n").unwrap();
        drain(&mut mock);
        assert!(
            (mock.position().x - 10.0).abs() < 1e-9,
            "got {:?}",
            mock.position()
        );
    }

    #[test]
    fn laser_and_feed_state_is_tracked() {
        let mut mock = MockTransport::new();
        drain(&mut mock);
        assert!(!mock.laser_on());

        mock.write(b"M4\nG1 X10 F1200 S750\n").unwrap();
        drain(&mut mock);
        assert!(mock.laser_on());

        mock.write(b"?").unwrap();
        let Response::Status(s) = drain(&mut mock).remove(0) else {
            panic!("expected status");
        };
        assert_eq!(s.feed_rate, Some(1200.0));
        assert_eq!(s.spindle_speed, Some(750.0));

        mock.write(b"M5\n").unwrap();
        drain(&mut mock);
        assert!(!mock.laser_on());
    }

    #[test]
    fn a_posted_program_ends_where_it_started() {
        // A closed square emitted by hburn-post: absolute mode, modal words
        // suppressed after the first cut. Round-tripping it through the mock
        // must return the head to the starting corner.
        let mut mock = MockTransport::new();
        drain(&mut mock);
        for line in [
            "G90",
            "G21",
            "M5",
            "M4",
            "G0 X10 Y10",
            "G1 X30 Y10 F600 S750",
            "X30 Y30",
            "X10 Y30",
            "X10 Y10",
            "M5",
        ] {
            mock.write(format!("{line}\n").as_bytes()).unwrap();
        }
        drain(&mut mock);

        let p = mock.position();
        assert!(
            (p.x - 10.0).abs() < 1e-9 && (p.y - 10.0).abs() < 1e-9,
            "square did not close: {p:?}"
        );
        assert!(!mock.laser_on(), "program left the laser on");
    }

    #[test]
    fn ports_are_ordered_by_index_not_lexically() {
        let mut names = ["/dev/ttyS10", "/dev/ttyS2", "/dev/ttyS1"];
        names.sort_by_key(|n| port_sort_key(n));
        assert_eq!(names, ["/dev/ttyS1", "/dev/ttyS2", "/dev/ttyS10"]);
    }

    #[test]
    fn a_port_with_no_trailing_index_still_sorts() {
        // Not every platform names ports with a number on the end.
        assert_eq!(port_sort_key("/dev/ttyUSB0"), ("/dev/ttyUSB".into(), 0));
        assert_eq!(port_sort_key("COM3"), ("COM".into(), 3));
        assert_eq!(port_sort_key("/dev/rfcomm"), ("/dev/rfcomm".into(), 0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_legacy_uart_nodes_are_screened() {
        // USB adapters exist only when plugged in, so they are never screened
        // out — including when sysfs has nothing to say about them.
        assert!(is_real_uart("/dev/ttyUSB0"));
        assert!(is_real_uart("/dev/ttyACM0"));
        // An unrecognised name is kept rather than guessed at.
        assert!(is_real_uart("/dev/rfcomm0"));
        assert!(is_real_uart("COM3"));
        // A ttyS node that sysfs knows nothing about is kept too: absent
        // evidence is not evidence that the port is phantom.
        assert!(is_real_uart("/dev/ttyS9999"));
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
