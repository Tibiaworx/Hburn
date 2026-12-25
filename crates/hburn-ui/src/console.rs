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

/// Longest the test beam may stay on without the button being held, in seconds.
///
/// A backstop, not the primary control — the button is press-and-hold, so
/// letting go stops it. This catches the case where the release is never seen:
/// the window loses focus mid-press, the app is dragged to another workspace,
/// or a frame is dropped at exactly the wrong moment. Without it a missed event
/// leaves a stationary beam burning into the bed.
const FIRE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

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
    /// Z jog distance, separate from X/Y.
    ///
    /// Focus is set in fractions of a millimetre while the gantry is moved in
    /// tens, so one shared step would make Z either unusably coarse or the bed
    /// unusably slow to cross.
    jog_step_z: f64,
    /// Z jog feed rate, mm/min.
    jog_feed_z: f64,
    /// Test-beam power, `0.0..=1.0`.
    ///
    /// Not persisted, deliberately. It resets to a barely-visible value every
    /// launch so a session that dialled it up for a focus test cannot arm the
    /// next one at that power without anybody choosing it again.
    fire_power: f64,
    /// When the test beam was turned on, if it is on.
    ///
    /// `Some` is the single source of truth for "the laser is emitting", so the
    /// off command is sent exactly once and the timeout has something to measure.
    firing_since: Option<std::time::Instant>,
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
            jog_step_z: 0.5,
            jog_feed_z: 300.0,
            fire_power: 0.01,
            firing_since: None,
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
                // Forget the beam state rather than trying to turn it off: the
                // transport is already gone, so an M5 would go nowhere. The
                // controller stops emitting when the link drops, and leaving
                // this set would make the button think it was still on.
                self.firing_since = None;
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
            DeviceEvent::JobRefused(why) => {
                self.push(LineKind::Error, format!("job not started: {why}"));
            }
            DeviceEvent::Error(msg) => self.push(LineKind::Error, msg.clone()),
        }
    }

    /// Draw the panel.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        device: &DeviceHandle,
        status: Option<&MachineStatus>,
        has_z_axis: bool,
        job_running: bool,
    ) {
        self.connection_bar(ui, device);
        ui.separator();
        self.status_readout(ui, status);
        ui.separator();
        self.jog_controls(ui, device, status, has_z_axis, job_running);
        ui.separator();
        self.fire_controls(ui, device, status, job_running);
        ui.separator();
        self.scrollback(ui);
        self.command_entry(ui, device, job_running);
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
        has_z_axis: bool,
        job_running: bool,
    ) {
        let state = status.map_or(MachineState::Disconnected, |s| s.state);
        let can_jog = self.connected && accepts_manual_moves(state, job_running);

        if job_running {
            ui.weak("Locked while a job is running. Hold and Reset still work.");
        }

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

            // Shown greyed rather than hidden, matching the Z rows in Cuts &
            // Layers and the rest of the app. Hiding it meant a machine that
            // has a Z axis showed no Z controls and no hint that any existed,
            // so the feature read as missing rather than as switched off.
            ui.add_space(4.0);
            ui.add_enabled_ui(has_z_axis, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Z")
                        .on_disabled_hover_text("Enable Machine ▸ Z axis fitted to jog Z.");
                    if ui
                        .button("Z+")
                        .on_hover_text("Raise the head — usually away from the work")
                        .clicked()
                    {
                        self.jog_z(device, self.jog_step_z);
                    }
                    if ui
                        .button("Z−")
                        .on_hover_text("Lower the head — usually towards the work")
                        .clicked()
                    {
                        self.jog_z(device, -self.jog_step_z);
                    }
                    ui.add(
                        egui::DragValue::new(&mut self.jog_step_z)
                            .range(0.01..=25.0)
                            .speed(0.05)
                            .max_decimals(3)
                            .suffix(" mm"),
                    )
                    .on_hover_text("Z step. Focus is set in fractions of a millimetre.");
                    ui.add(
                        egui::DragValue::new(&mut self.jog_feed_z)
                            .range(1.0..=5000.0)
                            .speed(10.0)
                            .suffix(" mm/min"),
                    )
                    .on_hover_text(
                        "Z feed rate, kept separate from X/Y: a Z screw is geared \
                         far lower than the gantry and will stall at a rate that \
                         crosses the bed comfortably.",
                    );
                    // Separate from Set origin: X/Y zero moves with every piece
                    // of material, focus only when the thickness changes.
                    if ui
                        .button("Set Z zero")
                        .on_hover_text(
                            "Make the current height Z0 (G10 L20 P0). Press it with \
                             the laser in focus on the material: every layer's Z \
                             offset is measured from here. Stored by the \
                             controller; X and Y are left alone.",
                        )
                        .clicked()
                    {
                        device.send(DeviceCommand::Send(SET_Z_ZERO.into()));
                    }
                });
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

    /// The test beam: hold to fire, release to stop.
    ///
    /// For checking that the tube or diode actually emits, and for judging spot
    /// size when setting focus by eye.
    ///
    /// # Why `M3` here when framing uses `M4`
    ///
    /// `M4` scales power with feed rate, and a stationary head has no feed — so
    /// an `M4` test beam produces nothing at all and looks like a dead laser.
    /// A stationary beam has to be `M3` constant power. The property that makes
    /// `M4` right for framing is exactly what makes it useless here.
    fn fire_controls(
        &mut self,
        ui: &mut egui::Ui,
        device: &DeviceHandle,
        status: Option<&MachineStatus>,
        job_running: bool,
    ) {
        let state = status.map_or(MachineState::Disconnected, |s| s.state);
        let can_fire = self.connected && !job_running && state.can_start_job();

        ui.horizontal_wrapped(|ui| {
            // The label must not change with the firing state. egui derives a
            // widget's id from its text, so a button that relabels itself on
            // press takes a *new* id mid-gesture, loses the pointer grab, and
            // stops reporting as held — which for hold-to-fire means the beam
            // latches on with no release ever arriving. State is shown by fill
            // colour and the label beside it, neither of which touch the id.
            let firing = self.firing_since.is_some();
            let button = ui.add_enabled(
                can_fire,
                egui::Button::new(egui::RichText::new("☀  Hold to fire").strong().color(
                    if firing {
                        egui::Color32::WHITE
                    } else {
                        ui.visuals().widgets.inactive.fg_stroke.color
                    },
                ))
                .fill(if firing {
                    egui::Color32::from_rgb(168, 46, 46)
                } else {
                    ui.visuals().widgets.inactive.weak_bg_fill
                }),
            );

            // Held, not toggled. A toggle can be left on by walking away; a
            // button that stops when you let go cannot.
            let held = button.is_pointer_button_down_on();
            let expired = self
                .firing_since
                .is_some_and(|since| since.elapsed() > FIRE_TIMEOUT);

            if held && can_fire && self.firing_since.is_none() {
                self.start_firing(device);
            } else if (!held || !can_fire || expired) && self.firing_since.is_some() {
                self.stop_firing(device);
                if expired {
                    self.push(
                        LineKind::Notice,
                        "test beam stopped: held longer than the safety timeout",
                    );
                }
            }

            let mut percent = self.fire_power * 100.0;
            if ui
                .add(
                    egui::DragValue::new(&mut percent)
                        .range(0.1..=100.0)
                        .speed(0.25)
                        .max_decimals(2)
                        .suffix(" %"),
                )
                .on_hover_text(
                    "Test-beam power. Resets to 1% every launch so a value set \
                     for one check is never inherited by the next session.",
                )
                .changed()
            {
                self.fire_power = percent / 100.0;
                // Take effect on the next press rather than mid-beam: changing
                // power under a held button is not something to do silently.
            }

            if self.firing_since.is_some() {
                ui.colored_label(
                    egui::Color32::from_rgb(240, 140, 100),
                    "beam on — eye protection",
                );
            }
        });

        // Repaint while firing so the timeout is actually evaluated. egui is
        // reactive and would otherwise sit idle with the beam on until some
        // unrelated event happened to wake it.
        if self.firing_since.is_some() {
            ui.ctx().request_repaint();
        }
    }

    fn start_firing(&mut self, device: &DeviceHandle) {
        // S is scaled against the machine's $30 in the post-processor for jobs,
        // but this is a raw command, so it goes out against the same default
        // the Machine menu shows. 1000 is GRBL's stock $30.
        let s = (self.fire_power.clamp(0.0, 1.0) * 1000.0).round();
        device.send(DeviceCommand::Send(format!("M3 S{s}")));
        // G1 with no movement is what actually turns the beam on in laser mode;
        // M3 alone only sets the mode on some firmware builds.
        device.send(DeviceCommand::Send("G1 F1".into()));
        self.firing_since = Some(std::time::Instant::now());
    }

    fn stop_firing(&mut self, device: &DeviceHandle) {
        device.send(DeviceCommand::Send("M5".into()));
        device.send(DeviceCommand::Send("S0".into()));
        self.firing_since = None;
    }

    fn jog(&self, device: &DeviceHandle, dx: f64, dy: f64) {
        self.jog_axes(device, dx, dy, 0.0);
    }

    /// Jog the Z axis, for setting focus by hand.
    ///
    /// Its own feed rate rather than the X/Y one: a Z screw is geared far lower
    /// than the gantry, and a rate that is brisk across the bed will trip the
    /// firmware's limit or stall the motor on Z.
    fn jog_z(&self, device: &DeviceHandle, dz: f64) {
        let mut cmd = format!("$J=G91 G21 Z{dz}");
        cmd.push_str(&format!(" F{}", self.jog_feed_z));
        device.send(DeviceCommand::Send(cmd));
    }

    fn jog_axes(&self, device: &DeviceHandle, dx: f64, dy: f64, dz: f64) {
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
        if dz != 0.0 {
            cmd.push_str(&format!(" Z{dz}"));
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

    fn command_entry(&mut self, ui: &mut egui::Ui, device: &DeviceHandle, job_running: bool) {
        ui.horizontal(|ui| {
            let response = ui.add_enabled(
                self.connected && !job_running,
                egui::TextEdit::singleline(&mut self.input)
                    .hint_text(if job_running {
                        "Locked while a job is running"
                    } else {
                        "G-code or $ command"
                    })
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

/// Makes the current height Z0 in the active work coordinates.
///
/// Names Z alone. `G10 L20` changes only the axes it is given, so this cannot
/// disturb an X/Y origin already set for the material.
const SET_Z_ZERO: &str = "G10 L20 P0 Z0";

/// Whether jogging, homing and setting the origin make sense right now.
///
/// Not in an alarm, where the firmware refuses them anyway and greying the
/// buttons says so before the user gets an error:9. And not while anything else
/// is driving the head: a jog is rejected mid-motion, while moving the origin
/// or sending the head to it is accepted, and wrecks the cut in progress. The
/// machine state is checked as well as the job, because the last moves of a job
/// are still running after its final line has been acknowledged.
fn accepts_manual_moves(state: MachineState, job_running: bool) -> bool {
    !job_running
        && !state.needs_attention()
        && !matches!(
            state,
            MachineState::Run | MachineState::Hold | MachineState::Home
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_moves_are_locked_while_the_head_is_busy() {
        assert!(accepts_manual_moves(MachineState::Idle, false));
        // Queuing another jog behind the current one is normal use.
        assert!(accepts_manual_moves(MachineState::Jog, false));

        // The status poll lags a job's start, so the job alone must lock it.
        assert!(!accepts_manual_moves(MachineState::Idle, true));
        for state in [
            MachineState::Run,
            MachineState::Hold,
            MachineState::Home,
            MachineState::Alarm,
        ] {
            assert!(!accepts_manual_moves(state, false), "{state:?}");
        }
    }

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
