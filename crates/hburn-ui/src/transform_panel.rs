//! Numeric position and size for the selection.
//!
//! Dragging is for arranging; this is for when the number matters. A part that
//! has to be 60.0mm wide is not something to nudge towards — you type it.

use crate::snap::SnapSettings;
use crate::tool::ToolAction;
use hburn_doc::{Document, Selection, TransformShapes};
use hburn_geom::{Affine, Rect, Unit};

/// Smallest dimension the panel will accept.
///
/// A zero-width transform is not invertible, so `TransformShapes::revert` could
/// not undo it — the same reason drag-scaling is clamped.
const MIN_SIZE_MM: f64 = 0.05;

#[derive(Default)]
pub struct TransformPanel {
    /// Keep width and height in proportion.
    pub lock_aspect: bool,
    /// Field being edited, so a partly-typed number is not fought over by the
    /// panel rewriting it from the document every frame.
    editing: Option<Field>,
    draft: f64,
    /// The text box's contents, owned here so egui keeps its cursor.
    text_draft: String,
    /// Which shape `text_draft` belongs to, so selecting a different text run
    /// reloads the box instead of pasting the last one's contents over it.
    text_owner: Option<hburn_doc::ShapeId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    X,
    Y,
    Width,
    Height,
}

impl TransformPanel {
    #[must_use]
    pub fn new() -> Self {
        Self {
            lock_aspect: true,
            ..Default::default()
        }
    }

    /// Draw the panel, returning any edit it produced.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        doc: &Document,
        selection: &Selection,
        snap: &mut SnapSettings,
        unit: Unit,
    ) -> Vec<ToolAction> {
        let mut actions = Vec::new();

        self.snap_controls(ui, snap);
        ui.separator();

        let Some(bounds) = selection.bounds(doc) else {
            ui.weak("Nothing selected.");
            return actions;
        };

        ui.horizontal_wrapped(|ui| {
            ui.weak(format!(
                "{} shape{}",
                selection.len(),
                if selection.len() == 1 { "" } else { "s" }
            ));

            // Cut settings live on the *layer*, not the shape — so this is how
            // one part gets different speed and power from another. Without it
            // everything imported or drawn stays on layer 0 and there is only
            // ever one set of settings to edit.
            ui.separator();
            ui.label("Layer");

            // The layers the selection is already on. Shown rather than assumed
            // to be one, because a mixed selection has no single answer.
            let mut layers: Vec<u8> = selection
                .ids()
                .iter()
                .filter_map(|&id| doc.get(id).map(|s| s.layer))
                .collect();
            layers.sort_unstable();
            layers.dedup();

            let current = layers.first().copied().unwrap_or(0);
            let shown = if layers.len() > 1 {
                // No single answer, and picking one of them to display would
                // imply the whole selection is on it.
                "Mixed".to_string()
            } else {
                doc.layer(current).map_or_else(
                    || format!("{current:02}"),
                    |l| format!("{} · {}", l.name(), l.settings.mode.label()),
                )
            };

            egui::ComboBox::from_id_salt("hburn-shape-layer")
                .width(150.0)
                .selected_text(shown)
                .show_ui(ui, |ui| {
                    for index in 0..hburn_doc::TOTAL_LAYERS {
                        let index = u8::try_from(index).unwrap_or(0);
                        let Some(layer) = doc.layer(index) else {
                            continue;
                        };
                        let count = doc.iter().filter(|(_, s)| s.layer == index).count();
                        let label = format!(
                            "{} · {}{}",
                            layer.name(),
                            layer.settings.mode.label(),
                            if count > 0 {
                                format!("  ({count})")
                            } else {
                                String::new()
                            }
                        );
                        if ui.selectable_label(layers == [index], label).clicked() {
                            actions.push(ToolAction::Edit(Box::new(
                                hburn_doc::SetShapeLayer::new(selection.ids().to_vec(), index),
                            )));
                        }
                    }
                });
        });

        let mut requested: Option<(Field, f64)> = None;

        egui::Grid::new("hburn-transform")
            .num_columns(2)
            .spacing([8.0, 4.0])
            .show(ui, |ui| {
                for (field, label, current) in [
                    (Field::X, "X", bounds.x0),
                    (Field::Y, "Y", bounds.y0),
                    (Field::Width, "Width", bounds.width()),
                    (Field::Height, "Height", bounds.height()),
                ] {
                    ui.label(label);
                    // Show the document's value unless this field is mid-edit,
                    // in which case show what is being typed.
                    let mut shown = if self.editing == Some(field) {
                        self.draft
                    } else {
                        unit.from_mm(current)
                    };
                    let response = ui.add(
                        egui::DragValue::new(&mut shown)
                            .speed(0.1)
                            .max_decimals(3)
                            .suffix(format!(" {}", unit.suffix())),
                    );
                    if response.changed() {
                        self.editing = Some(field);
                        self.draft = shown;
                        requested = Some((field, unit.to_mm(shown)));
                    }
                    if response.lost_focus() || response.drag_stopped() {
                        self.editing = None;
                    }
                    ui.end_row();
                }

                ui.label("Lock aspect");
                ui.checkbox(&mut self.lock_aspect, "");
                ui.end_row();
            });

        if let Some((field, value)) = requested
            && let Some(transform) = Self::transform_for(field, bounds, value, self.lock_aspect)
        {
            actions.push(ToolAction::Edit(Box::new(TransformShapes::new(
                selection.ids().to_vec(),
                transform,
            ))));
        }

        ui.separator();
        actions.extend(Self::align_controls(ui, doc, selection, bounds));
        actions
    }

    /// Edit the selected text run, if exactly one is selected.
    ///
    /// One only: editing several at once would need a shared spec, and two runs
    /// rarely want the same string.
    pub fn text_ui(
        &mut self,
        ui: &mut egui::Ui,
        doc: &Document,
        selection: &Selection,
        fonts: &hburn_text::FontLibrary,
    ) -> Vec<ToolAction> {
        let mut actions = Vec::new();
        if selection.len() != 1 {
            return actions;
        }
        let Some(id) = selection.ids().first().copied() else {
            return actions;
        };
        let Some(spec) = doc.get(id).and_then(hburn_doc::Shape::text_spec) else {
            return actions;
        };

        ui.separator();
        ui.weak("Text");

        let mut edited = spec.clone();
        let mut changed = false;

        // A different shape needs the box reloaded *before* it is drawn, or one
        // frame of the previous shape's text is shown over the new one.
        adopt(&mut self.text_owner, &mut self.text_draft, id, &spec.text);

        // Multi-line: text on a laser is routinely two or three lines, and a
        // single-line box would make Enter mean "finish" instead of "newline".
        let response = ui.add(
            egui::TextEdit::multiline(&mut self.text_draft)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .hint_text("Type here"),
        );
        if response.changed() {
            edited.text.clone_from(&self.text_draft);
            changed = true;
        }
        // An outside change — undo, redo — reloads the box, but only once it is
        // not being typed in. Checked after drawing because that is when focus
        // is known; a frame's delay in reflecting an undo is invisible, whereas
        // guessing at focus beforehand would risk eating a keystroke.
        refresh(&mut self.text_draft, &spec.text, response.has_focus());

        egui::Grid::new("hburn-text-edit")
            .num_columns(2)
            .spacing([8.0, 4.0])
            .show(ui, |ui| {
                ui.label("Font");
                let families = fonts.families();
                egui::ComboBox::from_id_salt("hburn-text-family")
                    .width(150.0)
                    .selected_text(edited.family.clone())
                    .show_ui(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(320.0)
                            .show(ui, |ui| {
                                for family in &families {
                                    if ui
                                        .selectable_label(&edited.family == family, family)
                                        .clicked()
                                    {
                                        edited.family = family.clone();
                                        changed = true;
                                    }
                                }
                            });
                    });
                ui.end_row();

                ui.label("Size");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut edited.size_mm)
                            .range(0.5..=500.0)
                            .speed(0.5)
                            .max_decimals(2)
                            .suffix(" mm"),
                    )
                    .changed();
                ui.end_row();

                ui.label("Letter spacing");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut edited.letter_spacing)
                            .range(-10.0..=50.0)
                            .speed(0.1)
                            .max_decimals(2)
                            .suffix(" mm"),
                    )
                    .changed();
                ui.end_row();

                ui.label("Line spacing");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut edited.line_spacing)
                            .range(0.5..=5.0)
                            .speed(0.05)
                            .max_decimals(2)
                            .suffix("×"),
                    )
                    .changed();
                ui.end_row();

                ui.label("Style");
                ui.horizontal(|ui| {
                    changed |= ui.checkbox(&mut edited.bold, "Bold").changed();
                    changed |= ui.checkbox(&mut edited.italic, "Italic").changed();
                });
                ui.end_row();
            });

        if changed {
            // Re-shaped where it already sits: the outline is baseline-relative,
            // so placing it back by the old box keeps the text from jumping as
            // its width changes under the cursor.
            let anchor = doc
                .get(id)
                .and_then(hburn_doc::Shape::bounds)
                .map_or(hburn_geom::Point::ZERO, |b| {
                    hburn_geom::Point::new(b.x0, b.y0)
                });
            let outline = fonts.outline_at(&edited, anchor);
            actions.push(ToolAction::Edit(Box::new(hburn_doc::SetText::new(
                id, edited, outline,
            ))));
        }

        actions
    }

    fn snap_controls(&mut self, ui: &mut egui::Ui, snap: &mut SnapSettings) {
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut snap.enabled, "Snap")
                .on_hover_text("Hold Ctrl while dragging to suspend");
            ui.add_enabled_ui(snap.enabled, |ui| {
                ui.checkbox(&mut snap.to_grid, "Grid");
                ui.add(
                    egui::DragValue::new(&mut snap.grid_mm)
                        .range(0.1..=100.0)
                        .speed(0.1)
                        .max_decimals(2)
                        .suffix(" mm"),
                );
                ui.checkbox(&mut snap.to_bed, "Bed");
                ui.checkbox(&mut snap.to_shapes, "Shapes");
            });
        });
    }

    /// The transform that puts `field` at `value`.
    fn transform_for(field: Field, bounds: Rect, value: f64, lock_aspect: bool) -> Option<Affine> {
        if !value.is_finite() {
            return None;
        }

        match field {
            Field::X => Some(Affine::translate((value - bounds.x0, 0.0))),
            Field::Y => Some(Affine::translate((0.0, value - bounds.y0))),

            Field::Width | Field::Height => {
                let current = if field == Field::Width {
                    bounds.width()
                } else {
                    bounds.height()
                };
                // A degenerate extent has no ratio to scale by: a horizontal
                // line has zero height, and "make it 10mm tall" is not a scale.
                if current <= MIN_SIZE_MM {
                    return None;
                }
                let ratio = value.max(MIN_SIZE_MM) / current;
                let other_ratio = if lock_aspect { ratio } else { 1.0 };

                let (sx, sy) = if field == Field::Width {
                    (ratio, other_ratio)
                } else {
                    (other_ratio, ratio)
                };

                // Scale about the lower-left corner, so setting a width does
                // not also shift the part sideways — the X and Y fields right
                // above are what move it.
                let anchor = (bounds.x0, bounds.y0);
                Some(
                    Affine::translate(anchor)
                        * Affine::scale_non_uniform(sx, sy)
                        * Affine::translate((-anchor.0, -anchor.1)),
                )
            }
        }
    }

    /// Align and distribute across a multi-shape selection.
    fn align_controls(
        ui: &mut egui::Ui,
        doc: &Document,
        selection: &Selection,
        bounds: Rect,
    ) -> Vec<ToolAction> {
        let mut actions = Vec::new();
        let multiple = selection.len() > 1;

        ui.weak("Align");
        ui.add_enabled_ui(multiple, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (hint, align) in [
                    ("Left edges", Align::Left),
                    ("Horizontal centres", Align::CenterX),
                    ("Right edges", Align::Right),
                    ("Top edges", Align::Top),
                    ("Vertical centres", Align::CenterY),
                    ("Bottom edges", Align::Bottom),
                ] {
                    if align_button(ui, align, hint).clicked() {
                        actions.extend(Self::align(doc, selection, bounds, align));
                    }
                }
            });
        });

        actions
    }

    /// One edit per shape, so the whole alignment is a single undo entry only
    /// if the caller wraps it in a gesture.
    fn align(doc: &Document, selection: &Selection, bounds: Rect, align: Align) -> Vec<ToolAction> {
        let mut actions = vec![ToolAction::BeginGesture];

        for &id in selection.ids() {
            let Some(shape_bounds) = doc.get(id).and_then(hburn_doc::Shape::bounds) else {
                continue;
            };
            let (dx, dy) = match align {
                Align::Left => (bounds.x0 - shape_bounds.x0, 0.0),
                Align::Right => (bounds.x1 - shape_bounds.x1, 0.0),
                Align::CenterX => (bounds.center().x - shape_bounds.center().x, 0.0),
                Align::Bottom => (0.0, bounds.y0 - shape_bounds.y0),
                Align::Top => (0.0, bounds.y1 - shape_bounds.y1),
                Align::CenterY => (0.0, bounds.center().y - shape_bounds.center().y),
            };
            if dx.abs() > 1e-9 || dy.abs() > 1e-9 {
                actions.push(ToolAction::Edit(Box::new(TransformShapes::translate(
                    vec![id],
                    dx,
                    dy,
                ))));
            }
        }

        actions.push(ToolAction::EndGesture);
        actions
    }
}

// The text box cannot bind straight to the document. Rebuilding the `String`
// every frame hands egui a freshly allocated one on each keystroke, which
// resets the cursor to the end and drops any selection — the box looks live and
// cannot actually be typed in. So the panel owns the string, and these two
// functions reconcile it.

/// Take ownership of the box for `id`, reloading it if it belonged to another
/// shape. Returns whether it was reloaded.
///
/// Unconditional, because showing one shape's text while another is selected
/// would write it into the wrong shape on the next keystroke.
fn adopt(
    owner: &mut Option<hburn_doc::ShapeId>,
    draft: &mut String,
    id: hburn_doc::ShapeId,
    document_text: &str,
) -> bool {
    if *owner == Some(id) {
        return false;
    }
    *owner = Some(id);
    draft.clear();
    draft.push_str(document_text);
    true
}

/// Pull an outside change back into the box, unless it is being typed in.
///
/// Equality is checked first: reallocating an identical string would reset the
/// cursor just as surely as a different one.
fn refresh(draft: &mut String, document_text: &str, has_focus: bool) {
    if has_focus || draft == document_text {
        return;
    }
    draft.clear();
    draft.push_str(document_text);
}

#[derive(Debug, Clone, Copy)]
enum Align {
    Left,
    CenterX,
    Right,
    Top,
    CenterY,
    Bottom,
}

impl Align {
    /// Whether this alignment moves shapes horizontally.
    ///
    /// Decides which way the icon is drawn: the reference line runs across the
    /// axis of travel, and the bars lie along it.
    const fn is_horizontal(self) -> bool {
        matches!(self, Self::Left | Self::CenterX | Self::Right)
    }

    /// Where the reference line sits, as a fraction across the icon.
    const fn fraction(self) -> f32 {
        match self {
            // Screen Y is inverted relative to the world, so "top" is 0.0 here
            // even though it is the larger world coordinate.
            Self::Left | Self::Top => 0.0,
            Self::CenterX | Self::CenterY => 0.5,
            Self::Right | Self::Bottom => 1.0,
        }
    }
}

/// Size of an align button, in points.
const ALIGN_BUTTON_PX: f32 = 22.0;

/// An align button drawn rather than typeset.
///
/// The obvious labels — ⇤ ⇔ ⇥ and friends — are not in egui's bundled fonts and
/// render as tofu boxes. These icons are pure geometry anyway, so drawing them
/// is both more reliable and clearer than any glyph would have been: a
/// reference line with two bars of different lengths snapped against it shows
/// exactly what the button will do.
fn align_button(ui: &mut egui::Ui, align: Align, hint: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ALIGN_BUTTON_PX, ALIGN_BUTTON_PX),
        egui::Sense::click(),
    );

    if ui.is_rect_visible(rect) {
        let visuals = *ui.style().interact(&response);
        let painter = ui.painter();
        painter.rect_filled(rect, visuals.corner_radius, visuals.weak_bg_fill);
        painter.rect_stroke(
            rect,
            visuals.corner_radius,
            visuals.bg_stroke,
            egui::StrokeKind::Inside,
        );

        let inner = rect.shrink(5.0);
        let bar = visuals.fg_stroke.color.gamma_multiply(0.75);
        // Two different lengths, or the icon would look like one bar and say
        // nothing about which edge is being aligned.
        let lengths = [1.0_f32, 0.55];
        let thickness = 3.0;
        let gap = 2.0;

        if align.is_horizontal() {
            let x = inner.left() + inner.width() * align.fraction();
            for (i, factor) in lengths.into_iter().enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let y = inner.center().y - thickness - gap / 2.0 + (i as f32) * (thickness + gap);
                let len = inner.width() * factor;
                // Grow away from the reference line, whichever side it is on.
                let left = x - len * align.fraction();
                painter.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(left, y), egui::vec2(len, thickness)),
                    1.0,
                    bar,
                );
            }
            painter.vline(
                x,
                inner.top() - 1.0..=inner.bottom() + 1.0,
                visuals.fg_stroke,
            );
        } else {
            let y = inner.top() + inner.height() * align.fraction();
            for (i, factor) in lengths.into_iter().enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let x = inner.center().x - thickness - gap / 2.0 + (i as f32) * (thickness + gap);
                let len = inner.height() * factor;
                let top = y - len * align.fraction();
                painter.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(x, top), egui::vec2(thickness, len)),
                    1.0,
                    bar,
                );
            }
            painter.hline(
                inner.left() - 1.0..=inner.right() + 1.0,
                y,
                visuals.fg_stroke,
            );
        }
    }

    response.on_hover_text(hint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_doc::{History, Shape};
    use hburn_geom::Shape as _;

    fn square(x: f64, y: f64, size: f64) -> Shape {
        Shape::path(hburn_geom::Rect::new(x, y, x + size, y + size).to_path(0.01))
    }

    /// Apply whatever the panel produced, as the app would.
    fn apply(doc: &mut Document, actions: Vec<ToolAction>) {
        let mut history = History::new();
        for action in actions {
            match action {
                ToolAction::Edit(edit) => history.push(doc, edit),
                ToolAction::BeginGesture => history.begin_gesture(),
                ToolAction::EndGesture => history.end_gesture(),
                ToolAction::SelectAdded(_) | ToolAction::Repaint | ToolAction::OpenTrace(_) => {}
            }
        }
    }

    /// Two distinct shape ids, from a real document.
    fn two_ids() -> (Document, hburn_doc::ShapeId, hburn_doc::ShapeId) {
        let mut doc = Document::new();
        let a = doc.add(square(0.0, 0.0, 10.0));
        let b = doc.add(square(20.0, 0.0, 10.0));
        (doc, a, b)
    }

    #[test]
    fn typing_is_not_overwritten_by_the_document() {
        // The bug this guards: binding the box straight to the document handed
        // egui a new String every keystroke, which reset the cursor and made
        // the field impossible to type in.
        let mut draft = "Hell".to_string();
        refresh(&mut draft, "Hel", true);
        assert_eq!(draft, "Hell", "the document clobbered what was being typed");
    }

    #[test]
    fn an_outside_change_reloads_the_box_when_it_is_not_focused() {
        // Undo has to be visible in the field, or the box and the canvas
        // disagree about what the text says.
        let mut draft = "Hello".to_string();
        refresh(&mut draft, "Hi", false);
        assert_eq!(draft, "Hi");
    }

    #[test]
    fn selecting_another_shape_reloads_even_while_focused() {
        // Otherwise the previous shape's text is shown over the new one, and
        // the next keystroke writes it into the wrong shape.
        let (_doc, a, b) = two_ids();
        let mut owner = Some(a);
        let mut draft = "First".to_string();

        assert!(adopt(&mut owner, &mut draft, b, "Second"));
        assert_eq!(draft, "Second");
        assert_eq!(owner, Some(b));
    }

    #[test]
    fn staying_on_one_shape_does_not_disturb_the_box() {
        // Adopt runs every frame; if it reloaded each time, nothing could ever
        // be typed.
        let (_doc, a, _) = two_ids();
        let mut owner = Some(a);
        let mut draft = "Half typed".to_string();

        assert!(!adopt(&mut owner, &mut draft, a, "Different"));
        assert_eq!(draft, "Half typed");
    }

    #[test]
    fn an_unchanged_document_leaves_the_draft_alone() {
        // Reallocating an identical string would reset the cursor just as
        // surely as a different one.
        let mut draft = "Same".to_string();
        refresh(&mut draft, "Same", false);
        assert_eq!(draft, "Same");
    }

    #[test]
    fn setting_x_moves_without_resizing() {
        let bounds = Rect::new(10.0, 20.0, 30.0, 40.0);
        let t = TransformPanel::transform_for(Field::X, bounds, 100.0, false).expect("transform");
        let moved = t * hburn_geom::Point::new(bounds.x0, bounds.y0);
        let far = t * hburn_geom::Point::new(bounds.x1, bounds.y1);

        assert!((moved.x - 100.0).abs() < 1e-9, "{moved:?}");
        assert!((moved.y - 20.0).abs() < 1e-9, "Y should not change");
        assert!(
            (far.x - moved.x - 20.0).abs() < 1e-9,
            "width should not change"
        );
    }

    #[test]
    fn setting_width_scales_from_the_lower_left() {
        // Setting a width must not also shift the part sideways; that is what
        // the X field is for.
        let bounds = Rect::new(10.0, 20.0, 30.0, 40.0);
        let t =
            TransformPanel::transform_for(Field::Width, bounds, 40.0, false).expect("transform");

        let low = t * hburn_geom::Point::new(bounds.x0, bounds.y0);
        let high = t * hburn_geom::Point::new(bounds.x1, bounds.y1);
        assert!((low.x - 10.0).abs() < 1e-9, "anchor moved: {low:?}");
        assert!((low.y - 20.0).abs() < 1e-9, "anchor moved: {low:?}");
        assert!((high.x - low.x - 40.0).abs() < 1e-9, "width wrong");
        assert!(
            (high.y - low.y - 20.0).abs() < 1e-9,
            "height should not change"
        );
    }

    #[test]
    fn locking_aspect_scales_both_axes() {
        let bounds = Rect::new(0.0, 0.0, 20.0, 10.0);
        let t = TransformPanel::transform_for(Field::Width, bounds, 40.0, true).expect("transform");

        let high = t * hburn_geom::Point::new(bounds.x1, bounds.y1);
        assert!((high.x - 40.0).abs() < 1e-9, "{high:?}");
        assert!(
            (high.y - 20.0).abs() < 1e-9,
            "aspect not preserved: {high:?}"
        );
    }

    #[test]
    fn a_size_of_zero_is_refused() {
        // A zero scale is not invertible, so undo could not bring it back.
        let bounds = Rect::new(0.0, 0.0, 20.0, 20.0);
        let t = TransformPanel::transform_for(Field::Width, bounds, 0.0, false).expect("transform");
        let high = t * hburn_geom::Point::new(bounds.x1, bounds.y1);
        assert!(high.x > 0.0, "collapsed to {high:?}");

        assert!(TransformPanel::transform_for(Field::Width, bounds, f64::NAN, false).is_none());
    }

    #[test]
    fn resizing_a_degenerate_selection_is_refused() {
        // A horizontal line has zero height; scaling it by a ratio of anything
        // over zero is meaningless.
        let flat = Rect::new(0.0, 5.0, 20.0, 5.0);
        assert!(TransformPanel::transform_for(Field::Height, flat, 10.0, false).is_none());
    }

    #[test]
    fn align_left_brings_every_shape_to_the_same_edge() {
        let mut doc = Document::new();
        let a = doc.add(square(0.0, 0.0, 10.0));
        let b = doc.add(square(50.0, 30.0, 20.0));
        let mut selection = Selection::new();
        selection.set(vec![a, b]);
        let bounds = selection.bounds(&doc).expect("bounds");

        let actions = TransformPanel::align(&doc, &selection, bounds, Align::Left);
        apply(&mut doc, actions);

        let left_a = doc.get(a).expect("a").bounds().expect("bounds").x0;
        let left_b = doc.get(b).expect("b").bounds().expect("bounds").x0;
        assert!((left_a - left_b).abs() < 1e-9, "{left_a} vs {left_b}");
        assert!((left_a - 0.0).abs() < 1e-9);
    }

    #[test]
    fn align_centres_uses_the_selection_centre() {
        let mut doc = Document::new();
        let a = doc.add(square(0.0, 0.0, 10.0));
        let b = doc.add(square(50.0, 0.0, 20.0));
        let mut selection = Selection::new();
        selection.set(vec![a, b]);
        let bounds = selection.bounds(&doc).expect("bounds");
        let centre = bounds.center().x;

        let actions = TransformPanel::align(&doc, &selection, bounds, Align::CenterX);
        apply(&mut doc, actions);

        for id in [a, b] {
            let c = doc
                .get(id)
                .expect("shape")
                .bounds()
                .expect("bounds")
                .center()
                .x;
            assert!((c - centre).abs() < 1e-9, "{c} vs {centre}");
        }
    }

    #[test]
    fn aligning_wraps_itself_in_one_gesture() {
        // Otherwise aligning six shapes would be six undo steps.
        let mut doc = Document::new();
        let a = doc.add(square(0.0, 0.0, 10.0));
        let b = doc.add(square(50.0, 30.0, 20.0));
        let mut selection = Selection::new();
        selection.set(vec![a, b]);
        let bounds = selection.bounds(&doc).expect("bounds");

        let actions = TransformPanel::align(&doc, &selection, bounds, Align::Left);
        assert!(matches!(actions.first(), Some(ToolAction::BeginGesture)));
        assert!(matches!(actions.last(), Some(ToolAction::EndGesture)));
    }

    #[test]
    fn aligning_shapes_already_in_place_produces_no_edits() {
        let mut doc = Document::new();
        let a = doc.add(square(0.0, 0.0, 10.0));
        let b = doc.add(square(0.0, 30.0, 10.0));
        let mut selection = Selection::new();
        selection.set(vec![a, b]);
        let bounds = selection.bounds(&doc).expect("bounds");

        let actions = TransformPanel::align(&doc, &selection, bounds, Align::Left);
        let edits = actions
            .iter()
            .filter(|a| matches!(a, ToolAction::Edit(_)))
            .count();
        assert_eq!(edits, 0, "moved shapes that were already aligned");
    }
}
