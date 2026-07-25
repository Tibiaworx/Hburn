//! The Cuts & Layers panel: which layers burn, and how.

use hburn_doc::{DitherMode, Document, LayerMode};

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
            ui.weak("No geometry. Use File > Import SVG to load artwork.");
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
            // The swatch is the colour picker. Layer colour is stored linear —
            // it goes straight to the shader — while egui's picker works in
            // sRGB bytes, so both directions go through the conversion rather
            // than multiplying by 255 and hoping.
            let linear = egui::Rgba::from_rgb(layer.color[0], layer.color[1], layer.color[2]);
            let shown = egui::Color32::from(linear);
            let mut rgb = [shown.r(), shown.g(), shown.b()];
            if ui
                .color_edit_button_srgb(&mut rgb)
                .on_hover_text(
                    "Colour on the canvas and in the preview. Cosmetic — it says \
                     nothing to the machine.",
                )
                .changed()
            {
                let picked = egui::Rgba::from(egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
                layer.color = [picked.r(), picked.g(), picked.b(), layer.color[3]];
                changed = true;
            }

            ui.monospace(&name);

            // Mode in the row, not just inside the expander: Fill and Line are
            // wildly different amounts of machine time, and which one a layer
            // is set to should not need a click to find out.
            if !is_tool {
                ui.weak(layer.settings.mode.label());
            }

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
            if ui.button(if expanded { "⏷" } else { "⏵" }).clicked() {
                self.selected = if expanded { None } else { Some(index) };
            }
        });

        if self.selected == Some(index) && !is_tool {
            changed |= Self::settings_editor(ui, doc, index);
            changed |= Self::image_editor(ui, doc, index);
        }

        ui.separator();
        changed
    }

    /// Per-image tonal adjustments for the images on this layer.
    ///
    /// These live on the *shape*, not the layer, so two copies of one photo can
    /// be tuned differently.
    fn image_editor(ui: &mut egui::Ui, doc: &mut Document, index: u8) -> bool {
        let image_ids: Vec<hburn_doc::ShapeId> = doc
            .iter()
            .filter(|(_, s)| s.layer == index && s.is_image())
            .map(|(id, _)| id)
            .collect();

        if image_ids.is_empty() {
            return false;
        }

        let mut changed = false;
        for id in image_ids {
            let Some(shape) = doc.get_mut(id) else {
                continue;
            };
            let name = if shape.name.is_empty() {
                "image".to_string()
            } else {
                shape.name.clone()
            };
            let Some(adjustments) = shape.adjustments_mut() else {
                continue;
            };

            ui.separator();
            ui.weak(name);

            egui::Grid::new(("hburn-image-adjust", id))
                .num_columns(2)
                .spacing([8.0, 4.0])
                .show(ui, |ui| {
                    ui.label("Brightness");
                    changed |= ui
                        .add(egui::Slider::new(&mut adjustments.brightness, -1.0..=1.0))
                        .changed();
                    ui.end_row();

                    ui.label("Contrast");
                    changed |= ui
                        .add(egui::Slider::new(&mut adjustments.contrast, -0.99..=0.99))
                        .changed();
                    ui.end_row();

                    ui.label("Gamma");
                    changed |= ui
                        .add(egui::Slider::new(&mut adjustments.gamma, 0.1..=5.0).logarithmic(true))
                        .changed();
                    ui.end_row();

                    ui.label("Invert");
                    changed |= ui
                        .checkbox(&mut adjustments.invert, "")
                        .on_hover_text(
                            "Engraving usually removes material to leave a light mark on \
                             a dark surface, so a photo often needs inverting to look right.",
                        )
                        .changed();
                    ui.end_row();
                });

            if ui.button("Reset adjustments").clicked() {
                *adjustments = hburn_doc::ImageAdjustments::default();
                changed = true;
            }
        }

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

                if s.mode.is_scanned() {
                    ui.label("Interval");
                    ui.horizontal(|ui| {
                        changed |= ui
                            .add(
                                egui::DragValue::new(&mut s.interval)
                                    .range(0.005..=5.0)
                                    .speed(0.005)
                                    .max_decimals(3)
                                    .suffix(" mm"),
                            )
                            .changed();
                        // Engraving resolution is usually quoted as LPI, so
                        // show both rather than making the user convert.
                        let mut lpi = s.lines_per_inch();
                        if ui
                            .add(
                                egui::DragValue::new(&mut lpi)
                                    .range(5.0..=5080.0)
                                    .speed(5.0)
                                    .max_decimals(0)
                                    .suffix(" LPI"),
                            )
                            .changed()
                        {
                            s.set_lines_per_inch(lpi);
                            changed = true;
                        }
                    });
                    ui.end_row();

                    ui.label("Overscan");
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut s.overscan)
                                .range(0.0..=25.0)
                                .speed(0.1)
                                .suffix(" mm"),
                        )
                        .on_hover_text(
                            "Extra travel at each end of a scan line, run with the laser \
                             off so the head is already at speed when it reaches the \
                             material. Without it the slow-moving head over-burns both \
                             edges and leaves dark bands down the sides.",
                        )
                        .changed();
                    ui.end_row();

                    ui.label("Bidirectional");
                    changed |= ui
                        .checkbox(&mut s.bidirectional, "")
                        .on_hover_text(
                            "Burn on the return sweep too. Roughly halves the time; any \
                             backlash in the machine shows up as a comb pattern.",
                        )
                        .changed();
                    ui.end_row();
                }

                if matches!(s.mode, LayerMode::Fill | LayerMode::FillAndLine) {
                    ui.label("Fill angle");
                    let mut degrees = s.fill_angle.to_degrees();
                    if ui
                        .add(
                            egui::DragValue::new(&mut degrees)
                                .range(-180.0..=180.0)
                                .speed(1.0)
                                .suffix("°"),
                        )
                        .changed()
                    {
                        s.fill_angle = degrees.to_radians();
                        changed = true;
                    }
                    ui.end_row();

                    ui.label("Cross-hatch");
                    changed |= ui
                        .checkbox(&mut s.cross_hatch, "")
                        .on_hover_text("Second pass rotated 90°, for more even coverage")
                        .changed();
                    ui.end_row();
                }

                if s.mode == LayerMode::Image {
                    ui.label("Dither");
                    egui::ComboBox::from_id_salt(("hburn-dither", index))
                        .selected_text(s.dither.label())
                        .show_ui(ui, |ui| {
                            for mode in DitherMode::all() {
                                if ui
                                    .selectable_label(s.dither == mode, mode.label())
                                    .on_hover_text(dither_hint(mode))
                                    .clicked()
                                {
                                    s.dither = mode;
                                    changed = true;
                                }
                            }
                        });
                    ui.end_row();
                }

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

/// What each dither mode is good for, in one line.
fn dither_hint(mode: DitherMode) -> &'static str {
    match mode {
        DitherMode::Grayscale => {
            "Modulate power continuously. Best on materials with real tonal range \
             — anodised aluminium, painted steel, slate."
        }
        DitherMode::Threshold => "Hard cut at 50%. Line art and logos.",
        DitherMode::Ordered => "Regular crosshatch texture. Fast and predictable.",
        DitherMode::FloydSteinberg => "The usual choice for photographs.",
        DitherMode::Jarvis => "Smoother gradients than Floyd-Steinberg, softer detail.",
        DitherMode::Stucki => "Similar reach to Jarvis with more contrast.",
        DitherMode::Atkinson => {
            "Higher contrast, cleaner whites. Suits engraving, where a faint \
             isolated dot would not mark the material anyway."
        }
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
