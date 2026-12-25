//! The Cuts & Layers panel: which layers burn, and how.

use crate::icons::{Icon, IconButton};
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
    /// Name being typed into the save-material box.
    new_material: String,
}

/// What the material row wants the app to do.
///
/// Returned rather than performed because the library lives in the app and
/// writing it to disk is not something a panel should be doing mid-frame.
#[derive(Debug, Clone)]
pub enum MaterialAction {
    /// Copy a saved material's settings onto this layer.
    Apply {
        layer: u8,
        name: String,
    },
    /// Save this layer's settings under a name, replacing any match.
    Save {
        layer: u8,
        name: String,
    },
    Delete {
        name: String,
    },
}

/// The machine and library context a layer row needs.
///
/// Bundled rather than passed as four more parameters: they travel together
/// through every level of the panel and none of them is meaningful alone.
struct RowContext<'a> {
    materials: &'a hburn_doc::MaterialLibrary,
    /// Device profile name, for warning about presets from another machine.
    machine: &'a str,
    /// Whether the machine has a motorised Z, so the Z rows can explain
    /// themselves rather than silently doing nothing.
    has_z_axis: bool,
}

impl LayersPanel {
    /// Draw the panel. Returns true if anything changed, so the caller knows to
    /// invalidate a previously generated toolpath.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        doc: &mut Document,
        materials: &hburn_doc::MaterialLibrary,
        machine: &str,
        // Whether the machine has a motorised Z, so the Z rows can explain
        // themselves rather than silently doing nothing.
        has_z_axis: bool,
        actions: &mut Vec<MaterialAction>,
    ) -> bool {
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
            ui.weak(
                "No geometry. Use File > Import artwork, drop a file on the window, \
                 or draw something with the tools on the left.",
            );
            return false;
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let context = RowContext {
                    materials,
                    machine,
                    has_z_axis,
                };
                for index in used {
                    // A card each, so an expanded layer's settings visibly
                    // belong to it and not to the row underneath.
                    egui::Frame::new()
                        .fill(ui.visuals().faint_bg_color)
                        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                        .corner_radius(6)
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            changed |= self.layer_row(ui, doc, index, &context, actions);
                        });
                }
            });

        changed
    }

    fn layer_row(
        &mut self,
        ui: &mut egui::Ui,
        doc: &mut Document,
        index: u8,
        context: &RowContext<'_>,
        actions: &mut Vec<MaterialAction>,
    ) -> bool {
        let mut changed = false;
        let shape_count = doc.iter().filter(|(_, s)| s.layer == index).count();

        let Some(layer) = doc.layer_mut(index) else {
            return false;
        };
        let is_tool = layer.is_tool_layer();
        let name = layer.name();

        let mut toggle = false;
        // Wrapped, and the disclosure comes first. As the last item in a
        // non-wrapping row it could be pushed past the panel edge by a long
        // layer name, and egui clips interaction as well as painting — leaving
        // an expanded layer with no way to close it.
        ui.horizontal_wrapped(|ui| {
            let expanded = self.selected == Some(index);
            let icon = if expanded {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            };
            if ui
                .add(IconButton::square(icon, "Cut settings", 24.0).quiet())
                .on_hover_text(if expanded {
                    "Hide cut settings"
                } else {
                    "Show cut settings"
                })
                .clicked()
            {
                toggle = true;
            }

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

            // The name toggles too: a 20px chevron is a small target for
            // something reached for constantly.
            if ui
                .add(
                    egui::Label::new(egui::RichText::new(&name).monospace())
                        .sense(egui::Sense::click()),
                )
                .on_hover_text("Show or hide cut settings")
                .clicked()
            {
                toggle = true;
            }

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
        });

        if toggle {
            self.selected = if self.selected == Some(index) {
                None
            } else {
                Some(index)
            };
        }

        if self.selected == Some(index) && !is_tool {
            self.material_row(ui, doc, index, context.materials, context.machine, actions);
            changed |= Self::settings_editor(ui, doc, index, context.has_z_axis);
            changed |= Self::image_editor(ui, doc, index);
        }

        changed
    }

    /// Load a saved material onto this layer, or save this layer as one.
    fn material_row(
        &mut self,
        ui: &mut egui::Ui,
        doc: &Document,
        index: u8,
        materials: &hburn_doc::MaterialLibrary,
        machine: &str,
        actions: &mut Vec<MaterialAction>,
    ) {
        // Which saved material this layer is currently on, found by comparing
        // the settings themselves rather than remembering what was last
        // clicked. Nothing to keep in sync, and it self-corrects: nudge a
        // slider and the box says Custom, because that is now the truth.
        let applied = doc
            .layer(index)
            .and_then(|layer| applied_material(materials, &layer.settings));

        ui.horizontal_wrapped(|ui| {
            ui.label("Material");

            egui::ComboBox::from_id_salt(("hburn-material", index))
                .width(140.0)
                .selected_text(match (applied, materials.is_empty()) {
                    (Some(name), _) => name.to_string(),
                    (None, true) => "None saved".to_string(),
                    (None, false) => "Custom".to_string(),
                })
                .show_ui(ui, |ui| {
                    if materials.is_empty() {
                        ui.weak("Nothing saved yet");
                    }
                    for material in materials.iter() {
                        // Settings tuned on another machine transfer
                        // arithmetically but not physically — power is stored
                        // normalized, so 40% of a 5W diode reads as 40% of a
                        // 60W CO2. Flagged in the list rather than after the
                        // fact.
                        let mismatch = hburn_doc::machine_differs(material, machine);
                        let label = if mismatch {
                            format!("{}  (from {})", material.name, material.machine)
                        } else {
                            material.name.clone()
                        };

                        let response = ui
                            .selectable_label(applied == Some(material.name.as_str()), label)
                            .on_hover_text(format!(
                                "{}{}{}",
                                material.summary(),
                                if material.thickness_mm > 0.0 {
                                    format!("\n{:.1} mm stock", material.thickness_mm)
                                } else {
                                    String::new()
                                },
                                if material.notes.is_empty() {
                                    String::new()
                                } else {
                                    format!("\n{}", material.notes)
                                }
                            ));
                        if response.clicked() {
                            actions.push(MaterialAction::Apply {
                                layer: index,
                                name: material.name.clone(),
                            });
                            ui.close();
                        }
                    }
                });

            // Deleting the one that is showing, rather than a second copy of
            // the whole list inside the dropdown.
            if ui
                .add_enabled(
                    applied.is_some(),
                    IconButton::square(Icon::Trash, "Delete material", 24.0),
                )
                .on_hover_text(match applied {
                    Some(name) => format!("Remove {name} from the library"),
                    None => "Load a material first".to_string(),
                })
                .clicked()
                && let Some(name) = applied
            {
                actions.push(MaterialAction::Delete {
                    name: name.to_string(),
                });
            }

            ui.add(
                egui::TextEdit::singleline(&mut self.new_material)
                    .desired_width(100.0)
                    .hint_text("Save as…"),
            );

            let name = self.new_material.trim().to_string();
            let exists = materials.get(&name).is_some();
            if ui
                .add_enabled(!name.is_empty(), IconButton::new(Icon::Save, "Save"))
                .on_hover_text(if exists {
                    "Replace the saved settings under this name"
                } else {
                    "Save this layer's settings for reuse"
                })
                .clicked()
            {
                actions.push(MaterialAction::Save { layer: index, name });
                self.new_material.clear();
            }
        });

        if let Some(layer) = doc.layer(index)
            && layer.settings.max_power > 0.9
        {
            // Not a rule, a reminder: presets are usually captured after a
            // successful cut, and full power is rarely where one lands.
            ui.weak("Saving at over 90% power — worth checking that is intended.");
        }

        ui.separator();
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

    fn settings_editor(ui: &mut egui::Ui, doc: &mut Document, index: u8, has_z_axis: bool) -> bool {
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

                // Greyed rather than hidden when there is no Z: the settings
                // are real and saved either way, and hiding them would make a
                // project that relies on them look like it lost data.
                ui.label("Z offset");
                ui.add_enabled_ui(has_z_axis, |ui| {
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut s.z_offset)
                                .range(-100.0..=100.0)
                                .speed(0.1)
                                .max_decimals(3)
                                .suffix(" mm"),
                        )
                        .on_hover_text(
                            "Height this layer is cut at, relative to Z zero. Focus \
                             on the material's surface first, then press Set Z \
                             zero in the console.",
                        )
                        .on_disabled_hover_text("Enable Machine > Z axis fitted to use this.")
                        .changed();
                });
                ui.end_row();

                // Only meaningful with more than one pass, so it follows the
                // pass count and disables with it rather than sitting there
                // inviting a value that would do nothing.
                let multi_pass = s.passes > 1;
                ui.label("Z step per pass");
                ui.add_enabled_ui(has_z_axis && multi_pass, |ui| {
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut s.z_step)
                                .range(-10.0..=10.0)
                                .speed(0.05)
                                .max_decimals(3)
                                .suffix(" mm"),
                        )
                        .on_hover_text(
                            "Added to Z on every pass after the first, for cutting \
                             thick stock by stepping the focus down into the kerf. \
                             Negative moves the head down on most machines.",
                        )
                        .on_disabled_hover_text(if has_z_axis {
                            "Only applies with more than one pass."
                        } else {
                            "Enable Machine > Z axis fitted to use this."
                        })
                        .changed();
                });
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

/// The saved material whose settings these are, if any.
///
/// Identity rather than remembered state: a "last applied" field would have to
/// be cleared every time a slider moved, and any path that forgot would leave
/// the box naming a material the layer is no longer on — which for cut settings
/// is a lie about what the machine will do.
///
/// Exact comparison is right here despite the floats. Applying copies the
/// numbers verbatim, so a match is bit-identical; anything else genuinely is
/// custom.
fn applied_material<'a>(
    materials: &'a hburn_doc::MaterialLibrary,
    settings: &hburn_doc::CutSettings,
) -> Option<&'a str> {
    materials
        .iter()
        .find(|m| &m.settings == settings)
        .map(|m| m.name.as_str())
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

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_doc::{CutSettings, Material, MaterialLibrary};

    fn library() -> MaterialLibrary {
        let mut library = MaterialLibrary::new();
        library.insert(Material::new(
            "3mm ply",
            "Diode",
            CutSettings {
                speed: 320.0,
                max_power: 0.85,
                ..Default::default()
            },
        ));
        library.insert(Material::new(
            "Card",
            "Diode",
            CutSettings {
                speed: 1200.0,
                max_power: 0.25,
                ..Default::default()
            },
        ));
        library
    }

    #[test]
    fn the_box_names_the_material_that_was_loaded() {
        // The bug this fixes: the dropdown said "Load…" forever, so applying a
        // material looked like it had done nothing.
        let library = library();
        let loaded = library.get("3mm ply").expect("present").settings.clone();
        assert_eq!(applied_material(&library, &loaded), Some("3mm ply"));
    }

    #[test]
    fn changing_a_setting_makes_it_custom_again() {
        // Otherwise the box keeps naming a material the layer is no longer on,
        // which for cut settings is a lie about what the machine will do.
        let library = library();
        let mut settings = library.get("3mm ply").expect("present").settings.clone();
        settings.speed += 1.0;
        assert_eq!(applied_material(&library, &settings), None);
    }

    #[test]
    fn an_unrelated_layer_matches_nothing() {
        assert_eq!(applied_material(&library(), &CutSettings::default()), None);
    }

    #[test]
    fn an_empty_library_matches_nothing() {
        let settings = CutSettings::default();
        assert_eq!(applied_material(&MaterialLibrary::new(), &settings), None);
    }

    #[test]
    fn every_field_participates_in_the_match() {
        // A material differing only in pass count is a different material: two
        // passes at 85% is not one pass at 85%.
        let library = library();
        let mut settings = library.get("3mm ply").expect("present").settings.clone();
        settings.passes += 1;
        assert_eq!(applied_material(&library, &settings), None);

        let mut settings = library.get("3mm ply").expect("present").settings.clone();
        settings.air_assist = !settings.air_assist;
        assert_eq!(applied_material(&library, &settings), None);
    }
}
