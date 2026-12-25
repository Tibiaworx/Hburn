//! Machine console: connection, raw command entry, jogging and scrollback.

use crate::device_worker::{DeviceCommand, DeviceEvent, DeviceHandle};
use crate::icons::{Icon, IconButton};
use crate::theme::{self, PRIMARY_FILL, Palette, STOP_FILL};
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

/// Side of a key in the jog pad, in points.
const JOG_KEY_PX: f32 = 32.0;

/// Narrowest panel that fits the jog pad, Z and origin controls side by side.
const JOG_ROW_PX: f32 = 400.0;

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
    /// The press now under way has already fired and been cut off.
    ///
    /// Without this, a button still held when the safety timeout stops the beam
    /// would start it again on the very next frame.
    fire_spent: bool,
    connected: bool,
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
            fire_spent: false,
            connected: false,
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

    /// Draw the controls: connection, position, jogging and the test beam.
    pub fn control_ui(
        &mut self,
        ui: &mut egui::Ui,
        device: &DeviceHandle,
        status: Option<&MachineStatus>,
        has_z_axis: bool,
        job_running: bool,
    ) {
        self.connection_bar(ui, device);
        self.status_readout(ui, status);
        theme::section(ui, "Move");
        self.jog_controls(ui, device, status, has_z_axis, job_running);
        theme::section(ui, "Test beam");
        // A fixed id, rather than one derived from what was drawn before it.
        // egui numbers widgets in order, so a line appearing further up this
        // panel while the button is held would give it a new identity, lose the
        // press, and with it the release that turns the beam off.
        ui.scope_builder(
            egui::UiBuilder::new().id(egui::Id::new("hburn-test-beam")),
            |ui| self.fire_controls(ui, device, status, job_running),
        );
    }

    /// Draw the log and the command line.
    ///
    /// Apart from the controls, under the canvas, because this is where every
    /// error in the program is reported. Sharing a panel with the jog pad left
    /// it two lines tall on a small screen.
    pub fn log_ui(&mut self, ui: &mut egui::Ui, device: &DeviceHandle, job_running: bool) {
        self.scrollback(ui);
        self.command_entry(ui, device, job_running);
    }

    fn connection_bar(&mut self, ui: &mut egui::Ui, device: &DeviceHandle) {
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!self.connected, |ui| {
                egui::ComboBox::from_id_salt("hburn-port")
                    .width(112.0)
                    .selected_text(self.selected_port.as_deref().unwrap_or("no port"))
                    .show_ui(ui, |ui| {
                        for port in &self.ports {
                            ui.selectable_value(&mut self.selected_port, Some(port.clone()), port);
                        }
                    });

                egui::ComboBox::from_id_salt("hburn-baud")
                    .width(64.0)
                    .selected_text(self.baud.to_string())
                    .show_ui(ui, |ui| {
                        for baud in BAUD_RATES {
                            ui.selectable_value(&mut self.baud, baud, baud.to_string());
                        }
                    });

                if ui
                    .add(IconButton::square(Icon::Refresh, "Refresh ports", 24.0))
                    .on_hover_text("Look for serial ports again")
                    .clicked()
                {
                    self.ports = hburn_device::list_ports();
                    if self.selected_port.is_none() {
                        self.selected_port = self.ports.first().cloned();
                    }
                }
            });

            if self.connected {
                if ui
                    .add(IconButton::new(Icon::Disconnect, "Disconnect"))
                    .clicked()
                {
                    device.send(DeviceCommand::Disconnect);
                }
            } else {
                let can_connect = self.selected_port.is_some();
                if ui
                    .add_enabled(can_connect, {
                        let button = IconButton::new(Icon::Connect, "Connect");
                        if can_connect {
                            button.filled(PRIMARY_FILL)
                        } else {
                            button
                        }
                    })
                    .clicked()
                    && let Some(port) = self.selected_port.clone()
                {
                    device.send(DeviceCommand::Connect {
                        port,
                        baud: self.baud,
                    });
                }
                if ui
                    .add(IconButton::new(Icon::Simulator, "Simulator"))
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

    /// State and position, set like the readout on a machine tool.
    ///
    /// Drawn whether or not anything is attached, with dashes when it is not:
    /// a panel that grows a line on connecting moves every control below it.
    fn status_readout(&self, ui: &mut egui::Ui, status: Option<&MachineStatus>) {
        let palette = Palette::of(ui);
        let state = status.map_or(MachineState::Disconnected, |s| s.state);

        egui::Frame::new()
            .fill(palette.well)
            .corner_radius(6)
            .inner_margin(egui::Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    let (label, color) = theme::machine_state(state, palette);
                    theme::chip(ui, label, color);

                    let position = status.map(MachineStatus::work_position);
                    for (axis, value) in [
                        ("X", position.map(|p| p.x)),
                        ("Y", position.map(|p| p.y)),
                        ("Z", position.map(|p| p.z)),
                    ] {
                        ui.add_space(4.0);
                        ui.weak(axis);
                        let text = value.map_or_else(|| "    —   ".into(), |v| format!("{v:>8.3}"));
                        ui.label(egui::RichText::new(text).monospace().size(14.5).strong());
                    }
                });
            });

        if state == MachineState::Alarm {
            theme::notice(
                ui,
                palette.danger,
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
            ui.weak("mm");
            ui.add_space(6.0);
            ui.label("Feed");
            ui.add(
                egui::DragValue::new(&mut self.jog_feed)
                    .range(1.0..=20_000.0)
                    .speed(50.0)
                    .suffix(" mm/min"),
            );
        });

        ui.add_enabled_ui(can_jog, |ui| {
            // Side by side while there is room, so the log keeps the height;
            // stacked when the panel has been dragged narrow.
            if ui.available_width() >= JOG_ROW_PX {
                ui.horizontal_top(|ui| {
                    self.jog_pad(ui, device);
                    ui.add_space(8.0);
                    ui.vertical(|ui| self.z_controls(ui, device, has_z_axis));
                    ui.add_space(8.0);
                    ui.vertical(|ui| Self::origin_controls(ui, device));
                });
            } else {
                self.jog_pad(ui, device);
                self.z_controls(ui, device, has_z_axis);
                ui.horizontal_wrapped(|ui| Self::origin_controls(ui, device));
            }
        });

        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(self.connected, |ui| {
                if ui
                    .add(IconButton::new(Icon::Pause, "Hold"))
                    .on_hover_text("Feed hold (!)")
                    .clicked()
                {
                    device.send(DeviceCommand::Realtime(Grbl11.feed_hold_byte()));
                }
                if ui
                    .add(IconButton::new(Icon::Play, "Resume"))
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
                    .add(IconButton::new(Icon::Power, "Reset").ink(Palette::of(ui).danger))
                    .on_hover_text("Soft reset (Ctrl-X). Aborts any running job.")
                    .clicked()
                {
                    device.send(DeviceCommand::Realtime(Grbl11.soft_reset_byte()));
                }
                if state == MachineState::Alarm
                    && ui
                        .add(IconButton::new(Icon::Unlock, "Unlock ($X)"))
                        .clicked()
                {
                    device.send(DeviceCommand::Send("$X".into()));
                }
            });
        });
    }

    /// A 3x3 pad: blank, +Y, blank / -X, home, +X / blank, -Y, blank.
    fn jog_pad(&self, ui: &mut egui::Ui, device: &DeviceHandle) {
        let step = self.jog_step;
        let key = |ui: &mut egui::Ui, icon, name: &str| {
            ui.add(IconButton::square(icon, name, JOG_KEY_PX))
                .on_hover_text(name)
                .clicked()
        };

        egui::Grid::new("hburn-jog-pad")
            .spacing([4.0, 4.0])
            .min_col_width(JOG_KEY_PX)
            .show(ui, |ui| {
                ui.label("");
                if key(ui, Icon::Up, &format!("Y+ {step} mm")) {
                    self.jog(device, 0.0, step);
                }
                ui.label("");
                ui.end_row();

                if key(ui, Icon::Left, &format!("X− {step} mm")) {
                    self.jog(device, -step, 0.0);
                }
                if key(ui, Icon::Home, "Home ($H)") {
                    device.send(DeviceCommand::Send("$H".into()));
                }
                if key(ui, Icon::Right, &format!("X+ {step} mm")) {
                    self.jog(device, step, 0.0);
                }
                ui.end_row();

                ui.label("");
                if key(ui, Icon::Down, &format!("Y− {step} mm")) {
                    self.jog(device, 0.0, -step);
                }
                ui.label("");
                ui.end_row();
            });
    }

    /// Raise, lower and zero the head.
    ///
    /// Shown greyed rather than hidden, matching the Z rows in Cuts & Layers
    /// and the rest of the app. Hiding it meant a machine that has a Z axis
    /// showed no Z controls and no hint that any existed, so the feature read
    /// as missing rather than as switched off.
    fn z_controls(&mut self, ui: &mut egui::Ui, device: &DeviceHandle, has_z_axis: bool) {
        const OFF: &str = "Enable Machine > Z axis fitted to use the Z controls.";

        ui.add_enabled_ui(has_z_axis, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                if ui
                    .add(IconButton::square(Icon::ZUp, "Z up", JOG_KEY_PX))
                    .on_hover_text("Z+ — raise the head, usually away from the work")
                    .on_disabled_hover_text(OFF)
                    .clicked()
                {
                    self.jog_z(device, self.jog_step_z);
                }
                ui.add(
                    egui::DragValue::new(&mut self.jog_step_z)
                        .range(0.01..=25.0)
                        .speed(0.05)
                        .max_decimals(3)
                        .suffix(" mm"),
                )
                .on_hover_text("Z step. Focus is set in fractions of a millimetre.");
            });
            ui.horizontal(|ui| {
                if ui
                    .add(IconButton::square(Icon::ZDown, "Z down", JOG_KEY_PX))
                    .on_hover_text("Z− — lower the head, usually towards the work")
                    .on_disabled_hover_text(OFF)
                    .clicked()
                {
                    self.jog_z(device, -self.jog_step_z);
                }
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
            });
            // Separate from Set origin: X/Y zero moves with every piece
            // of material, focus only when the thickness changes.
            if ui
                .add(
                    IconButton::new(Icon::SetFocus, "Set Z zero")
                        .min_size(egui::vec2(0.0, JOG_KEY_PX)),
                )
                .on_hover_text(
                    "Make the current height Z0 (G10 L20 P0). Press it with \
                     the laser in focus on the material: every layer's Z \
                     offset is measured from here. Stored by the \
                     controller; X and Y are left alone.",
                )
                .on_disabled_hover_text(OFF)
                .clicked()
            {
                device.send(DeviceCommand::Send(SET_Z_ZERO.into()));
            }
        });
    }

    /// Choose where X0 Y0 is.
    fn origin_controls(ui: &mut egui::Ui, device: &DeviceHandle) {
        ui.spacing_mut().item_spacing.y = 4.0;
        let size = egui::vec2(122.0, JOG_KEY_PX);

        // The other half of "start from user origin": jog the head to
        // the corner of the material, press this, and every job posted
        // in that mode lands there.
        if ui
            .add(IconButton::new(Icon::SetOrigin, "Set origin").min_size(size))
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
            .add(IconButton::new(Icon::GoToOrigin, "Go to origin").min_size(size))
            .on_hover_text("Rapid to X0 Y0 with the laser off (G0)")
            .clicked()
        {
            device.send(DeviceCommand::Send("G0 X0 Y0".into()));
        }
        if ui
            .add(IconButton::new(Icon::ClearOrigin, "Clear offset").min_size(size))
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
            // The label stays the same whatever the firing state, and so does
            // everything before it in the row: a button whose identity changes
            // under the pointer stops reporting as held, and for hold-to-fire
            // that means the beam latches on with no release ever arriving.
            // State is shown by fill and by the words after it.
            let firing = self.firing_since.is_some();
            let button = IconButton::new(Icon::Beam, "Hold to fire")
                .min_size(egui::vec2(130.0, JOG_KEY_PX))
                .holdable();
            let button = ui.add_enabled(
                can_fire,
                if firing {
                    button.filled(STOP_FILL)
                } else {
                    button
                },
            );

            // Held, not toggled. A toggle can be left on by walking away; a
            // button that stops when you let go cannot. Sliding off the button
            // counts as letting go.
            let down = button.is_pointer_button_down_on();
            let held = down && button.contains_pointer();
            let expired = self
                .firing_since
                .is_some_and(|since| since.elapsed() > FIRE_TIMEOUT);

            if self.firing_since.is_some() {
                if !held || !can_fire || expired {
                    self.stop_firing(device);
                    self.fire_spent = true;
                    if expired {
                        self.push(
                            LineKind::Notice,
                            "test beam stopped: held longer than the safety timeout",
                        );
                    }
                }
            } else if held && can_fire && !self.fire_spent {
                self.start_firing(device);
            }
            // One press, one burst: only letting go arms it again.
            if !down {
                self.fire_spent = false;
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
                ui.colored_label(Palette::of(ui).danger, "beam on — eye protection");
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

    fn scrollback(&self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            // Follows new lines only while already at the end, so scrolling back
            // through history is not undone by the next one to arrive.
            .stick_to_bottom(true)
            .max_height((ui.available_height() - 32.0).max(20.0))
            .show(ui, |ui| {
                let palette = Palette::of(ui);
                ui.spacing_mut().item_spacing.y = 2.0;
                for line in &self.lines {
                    let color = match line.kind {
                        LineKind::Sent => palette.busy,
                        LineKind::Received => ui.visuals().text_color(),
                        LineKind::Error => palette.danger,
                        LineKind::Notice => palette.ok,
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

    /// Drives the test-beam row in a window of its own, with a fake pointer.
    struct BeamRig {
        ctx: egui::Context,
        console: Console,
        device: DeviceHandle,
        time: f64,
    }

    impl BeamRig {
        const ON: egui::Pos2 = egui::pos2(40.0, 24.0);
        const OFF: egui::Pos2 = egui::pos2(40.0, 200.0);

        fn new() -> Self {
            let console = Console {
                connected: true,
                ..Console::default()
            };
            let mut rig = Self {
                ctx: egui::Context::default(),
                console,
                device: DeviceHandle::spawn(),
                time: 0.0,
            };
            // Widgets are hit-tested against the previous frame.
            rig.frame(vec![]);
            rig.frame(vec![egui::Event::PointerMoved(Self::ON)]);
            rig
        }

        /// One frame, 50 ms after the last. Returns whether the beam is on.
        fn frame(&mut self, events: Vec<egui::Event>) -> bool {
            self.time += 0.05;
            let status = MachineStatus {
                state: MachineState::Idle,
                ..Default::default()
            };
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (console, device) = (&mut self.console, &self.device);
            let _ = self.ctx.run_ui(input, |ui| {
                console.fire_controls(ui, device, Some(&status), false);
            });
            self.console.firing_since.is_some()
        }

        fn button(&mut self, pressed: bool) -> bool {
            self.frame(vec![egui::Event::PointerButton {
                pos: Self::ON,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }])
        }

        fn hold(&mut self, frames: u32) -> bool {
            (0..frames).all(|_| self.frame(vec![]))
        }
    }

    #[test]
    fn the_test_beam_stays_on_for_as_long_as_it_is_held() {
        // egui gives up on a press as a click after 0.8 s, and the beam went
        // off with it — too short to set focus by.
        let mut rig = BeamRig::new();
        rig.button(true);
        assert!(rig.hold(60), "beam dropped out during a three-second hold");

        // A hand resting on a mouse is not perfectly still.
        rig.frame(vec![egui::Event::PointerMoved(
            BeamRig::ON + egui::vec2(9.0, 0.0),
        )]);
        assert!(rig.hold(5), "beam dropped out when the pointer drifted");

        assert!(!rig.button(false), "beam stayed on after release");
        assert!(!rig.hold(1));
    }

    #[test]
    fn sliding_off_the_button_stops_the_test_beam() {
        let mut rig = BeamRig::new();
        rig.button(true);
        assert!(rig.hold(2));

        rig.frame(vec![egui::Event::PointerMoved(BeamRig::OFF)]);
        assert!(!rig.frame(vec![]), "beam on with the pointer elsewhere");
        // Coming back without letting go must not relight it.
        rig.frame(vec![egui::Event::PointerMoved(BeamRig::ON)]);
        assert!(!rig.frame(vec![]) && !rig.frame(vec![]));
    }

    #[test]
    fn the_safety_timeout_is_not_undone_by_still_holding() {
        let mut rig = BeamRig::new();
        rig.button(true);
        assert!(rig.hold(2));

        rig.console.firing_since =
            std::time::Instant::now().checked_sub(FIRE_TIMEOUT + std::time::Duration::from_secs(1));
        assert!(
            rig.console.firing_since.is_some(),
            "clock too young to test"
        );
        assert!(!rig.frame(vec![]), "timeout did not stop the beam");
        for _ in 0..10 {
            assert!(!rig.frame(vec![]), "beam relit while still held");
        }

        // A fresh press works as usual.
        rig.button(false);
        rig.button(true);
        assert!(rig.hold(2));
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
