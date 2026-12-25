//! The job streaming state machine.
//!
//! # Why character counting
//!
//! The naive protocol — send a line, wait for `ok`, send the next — is simple
//! and safe, but leaves the machine idle for one serial round trip between
//! every move. On long moves that is invisible. On a job made of thousands of
//! short segments it starves the motion planner, and the head visibly stutters
//! and leaves burn marks at every hesitation.
//!
//! Character counting instead tracks how many bytes are sitting unacknowledged
//! in the firmware's receive buffer and keeps it as full as it can without
//! overflowing. The planner always has work queued, so motion stays smooth.
//!
//! The cost is that queued lines execute before the sender can react. If line
//! 500 is rejected, lines 501-510 may already be in the buffer and will run.
//! That is why [`JobStreamer`] stops the job on the first error and expects the
//! caller to follow with a soft reset — recovering gracefully is not possible
//! once the machine is already executing past the failure.

use crate::dialect::Response;
use std::collections::VecDeque;

/// Where a job is in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JobState {
    #[default]
    Idle,
    Running,
    /// Feed hold requested; queued motion is paused but not discarded.
    Paused,
    Completed,
    /// The firmware rejected a line, or raised an alarm mid-job.
    Failed,
    /// The operator stopped it.
    Aborted,
}

impl JobState {
    /// Whether the job has stopped for good, one way or another.
    #[must_use]
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Aborted)
    }

    #[must_use]
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Paused)
    }
}

/// What went wrong, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobFailure {
    /// 1-based line number within the program as sent.
    pub line_number: usize,
    pub line: String,
    pub message: String,
}

/// A snapshot for the UI.
#[derive(Debug, Clone, PartialEq)]
pub struct JobProgress {
    pub state: JobState,
    pub lines_total: usize,
    pub lines_acked: usize,
    pub bytes_in_flight: usize,
    pub failure: Option<JobFailure>,
}

impl JobProgress {
    /// Completion fraction, `0.0..=1.0`.
    ///
    /// Based on lines acknowledged rather than lines *sent*: sent-but-queued
    /// lines have not physically happened yet, and counting them would show
    /// 100% while the machine is still cutting.
    #[must_use]
    pub fn fraction(&self) -> f64 {
        if self.lines_total == 0 {
            return 0.0;
        }
        // Precision loss here is irrelevant: this drives a progress bar.
        #[allow(clippy::cast_precision_loss)]
        {
            (self.lines_acked as f64 / self.lines_total as f64).clamp(0.0, 1.0)
        }
    }
}

/// Streams a G-code program to a controller using character counting.
///
/// Transport-agnostic by design: it decides *what* to send and *when*, and the
/// caller performs the actual writes. That keeps it fully testable without a
/// serial port, and means the same logic drives serial, telnet and WebSocket.
#[derive(Debug)]
pub struct JobStreamer {
    lines: Vec<String>,
    /// Index of the next line to transmit.
    cursor: usize,
    /// Byte cost of each transmitted-but-unacknowledged line, oldest first.
    in_flight: VecDeque<usize>,
    bytes_in_flight: usize,
    /// Index of the oldest unacknowledged line, for error attribution.
    oldest_unacked: usize,
    rx_capacity: usize,
    state: JobState,
    failure: Option<JobFailure>,
}

impl JobStreamer {
    /// Prepare a program for streaming.
    ///
    /// Comments and blank lines are stripped here rather than sent: they cost
    /// buffer space and serial bandwidth, and GRBL discards them anyway.
    #[must_use]
    pub fn new(program: &str, rx_capacity: usize) -> Self {
        let lines = program
            .lines()
            .map(|l| {
                // Strip trailing comments; ';' is the GRBL convention and
                // '(' ... ')' the classic RS-274 form.
                let l = l.split(';').next().unwrap_or("");
                let l = match (l.find('('), l.find(')')) {
                    (Some(open), Some(close)) if close > open => {
                        format!("{}{}", &l[..open], &l[close + 1..])
                    }
                    _ => l.to_string(),
                };
                l.trim().to_string()
            })
            .filter(|l| !l.is_empty())
            .collect();

        Self {
            lines,
            cursor: 0,
            in_flight: VecDeque::new(),
            bytes_in_flight: 0,
            oldest_unacked: 0,
            // Never trust a reported capacity of zero; fall back to the classic
            // GRBL buffer rather than deadlocking with nothing sendable.
            rx_capacity: if rx_capacity == 0 { 128 } else { rx_capacity },
            state: JobState::Idle,
            failure: None,
        }
    }

    /// Begin streaming. No effect unless the job is idle.
    pub fn start(&mut self) {
        if self.state == JobState::Idle {
            self.state = if self.lines.is_empty() {
                JobState::Completed
            } else {
                JobState::Running
            };
        }
    }

    /// Request a feed hold. The caller sends the real-time hold byte.
    pub fn pause(&mut self) {
        if self.state == JobState::Running {
            self.state = JobState::Paused;
        }
    }

    /// Resume after a hold.
    pub fn resume(&mut self) {
        if self.state == JobState::Paused {
            self.state = JobState::Running;
        }
    }

    /// Stop the job. The caller is responsible for the soft reset that actually
    /// halts the machine — in-flight lines will otherwise keep executing.
    pub fn abort(&mut self) {
        if self.state.is_active() {
            self.state = JobState::Aborted;
        }
    }

    /// The next line to transmit, if one fits in the firmware's buffer.
    ///
    /// Returns `None` when the job is not running, is exhausted, or when
    /// sending would risk overflowing the receive buffer. Callers should keep
    /// calling until it returns `None`, then service reads.
    pub fn next_line(&mut self) -> Option<String> {
        if self.state != JobState::Running || self.cursor >= self.lines.len() {
            return None;
        }

        let line = &self.lines[self.cursor];
        let cost = line.len() + 1; // the terminating newline occupies buffer too

        // A single line longer than the whole buffer can never be sent. Rather
        // than spin forever, send it alone once the buffer has drained; the
        // firmware will reject it and the error path reports which line.
        if cost > self.rx_capacity {
            if !self.in_flight.is_empty() {
                return None;
            }
        } else if self.bytes_in_flight + cost > self.rx_capacity {
            return None;
        }

        let line = line.clone();
        self.cursor += 1;
        self.bytes_in_flight += cost;
        self.in_flight.push_back(cost);
        Some(line)
    }

    /// Feed a response from the firmware into the state machine.
    pub fn on_response(&mut self, response: &Response) {
        match response {
            Response::Ok => self.retire_oldest(),

            Response::Error { code, message } => {
                let line_number = self.oldest_unacked + 1;
                let line = self
                    .lines
                    .get(self.oldest_unacked)
                    .cloned()
                    .unwrap_or_default();
                self.retire_oldest();
                self.fail(JobFailure {
                    line_number,
                    line,
                    message: format!("error:{code} — {message}"),
                });
            }

            // An alarm is not tied to a specific line: it means the machine has
            // physically gone wrong (limit hit, reset mid-motion). Position is
            // suspect, so the job cannot meaningfully continue.
            Response::Alarm { code, message } => {
                self.fail(JobFailure {
                    line_number: self.oldest_unacked + 1,
                    line: self
                        .lines
                        .get(self.oldest_unacked)
                        .cloned()
                        .unwrap_or_default(),
                    message: format!("ALARM:{code} — {message}"),
                });
            }

            Response::Status(_)
            | Response::Setting { .. }
            | Response::Message(_)
            | Response::Welcome { .. }
            | Response::Unknown(_) => {}
        }
    }

    /// Acknowledge the oldest in-flight line, freeing its buffer space.
    fn retire_oldest(&mut self) {
        if let Some(cost) = self.in_flight.pop_front() {
            self.bytes_in_flight = self.bytes_in_flight.saturating_sub(cost);
            self.oldest_unacked += 1;
        }

        if self.state == JobState::Running
            && self.cursor >= self.lines.len()
            && self.in_flight.is_empty()
        {
            self.state = JobState::Completed;
        }
    }

    /// End the job because something outside the program cut it short — the
    /// controller reset itself, or the link dropped.
    ///
    /// Whatever was in flight is gone, so there is no resuming: the firmware
    /// has forgotten its modal state, and the next line would run without the
    /// `G1`, feed or laser mode it relies on.
    pub fn interrupt(&mut self, reason: &str) {
        if !self.state.is_active() {
            return;
        }
        self.fail(JobFailure {
            line_number: self.oldest_unacked + 1,
            line: self
                .lines
                .get(self.oldest_unacked)
                .cloned()
                .unwrap_or_default(),
            message: reason.to_string(),
        });
    }

    fn fail(&mut self, failure: JobFailure) {
        if self.failure.is_none() {
            self.failure = Some(failure);
        }
        if self.state.is_active() {
            self.state = JobState::Failed;
        }
    }

    #[must_use]
    pub fn state(&self) -> JobState {
        self.state
    }

    #[must_use]
    pub fn failure(&self) -> Option<&JobFailure> {
        self.failure.as_ref()
    }

    #[must_use]
    pub fn progress(&self) -> JobProgress {
        JobProgress {
            state: self.state,
            lines_total: self.lines.len(),
            lines_acked: self.oldest_unacked,
            bytes_in_flight: self.bytes_in_flight,
            failure: self.failure.clone(),
        }
    }

    /// Number of program lines after comment stripping.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::{Dialect, Grbl11};
    use crate::transport::{MockFaults, MockTransport, Transport};

    const PROGRAM: &str = "G90\nG21\nM4\nG0 X10 Y10\nG1 X30 Y10 F600 S750\nX30 Y30\nM5\n";

    #[test]
    fn comments_and_blanks_are_stripped_before_sending() {
        let s = JobStreamer::new(
            "; a comment\nG90\n\n   \nG0 X1 ; trailing\n(paren comment)\nG0 X2\n",
            128,
        );
        assert_eq!(s.len(), 3, "expected G90, G0 X1, G0 X2");
    }

    #[test]
    fn keeps_the_buffer_full_rather_than_waiting_for_each_ok() {
        // The entire point of character counting: several lines in flight at
        // once, so the planner never runs dry.
        let mut s = JobStreamer::new(PROGRAM, 128);
        s.start();

        let mut sent = 0;
        while s.next_line().is_some() {
            sent += 1;
        }
        assert!(sent > 1, "only {sent} line(s) in flight — not pipelining");
        assert!(s.progress().bytes_in_flight <= 128);
    }

    #[test]
    fn never_exceeds_the_reported_buffer_capacity() {
        // Overflowing the firmware's RX buffer corrupts the job silently.
        let mut s = JobStreamer::new(&"G1 X100 Y100 F1000 S1000\n".repeat(50), 128);
        s.start();

        for _ in 0..200 {
            if s.next_line().is_none() {
                break;
            }
            assert!(
                s.progress().bytes_in_flight <= 128,
                "overflowed: {} bytes",
                s.progress().bytes_in_flight
            );
        }
    }

    #[test]
    fn acknowledgement_frees_buffer_space() {
        let mut s = JobStreamer::new(PROGRAM, 40);
        s.start();
        while s.next_line().is_some() {}

        let before = s.progress().bytes_in_flight;
        s.on_response(&Response::Ok);
        assert!(
            s.progress().bytes_in_flight < before,
            "ok did not free space"
        );
        assert!(s.next_line().is_some(), "space freed but nothing sent");
    }

    #[test]
    fn completes_only_after_the_last_ok_not_the_last_send() {
        // Reporting completion when the last line is *sent* would show 100%
        // while the machine is still cutting the tail of the job.
        let mut s = JobStreamer::new(PROGRAM, 1024);
        s.start();
        while s.next_line().is_some() {}

        assert_eq!(s.state(), JobState::Running, "sent is not the same as done");

        for _ in 0..s.len() {
            s.on_response(&Response::Ok);
        }
        assert_eq!(s.state(), JobState::Completed);
        assert!((s.progress().fraction() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn an_error_stops_the_job_and_names_the_offending_line() {
        let mut s = JobStreamer::new(PROGRAM, 1024);
        s.start();
        while s.next_line().is_some() {}

        s.on_response(&Response::Ok); // G90
        s.on_response(&Response::Ok); // G21
        s.on_response(&Grbl11.parse_line("error:20")); // M4

        assert_eq!(s.state(), JobState::Failed);
        let f = s.failure().expect("failure recorded");
        assert_eq!(f.line_number, 3);
        assert_eq!(f.line, "M4");
        assert!(f.message.contains("error:20"));
    }

    #[test]
    fn an_alarm_mid_job_fails_it() {
        let mut s = JobStreamer::new(PROGRAM, 1024);
        s.start();
        while s.next_line().is_some() {}
        s.on_response(&Grbl11.parse_line("ALARM:1"));

        assert_eq!(s.state(), JobState::Failed);
        assert!(
            s.failure().expect("failure").message.contains("Hard limit"),
            "alarm text should be actionable"
        );
        assert!(
            s.next_line().is_none(),
            "must not keep feeding a crashed machine"
        );
    }

    #[test]
    fn a_failed_job_sends_nothing_further() {
        let mut s = JobStreamer::new(PROGRAM, 40);
        s.start();
        s.next_line();
        s.on_response(&Grbl11.parse_line("error:2"));
        assert!(s.next_line().is_none());
    }

    #[test]
    fn pause_stops_sending_but_keeps_progress() {
        let mut s = JobStreamer::new(PROGRAM, 40);
        s.start();
        s.next_line();
        s.on_response(&Response::Ok);

        s.pause();
        assert!(s.next_line().is_none(), "paused job kept sending");
        let acked = s.progress().lines_acked;

        s.resume();
        assert_eq!(s.state(), JobState::Running);
        assert_eq!(s.progress().lines_acked, acked, "pause lost progress");
        assert!(s.next_line().is_some());
    }

    #[test]
    fn abort_is_final() {
        let mut s = JobStreamer::new(PROGRAM, 128);
        s.start();
        s.abort();
        assert_eq!(s.state(), JobState::Aborted);
        assert!(s.next_line().is_none());
        s.resume();
        assert_eq!(s.state(), JobState::Aborted, "abort must not be resumable");
    }

    #[test]
    fn an_empty_program_completes_immediately() {
        let mut s = JobStreamer::new("; nothing but comments\n\n", 128);
        s.start();
        assert_eq!(s.state(), JobState::Completed);
        assert_eq!(s.progress().fraction(), 0.0);
    }

    #[test]
    fn a_line_longer_than_the_buffer_still_gets_sent() {
        // Rather than deadlocking, send it alone and let the firmware reject
        // it so the error path can report which line is at fault.
        let long = format!("G1 {} F600\n", "X100.123456 ".repeat(20));
        let mut s = JobStreamer::new(&long, 32);
        s.start();
        assert!(s.next_line().is_some(), "deadlocked on an over-long line");
    }

    #[test]
    fn zero_capacity_falls_back_instead_of_deadlocking() {
        let mut s = JobStreamer::new(PROGRAM, 0);
        s.start();
        assert!(s.next_line().is_some());
    }

    /// Drive the streamer against the emulator, end to end.
    fn run_against_mock(program: &str, faults: MockFaults) -> (JobStreamer, MockTransport) {
        let mut mock = MockTransport::with_faults(faults);
        let mut streamer = JobStreamer::new(program, 128);
        streamer.start();

        let mut pending = String::new();
        for _ in 0..10_000 {
            while let Some(line) = streamer.next_line() {
                mock.write(format!("{line}\n").as_bytes())
                    .expect("mock write");
            }

            let mut buf = [0u8; 512];
            let n = mock.read(&mut buf).expect("mock read");
            if n > 0 {
                pending.push_str(&String::from_utf8_lossy(&buf[..n]));
                while let Some(pos) = pending.find('\n') {
                    let line: String = pending.drain(..=pos).collect();
                    let line = line.trim();
                    if !line.is_empty() {
                        streamer.on_response(&Grbl11.parse_line(line));
                    }
                }
            } else if streamer.state().is_finished() {
                break;
            }
        }
        (streamer, mock)
    }

    #[test]
    fn streams_a_whole_program_against_the_emulator() {
        let (streamer, mock) = run_against_mock(PROGRAM, MockFaults::default());

        assert_eq!(streamer.state(), JobState::Completed);
        assert_eq!(streamer.progress().lines_acked, streamer.len());
        assert_eq!(streamer.progress().bytes_in_flight, 0);

        // The machine actually executed it: head at the last commanded point,
        // laser off.
        let p = mock.position();
        assert!(
            (p.x - 30.0).abs() < 1e-9 && (p.y - 30.0).abs() < 1e-9,
            "{p:?}"
        );
        assert!(!mock.laser_on(), "program left the laser on");
    }

    #[test]
    fn a_rejected_line_stops_the_stream_against_the_emulator() {
        let (streamer, _) = run_against_mock(
            PROGRAM,
            MockFaults {
                error_on_command: Some((3, 20)),
                ..Default::default()
            },
        );

        assert_eq!(streamer.state(), JobState::Failed);
        let f = streamer.failure().expect("failure recorded");
        assert_eq!(f.line_number, 4, "should blame the 4th line");
        assert!(f.line.starts_with("G0 X10"), "got {:?}", f.line);
    }

    #[test]
    fn an_alarm_from_the_machine_stops_the_stream() {
        let (streamer, _) = run_against_mock(
            PROGRAM,
            MockFaults {
                alarm_after: Some((2, 1)),
                ..Default::default()
            },
        );
        assert_eq!(streamer.state(), JobState::Failed);
        assert!(
            streamer
                .failure()
                .expect("failure")
                .message
                .contains("ALARM:1")
        );
    }
}
