//! The Trace Image dialog.
//!
//! Turns a selected bitmap into vector outlines that can be cut, as opposed to
//! engraving it — see [`hburn_import::trace`] for what that distinction means.
//!
//! # Why the preview retraces on release rather than per frame
//!
//! Threshold is the setting people actually tune, and tuning it blind means
//! applying, looking, undoing, and reopening the dialog. So the panel retraces
//! as the settings change and reports how many contours came out.
//!
//! Tracing a 12-megapixel photo is not free, though, and doing it on every
//! frame of a slider drag would make the slider itself unusable. The panel
//! therefore marks itself dirty on any change and retraces only once the
//! pointer is released, which costs one trace per adjustment instead of sixty.

use hburn_doc::{Document, Shape, ShapeId};
use hburn_import::{TraceMode, TraceOptions};

/// What the dialog wants the app to do.
pub enum TraceAction {
    /// Still open, nothing to do.
    None,
    /// Add these outlines to the document, as one undoable edit.
    Apply(Vec<Shape>),
}

/// Closed, with [`TraceOptions`]'s own defaults — not derived field-by-field.
#[derive(Default)]
pub struct TracePanel {
    open: bool,
    /// The image being traced. Held across frames, and re-checked every frame:
    /// the shape can be deleted while the dialog is open.
    target: Option<ShapeId>,
    options: TraceOptions,
    /// Outlines from the last trace, reused when Add is clicked so the work is
    /// not repeated.
    preview: Vec<Shape>,
    /// The same outlines in world space, for the canvas overlay.
    ///
    /// Kept beside `preview` rather than derived on demand — see [`Self::ghost`].
    ghost: Vec<hburn_geom::BezPath>,
    /// Why the last trace produced nothing, if it did.
    message: Option<String>,
    /// Settings changed and the preview is stale.
    dirty: bool,
}

impl TracePanel {
    /// Open the dialog for one image shape.
    ///
    /// The layer defaults to one the artwork is not already on, so the traced
    /// outline does not inherit the image's engraving speed and power.
    pub fn open(&mut self, id: ShapeId, doc: &Document) {
        self.open = true;
        self.target = Some(id);
        self.preview.clear();
        self.ghost.clear();
        self.message = None;
        self.dirty = true;

        if let Some(free) = first_free_cut_layer(doc) {
            self.options.layer = free;
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Outlines the current settings would add, for the canvas to draw.
    ///
    /// Built once per retrace rather than per frame: the canvas asks every
    /// frame and a detailed trace is thousands of segments, so rebuilding here
    /// would allocate continuously while the dialog just sits open.
    #[must_use]
    pub fn ghost(&self) -> &[hburn_geom::BezPath] {
        &self.ghost
    }

    /// Draw the dialog and report what the user asked for.
    pub fn show(&mut self, ctx: &egui::Context, doc: &Document) -> TraceAction {
        if !self.open {
            return TraceAction::None;
        }

        // The shape can go away underneath an open dialog — deleted, or a new
        // document imported. Tracing a stale id would panic or silently do
        // nothing, so close instead.
        let Some(target) = self
            .target
            .filter(|id| doc.get(*id).is_some_and(hburn_doc::Shape::is_image))
        else {
            self.close();
            return TraceAction::None;
        };

        let mut action = TraceAction::None;
        let mut open = self.open;

        egui::Window::new("Trace image to outlines")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                self.controls(ui, doc, target, &mut action);
            });

        if !open {
            self.close();
        }
        action
    }

    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        doc: &Document,
        target: ShapeId,
        action: &mut TraceAction,
    ) {
        ui.label(
            "Finds the edges in a bitmap and produces closed outlines to cut. \
             The image itself is left in place.",
        );
        ui.separator();

        let mut changed = false;

        egui::Grid::new("trace-settings")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Threshold");
                changed |= ui
                    .add(egui::Slider::new(&mut self.options.threshold, 0..=255))
                    .on_hover_text(
                        "Pixels darker than this are treated as ink. Raise it to \
                         catch more of a faint scan, lower it to drop background.",
                    )
                    .changed();
                ui.end_row();

                ui.label("Invert");
                changed |= ui
                    .checkbox(&mut self.options.invert, "Light artwork on a dark ground")
                    .on_hover_text(
                        "For white-on-black artwork, which otherwise traces the \
                         background and returns one rectangle.",
                    )
                    .changed();
                ui.end_row();

                ui.label("Output");
                ui.horizontal(|ui| {
                    changed |= ui
                        .radio_value(&mut self.options.mode, TraceMode::Spline, "Curves")
                        .on_hover_text("Smooth cubic curves. Best for logos and lettering.")
                        .changed();
                    changed |= ui
                        .radio_value(&mut self.options.mode, TraceMode::Polygon, "Straight")
                        .on_hover_text(
                            "Straight segments only. Truer to the pixels, and the \
                             right choice for genuinely polygonal artwork.",
                        )
                        .changed();
                });
                ui.end_row();

                ui.label("Ignore specks");
                changed |= ui
                    .add(egui::Slider::new(&mut self.options.despeckle_px, 0..=200).suffix(" px"))
                    .on_hover_text(
                        "Drop shapes smaller than this many pixels. Scans and JPEG \
                         artefacts otherwise become hundreds of tiny contours.",
                    )
                    .changed();
                ui.end_row();

                if self.options.mode == TraceMode::Spline {
                    ui.label("Corner threshold");
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut self.options.corner_threshold_deg, 0.0..=180.0)
                                .suffix("°"),
                        )
                        .on_hover_text(
                            "Turns sharper than this stay corners; gentler ones are \
                             smoothed into the curve.",
                        )
                        .changed();
                    ui.end_row();
                }

                ui.label("Onto layer");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut self.options.layer)
                            .range(0..=(hburn_doc::CUT_LAYER_COUNT.saturating_sub(1)) as u8),
                    )
                    .on_hover_text(
                        "Kept separate from the image's own layer: the outline cuts \
                         and the image engraves, which are different settings.",
                    )
                    .changed();
                ui.end_row();
            });

        if changed {
            self.dirty = true;
        }

        // Retrace once the drag ends rather than during it. See the module note.
        let dragging = ui.ctx().input(|i| i.pointer.any_down());
        if self.dirty && !dragging {
            self.retrace(doc, target);
        }

        ui.separator();

        match (&self.message, self.preview.len()) {
            (Some(problem), _) => {
                ui.colored_label(ui.visuals().warn_fg_color, problem);
            }
            (None, 0) if self.dirty => {
                ui.label("Tracing…");
            }
            (None, n) => {
                ui.label(format!(
                    "{n} outline{} — they will go on layer {}.",
                    if n == 1 { "" } else { "s" },
                    self.options.layer
                ));
            }
        }

        ui.separator();
        ui.horizontal(|ui| {
            let ready = !self.preview.is_empty();
            if ui
                .add_enabled(ready, egui::Button::new("Add outlines"))
                .clicked()
            {
                *action = TraceAction::Apply(std::mem::take(&mut self.preview));
                self.close();
            }
            if ui.button("Cancel").clicked() {
                self.close();
            }
        });
    }

    fn retrace(&mut self, doc: &Document, target: ShapeId) {
        self.dirty = false;
        match hburn_import::trace_shapes(doc, target, &self.options) {
            Ok(shapes) => {
                // World space, because the canvas draws in bed coordinates
                // while a shape stores its geometry untransformed. Traced
                // shapes carry an identity transform today, but reading the
                // geometry directly would misplace the preview the moment
                // that stops being true.
                self.ghost = shapes.iter().map(Shape::world_path).collect();
                self.preview = shapes;
                self.message = None;
            }
            Err(_) => {
                self.preview.clear();
                self.ghost.clear();
                // The only failure that reaches a user with a valid image
                // selected is "nothing survived", and the two settings that
                // cause it are the two worth naming.
                self.message = Some(
                    "Nothing to trace at these settings. Try moving the threshold, \
                     turning on Invert, or lowering Ignore specks."
                        .to_string(),
                );
            }
        }
    }

    fn close(&mut self) {
        self.open = false;
        self.target = None;
        self.preview.clear();
        // Or the outlines stay drawn on the canvas after the dialog is gone,
        // looking like geometry that was added.
        self.ghost.clear();
        self.message = None;
        self.dirty = false;
    }
}

/// A cut layer with nothing on it, for the traced outlines to land on.
///
/// Falls back to `None` when every layer is in use, leaving whatever the panel
/// already had rather than displacing the user's choice.
fn first_free_cut_layer(doc: &Document) -> Option<u8> {
    let used: std::collections::HashSet<u8> = doc.iter().map(|(_, s)| s.layer).collect();
    (0..u8::try_from(hburn_doc::CUT_LAYER_COUNT).unwrap_or(30)).find(|i| !used.contains(i))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_geom::Rect;

    fn doc_with_image() -> (Document, ShapeId) {
        let mut pixels = vec![255u8; 40 * 40];
        for y in 10..30 {
            for x in 10..30 {
                pixels[y * 40 + x] = 0;
            }
        }
        let data = hburn_doc::ImageData::new(40, 40, pixels, "logo.png".into()).expect("valid");
        let mut doc = Document::new();
        let id = doc.add_image(data, Rect::new(0.0, 0.0, 40.0, 40.0));
        (doc, id)
    }

    #[test]
    fn opening_picks_a_layer_the_artwork_is_not_already_on() {
        // The image lands on layer 0, so the outline must not.
        let (doc, id) = doc_with_image();
        let mut panel = TracePanel::default();
        panel.open(id, &doc);

        assert!(panel.is_open());
        assert_ne!(panel.options.layer, 0, "would inherit the image's settings");
    }

    #[test]
    fn a_retrace_produces_outlines() {
        let (doc, id) = doc_with_image();
        let mut panel = TracePanel::default();
        panel.open(id, &doc);
        panel.retrace(&doc, id);

        assert_eq!(panel.preview.len(), 1);
        assert!(panel.message.is_none());
        assert!(!panel.dirty, "retracing clears the stale flag");
    }

    #[test]
    fn a_blank_image_reports_a_reason_rather_than_zero_outlines() {
        // "0 outlines" with no explanation reads as the dialog being broken.
        let data =
            hburn_doc::ImageData::new(16, 16, vec![255; 256], "blank.png".into()).expect("valid");
        let mut doc = Document::new();
        let id = doc.add_image(data, Rect::new(0.0, 0.0, 16.0, 16.0));

        let mut panel = TracePanel::default();
        panel.open(id, &doc);
        panel.retrace(&doc, id);

        assert!(panel.preview.is_empty());
        assert!(panel.message.is_some(), "should say why");
    }

    #[test]
    fn traced_shapes_carry_the_chosen_layer() {
        let (doc, id) = doc_with_image();
        let mut panel = TracePanel::default();
        panel.open(id, &doc);
        panel.options.layer = 7;
        panel.retrace(&doc, id);

        assert!(panel.preview.iter().all(|s| s.layer == 7));
    }

    #[test]
    fn the_canvas_overlay_matches_what_would_be_added() {
        let (doc, id) = doc_with_image();
        let mut panel = TracePanel::default();
        panel.open(id, &doc);
        panel.retrace(&doc, id);

        assert_eq!(
            panel.ghost().len(),
            panel.preview.len(),
            "one outline drawn per outline that would be added"
        );
        assert!(!panel.ghost().is_empty());
    }

    #[test]
    fn closing_clears_the_canvas_overlay() {
        // Left behind, the outlines keep being drawn over the document after
        // the dialog is gone — indistinguishable from geometry that was added.
        let (doc, id) = doc_with_image();
        let mut panel = TracePanel::default();
        panel.open(id, &doc);
        panel.retrace(&doc, id);
        assert!(!panel.ghost().is_empty());

        panel.close();
        assert!(panel.ghost().is_empty());
    }

    #[test]
    fn a_failed_retrace_clears_the_overlay() {
        // Otherwise dragging the threshold past the point where nothing traces
        // leaves the previous result on screen, contradicting the message that
        // says nothing was found.
        let (doc, id) = doc_with_image();
        let mut panel = TracePanel::default();
        panel.open(id, &doc);
        panel.retrace(&doc, id);
        assert!(!panel.ghost().is_empty());

        // A despeckle limit larger than the image drops every component.
        panel.options.despeckle_px = 100_000;
        panel.retrace(&doc, id);

        assert!(panel.message.is_some());
        assert!(
            panel.ghost().is_empty(),
            "stale outlines left on the canvas"
        );
    }

    #[test]
    fn closing_releases_the_preview() {
        // The preview holds full geometry; leaving it behind would keep a
        // traced photo's contours alive for the rest of the session.
        let (doc, id) = doc_with_image();
        let mut panel = TracePanel::default();
        panel.open(id, &doc);
        panel.retrace(&doc, id);
        assert!(!panel.preview.is_empty());

        panel.close();
        assert!(panel.preview.is_empty());
        assert!(!panel.is_open());
        assert!(panel.target.is_none());
    }

    #[test]
    fn the_free_layer_search_skips_occupied_ones() {
        let (mut doc, _) = doc_with_image();
        doc.add(hburn_doc::Shape::path(hburn_geom::BezPath::new()).with_layer(1));
        assert_eq!(first_free_cut_layer(&doc), Some(2));
    }
}
