//! The Material Test dialog.
//!
//! Sets up a card — see [`hburn_toolpath::material_test`] — and hands it to the
//! Job panel as the current job, where it can be previewed, framed and run like
//! any other.
//!
//! # Why it rebuilds on change rather than on Create
//!
//! The footprint depends on the labels, and the label widths depend on the
//! font. Showing "this card is 42 x 38 mm" before anyone burns it is the thing
//! that stops a test running off the edge of a scrap, and the only honest way
//! to get that number is to build the card. It is rebuilt when a setting
//! changes, not every frame, and Create hands over the card already built.

use hburn_doc::FontLibrary;
use hburn_geom::Rect;
use hburn_toolpath::{Card, Labels, MAX_STEPS, MaterialTest, TestMode, Toolpath, material_test};

/// What the dialog wants the app to do.
pub enum MaterialTestAction {
    None,
    /// Make this the current job.
    Create(Toolpath),
}

pub struct MaterialTestPanel {
    open: bool,
    test: MaterialTest,
    /// Label settings kept while labels are switched off, so ticking the box
    /// again restores what was there rather than resetting it.
    labels: Labels,
    labels_on: bool,
    /// The card for `built_from`, or why it could not be built.
    built: Option<Result<Card, String>>,
    /// Settings the cached card was built from.
    built_from: Option<MaterialTest>,
}

impl Default for MaterialTestPanel {
    fn default() -> Self {
        let test = MaterialTest::default();
        let labels = test.labels.unwrap_or(Labels {
            size: 2.5,
            speed: 3000.0,
            power: 0.1,
        });
        Self {
            open: false,
            test,
            labels,
            labels_on: true,
            built: None,
            built_from: None,
        }
    }
}

impl MaterialTestPanel {
    pub fn open(&mut self) {
        self.open = true;
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Draw the dialog.
    ///
    /// `bed` and `absolute` are for the size warning: only in absolute mode is
    /// the card's position on the bed known — it starts at the corner — so only
    /// then can "it will not fit" be said with any confidence.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        fonts: &FontLibrary,
        bed: Rect,
        absolute: bool,
    ) -> MaterialTestAction {
        if !self.open {
            return MaterialTestAction::None;
        }

        let mut action = MaterialTestAction::None;
        let mut open = self.open;
        egui::Window::new("Material test")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                self.controls(ui);
                self.rebuild_if_changed(fonts);
                ui.separator();
                action = self.summary_and_buttons(ui, bed, absolute);
            });
        if !open {
            self.open = false;
        }
        action
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        ui.label(
            "Burns a grid of squares — speed across, power up — so the right \
             setting for a material can be picked by eye. Run it on scrap.",
        );
        ui.separator();

        let t = &mut self.test;
        egui::Grid::new("material-test-settings")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Burn each square as");
                ui.horizontal(|ui| {
                    ui.radio_value(&mut t.mode, TestMode::Fill, "Fill")
                        .on_hover_text("Engrave the whole square. For engraving settings.");
                    ui.radio_value(&mut t.mode, TestMode::Line, "Outline")
                        .on_hover_text("Trace the edge. For finding what cuts through.");
                });
                ui.end_row();

                ui.label("Speed, mm/min");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::DragValue::new(&mut t.speed.min)
                            .range(1.0..=20_000.0)
                            .speed(10.0),
                    )
                    .on_hover_text("Left-hand column");
                    ui.label("to");
                    ui.add(
                        egui::DragValue::new(&mut t.speed.max)
                            .range(1.0..=20_000.0)
                            .speed(10.0),
                    )
                    .on_hover_text("Right-hand column");
                    ui.label("in");
                    ui.add(egui::DragValue::new(&mut t.speed.steps).range(1..=MAX_STEPS))
                        .on_hover_text("Number of columns");
                });
                ui.end_row();

                ui.label("Power, %");
                ui.horizontal(|ui| {
                    let mut lo = t.power.min * 100.0;
                    let mut hi = t.power.max * 100.0;
                    if ui
                        .add(
                            egui::DragValue::new(&mut lo)
                                .range(0.0..=100.0)
                                .speed(0.5)
                                .max_decimals(1),
                        )
                        .on_hover_text("Bottom row — burned first")
                        .changed()
                    {
                        t.power.min = lo / 100.0;
                    }
                    ui.label("to");
                    if ui
                        .add(
                            egui::DragValue::new(&mut hi)
                                .range(0.0..=100.0)
                                .speed(0.5)
                                .max_decimals(1),
                        )
                        .on_hover_text("Top row — burned last")
                        .changed()
                    {
                        t.power.max = hi / 100.0;
                    }
                    ui.label("in");
                    ui.add(egui::DragValue::new(&mut t.power.steps).range(1..=MAX_STEPS))
                        .on_hover_text("Number of rows");
                });
                ui.end_row();

                ui.label("Square");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::DragValue::new(&mut t.cell_size)
                            .range(1.0..=100.0)
                            .speed(0.1)
                            .max_decimals(1)
                            .suffix(" mm"),
                    );
                    ui.label("gap");
                    ui.add(
                        egui::DragValue::new(&mut t.gap)
                            .range(0.0..=50.0)
                            .speed(0.1)
                            .max_decimals(1)
                            .suffix(" mm"),
                    );
                });
                ui.end_row();

                match t.mode {
                    TestMode::Fill => {
                        ui.label("Line interval");
                        ui.add(
                            egui::DragValue::new(&mut t.interval)
                                .range(0.02..=2.0)
                                .speed(0.005)
                                .max_decimals(3)
                                .suffix(" mm"),
                        )
                        .on_hover_text(
                            "Scan-line spacing. Use the interval you mean to engrave \
                             with — the right power depends on it.",
                        );
                    }
                    TestMode::Line => {
                        ui.label("Passes");
                        ui.add(egui::DragValue::new(&mut t.passes).range(1..=20));
                    }
                }
                ui.end_row();

                ui.label("Air assist");
                ui.checkbox(&mut t.air_assist, "")
                    .on_hover_text("Match how the real job will run — air changes the result.");
                ui.end_row();

                ui.label("Labels");
                ui.checkbox(
                    &mut self.labels_on,
                    "Engrave speed and power beside the grid",
                )
                .on_hover_text(
                    "Without labels the card only makes sense while you still \
                         remember which way round it was.",
                );
                ui.end_row();

                if self.labels_on {
                    ui.label("  label text");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::DragValue::new(&mut self.labels.size)
                                .range(1.0..=20.0)
                                .speed(0.1)
                                .max_decimals(1)
                                .suffix(" mm"),
                        );
                        ui.add(
                            egui::DragValue::new(&mut self.labels.speed)
                                .range(1.0..=20_000.0)
                                .speed(10.0)
                                .suffix(" mm/min"),
                        );
                        let mut percent = self.labels.power * 100.0;
                        if ui
                            .add(
                                egui::DragValue::new(&mut percent)
                                    .range(0.0..=100.0)
                                    .speed(0.5)
                                    .max_decimals(1)
                                    .suffix(" %"),
                            )
                            .on_hover_text(
                                "Keep this gentle — the gentlest square on the card is \
                                 a safe choice. Labels burn first.",
                            )
                            .changed()
                        {
                            self.labels.power = percent / 100.0;
                        }
                    });
                    ui.end_row();
                }
            });

        self.test.labels = self.labels_on.then_some(self.labels);
    }

    fn rebuild_if_changed(&mut self, fonts: &FontLibrary) {
        if self.built_from.as_ref() == Some(&self.test) {
            return;
        }
        self.built = Some(material_test::build(&self.test, Some(fonts)).map_err(|e| e.to_string()));
        self.built_from = Some(self.test.clone());
    }

    fn summary_and_buttons(
        &mut self,
        ui: &mut egui::Ui,
        bed: Rect,
        absolute: bool,
    ) -> MaterialTestAction {
        let mut action = MaterialTestAction::None;

        match &self.built {
            Some(Ok(card)) => {
                let cells = self.test.speed.steps * self.test.power.steps;
                ui.label(format!(
                    "{cells} squares — card is {:.1} × {:.1} mm",
                    card.footprint.width(),
                    card.footprint.height()
                ));
                if self.test.labels.is_some() && !card.labelled {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "No usable font was found, so the card will have no labels.",
                    );
                }
                // Everywhere the head goes, not just what is burned: the run-out
                // past the last column has to fit as well.
                let reach = card.toolpath.bounds().unwrap_or(card.footprint);
                if absolute && (reach.x1 > bed.x1 || reach.y1 > bed.y1) {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        "Larger than the bed — it will not fit.",
                    );
                } else if !absolute {
                    ui.weak("Runs around your origin. Frame it before burning.");
                }
            }
            Some(Err(problem)) => {
                ui.colored_label(ui.visuals().warn_fg_color, problem);
            }
            None => {}
        }

        ui.separator();
        ui.horizontal(|ui| {
            let ready = matches!(self.built, Some(Ok(_)));
            if ui
                .add_enabled(ready, egui::Button::new("Make this the job"))
                .on_hover_text(
                    "Replaces the current job. Preview it, Frame it, then Run from the \
                     Job panel.",
                )
                .clicked()
                && let Some(Ok(card)) = self.built.take()
            {
                action = MaterialTestAction::Create(card.toolpath);
                // The card was handed over, so the cache no longer matches.
                self.built_from = None;
                self.open = false;
            }
            if ui.button("Cancel").clicked() {
                self.open = false;
            }
        });

        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_and_closing() {
        let mut panel = MaterialTestPanel::default();
        assert!(!panel.is_open());
        panel.open();
        assert!(panel.is_open());
    }

    #[test]
    fn the_card_is_rebuilt_only_when_a_setting_changes() {
        // Built every frame, shaping the labels and filling every square would
        // cost far more than the dialog is worth while it just sits there.
        let fonts = FontLibrary::empty();
        let mut panel = MaterialTestPanel::default();
        panel.test.labels = None;

        panel.rebuild_if_changed(&fonts);
        assert!(matches!(panel.built, Some(Ok(_))));
        let before = panel.built_from.clone();

        panel.built = None;
        panel.rebuild_if_changed(&fonts);
        assert!(panel.built.is_none(), "rebuilt with nothing changed");

        panel.test.cell_size = 8.0;
        panel.rebuild_if_changed(&fonts);
        assert!(
            matches!(panel.built, Some(Ok(_))),
            "did not rebuild after a change"
        );
        assert_ne!(panel.built_from, before);
    }

    #[test]
    fn a_bad_setting_surfaces_as_a_message_not_a_card() {
        let fonts = FontLibrary::empty();
        let mut panel = MaterialTestPanel::default();
        panel.test.power.max = 2.0;
        panel.rebuild_if_changed(&fonts);
        assert!(matches!(panel.built, Some(Err(_))));
    }
}
