//! The Cuts & Layers panel: which layers burn, and how.

use hburn_doc::{Document, LayerMode};

/// Layer modes offered in the dropdown, in LightBurn's order.
const MODES: [LayerMode; 5] = [
    LayerMode::Line,
    LayerMode::Fill,
    LayerMode::OffsetFill,
    LayerMode::FillAndLine,
    LayerMode::Image,
];

#[derive(Default)]
pub struct LayersPanel {
    /// Layer whose settings are expanded, if any.
    selected: Option<u8>,
}

impl LayersPanel {
    /// Draw the panel. Returns true if anything changed, so the caller knows to
    /// invalidate a previously generated toolpath.
    pub fn ui(&mut self, ui: &mut egui::Ui, doc: &mut Document) -> bool {
        let mut changed = false;

        // Only layers that actually hold geometry. Showing all 32 would bury
        // the two or three a real job uses.
        let used: Vec<u8> = {
            let mut seen: Vec<u8> = doc.iter().map(|(_, s)| s.layer).collect();
            seen.sort_unstable();
            seen.dedup();
            seen
        };

        if used.is_empty() {
            ui.weak("No geometry. Use File ▸ Import SVG to load artwork.");
            return false;
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for index in used {
                    changed |= self.layer_row(ui, doc, index);
                }
            });

        changed
    }

    fn layer_row(&mut self, ui: &mut egui::Ui, doc: &mut Document, index: u8) -> bool {
        let mut changed = false;
        let shape_count = doc.iter().filter(|(_, s)| s.layer == index).count();

        let Some(layer) = doc.layer_mut(index) else {
            return false;
        };
        let is_tool = layer.is_tool_layer();
        let name = layer.name();

        ui.horizontal(|ui| {
            let mut swatch = egui::Color32::from_rgb(
                (layer.color[0] * 255.0) as u8,
                (layer.color[1] * 255.0) as u8,
                (layer.color[2] * 255.0) as u8,
            );
            // Near-black layer colours are invisible on a dark swatch.
            let brightness = u32::from(swatch.r()) + u32::from(swatch.g()) + u32::from(swatch.b());
            if brightness < 60 {
                swatch = egui::Color32::from_rgb(90, 90, 90);
            }
            let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, 2.0, swatch);

            ui.monospace(&name);

            // Tool layers cannot output at all, so the checkbox is disabled
            // rather than silently ignored.
            ui.add_enabled_ui(!is_tool, |ui| {
                changed |= ui
                    .checkbox(&mut layer.output, "Output")
                    .on_hover_text(if is_tool {
                        "Tool layers are never sent to the machine"
                    } else {
                        "Send this layer to the machine"
                    })
                    .changed();
            });

            changed |= ui.checkbox(&mut layer.visible, "Show").changed();

            ui.weak(format!(
                "{shape_count} shape{}",
                if shape_count == 1 { "" } else { "s" }
            ));

            let expanded = self.selected == Some(index);
            if ui.button(if expanded { "▾" } else { "▸" }).clicked() {
                self.selected = if expanded { None } else { Some(index) };
            }
        });

        if self.selected == Some(index) && !is_tool {
            changed |= Self::settings_editor(ui, doc, index);
        }

        ui.separator();
        changed
    }

    fn settings_editor(ui: &mut egui::Ui, doc: &mut Document, index: u8) -> bool {
        let Some(layer) = doc.layer_mut(index) else {
            return false;
        };
        let s = &mut layer.settings;
        let mut changed = false;

        egui::Grid::new(("hburn-cut-settings", index))
            .num_columns(2)
            .spacing([8.0, 4.0])
            .show(ui, |ui| {
                ui.label("Mode");
                egui::ComboBox::from_id_salt(("hburn-mode", index))
                    .selected_text(s.mode.label())
                    .show_ui(ui, |ui| {
                        for mode in MODES {
                            // Unimplemented modes are shown but disabled, so the
                            // roadmap is visible rather than looking like the
                            // feature is missing entirely.
                            let enabled = mode.is_implemented();
                            let response = ui
                                .add_enabled_ui(enabled, |ui| {
                                    ui.selectable_label(s.mode == mode, mode.label())
                                })
                                .inner;
                            if enabled && response.clicked() {
                                s.mode = mode;
                                changed = true;
                            }
                            if !enabled {
                                response.on_hover_text("Not implemented yet");
                            }
                        }
                    });
                ui.end_row();

                ui.label("Speed");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut s.speed)
                            .range(1.0..=30_000.0)
                            .speed(10.0)
                            .suffix(" mm/min"),
                    )
                    .changed();
                ui.end_row();

                ui.label("Max power");
                changed |= power_slider(ui, &mut s.max_power);
                ui.end_row();

                ui.label("Min power");
                changed |= power_slider(ui, &mut s.min_power);
                ui.end_row();

                ui.label("Passes");
                changed |= ui
                    .add(egui::DragValue::new(&mut s.passes).range(1..=100))
                    .changed();
                ui.end_row();

                ui.label("Air assist");
                changed |= ui.checkbox(&mut s.air_assist, "").changed();
                ui.end_row();

                ui.label("Constant power");
                changed |= ui
                    .checkbox(&mut s.constant_power, "M3")
                    .on_hover_text(
                        "Off (M4) scales power with speed so corners do not over-burn. \
                         On (M3) holds power constant — for galvo work, or firmware \
                         without laser mode.",
                    )
                    .changed();
                ui.end_row();
            });

        // A floor above the ceiling makes dynamic power ramp the wrong way, so
        // correct it as the user drags rather than silently at generation time.
        if s.min_power > s.max_power {
            s.min_power = s.max_power;
            changed = true;
        }

        changed
    }
}

/// A 0-100% slider over a normalized `0.0..=1.0` power value.
fn power_slider(ui: &mut egui::Ui, value: &mut f64) -> bool {
    let mut percent = *value * 100.0;
    let response = ui.add(
        egui::DragValue::new(&mut percent)
            .range(0.0..=100.0)
            .speed(0.5)
            .suffix(" %"),
    );
    if response.changed() {
        *value = (percent / 100.0).clamp(0.0, 1.0);
        return true;
    }
    false
}
