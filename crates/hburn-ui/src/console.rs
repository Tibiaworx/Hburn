//! Machine console: connection, raw command entry, jogging and scrollback.

use crate::device_worker::{DeviceCommand, DeviceEvent, DeviceHandle};
use hburn_device::{Dialect, Grbl11, MachineState, MachineStatus, Response};

/// Where a console line came from, which drives its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Sent,
    Received,
    Error,
    Notice,
}

/// One line of scrollback.
#[derive(Debug, Clone)]
pub struct ConsoleLine {
    pub kind: LineKind,
    pub text: String,
}

/// Maximum scrollback retained.
///
/// A raster engrave can push millions of lines through this console. Without a
/// cap, an overnight job would exhaust memory — so old lines are discarded.
const MAX_SCROLLBACK: usize = 2000;

/// Baud rates offered in the connection dropdown.
const BAUD_RATES: [u32; 5] = [9600, 57600, 115_200, 230_400, 250_000];

/// Jog step sizes in millimetres.
const JOG_STEPS: [f64; 4] = [0.1, 1.0, 10.0, 100.0];

pub struct Console {
    lines: Vec<ConsoleLine>,
    input: String,
    history: Vec<String>,
    history_cursor: Option<usize>,
    ports: Vec<String>,
    selected_port: Option<String>,
    baud: u32,
    jog_step: f64,
    jog_feed: f64,
    connected: bool,
    /// Set when new lines arrive, so the view only auto-scrolls then and the
    /// user can scroll back through history without being yanked to the bottom.
    scroll_to_bottom: bool,
}

impl Default for Console {
    fn default() -> Self {
        let ports = hburn_device::list_ports();
        Self {
            lines: Vec::new(),
            input: String::new(),
            history: Vec::new(),
            history_cursor: None,
            selected_port: ports.first().cloned(),
            ports,
            baud: 115_200,
            jog_step: 10.0,
            jog_feed: 3000.0,
            connected: false,
            scroll_to_bottom: false,
        }
    }
}

impl Console {
    /// Whether a transport is currently open.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// Surface an application-level error in the console log.
    ///
    /// Import and file errors have nowhere else to go, and a message box would
    /// interrupt; the console is already where the user looks when something
    /// did not work.
    pub fn push_notice_error(&mut self, text: impl Into<String>) {
        self.push(LineKind::Error, text);
    }

    fn push(&mut self, kind: LineKind, text: impl Into<String>) {
        self.lines.push(ConsoleLine {
            kind,
            text: text.into(),
        });
        if self.lines.len() > MAX_SCROLLBACK {
            // Drop the oldest quarter at once rather than one line per push,
            // which would make every append an O(n) shift.
            self.lines.drain(..MAX_SCROLLBACK / 4);
        }
        self.scroll_to_bottom = true;
    }

    /// Fold a device event into the console's scrollback.
    ///
    /// Takes the event by reference: the app dispatches each event to several
    /// observers, and the console is only one of them.
    pub fn handle_event(&mut self, event: &DeviceEvent) {
        match event {
            DeviceEvent::Connected(desc) => {
                self.connected = true;
                self.push(LineKind::Notice, format!("connected to {desc}"));
            }
            DeviceEvent::Disconnected => {
                self.connected = false;
                self.push(LineKind::Notice, "disconnected");
            }
            DeviceEvent::Sent(line) => self.push(LineKind::Sent, format!("> {line}")),

            // Job outcomes belong in the log; per-line progress does not, or it
            // would bury everything else during a long job.
            DeviceEvent::JobProgress(progress) => match progress.state {
                hburn_device::JobState::Completed => {
                    self.push(LineKind::Notice, "job complete");
                }
                hburn_device::JobState::Failed => {
                    let detail = progress.failure.as_ref().map_or_else(
                        || "job failed".to_string(),
                        |f| {
                            format!(
                                "job failed at line {}: {} — {}",
                                f.line_number, f.line, f.message
                            )
                        },
                    );
                    self.push(LineKind::Error, detail);
                }
                hburn_device::JobState::Aborted => {
                    self.push(LineKind::Notice, "job aborted");
                }
                _ => {}
            },

            DeviceEvent::Received { raw, response } => {
                // Status reports arrive 5x a second; echoing them would bury
                // everything else. They drive the readout instead.
                if !matches!(response, Response::Status(_)) {
                    let kind = match response {
                        Response::Error { .. } | Response::Alarm { .. } => LineKind::Error,
                        _ => LineKind::Received,
                    };
                    let text = match response {
                        Response::Error { code, message } => {
                            format!("error:{code} — {message}")
                        }
                        Response::Alarm { code, message } => {
                            format!("ALARM:{code} — {message}")
                        }
                        _ => raw.clone(),
                    };
                    self.push(kind, text);
                }
            }
            // Drives the position readout, not the log.
            DeviceEvent::Status(_) => {}
            DeviceEvent::Error(msg) => self.push(LineKind::Error, msg.clone()),
        }
    }

    /// Draw the panel.
    pub fn ui(&mut self, ui: &mut egui::Ui, device: &DeviceHandle, status: Option<&MachineStatus>) {
        self.connection_bar(ui, device);
        ui.separator();
        self.status_readout(ui, status);
        ui.separator();
        self.jog_controls(ui, device, status);
        ui.separator();
        self.scrollback(ui);
        self.command_entry(ui, device);
    }

    fn connection_bar(&mut self, ui: &mut egui::Ui, device: &DeviceHandle) {
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!self.connected, |ui| {
                egui::ComboBox::from_id_salt("hburn-port")
                    .width(120.0)
                    .selected_text(self.selected_port.as_deref().unwrap_or("no port"))
                    .show_ui(ui, |ui| {
                        for port in &self.ports {
                            ui.selectable_value(&mut self.selected_port, Some(port.clone()), port);
                        }
                    });

                egui::ComboBox::from_id_salt("hburn-baud")
                    .width(80.0)
                    .selected_text(self.baud.to_string())
                    .show_ui(ui, |ui| {
                        for baud in BAUD_RATES {
                            ui.selectable_value(&mut self.baud, baud, baud.to_string());
                        }
                    });

                if ui.button("Refresh").clicked() {
                    self.ports = hburn_device::list_ports();
                    if self.selected_port.is_none() {
                        self.selected_port = self.ports.first().cloned();
                    }
                }
            });

            if self.connected {
                if ui.button("Disconnect").clicked() {
                    device.send(DeviceCommand::Disconnect);
                }
            } else {
                let can_connect = self.selected_port.is_some();
                if ui
                    .add_enabled(can_connect, egui::Button::new("Connect"))
                    .clicked()
                    && let Some(port) = self.selected_port.clone()
                {
                    device.send(DeviceCommand::Connect {
                        port,
                        baud: self.baud,
                    });
                }
                if ui
                    .button("Simulator")
                    .on_hover_text(
                        "Attach an in-process GRBL 1.1 emulator. \
                         Lets you exercise the whole application with no hardware connected.",
                    )
                    .clicked()
                {
                    device.send(DeviceCommand::ConnectMock);
                }
            }
        });
    }

    fn status_readout(&self, ui: &mut egui::Ui, status: Option<&MachineStatus>) {
        let Some(status) = status else {
            ui.weak("no status");
            return;
        };

        ui.horizontal_wrapped(|ui| {
            let (label, color) = match status.state {
                MachineState::Idle => ("IDLE", egui::Color32::from_rgb(120, 200, 120)),
                MachineState::Run => ("RUN", egui::Color32::from_rgb(120, 180, 240)),
                MachineState::Jog => ("JOG", egui::Color32::from_rgb(120, 180, 240)),
                MachineState::Home => ("HOME", egui::Color32::from_rgb(120, 180, 240)),
                MachineState::Hold => ("HOLD", egui::Color32::from_rgb(240, 200, 100)),
                MachineState::Door => ("DOOR", egui::Color32::from_rgb(240, 140, 80)),
                MachineState::Alarm => ("ALARM", egui::Color32::from_rgb(240, 100, 100)),
                MachineState::Check => ("CHECK", egui::Color32::from_rgb(180, 160, 220)),
                MachineState::Sleep => ("SLEEP", egui::Color32::GRAY),
                MachineState::Connecting => ("...", egui::Color32::GRAY),
                MachineState::Disconnected | MachineState::Unknown => ("—", egui::Color32::GRAY),
            };
            ui.colored_label(color, egui::RichText::new(label).strong());

            let p = status.work_position();
            ui.monospace(format!("X {:>9.3}", p.x));
            ui.monospace(format!("Y {:>9.3}", p.y));
            ui.monospace(format!("Z {:>9.3}", p.z));
        });

        if status.state == MachineState::Alarm {
            ui.colored_label(
                egui::Color32::from_rgb(240, 100, 100),
                "Machine is in alarm. Home ($H) or unlock ($X) before continuing.",
            );
        }
    }

    fn jog_controls(
        &mut self,
        ui: &mut egui::Ui,
        device: &DeviceHandle,
        status: Option<&MachineStatus>,
    ) {
        let state = status.map_or(MachineState::Disconnected, |s| s.state);
        // Jogging into an alarm state is refused by the firmware anyway; greying
        // the buttons out says so before the user gets an error:9.
        let can_jog = self.connected && !state.needs_attention();

        ui.horizontal_wrapped(|ui| {
            ui.label("Step");
            for step in JOG_STEPS {
                ui.selectable_value(&mut self.jog_step, step, format!("{step}"));
            }
            ui.label("mm  Feed");
            ui.add(
                egui::DragValue::new(&mut self.jog_feed)
                    .range(1.0..=20_000.0)
                    .speed(50.0)
                    .suffix(" mm/min"),
            );
        });

        ui.add_enabled_ui(can_jog, |ui| {
            // A 3x3 pad: blank, +Y, blank / -X, home, +X / blank, -Y, blank.
            egui::Grid::new("hburn-jog-pad")
                .spacing([4.0, 4.0])
                .show(ui, |ui| {
                    ui.label("");
                    if ui.button("Y+").clicked() {
                        self.jog(device, 0.0, self.jog_step);
                    }
                    ui.label("");
                    ui.end_row();

                    if ui.button("X−").clicked() {
                        self.jog(device, -self.jog_step, 0.0);
                    }
                    if ui.button("⌖").on_hover_text("Home ($H)").clicked() {
                        device.send(DeviceCommand::Send("$H".into()));
                    }
                    if ui.button("X+").clicked() {
                        self.jog(device, self.jog_step, 0.0);
                    }
                    ui.end_row();

                    ui.label("");
                    if ui.button("Y−").clicked() {
                        self.jog(device, 0.0, -self.jog_step);
                    }
                    ui.label("");
                    ui.end_row();
                });

            ui.horizontal_wrapped(|ui| {
                // The other half of "start from user origin": jog the head to
                // the corner of the material, press this, and every job posted
                // in that mode lands there.
                if ui
                    .button("Set origin")
                    .on_hover_text(
                        "Make the current position X0 Y0 (G10 L20 P0). Stored by \
                         the controller, so it survives a reset and applies to \
                         every job set to start from the user origin.",
                    )
                    .clicked()
                {
                    device.send(DeviceCommand::Send("G10 L20 P0 X0 Y0".into()));
                }
                if ui
                    .button("Go to origin")
                    .on_hover_text("Rapid to X0 Y0 with the laser off (G0)")
                    .clicked()
                {
                    device.send(DeviceCommand::Send("G0 X0 Y0".into()));
                }
                if ui
                    .button("Clear offset")
                    .on_hover_text(
                        "Discard the stored origin (G10 L20 P0 back to machine \
                         zero, then G92.1). Coordinates return to being measured \
                         from the homing switches.",
                    )
                    .clicked()
                {
                    device.send(DeviceCommand::Send("G10 L2 P0 X0 Y0".into()));
                    device.send(DeviceCommand::Send("G92.1".into()));
                }
            });
        });

        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(self.connected, |ui| {
                if ui.button("Hold").on_hover_text("Feed hold (!)").clicked() {
                    device.send(DeviceCommand::Realtime(Grbl11.feed_hold_byte()));
                }
                if ui
                    .button("Resume")
                    .on_hover_text("Cycle start (~)")
                    .clicked()
                {
                    device.send(DeviceCommand::Realtime(Grbl11.resume_byte()));
                }
                if ui
                    .button("Cancel jog")
                    .on_hover_text("Jog cancel (0x85)")
                    .clicked()
                {
                    device.send(DeviceCommand::Realtime(Grbl11.jog_cancel_byte()));
                }
                if ui
                    .button(
                        egui::RichText::new("Reset").color(egui::Color32::from_rgb(240, 120, 120)),
                    )
                    .on_hover_text("Soft reset (Ctrl-X). Aborts any running job.")
                    .clicked()
                {
                    device.send(DeviceCommand::Realtime(Grbl11.soft_reset_byte()));
                }
                if state == MachineState::Alarm && ui.button("Unlock ($X)").clicked() {
                    device.send(DeviceCommand::Send("$X".into()));
                }
            });
        });
    }

    fn jog(&self, device: &DeviceHandle, dx: f64, dy: f64) {
        // $J= is a dedicated jog command: it runs outside the modal G-code
        // state, so jogging cannot silently leave the parser in G91 and corrupt
        // the next job.
        let mut cmd = String::from("$J=G91 G21");
        if dx != 0.0 {
            cmd.push_str(&format!(" X{dx}"));
        }
        if dy != 0.0 {
            cmd.push_str(&format!(" Y{dy}"));
        }
        cmd.push_str(&format!(" F{}", self.jog_feed));
        device.send(DeviceCommand::Send(cmd));
    }

    fn scrollback(&mut self, ui: &mut egui::Ui) {
        let take_focus = std::mem::take(&mut self.scroll_to_bottom);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(take_focus)
            .max_height(ui.available_height() - 32.0)
            .show(ui, |ui| {
                for line in &self.lines {
                    let color = match line.kind {
                        LineKind::Sent => egui::Color32::from_rgb(140, 170, 220),
                        LineKind::Received => ui.visuals().text_color(),
                        LineKind::Error => egui::Color32::from_rgb(240, 110, 110),
                        LineKind::Notice => egui::Color32::from_rgb(160, 200, 150),
                    };
                    ui.colored_label(color, egui::RichText::new(&line.text).monospace());
                }
            });
    }

    fn command_entry(&mut self, ui: &mut egui::Ui, device: &DeviceHandle) {
        ui.horizontal(|ui| {
            let response = ui.add_enabled(
                self.connected,
                egui::TextEdit::singleline(&mut self.input)
                    .hint_text("G-code or $ command")
                    .desired_width(f32::INFINITY)
                    .font(egui::TextStyle::Monospace),
            );

            if response.has_focus() {
                self.recall_history(ui, &response);
            }

            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let line = self.input.trim().to_string();
                if !line.is_empty() {
                    device.send(DeviceCommand::Send(line.clone()));
                    self.history.push(line);
                    self.history_cursor = None;
                    self.input.clear();
                }
                response.request_focus();
            }
        });
    }

    /// Up/down arrow recall through previously sent commands.
    fn recall_history(&mut self, ui: &egui::Ui, response: &egui::Response) {
        if self.history.is_empty() {
            return;
        }
        let (up, down) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowDown),
            )
        });

        if up {
            self.history_cursor = Some(match self.history_cursor {
                None => self.history.len() - 1,
                Some(0) => 0,
                Some(i) => i - 1,
            });
        } else if down {
            match self.history_cursor {
                Some(i) if i + 1 < self.history.len() => self.history_cursor = Some(i + 1),
                Some(_) => {
                    self.history_cursor = None;
                    self.input.clear();
                }
                None => {}
            }
        } else {
            return;
        }

        if let Some(i) = self.history_cursor {
            self.input = self.history[i].clone();
        }
        response.request_focus();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollback_is_bounded() {
        let mut console = Console::default();
        for i in 0..MAX_SCROLLBACK * 3 {
            console.push(LineKind::Received, format!("line {i}"));
        }
        assert!(
            console.lines.len() <= MAX_SCROLLBACK,
            "scrollback grew to {}",
            console.lines.len()
        );
        // The most recent line must survive trimming.
        assert!(
            console
                .lines
                .last()
                .expect("non-empty")
                .text
                .contains(&format!("{}", MAX_SCROLLBACK * 3 - 1))
        );
    }

    #[test]
    fn status_reports_do_not_flood_the_scrollback() {
        let mut console = Console::default();
        for _ in 0..100 {
            console.handle_event(&DeviceEvent::Received {
                raw: "<Idle|MPos:0.000,0.000,0.000>".into(),
                response: Grbl11.parse_line("<Idle|MPos:0.000,0.000,0.000>"),
            });
        }
        assert!(console.lines.is_empty(), "status spam reached the console");
    }

    #[test]
    fn errors_are_expanded_with_their_meaning() {
        let mut console = Console::default();
        console.handle_event(&DeviceEvent::Received {
            raw: "error:9".into(),
            response: Grbl11.parse_line("error:9"),
        });
        let line = console.lines.last().expect("a line was pushed");
        assert_eq!(line.kind, LineKind::Error);
        assert!(line.text.contains("error:9"));
        assert!(
            line.text.contains("alarm"),
            "raw code alone is not actionable"
        );
    }

    #[test]
    fn connection_events_toggle_state() {
        let mut console = Console::default();
        assert!(!console.is_connected());
        console.handle_event(&DeviceEvent::Connected("mock".into()));
        assert!(console.is_connected());
        console.handle_event(&DeviceEvent::Disconnected);
        assert!(!console.is_connected());
    }

    #[test]
    fn status_events_drive_the_readout_not_the_log() {
        // The app owns the position readout; the console must not also echo
        // five status reports a second into the scrollback.
        let mut console = Console::default();
        let Response::Status(status) = Grbl11.parse_line("<Run|MPos:1.0,2.0,3.0>") else {
            panic!("expected status");
        };
        console.handle_event(&DeviceEvent::Status(status));
        assert!(console.lines.is_empty());
    }

    #[test]
    fn job_outcomes_are_logged_but_progress_is_not() {
        use hburn_device::{JobFailure, JobProgress, JobState};

        let mut console = Console::default();
        let running = JobProgress {
            state: JobState::Running,
            lines_total: 100,
            lines_acked: 42,
            bytes_in_flight: 60,
            failure: None,
        };
        for _ in 0..50 {
            console.handle_event(&DeviceEvent::JobProgress(Box::new(running.clone())));
        }
        assert!(
            console.lines.is_empty(),
            "per-line progress flooded the log"
        );

        console.handle_event(&DeviceEvent::JobProgress(Box::new(JobProgress {
            state: JobState::Failed,
            failure: Some(JobFailure {
                line_number: 7,
                line: "G1 X9999".into(),
                message: "error:15 — Jog target exceeds machine travel".into(),
            }),
            ..running
        })));

        let last = console.lines.last().expect("failure logged");
        assert_eq!(last.kind, LineKind::Error);
        assert!(last.text.contains("line 7"), "got {:?}", last.text);
        assert!(last.text.contains("G1 X9999"), "got {:?}", last.text);
    }

    #[test]
    fn jog_uses_the_dedicated_jog_command() {
        // $J= keeps jogging out of the modal G-code state. Using "G91 G0" here
        // instead would leave the parser in relative mode and corrupt the next
        // job's coordinates.
        let console = Console::default();
        let handle = DeviceHandle::spawn();
        handle.send(DeviceCommand::ConnectMock);
        console.jog(&handle, 10.0, 0.0);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut sent = Vec::new();
        while std::time::Instant::now() < deadline {
            for event in handle.poll() {
                if let DeviceEvent::Sent(line) = event {
                    sent.push(line);
                }
            }
            if !sent.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let jog = sent.first().expect("a jog command was sent");
        assert!(jog.starts_with("$J="), "got {jog:?}");
        assert!(jog.contains("G91"), "jog must be relative: {jog:?}");
        assert!(jog.contains("X10"), "got {jog:?}");
        assert!(jog.contains("F3000"), "jog needs a feed rate: {jog:?}");
    }
}
