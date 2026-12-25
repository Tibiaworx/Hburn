//! The Job panel: generate a toolpath, preview it, send it.

use crate::device_worker::{DeviceCommand, DeviceHandle};
use crate::icons::{Icon, IconButton};
use crate::theme::{self, HOLD_FILL, PRIMARY_FILL, Palette, RUN_FILL, STOP_FILL};
use hburn_device::{JobProgress, JobState, MachineState, MachineStatus};
use hburn_doc::Document;
use hburn_post::{DeviceProfile, GrblPost, PostProcessor, StartFrom};
use hburn_toolpath::{GenerateOptions, Toolpath, generate};

/// Size of a transport button, in points.
///
/// Deliberately larger than a default button. Stop in particular has to be
/// findable without aiming.
const TRANSPORT_SIZE: egui::Vec2 = egui::vec2(100.0, 38.0);

/// A large, colour-coded machine control.
///
/// Disabled buttons keep their shape but lose the colour, so the row does not
/// reflow as the machine changes state — a Stop button that moves because Pause
/// became available is a Stop button you miss.
fn transport_button(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    fill: egui::Color32,
    enabled: bool,
) -> egui::Response {
    let button = IconButton::new(icon, label).min_size(TRANSPORT_SIZE);
    ui.add_enabled(enabled, if enabled { button.filled(fill) } else { button })
}

/// What Stop does, wherever it appears.
pub const STOP_HINT: &str = "Abort and soft-reset the controller. Safe to press \
                             at any time the machine is connected.";

/// Size of the 3x3 job-origin selector, in points.
const ORIGIN_SELECTOR_PX: f32 = 62.0;

/// A 3x3 anchor picker drawn as the job's bounding box.
///
/// Nine labelled buttons would take the same space and say less. Drawn as a
/// rectangle with a dot at each anchor, it shows the thing being chosen: which
/// part of the artwork sits on the machine's zero.
fn origin_selector(ui: &mut egui::Ui, origin: &mut hburn_post::JobOrigin) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ORIGIN_SELECTOR_PX, ORIGIN_SELECTOR_PX),
        egui::Sense::click(),
    );
    let mut changed = false;

    // Where each cell's dot sits, inset so the outline is not drawn over.
    let inner = rect.shrink(10.0);
    let position = |column: usize, row: usize| {
        #[allow(clippy::cast_precision_loss)]
        egui::pos2(
            inner.left() + inner.width() * (column as f32) / 2.0,
            inner.top() + inner.height() * (row as f32) / 2.0,
        )
    };

    if response.clicked()
        && let Some(pointer) = response.interact_pointer_pos()
    {
        // Nearest anchor rather than a strict cell hit-test: the dots are small,
        // and every point in the widget has an unambiguous closest one.
        let nearest = hburn_post::JobOrigin::all().into_iter().min_by(|a, b| {
            let d = |o: &hburn_post::JobOrigin| {
                let (c, r) = o.cell();
                position(c, r).distance_sq(pointer)
            };
            d(a).total_cmp(&d(b))
        });
        if let Some(nearest) = nearest
            && nearest != *origin
        {
            *origin = nearest;
            changed = true;
        }
    }

    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact(&response);
        let painter = ui.painter();
        painter.rect_filled(rect, visuals.corner_radius, visuals.weak_bg_fill);
        // The artwork's extent, so the dots read as points on a job rather than
        // as an abstract nine-square grid.
        painter.rect_stroke(
            inner.expand(4.0),
            0.0,
            egui::Stroke::new(1.0, visuals.fg_stroke.color.gamma_multiply(0.5)),
            egui::StrokeKind::Middle,
        );

        for candidate in hburn_post::JobOrigin::all() {
            let (column, row) = candidate.cell();
            let at = position(column, row);
            if candidate == *origin {
                painter.circle_filled(at, 5.0, Palette::of(ui).busy);
            } else {
                painter.circle_stroke(
                    at,
                    3.0,
                    egui::Stroke::new(1.0, visuals.fg_stroke.color.gamma_multiply(0.6)),
                );
            }
        }
    }

    response.on_hover_text(format!(
        "Which part of the job sits on the machine's zero.\nCurrently: {}",
        origin.label()
    ));
    changed
}

/// Owns the generated job and the controls around it.
pub struct JobPanel {
    pub profile: DeviceProfile,
    pub options: GenerateOptions,
    /// The most recently generated toolpath, if it is still valid.
    pub toolpath: Option<Toolpath>,
    /// Posted G-code for the current toolpath.
    gcode: Option<String>,
    /// Why the last generation failed.
    error: Option<String>,
    /// Live progress from the device thread.
    pub progress: Option<JobProgress>,
    /// Draw the toolpath instead of the document.
    pub show_preview: bool,
    pub show_travels: bool,
    /// Preview scrubber position, `0.0..=1.0`.
    pub scrub: f32,
    /// How the outline-tracing frame runs.
    pub frame: hburn_post::FrameOptions,
    /// Whether the frame fires the laser.
    ///
    /// Held apart from `frame.power` so unticking it does not lose the power
    /// the user dialled in, and — more to the point — so the checkbox reads as
    /// a deliberate arming step rather than a value that happens to be nonzero.
    pub frame_fires: bool,
}

impl Default for JobPanel {
    fn default() -> Self {
        Self {
            profile: DeviceProfile::grbl_default(),
            options: GenerateOptions::default(),
            toolpath: None,
            gcode: None,
            error: None,
            progress: None,
            show_preview: false,
            show_travels: true,
            scrub: 1.0,
            frame: hburn_post::FrameOptions::default(),
            frame_fires: false,
        }
    }
}

impl JobPanel {
    /// Discard the generated job.
    ///
    /// Called whenever the document or its cut settings change. A stale
    /// toolpath is worse than none: the preview would show geometry that no
    /// longer matches what would actually be cut.
    pub fn invalidate(&mut self) {
        self.toolpath = None;
        self.gcode = None;
        self.error = None;
    }

    /// Show why the machine would not start the job.
    pub fn refused(&mut self, why: &str) {
        self.error = Some(format!("Not started: {why}"));
    }

    /// Whether a job is currently streaming.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.progress.as_ref().is_some_and(|p| p.state.is_active())
    }

    /// Where the job's anchor sits, for the canvas marker.
    ///
    /// `None` in absolute mode, where there is no anchor, and before Generate:
    /// the offset is taken from the *toolpath's* extents, which include travels
    /// and overscan and so are not quite the artwork's. Showing a marker from
    /// the document bounds would be off by the overscan and impossible to
    /// explain when the job landed somewhere else.
    #[must_use]
    pub fn origin_marker(&self) -> Option<hburn_geom::Point> {
        if !self.profile.start_from.is_relative() {
            return None;
        }
        let bounds = self.toolpath.as_ref()?.bounds()?;
        Some(self.profile.job_origin.point(bounds))
    }

    /// How many ops of the preview to draw, honouring the scrubber.
    #[must_use]
    pub fn preview_limit(&self) -> Option<usize> {
        let toolpath = self.toolpath.as_ref()?;
        if self.scrub >= 1.0 {
            return None;
        }
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        Some((toolpath.ops.len() as f32 * self.scrub.clamp(0.0, 1.0)) as usize)
    }

    /// Re-post the existing toolpath.
    ///
    /// The IR is always in bed coordinates, so changing where the job starts —
    /// or any other machine setting — changes only the G-code. No need to
    /// re-run generation, which for a raster engrave is seconds of work.
    pub fn repost(&mut self) {
        if let Some(toolpath) = &self.toolpath {
            self.gcode = Some(GrblPost.post(toolpath, &self.profile));
        }
    }

    /// Where the job starts, and which part of it lands there.
    fn origin_controls(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;

        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label("Start from");
                    egui::ComboBox::from_id_salt("hburn-start-from")
                        .selected_text(self.profile.start_from.label())
                        .show_ui(ui, |ui| {
                            for mode in StartFrom::all() {
                                if ui
                                    .selectable_label(self.profile.start_from == mode, mode.label())
                                    .on_hover_text(mode.hint())
                                    .clicked()
                                {
                                    self.profile.start_from = mode;
                                    changed = true;
                                }
                            }
                        });
                });

                ui.add_space(4.0);
                if self.profile.start_from.is_relative() {
                    ui.weak(self.profile.job_origin.label());
                } else {
                    // The anchor has no meaning in absolute mode, and saying so
                    // beats leaving a live-looking control that does nothing.
                    ui.weak("Anchor unused.\nNeeds a homed machine.");
                }
            });

            ui.add_space(8.0);
            ui.add_enabled_ui(self.profile.start_from.is_relative(), |ui| {
                changed |= origin_selector(ui, &mut self.profile.job_origin);
            });
        });

        if changed {
            self.repost();
        }
        changed
    }

    /// Make a toolpath built elsewhere the current job.
    ///
    /// For jobs that do not come from the document — a material test card.
    /// Posting here, the same way `regenerate` does, is what lets Preview,
    /// Frame, Save G-code and Run all work on it unchanged.
    pub fn load_toolpath(&mut self, toolpath: Toolpath) {
        self.error = None;
        self.gcode = Some(GrblPost.post(&toolpath, &self.profile));
        self.toolpath = Some(toolpath);
        self.show_preview = true;
        self.scrub = 1.0;
    }

    fn regenerate(&mut self, doc: &Document) {
        self.error = None;
        match generate(doc, &self.options) {
            Ok(toolpath) => {
                self.gcode = Some(GrblPost.post(&toolpath, &self.profile));
                self.toolpath = Some(toolpath);
                self.show_preview = true;
            }
            Err(e) => {
                self.toolpath = None;
                self.gcode = None;
                self.error = Some(e.to_string());
            }
        }
    }

    /// Draw the panel. Returns true if the preview needs redrawing.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        doc: &Document,
        device: &DeviceHandle,
        status: Option<&MachineStatus>,
        connected: bool,
    ) -> bool {
        // Pinned, so that Run and Stop are on screen and in the same place
        // however much is above them.
        egui::Panel::bottom("hburn-job-transport")
            .resizable(false)
            .frame(egui::Frame::new())
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.separator();
                self.controls(ui, device, status, connected);
                self.progress_bar(ui);
            });

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.setup(ui, doc, device, status, connected))
            .inner
    }

    /// Everything that comes before pressing Run.
    fn setup(
        &mut self,
        ui: &mut egui::Ui,
        doc: &Document,
        device: &DeviceHandle,
        status: Option<&MachineStatus>,
        connected: bool,
    ) -> bool {
        let mut dirty = false;

        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!doc.is_empty(), {
                    // The expected next step until there is a job, and an
                    // ordinary button after that — by then it is Run.
                    let button = IconButton::new(Icon::Generate, "Generate");
                    if self.toolpath.is_none() && !doc.is_empty() {
                        button.filled(PRIMARY_FILL)
                    } else {
                        button
                    }
                })
                .on_hover_text("Build the toolpath and post it to G-code")
                .clicked()
            {
                self.regenerate(doc);
                dirty = true;
            }

            let has_job = self.toolpath.is_some();
            dirty |= ui
                .add_enabled(
                    has_job,
                    egui::Checkbox::new(&mut self.show_preview, "Preview"),
                )
                .changed();
            dirty |= ui
                .add_enabled(
                    has_job && self.show_preview,
                    egui::Checkbox::new(&mut self.show_travels, "Travels"),
                )
                .changed();

            self.save_gcode(ui);
        });

        if let Some(error) = &self.error {
            theme::notice(ui, Palette::of(ui).danger, error);
        }

        if doc.exceeds_bed() {
            // Geometry past the limits either trips a soft-limit alarm mid-cut
            // or grinds the gantry into a hard stop. Worth interrupting for.
            theme::notice(
                ui,
                Palette::of(ui).caution,
                "Artwork extends beyond the bed.",
            );
        }

        if let Some(toolpath) = &self.toolpath {
            self.summary(ui, toolpath);

            ui.add_enabled_ui(self.show_preview, |ui| {
                let response = ui.add(
                    egui::Slider::new(&mut self.scrub, 0.0..=1.0)
                        .show_value(false)
                        .text("Scrub"),
                );
                dirty |= response.changed();
            });
        }

        theme::section(ui, "Position");
        dirty |= self.origin_controls(ui);

        theme::section(ui, "Frame");
        self.frame_controls(ui, device, status, connected);

        dirty
    }

    /// Trace the job's outline so material can be lined up under it.
    fn frame_controls(
        &mut self,
        ui: &mut egui::Ui,
        device: &DeviceHandle,
        status: Option<&MachineStatus>,
        connected: bool,
    ) {
        let machine = status.map_or(MachineState::Disconnected, |s| s.state);
        let ready =
            connected && self.toolpath.is_some() && !self.is_running() && machine.can_start_job();

        ui.horizontal_wrapped(|ui| {
            let button = ui
                .add_enabled(ready, IconButton::new(Icon::Frame, "Frame"))
                .on_disabled_hover_text(if !connected {
                    "Not connected"
                } else if self.toolpath.is_none() {
                    "Generate a toolpath first"
                } else if self.is_running() {
                    "A job is running"
                } else {
                    "Machine is not idle"
                })
                .on_hover_text(
                    "Trace the outline of the job so the material can be lined \
                     up. Runs as a travel move with the laser off unless Fire \
                     is ticked.",
                );

            ui.selectable_value(
                &mut self.frame.shape,
                hburn_post::FrameShape::BoundingBox,
                "Box",
            )
            .on_hover_text("The rectangle enclosing the job. Best for squaring up stock.");
            ui.selectable_value(&mut self.frame.shape, hburn_post::FrameShape::Hull, "Hull")
                .on_hover_text(
                    "The tightest outline around the artwork. Wastes less on an \
                     offcut than the bounding box.",
                );

            ui.add(
                egui::DragValue::new(&mut self.frame.repeats)
                    .range(1..=20)
                    .prefix("×"),
            )
            .on_hover_text("Times round the outline.");

            if button.clicked() {
                self.send_frame(device, status);
            }

            ui.add_space(6.0);
            // Arming is deliberate and not remembered anywhere: this resets to
            // off every time the app starts, so firing is never inherited from
            // a session the operator has forgotten about.
            ui.checkbox(&mut self.frame_fires, "Fire").on_hover_text(
                "Fire while framing. For diodes with no pointer, so the outline is visible. Wear \
                     eye protection: the beam is on while you are leaning over \
                     the machine positioning material.",
            );

            if self.frame_fires {
                let mut percent = self.frame.power.unwrap_or(0.005) * 100.0;
                let ceiling = hburn_post::MAX_FRAME_POWER * 100.0;
                ui.add(
                    egui::DragValue::new(&mut percent)
                        .range(0.1..=ceiling)
                        .speed(0.05)
                        .max_decimals(2)
                        .suffix(" %"),
                )
                .on_hover_text(format!(
                    "Framing power, capped at {ceiling}%. The cap is not \
                     adjustable — a frame is a positioning aid, not a cut."
                ));
                self.frame.power = Some(percent / 100.0);
            } else {
                self.frame.power = None;
            }
        });
    }

    /// Build and send the frame program.
    fn send_frame(&mut self, device: &DeviceHandle, status: Option<&MachineStatus>) {
        let Some(toolpath) = &self.toolpath else {
            return;
        };

        let mut options = self.frame.clone();
        // Come back to where the head was, so framing does not become the job's
        // new starting point on a machine running from its current position.
        // Taken from the last status report because there is no portable G-code
        // for "go back where you were".
        options.return_to =
            status.map(|s| hburn_geom::Point::new(s.work_position().x, s.work_position().y));

        match hburn_post::frame_program(toolpath, &options, &self.profile) {
            Ok(program) => {
                self.error = None;
                device.send(DeviceCommand::RunJob(program));
            }
            Err(e) => self.error = Some(format!("cannot frame: {e}")),
        }
    }

    fn summary(&self, ui: &mut egui::Ui, toolpath: &Toolpath) {
        let seconds = toolpath.estimated_seconds(self.profile.rapid_rate);
        let minutes = (seconds / 60.0).floor();
        let remainder = seconds - minutes * 60.0;

        egui::Grid::new("hburn-job-summary")
            .num_columns(4)
            .spacing([10.0, 3.0])
            .show(ui, |ui| {
                ui.weak("Cut");
                ui.monospace(format!("{:.1} mm", toolpath.cut_distance()));
                ui.weak("Travel");
                ui.monospace(format!("{:.1} mm", toolpath.rapid_distance()));
                ui.end_row();
                ui.weak("Estimate");
                ui.monospace(format!("{minutes:.0}m {remainder:04.1}s"))
                    .on_hover_text(
                        "Ignores acceleration, so short-segment work will take longer \
                         than this. A proper model arrives with the optimizer.",
                    );
                if let Some(gcode) = &self.gcode {
                    ui.weak("G-code");
                    ui.monospace(format!("{} lines", gcode.lines().count()));
                }
                ui.end_row();
            });
    }

    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        device: &DeviceHandle,
        status: Option<&MachineStatus>,
        connected: bool,
    ) {
        let machine = status.map_or(MachineState::Disconnected, |s| s.state);
        let running = self.is_running();
        let ready = connected && self.gcode.is_some() && !running && machine.can_start_job();

        let paused = self
            .progress
            .as_ref()
            .is_some_and(|p| p.state == JobState::Paused);

        ui.horizontal_wrapped(|ui| {
            let start = transport_button(ui, Icon::Play, "Run", RUN_FILL, ready);
            let start = if !connected {
                start.on_hover_text("Not connected")
            } else if self.gcode.is_none() {
                start.on_hover_text("Generate a toolpath first")
            } else if running {
                start.on_hover_text("A job is already running")
            } else if machine.can_start_job() {
                start.on_hover_text("Send the job to the machine")
            } else {
                start.on_hover_text(format!("Machine is {machine:?}, not idle"))
            };
            if start.clicked()
                && let Some(gcode) = self.gcode.clone()
            {
                self.progress = None;
                self.error = None;
                device.send(DeviceCommand::RunJob(gcode));
            }

            // One button, two labels: pause and resume are the same control, and
            // two separate buttons would leave a dead one on screen at all times.
            let (icon, label, hint) = if paused {
                (Icon::Play, "Resume", "Carry on from where the job stopped")
            } else {
                (Icon::Pause, "Pause", "Finish the current move, then hold")
            };
            if transport_button(ui, icon, label, HOLD_FILL, running)
                .on_hover_text(hint)
                .clicked()
            {
                if paused {
                    device.send(DeviceCommand::ResumeJob);
                } else {
                    device.send(DeviceCommand::PauseJob);
                }
            }

            // Enabled whenever there is a machine listening, not merely when
            // this app believes a job is running. If the head is moving and the
            // app has lost track of why, that is exactly when stop matters most.
            if transport_button(ui, Icon::Stop, "Stop", STOP_FILL, connected)
                .on_hover_text(STOP_HINT)
                .clicked()
            {
                device.send(DeviceCommand::AbortJob);
            }
        });
    }

    /// Write the program out for something else to send.
    ///
    /// Kept well away from the transport controls: a file dialog sitting next
    /// to Stop is a misclick waiting to happen.
    fn save_gcode(&mut self, ui: &mut egui::Ui) {
        if ui
            .add_enabled(self.gcode.is_some(), IconButton::new(Icon::Export, "Save G-code…"))
            .clicked()
            && let Some(gcode) = &self.gcode
            // Checked before rfd is reached: without a portal or zenity, asking
            // it for a dialog ends the process rather than returning an error.
            && match crate::file_dialog::precheck() {
                Ok(()) => true,
                Err(problem) => {
                    self.error = Some(problem);
                    false
                }
            }
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("G-code", &["nc", "gcode", "txt"])
                .set_file_name("hburn.nc")
                .save_file()
            && let Err(e) = std::fs::write(&path, gcode)
        {
            log::error!("could not write {}: {e}", path.display());
        }
    }

    fn progress_bar(&self, ui: &mut egui::Ui) {
        let Some(progress) = &self.progress else {
            return;
        };

        #[allow(clippy::cast_possible_truncation)]
        let fraction = progress.fraction() as f32;
        let label = match progress.state {
            JobState::Running => format!("{}/{} lines", progress.lines_acked, progress.lines_total),
            JobState::Paused => "paused".to_string(),
            JobState::Completed => "complete".to_string(),
            JobState::Failed => "failed".to_string(),
            JobState::Aborted => "aborted".to_string(),
            JobState::Idle => "idle".to_string(),
        };

        ui.add(egui::ProgressBar::new(fraction).text(label));

        if let Some(failure) = &progress.failure {
            ui.colored_label(
                Palette::of(ui).danger,
                format!(
                    "Line {}: {}\n{}",
                    failure.line_number, failure.line, failure.message
                ),
            );
        }
    }
}
