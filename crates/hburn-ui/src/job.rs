//! The Job panel: generate a toolpath, preview it, send it.

use crate::device_worker::{DeviceCommand, DeviceHandle};
use hburn_device::{JobProgress, JobState, MachineState, MachineStatus};
use hburn_doc::Document;
use hburn_post::{DeviceProfile, GrblPost, PostProcessor};
use hburn_toolpath::{GenerateOptions, Toolpath, generate};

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

    /// Whether a job is currently streaming.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.progress.as_ref().is_some_and(|p| p.state.is_active())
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
        let mut dirty = false;

        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!doc.is_empty(), egui::Button::new("Generate"))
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
        });

        if let Some(error) = &self.error {
            ui.colored_label(egui::Color32::from_rgb(240, 140, 100), error);
        }

        if doc.exceeds_bed() {
            // Geometry past the limits either trips a soft-limit alarm mid-cut
            // or grinds the gantry into a hard stop. Worth interrupting for.
            ui.colored_label(
                egui::Color32::from_rgb(240, 180, 90),
                "⚠ Artwork extends beyond the bed.",
            );
        }

        if let Some(toolpath) = &self.toolpath {
            ui.separator();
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

        ui.separator();
        self.controls(ui, device, status, connected);
        self.progress_bar(ui);

        dirty
    }

    fn summary(&self, ui: &mut egui::Ui, toolpath: &Toolpath) {
        let seconds = toolpath.estimated_seconds(self.profile.rapid_rate);
        let minutes = (seconds / 60.0).floor();
        let remainder = seconds - minutes * 60.0;

        egui::Grid::new("hburn-job-summary")
            .num_columns(2)
            .spacing([8.0, 2.0])
            .show(ui, |ui| {
                ui.weak("Cut");
                ui.monospace(format!("{:.1} mm", toolpath.cut_distance()));
                ui.end_row();
                ui.weak("Travel");
                ui.monospace(format!("{:.1} mm", toolpath.rapid_distance()));
                ui.end_row();
                ui.weak("Estimate");
                ui.monospace(format!("{minutes:.0}m {remainder:04.1}s"))
                    .on_hover_text(
                        "Ignores acceleration, so short-segment work will take longer \
                         than this. A proper model arrives with the optimizer.",
                    );
                ui.end_row();
                if let Some(gcode) = &self.gcode {
                    ui.weak("G-code");
                    ui.monospace(format!("{} lines", gcode.lines().count()));
                    ui.end_row();
                }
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

        ui.horizontal_wrapped(|ui| {
            let start = ui.add_enabled(
                ready,
                egui::Button::new(egui::RichText::new("▶ Run").strong()),
            );
            let start = if connected && !machine.can_start_job() && !running {
                start.on_hover_text(format!("Machine is {machine:?}, not idle"))
            } else {
                start
            };
            if start.clicked()
                && let Some(gcode) = self.gcode.clone()
            {
                self.progress = None;
                device.send(DeviceCommand::RunJob(gcode));
            }

            let paused = self
                .progress
                .as_ref()
                .is_some_and(|p| p.state == JobState::Paused);

            if paused {
                if ui
                    .add_enabled(running, egui::Button::new("Resume"))
                    .clicked()
                {
                    device.send(DeviceCommand::ResumeJob);
                }
            } else if ui
                .add_enabled(running, egui::Button::new("Pause"))
                .clicked()
            {
                device.send(DeviceCommand::PauseJob);
            }

            if ui
                .add_enabled(
                    running,
                    egui::Button::new(
                        egui::RichText::new("Stop").color(egui::Color32::from_rgb(240, 120, 120)),
                    ),
                )
                .on_hover_text("Abort the job and soft-reset the controller")
                .clicked()
            {
                device.send(DeviceCommand::AbortJob);
            }

            if ui
                .add_enabled(self.gcode.is_some(), egui::Button::new("Save G-code…"))
                .clicked()
                && let Some(gcode) = &self.gcode
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("G-code", &["nc", "gcode", "txt"])
                    .set_file_name("hburn.nc")
                    .save_file()
                && let Err(e) = std::fs::write(&path, gcode)
            {
                log::error!("could not write {}: {e}", path.display());
            }
        });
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
                egui::Color32::from_rgb(240, 110, 110),
                format!(
                    "Line {}: {}\n{}",
                    failure.line_number, failure.line, failure.message
                ),
            );
        }
    }
}
