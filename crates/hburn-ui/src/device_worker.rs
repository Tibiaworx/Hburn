//! The device thread.
//!
//! The transport is owned by a dedicated thread and never touched from the UI.
//! This is not tidiness — it is the difference between a smooth job and a
//! ruined workpiece. egui redraws on demand and can stall for tens of
//! milliseconds behind a font atlas rebuild or a file dialog; a laser mid-cut
//! cannot wait for that. Keeping the transport on its own thread means status
//! polling and real-time control stay on schedule no matter what the UI is
//! doing.
//!
//! Communication is over `crossbeam-channel`. Neither side ever blocks on the
//! other.

use crossbeam_channel::{Receiver, Sender, TryRecvError};
use hburn_device::{
    Dialect, Grbl11, JobProgress, JobStreamer, MachineState, MachineStatus, MockTransport,
    Response, SerialTransport, Transport,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Requests from the UI to the device thread.
#[derive(Debug, Clone)]
pub enum DeviceCommand {
    /// Open a serial port.
    Connect { port: String, baud: u32 },
    /// Attach the in-process GRBL emulator. Lets the whole UI be exercised
    /// with no hardware present.
    ConnectMock,
    /// Close the transport.
    Disconnect,
    /// Queue a G-code line. A newline is appended if absent. Refused while a
    /// job is running: it would be spliced into the middle of the program.
    Send(String),
    /// Write a real-time byte immediately, ahead of anything queued.
    Realtime(u8),
    /// Stream a complete G-code program.
    RunJob(String),
    /// Feed hold the running job.
    PauseJob,
    /// Resume after a feed hold.
    ResumeJob,
    /// Stop the running job and soft-reset the controller.
    AbortJob,
}

/// Notifications from the device thread to the UI.
#[derive(Debug, Clone)]
pub enum DeviceEvent {
    Connected(String),
    Disconnected,
    /// A line was written to the machine.
    Sent(String),
    /// A line was received, with its raw text preserved for the console.
    Received {
        raw: String,
        response: Response,
    },
    /// A decoded status report.
    Status(Box<MachineStatus>),
    /// Job streaming progress.
    JobProgress(Box<JobProgress>),
    /// A job was not started, and why.
    JobRefused(String),
    /// Something went wrong; the transport may have been dropped.
    Error(String),
}

/// How often to ask the machine where it is.
///
/// 5 Hz is the documented ceiling for classic GRBL — polling harder floods the
/// serial link and starves the motion planner of the very G-code it is trying
/// to report progress on.
const STATUS_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Idle sleep between transport reads, keeping the thread off a busy-spin while
/// staying responsive to control bytes.
const IDLE_SLEEP: Duration = Duration::from_millis(2);

/// How long the controller has to answer the settings check before a job.
///
/// A full `$$` listing is about half a kilobyte, so 50 ms on the wire. Running
/// this long over means it is not listening.
const SETTINGS_TIMEOUT: Duration = Duration::from_secs(2);

/// GRBL's laser mode setting.
const LASER_MODE_SETTING: u32 = 32;

/// Called by the device thread whenever it produces an event, to wake a
/// reactive UI that would otherwise never notice.
pub type Waker = Box<dyn Fn() + Send>;

/// Handle to the device thread. Dropping it shuts the thread down.
pub struct DeviceHandle {
    commands: Sender<DeviceCommand>,
    events: Receiver<DeviceEvent>,
    thread: Option<JoinHandle<()>>,
}

impl DeviceHandle {
    /// Spawn the device thread with no wake callback.
    ///
    /// Only appropriate when the caller polls on its own schedule — tests, or
    /// a headless job runner. A reactive UI must use
    /// [`DeviceHandle::spawn_with_waker`].
    #[must_use]
    pub fn spawn() -> Self {
        Self::spawn_with_waker(|| {})
    }

    /// Spawn the device thread, calling `waker` after every event it emits.
    ///
    /// This is not an optimization — it is required for correctness with a
    /// reactive UI. egui only runs a frame when something asks it to. Without a
    /// waker the sequence deadlocks: the user clicks Connect, egui goes idle,
    /// the device thread emits `Connected` into the channel, and nothing ever
    /// reads it because no further frame is scheduled. The UI cannot start
    /// polling because it does not know it is connected, and it cannot learn it
    /// is connected because it is not polling.
    #[must_use]
    pub fn spawn_with_waker(waker: impl Fn() + Send + 'static) -> Self {
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (evt_tx, evt_rx) = crossbeam_channel::unbounded();
        let waker: Waker = Box::new(waker);
        let thread = std::thread::Builder::new()
            .name("hburn-device".into())
            .spawn(move || run(&cmd_rx, &evt_tx, &waker))
            .expect("failed to spawn device thread");

        Self {
            commands: cmd_tx,
            events: evt_rx,
            thread: Some(thread),
        }
    }

    /// Send a command. Fails silently if the thread has gone away — the UI
    /// learns about that from the event stream instead.
    pub fn send(&self, cmd: DeviceCommand) {
        if self.commands.send(cmd).is_err() {
            log::error!("device thread is gone; command dropped");
        }
    }

    /// Drain pending events. Never blocks.
    pub fn poll(&self) -> Vec<DeviceEvent> {
        self.events.try_iter().collect()
    }
}

impl Drop for DeviceHandle {
    fn drop(&mut self) {
        // Closing the command channel is the shutdown signal.
        let (dead, _) = crossbeam_channel::bounded(0);
        drop(std::mem::replace(&mut self.commands, dead));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Event channel paired with the wake callback.
///
/// Every emission goes through here so that waking the UI cannot be forgotten
/// at an individual call site — which is exactly the bug this type exists to
/// prevent.
struct EventSink<'a> {
    tx: &'a Sender<DeviceEvent>,
    waker: &'a Waker,
}

impl EventSink<'_> {
    fn emit(&self, event: DeviceEvent) {
        if self.tx.send(event).is_ok() {
            (self.waker)();
        }
    }
}

/// A job waiting on the controller's settings before it may start.
///
/// The program sends `M4` once per layer and relies on laser mode (`$32=1`) to
/// turn the beam off for `G0` travels. With it off GRBL still accepts `M4`, as
/// plain "spindle counter-clockwise", and drags a lit beam between cuts. Asked
/// before every job rather than once on connecting, because the setting can be
/// changed at any time.
struct PendingJob {
    job: JobStreamer,
    asked: Instant,
    /// Whether any setting has arrived. An `ok` before the first one belongs to
    /// an earlier command, not to this query.
    answered: bool,
    /// `None` until the controller reports it.
    laser_mode: Option<bool>,
}

/// State owned exclusively by the device thread.
struct Worker {
    transport: Option<Box<dyn Transport>>,
    dialect: Grbl11,
    /// Bytes received but not yet terminated by a newline.
    partial: Vec<u8>,
    last_poll: Instant,
    state: MachineState,
    /// The job currently streaming, if any.
    job: Option<JobStreamer>,
    /// The job about to stream, once the settings check passes.
    pending: Option<PendingJob>,
    /// Last progress reported, so unchanged snapshots are not re-sent.
    last_progress: Option<JobProgress>,
}

fn run(commands: &Receiver<DeviceCommand>, tx: &Sender<DeviceEvent>, waker: &Waker) {
    let events = &EventSink { tx, waker };
    let mut worker = Worker {
        transport: None,
        dialect: Grbl11,
        partial: Vec::new(),
        last_poll: Instant::now(),
        state: MachineState::Disconnected,
        job: None,
        pending: None,
        last_progress: None,
    };

    loop {
        // 1. Drain every pending command before touching the wire, so a stop
        //    request issued this frame is acted on this iteration.
        loop {
            match commands.try_recv() {
                Ok(cmd) => {
                    if !worker.handle_command(cmd, events) {
                        return;
                    }
                }
                Err(TryRecvError::Empty) => break,
                // UI dropped the handle: shut down.
                Err(TryRecvError::Disconnected) => {
                    worker.halt_running_job(events);
                    return;
                }
            }
        }

        // 2. Push job lines while the firmware's buffer has room.
        worker.expire_pending(events);
        let sent = worker.pump_job(events);

        // 3. Service the transport.
        let received = worker.pump(events);

        // 4. Poll for status on schedule.
        if worker.transport.is_some() && worker.last_poll.elapsed() >= STATUS_POLL_INTERVAL {
            worker.last_poll = Instant::now();
            let byte = worker.dialect.status_query_byte();
            worker.write_raw(&[byte], events);
        }

        if !sent && !received {
            std::thread::sleep(IDLE_SLEEP);
        }
    }
}

impl Worker {
    /// Returns `false` to request thread shutdown.
    fn handle_command(&mut self, cmd: DeviceCommand, events: &EventSink<'_>) -> bool {
        match cmd {
            DeviceCommand::Connect { port, baud } => match SerialTransport::open(&port, baud) {
                Ok(t) => self.attach(Box::new(t), events),
                Err(e) => {
                    events.emit(DeviceEvent::Error(format!("could not open {port}: {e}")));
                }
            },
            DeviceCommand::ConnectMock => self.attach(Box::new(MockTransport::new()), events),
            DeviceCommand::Disconnect => {
                self.halt_running_job(events);
                // Already gone if the halt itself found the link dead.
                if self.transport.is_some() {
                    self.drop_link(events);
                }
            }
            DeviceCommand::Send(line) if self.is_busy() => {
                // Refused here and not only greyed out in the UI. A jog would
                // be rejected mid-motion and take the job down with it; a G10
                // or G0 would be accepted, moving the origin or the head under
                // a cut in progress.
                events.emit(DeviceEvent::Error(format!(
                    "\"{}\" not sent: a job is running",
                    line.trim_end()
                )));
            }
            DeviceCommand::Send(line) => {
                let mut line = line.trim_end().to_string();
                let echo = line.clone();
                line.push('\n');
                if self.write_raw(line.as_bytes(), events) {
                    events.emit(DeviceEvent::Sent(echo));
                }
            }
            // Real-time bytes deliberately skip any queueing: a feed hold that
            // waits its turn behind buffered motion is not a feed hold.
            DeviceCommand::Realtime(byte) => {
                self.write_raw(&[byte], events);
                // Keep the streamer in step with what the byte just did to the
                // machine. A reset throws away everything in flight, so a job
                // left alive here would wait forever for those lines — and then
                // carry on from the middle at the next `ok` from anything.
                if byte == self.dialect.soft_reset_byte() {
                    self.cancel_job(events);
                } else if let Some(job) = self.job.as_mut() {
                    if byte == self.dialect.feed_hold_byte() {
                        job.pause();
                    } else if byte == self.dialect.resume_byte() {
                        job.resume();
                    }
                }
            }

            DeviceCommand::RunJob(program) => {
                if self.transport.is_none() {
                    events.emit(DeviceEvent::JobRefused("not connected".into()));
                } else if self.is_busy() {
                    events.emit(DeviceEvent::JobRefused("a job is already running".into()));
                } else if self.state.needs_attention() {
                    // Refuse rather than let the firmware reject every line
                    // with error:9 and bury the real cause in scrollback.
                    events.emit(DeviceEvent::JobRefused(
                        "machine is in alarm; home ($H) or unlock ($X) first".into(),
                    ));
                } else if self.write_raw(b"$$\n", events) {
                    self.pending = Some(PendingJob {
                        job: JobStreamer::new(&program, self.dialect.rx_buffer_size()),
                        asked: Instant::now(),
                        answered: false,
                        laser_mode: None,
                    });
                }
            }

            DeviceCommand::PauseJob => {
                if let Some(job) = self.job.as_mut() {
                    job.pause();
                }
                self.write_raw(&[self.dialect.feed_hold_byte()], events);
            }

            DeviceCommand::ResumeJob => {
                if let Some(job) = self.job.as_mut() {
                    job.resume();
                }
                self.write_raw(&[self.dialect.resume_byte()], events);
            }

            DeviceCommand::AbortJob => {
                // A soft reset is the only way to stop motion already queued in
                // the planner. Without it, aborting merely stops *sending* and
                // the machine finishes whatever is buffered.
                self.write_raw(&[self.dialect.soft_reset_byte()], events);
                self.cancel_job(events);
            }
        }
        true
    }

    /// Whether a job is streaming or about to.
    fn is_busy(&self) -> bool {
        self.job.is_some() || self.pending.is_some()
    }

    /// Forget the current job because the operator stopped it. The caller has
    /// already told the machine.
    fn cancel_job(&mut self, events: &EventSink<'_>) {
        self.pending = None;
        if let Some(job) = self.job.as_mut() {
            job.abort();
        }
        self.report_progress(events);
        self.job = None;
    }

    /// Stop the machine if a job is running, before letting go of the link.
    ///
    /// Closing the port does not stop anything by itself: the controller
    /// finishes what it has buffered and halts wherever that ends, with a
    /// constant-power beam still lit.
    fn halt_running_job(&mut self, events: &EventSink<'_>) {
        if self.job.is_some() {
            self.write_raw(&[self.dialect.soft_reset_byte()], events);
        }
        self.cancel_job(events);
    }

    /// Close the transport and end anything that depended on it.
    ///
    /// The job has to go too. Left behind, it would resume into whatever is
    /// connected next, from the middle and with none of its modal state.
    fn drop_link(&mut self, events: &EventSink<'_>) {
        self.pending = None;
        if let Some(job) = self.job.as_mut() {
            job.interrupt("connection to the machine was lost");
        }
        self.report_progress(events);
        self.job = None;

        self.transport = None;
        self.partial.clear();
        self.state = MachineState::Disconnected;
        events.emit(DeviceEvent::Disconnected);
    }

    /// Feed a response to the settings check, if one is under way. Returns
    /// whether it was part of the answer.
    fn check_pending(&mut self, response: &Response, events: &EventSink<'_>) -> bool {
        let Some(pending) = self.pending.as_mut() else {
            return false;
        };
        match response {
            Response::Setting { number, value } => {
                pending.answered = true;
                if *number == LASER_MODE_SETTING {
                    // Some builds append a description: "1 (laser mode, bool)".
                    pending.laser_mode = Some(!value.starts_with('0'));
                }
                true
            }
            Response::Ok if pending.answered => {
                let Some(PendingJob {
                    mut job,
                    laser_mode,
                    ..
                }) = self.pending.take()
                else {
                    return true;
                };
                if laser_mode == Some(false) {
                    events.emit(DeviceEvent::JobRefused(
                        "laser mode is off on the controller ($32=0), so the beam \
                         could stay on while the head travels. Enter $32=1 in the \
                         console, then run again."
                            .into(),
                    ));
                    return true;
                }
                if laser_mode.is_none() {
                    // Older firmware has no such setting to report. Refusing
                    // would make the machine unusable, so say so and carry on.
                    events.emit(DeviceEvent::Error(
                        "the controller does not report laser mode ($32), so it \
                         could not be checked; watch that the beam goes off \
                         between cuts"
                            .into(),
                    ));
                }
                job.start();
                events.emit(DeviceEvent::JobProgress(Box::new(job.progress())));
                self.job = Some(job);
                true
            }
            _ => false,
        }
    }

    /// Give up on a settings check the controller never answered.
    fn expire_pending(&mut self, events: &EventSink<'_>) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.asked.elapsed() > SETTINGS_TIMEOUT)
        {
            self.pending = None;
            events.emit(DeviceEvent::JobRefused(
                "the controller did not answer a settings check ($$), so the job \
                 was not started"
                    .into(),
            ));
        }
    }

    /// Push as many job lines as the firmware's buffer will take.
    ///
    /// Returns whether anything was sent.
    fn pump_job(&mut self, events: &EventSink<'_>) -> bool {
        let Some(job) = self.job.as_mut() else {
            return false;
        };

        // One write for everything that fits, not one per line: each write
        // waits for the USB adapter to drain, and paying that per line on a
        // curve made of short moves is enough to starve the planner.
        let mut batch = String::new();
        while let Some(line) = job.next_line() {
            batch.push_str(&line);
            batch.push('\n');
        }

        let sent = !batch.is_empty();
        if sent {
            self.write_raw(batch.as_bytes(), events);
        }

        self.report_progress(events);

        // Retire a finished job so its final state is reported exactly once.
        if self.job.as_ref().is_some_and(|j| j.state().is_finished()) {
            self.job = None;
        }

        sent
    }

    /// Emit progress, but only when it actually changed.
    ///
    /// The send loop runs at thousands of iterations a second; forwarding an
    /// identical snapshot each time would swamp the UI channel and, through the
    /// waker, request a repaint on every one.
    fn report_progress(&mut self, events: &EventSink<'_>) {
        let Some(job) = self.job.as_ref() else { return };
        let progress = job.progress();
        if self.last_progress.as_ref() != Some(&progress) {
            self.last_progress = Some(progress.clone());
            events.emit(DeviceEvent::JobProgress(Box::new(progress)));
        }
    }

    fn attach(&mut self, transport: Box<dyn Transport>, events: &EventSink<'_>) {
        self.halt_running_job(events);
        let description = transport.description();
        self.transport = Some(transport);
        self.partial.clear();
        self.state = MachineState::Connecting;
        self.last_poll = Instant::now();
        events.emit(DeviceEvent::Connected(description));
    }

    /// Write bytes, reporting and dropping the transport on failure.
    fn write_raw(&mut self, bytes: &[u8], events: &EventSink<'_>) -> bool {
        let Some(transport) = self.transport.as_mut() else {
            events.emit(DeviceEvent::Error("not connected".into()));
            return false;
        };
        match transport.write(bytes) {
            Ok(()) => true,
            Err(e) => {
                events.emit(DeviceEvent::Error(format!("write failed: {e}")));
                self.drop_link(events);
                false
            }
        }
    }

    /// Read whatever is available and emit an event per complete line.
    /// Returns whether any bytes were processed.
    fn pump(&mut self, events: &EventSink<'_>) -> bool {
        let Some(transport) = self.transport.as_mut() else {
            return false;
        };

        let mut buf = [0u8; 1024];
        let n = match transport.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                events.emit(DeviceEvent::Error(format!("read failed: {e}")));
                self.drop_link(events);
                return false;
            }
        };
        if n == 0 {
            return false;
        }

        self.partial.extend_from_slice(&buf[..n]);

        // Split on newlines; a trailing fragment stays buffered for next time.
        while let Some(pos) = self.partial.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = self.partial.drain(..=pos).collect();
            let raw = String::from_utf8_lossy(&line_bytes).trim().to_string();
            if raw.is_empty() {
                continue;
            }
            let response = self.dialect.parse_line(&raw);
            if let Response::Status(status) = &response {
                self.state = status.state;
                events.emit(DeviceEvent::Status(status.clone()));
            }

            // The answer to our own settings check: not something the operator
            // asked for, so it stays out of the console.
            if self.check_pending(&response, events) {
                continue;
            }

            // Feed the streamer first: an `ok` frees buffer space, and an
            // error must stop the job before any further line is queued.
            if let Some(job) = self.job.as_mut() {
                job.on_response(&response);
                // A banner mid-job means the board restarted on its own, from a
                // brown-out or a pressed reset button. A job only starts once
                // the controller has answered, so this is never the power-up
                // banner arriving late.
                if matches!(response, Response::Welcome { .. }) {
                    job.interrupt("the controller restarted during the job");
                }
            }
            self.report_progress(events);
            if self.job.as_ref().is_some_and(|j| j.state().is_finished()) {
                // A rejected line means the machine is already executing past
                // the failure, so stop it rather than leaving it to run on.
                if self.job.as_ref().is_some_and(|j| j.failure().is_some()) {
                    let reset = self.dialect.soft_reset_byte();
                    self.write_raw(&[reset], events);
                }
                self.job = None;
            }

            events.emit(DeviceEvent::Received { raw, response });
        }

        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Collect events until `predicate` is satisfied or the deadline passes.
    fn wait_for<F>(handle: &DeviceHandle, mut predicate: F) -> Vec<DeviceEvent>
    where
        F: FnMut(&[DeviceEvent]) -> bool,
    {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut all = Vec::new();
        while Instant::now() < deadline {
            all.extend(handle.poll());
            if predicate(&all) {
                return all;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        all
    }

    #[test]
    fn connects_to_mock_and_reads_the_welcome_banner() {
        let handle = DeviceHandle::spawn();
        handle.send(DeviceCommand::ConnectMock);

        let events = wait_for(&handle, |e| {
            e.iter().any(|e| {
                matches!(
                    e,
                    DeviceEvent::Received {
                        response: Response::Welcome { .. },
                        ..
                    }
                )
            })
        });

        assert!(
            events
                .iter()
                .any(|e| matches!(e, DeviceEvent::Connected(_)))
        );
        assert!(events.iter().any(|e| matches!(
            e,
            DeviceEvent::Received {
                response: Response::Welcome { .. },
                ..
            }
        )));
    }

    #[test]
    fn round_trips_a_command_and_gets_ok() {
        let handle = DeviceHandle::spawn();
        handle.send(DeviceCommand::ConnectMock);
        handle.send(DeviceCommand::Send("G0 X10 Y20".into()));

        let events = wait_for(&handle, |e| {
            e.iter().any(|e| {
                matches!(
                    e,
                    DeviceEvent::Received {
                        response: Response::Ok,
                        ..
                    }
                )
            })
        });

        assert!(
            events
                .iter()
                .any(|e| matches!(e, DeviceEvent::Sent(l) if l == "G0 X10 Y20"))
        );
        assert!(events.iter().any(|e| matches!(
            e,
            DeviceEvent::Received {
                response: Response::Ok,
                ..
            }
        )));
    }

    #[test]
    fn polls_status_without_being_asked() {
        let handle = DeviceHandle::spawn();
        handle.send(DeviceCommand::ConnectMock);

        // No explicit '?' from the test: the worker must poll on its own.
        let events = wait_for(&handle, |e| {
            e.iter()
                .filter(|e| matches!(e, DeviceEvent::Status(_)))
                .count()
                >= 2
        });

        let statuses: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                DeviceEvent::Status(s) => Some(s),
                _ => None,
            })
            .collect();
        assert!(statuses.len() >= 2, "expected repeated polling");
        assert_eq!(statuses[0].state, MachineState::Idle);
    }

    #[test]
    fn reports_error_when_sending_while_disconnected() {
        let handle = DeviceHandle::spawn();
        handle.send(DeviceCommand::Send("G0 X1".into()));

        let events = wait_for(&handle, |e| {
            e.iter().any(|e| matches!(e, DeviceEvent::Error(_)))
        });
        assert!(events.iter().any(|e| matches!(e, DeviceEvent::Error(_))));
    }

    #[test]
    fn disconnect_stops_the_status_stream() {
        let handle = DeviceHandle::spawn();
        handle.send(DeviceCommand::ConnectMock);
        wait_for(&handle, |e| {
            e.iter().any(|e| matches!(e, DeviceEvent::Status(_)))
        });

        handle.send(DeviceCommand::Disconnect);
        wait_for(&handle, |e| {
            e.iter().any(|e| matches!(e, DeviceEvent::Disconnected))
        });

        // Give the worker time to emit anything further, then confirm silence.
        std::thread::sleep(STATUS_POLL_INTERVAL * 3);
        let after = handle.poll();
        assert!(
            !after.iter().any(|e| matches!(e, DeviceEvent::Status(_))),
            "status polling continued after disconnect"
        );
    }

    #[test]
    fn every_event_wakes_the_ui() {
        // Regression: without a waker, a reactive UI never learns that a
        // connection completed. It clicks Connect, goes idle, and the
        // `Connected` event sits unread in the channel forever. Assert the
        // callback fires at least once per event.
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let wakes = Arc::new(AtomicUsize::new(0));
        let handle = {
            let wakes = Arc::clone(&wakes);
            DeviceHandle::spawn_with_waker(move || {
                wakes.fetch_add(1, Ordering::SeqCst);
            })
        };

        handle.send(DeviceCommand::ConnectMock);
        handle.send(DeviceCommand::Send("G0 X1".into()));

        let events = wait_for(&handle, |e| {
            e.iter().any(|e| {
                matches!(
                    e,
                    DeviceEvent::Received {
                        response: Response::Ok,
                        ..
                    }
                )
            })
        });

        assert!(!events.is_empty());
        assert!(
            wakes.load(Ordering::SeqCst) >= events.len(),
            "{} wakes for {} events — the UI would miss some",
            wakes.load(Ordering::SeqCst),
            events.len()
        );
    }

    #[test]
    fn dropping_the_handle_shuts_the_thread_down() {
        let handle = DeviceHandle::spawn();
        handle.send(DeviceCommand::ConnectMock);
        wait_for(&handle, |e| {
            e.iter().any(|e| matches!(e, DeviceEvent::Connected(_)))
        });
        // Drop joins the thread; a hang here means the shutdown path is broken.
        drop(handle);
    }
}

/// Jobs that end badly, against a board that answers only when told to.
///
/// The simulator replies to every line the instant it arrives, so nothing is
/// ever in flight and none of these situations can arise with it.
#[cfg(test)]
mod interrupted_jobs {
    use super::*;
    use hburn_device::{JobState, TransportError};
    use std::sync::{Arc, Mutex};

    const BANNER: &str = "Grbl 1.1f ['$' for help]";
    const RESET: &str = "\u{18}";

    #[derive(Clone, Default)]
    struct Board {
        replies: Arc<Mutex<Vec<u8>>>,
        written: Arc<Mutex<String>>,
        unplugged: Arc<Mutex<bool>>,
    }

    impl Board {
        fn reply(&self, line: &str) {
            let mut replies = self.replies.lock().unwrap();
            replies.extend(line.as_bytes());
            replies.extend(b"\r\n");
        }

        /// Everything written since the last call.
        fn take_written(&self) -> String {
            std::mem::take(&mut *self.written.lock().unwrap())
        }
    }

    impl Transport for Board {
        fn write(&mut self, data: &[u8]) -> Result<(), TransportError> {
            self.written
                .lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(data));
            Ok(())
        }

        fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
            if *self.unplugged.lock().unwrap() {
                return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe).into());
            }
            let mut replies = self.replies.lock().unwrap();
            let n = replies.len().min(buf.len());
            buf[..n].copy_from_slice(&replies[..n]);
            replies.drain(..n);
            Ok(n)
        }

        fn description(&self) -> String {
            "scripted board".into()
        }
    }

    /// A worker driven by hand, one turn of the loop at a time.
    struct Rig {
        worker: Worker,
        board: Board,
        tx: Sender<DeviceEvent>,
        rx: Receiver<DeviceEvent>,
        waker: Waker,
    }

    impl Rig {
        fn new() -> Self {
            let (tx, rx) = crossbeam_channel::unbounded();
            let board = Board::default();
            Self {
                worker: Worker {
                    transport: Some(Box::new(board.clone())),
                    dialect: Grbl11,
                    partial: Vec::new(),
                    last_poll: Instant::now(),
                    state: MachineState::Idle,
                    job: None,
                    pending: None,
                    last_progress: None,
                },
                board,
                tx,
                rx,
                waker: Box::new(|| {}),
            }
        }

        fn command(&mut self, cmd: DeviceCommand) {
            let events = &EventSink {
                tx: &self.tx,
                waker: &self.waker,
            };
            self.worker.handle_command(cmd, events);
        }

        fn turn(&mut self) {
            let events = &EventSink {
                tx: &self.tx,
                waker: &self.waker,
            };
            self.worker.expire_pending(events);
            self.worker.pump_job(events);
            self.worker.pump(events);
            self.worker.pump_job(events);
        }

        fn reply(&mut self, line: &str) {
            self.board.reply(line);
            self.turn();
        }

        /// Start a job long enough that most of it cannot be in flight.
        fn running() -> Self {
            let mut rig = Self::new();
            rig.command(DeviceCommand::RunJob(program()));
            rig.reply("$32=1");
            rig.reply("ok");
            assert!(rig.board.take_written().contains("G1 X0 "), "not started");
            rig.events();
            rig
        }

        fn events(&self) -> Vec<DeviceEvent> {
            self.rx.try_iter().collect()
        }

        /// Unlock, as an operator would, and return what else went out.
        fn unlock(&mut self) -> String {
            self.board.take_written();
            self.command(DeviceCommand::Send("$X".into()));
            self.reply("ok");
            self.turn();
            self.board.take_written()
        }
    }

    fn program() -> String {
        (0..60)
            .map(|i| format!("G1 X{i} Y{i} F600 S500\n"))
            .collect()
    }

    fn last_job_state(events: &[DeviceEvent]) -> Option<JobState> {
        events.iter().rev().find_map(|e| match e {
            DeviceEvent::JobProgress(p) => Some(p.state),
            _ => None,
        })
    }

    fn refusal(events: &[DeviceEvent]) -> Option<&str> {
        events.iter().find_map(|e| match e {
            DeviceEvent::JobRefused(why) => Some(why.as_str()),
            _ => None,
        })
    }

    #[test]
    fn a_reset_job_does_not_resume_at_the_next_ok() {
        // Regression: Reset left the job alive with its lines counted as in
        // flight. The `ok` to an unlock freed room, and the cut carried on from
        // the middle with the head in whatever mode the reset left.
        let mut rig = Rig::running();
        rig.command(DeviceCommand::Realtime(0x18));
        assert_eq!(last_job_state(&rig.events()), Some(JobState::Aborted));

        rig.reply(BANNER);
        assert_eq!(rig.unlock(), "$X\n");
    }

    #[test]
    fn a_job_does_not_survive_the_cable_being_pulled() {
        let mut rig = Rig::running();
        *rig.board.unplugged.lock().unwrap() = true;
        rig.turn();
        let events = rig.events();
        assert_eq!(last_job_state(&events), Some(JobState::Failed));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, DeviceEvent::Disconnected))
        );

        // Plugged back in, the new connection must start with nothing to send.
        let board = Board::default();
        {
            let events = &EventSink {
                tx: &rig.tx,
                waker: &rig.waker,
            };
            rig.worker.attach(Box::new(board.clone()), events);
        }
        rig.board = board;
        rig.reply(BANNER);
        assert_eq!(rig.unlock(), "$X\n");
    }

    #[test]
    fn disconnecting_mid_job_stops_the_machine_first() {
        // Closing the port alone leaves the controller working through its
        // buffer with nobody able to stop it.
        let mut rig = Rig::running();
        rig.command(DeviceCommand::Disconnect);
        assert_eq!(rig.board.take_written(), RESET);
        let events = rig.events();
        assert_eq!(last_job_state(&events), Some(JobState::Aborted));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, DeviceEvent::Disconnected))
                .count(),
            1
        );
    }

    #[test]
    fn disconnecting_when_idle_does_not_reset_the_machine() {
        let mut rig = Rig::new();
        rig.command(DeviceCommand::Disconnect);
        assert_eq!(rig.board.take_written(), "");
    }

    #[test]
    fn a_controller_restart_ends_the_job() {
        let mut rig = Rig::running();
        rig.reply(BANNER);
        assert_eq!(last_job_state(&rig.events()), Some(JobState::Failed));
        // Lines sent after the board came back would run as rapids, so the
        // buffer is flushed as well.
        assert!(rig.board.take_written().starts_with(RESET));
        assert_eq!(rig.unlock(), "$X\n");
    }

    #[test]
    fn manual_commands_are_not_spliced_into_a_job() {
        let mut rig = Rig::running();
        for line in ["$J=G91 G21 X10 F1000", "G10 L20 P0 X0 Y0", "G0 X0 Y0"] {
            rig.command(DeviceCommand::Send(line.into()));
        }
        assert_eq!(rig.board.take_written(), "");
        assert!(rig.worker.job.is_some(), "the job itself must carry on");
        assert_eq!(
            rig.events()
                .iter()
                .filter(|e| matches!(e, DeviceEvent::Error(_)))
                .count(),
            3
        );
    }

    #[test]
    fn console_hold_and_resume_keep_the_job_in_step() {
        let mut rig = Rig::running();
        rig.command(DeviceCommand::Realtime(b'!'));
        rig.reply("ok");
        assert_eq!(rig.board.take_written(), "!", "sent more while held");
        rig.command(DeviceCommand::Realtime(b'~'));
        rig.turn();
        assert!(rig.board.take_written().contains("G1 X"));
    }

    #[test]
    fn laser_mode_off_refuses_the_job() {
        let mut rig = Rig::new();
        rig.command(DeviceCommand::RunJob(program()));
        rig.turn();
        assert_eq!(
            rig.board.take_written(),
            "$$\n",
            "nothing before the answer"
        );

        rig.reply("$32=0");
        rig.reply("ok");
        rig.turn();
        assert_eq!(rig.board.take_written(), "");
        let events = rig.events();
        assert!(refusal(&events).expect("refused").contains("$32=1"));
        // And the machine is usable again, to put it right.
        rig.command(DeviceCommand::Send("$32=1".into()));
        assert_eq!(rig.board.take_written(), "$32=1\n");
    }

    #[test]
    fn an_earlier_commands_ok_is_not_taken_for_the_answer() {
        let mut rig = Rig::new();
        rig.command(DeviceCommand::Send("G0 X5".into()));
        rig.command(DeviceCommand::RunJob(program()));
        rig.board.take_written();
        rig.reply("ok"); // for the G0
        assert_eq!(rig.board.take_written(), "");
        rig.reply("$32=1");
        rig.reply("ok");
        assert!(rig.board.take_written().contains("G1 X0 "));
    }

    #[test]
    fn firmware_without_laser_mode_runs_with_a_warning() {
        let mut rig = Rig::new();
        rig.command(DeviceCommand::RunJob(program()));
        rig.reply("$30=1000");
        rig.reply("ok");
        assert!(rig.board.take_written().contains("G1 X0 "));
        assert!(
            rig.events()
                .iter()
                .any(|e| matches!(e, DeviceEvent::Error(m) if m.contains("$32")))
        );
    }

    #[test]
    fn an_unanswered_check_does_not_start_the_job() {
        let mut rig = Rig::new();
        rig.command(DeviceCommand::RunJob(program()));
        rig.board.take_written();
        let pending = rig.worker.pending.as_mut().expect("waiting");
        pending.asked = Instant::now()
            .checked_sub(SETTINGS_TIMEOUT * 2)
            .expect("uptime exceeds the timeout");
        rig.turn();
        assert_eq!(rig.board.take_written(), "");
        assert!(refusal(&rig.events()).is_some());
        assert!(!rig.worker.is_busy());
    }

    #[test]
    fn stopping_during_the_check_cancels_the_job() {
        let mut rig = Rig::new();
        rig.command(DeviceCommand::RunJob(program()));
        rig.command(DeviceCommand::AbortJob);
        rig.board.take_written();
        rig.reply("$32=1");
        rig.reply("ok");
        assert_eq!(rig.board.take_written(), "");
    }

    #[test]
    fn a_second_job_is_refused_while_one_is_running() {
        let mut rig = Rig::running();
        rig.command(DeviceCommand::RunJob(program()));
        assert_eq!(rig.board.take_written(), "");
        assert!(refusal(&rig.events()).is_some());
    }

    #[test]
    fn the_simulator_runs_a_whole_job() {
        let handle = DeviceHandle::spawn();
        handle.send(DeviceCommand::ConnectMock);
        handle.send(DeviceCommand::RunJob(program()));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut events = Vec::new();
        while Instant::now() < deadline && last_job_state(&events) != Some(JobState::Completed) {
            events.extend(handle.poll());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(last_job_state(&events), Some(JobState::Completed));
    }
}
