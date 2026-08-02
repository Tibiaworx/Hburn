//! Placing text on the canvas.
//!
//! Click rather than drag: text is sized by its font size, not by a rectangle,
//! and dragging out a box would imply the type stretches to fill it. Scaling
//! comes afterwards through the ordinary transform handles.

use crate::tool::{Modifiers, Tool, ToolAction, ToolContext, ToolKey};
use hburn_doc::{AddShapes, Shape};
use hburn_geom::{BezPath, Point};
use hburn_text::{FontLibrary, TextSpec};

/// Places a text run where the canvas is clicked.
pub struct TextTool {
    /// What the next placement will say, and how it will look.
    pub spec: TextSpec,
    /// Layer new text lands on.
    pub layer: u8,
    /// Where the pointer went down, so a click can be told from a drag.
    press: Option<Point>,
}

impl TextTool {
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: TextSpec::default(),
            layer: 0,
            press: None,
        }
    }

    /// Build the shape this tool would place at `at`.
    ///
    /// Returns `None` when the text shapes to nothing — an empty string, or a
    /// font that produced no outlines. Adding an empty shape would leave an
    /// invisible, unselectable entry in the document.
    fn shape_at(&self, fonts: &FontLibrary, at: Point) -> Option<Shape> {
        let outline = fonts.outline_at(&self.spec, at);
        if outline.is_empty() {
            return None;
        }
        Some(
            Shape::text(self.spec.clone(), outline)
                .with_layer(self.layer)
                .with_name(preview_name(&self.spec.text)),
        )
    }
}

impl Default for TextTool {
    fn default() -> Self {
        Self::new()
    }
}

/// A short shape name taken from the text itself.
///
/// The layer list is much easier to read as "Hello world" than as a column of
/// identical "Text" entries.
fn preview_name(text: &str) -> String {
    const MAX: usize = 24;
    let first = text.lines().next().unwrap_or_default().trim();
    if first.is_empty() {
        return "Text".to_string();
    }
    if first.chars().count() <= MAX {
        return first.to_string();
    }
    let cut: String = first.chars().take(MAX).collect();
    format!("{cut}…")
}

impl Tool for TextTool {
    fn name(&self) -> &'static str {
        "Text"
    }

    fn on_pointer_down(&mut self, ctx: &mut ToolContext<'_>) -> Vec<ToolAction> {
        self.press = Some(ctx.world);
        vec![ToolAction::Repaint]
    }

    fn on_pointer_move(&mut self, _ctx: &mut ToolContext<'_>) -> Vec<ToolAction> {
        Vec::new()
    }

    fn on_pointer_up(&mut self, ctx: &mut ToolContext<'_>) -> Vec<ToolAction> {
        let Some(press) = self.press.take() else {
            return Vec::new();
        };
        // A drag is a pan or a mis-click, not a placement.
        if (ctx.world - press).hypot() > ctx.world_distance(crate::tool::DRAG_THRESHOLD_PX) {
            return vec![ToolAction::Repaint];
        }
        let Some(shape) = self.shape_at(ctx.fonts, press) else {
            return vec![ToolAction::Repaint];
        };
        vec![
            ToolAction::Edit(Box::new(AddShapes::new(vec![shape]))),
            ToolAction::SelectAdded(1),
            ToolAction::Repaint,
        ]
    }

    fn on_key(&mut self, key: ToolKey, _ctx: &mut ToolContext<'_>) -> Vec<ToolAction> {
        if key == ToolKey::Escape && self.press.take().is_some() {
            return vec![ToolAction::Repaint];
        }
        Vec::new()
    }

    fn preview(&self, _modifiers: Modifiers) -> Option<BezPath> {
        None
    }

    fn is_dragging(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_doc::{Document, History, Selection};

    fn library() -> &'static FontLibrary {
        static LIBRARY: std::sync::OnceLock<FontLibrary> = std::sync::OnceLock::new();
        LIBRARY.get_or_init(FontLibrary::system)
    }

    struct Harness {
        doc: Document,
        selection: Selection,
        history: History,
        tool: TextTool,
        snap: crate::snap::SnapSettings,
        targets: crate::snap::SnapTargets,
    }

    impl Harness {
        fn new() -> Self {
            let mut tool = TextTool::new();
            tool.spec.family = library().fallback_family().unwrap_or_default();
            Self {
                doc: Document::new(),
                selection: Selection::new(),
                history: History::new(),
                tool,
                snap: crate::snap::SnapSettings {
                    enabled: false,
                    ..Default::default()
                },
                targets: crate::snap::SnapTargets::default(),
            }
        }

        fn click(&mut self, at: Point, release: Point) {
            let actions = {
                let mut ctx = ToolContext {
                    doc: &self.doc,
                    selection: &mut self.selection,
                    world: at,
                    modifiers: Modifiers::default(),
                    px_per_mm: 2.0,
                    snap: &self.snap,
                    snap_targets: &self.targets,
                    fonts: library(),
                };
                self.tool.on_pointer_down(&mut ctx);
                ctx.world = release;
                self.tool.on_pointer_up(&mut ctx)
            };
            for action in actions {
                match action {
                    ToolAction::Edit(edit) => self.history.push(&mut self.doc, edit),
                    ToolAction::SelectAdded(n) => {
                        let ids: Vec<_> = self.doc.order.iter().rev().take(n).copied().collect();
                        self.selection.set(ids);
                    }
                    ToolAction::BeginGesture => self.history.begin_gesture(),
                    ToolAction::EndGesture => self.history.end_gesture(),
                    ToolAction::Repaint | ToolAction::OpenTrace(_) => {}
                }
            }
        }
    }

    #[test]
    fn clicking_places_text_where_it_was_clicked() {
        let mut h = Harness::new();
        h.tool.spec.text = "Hello".to_string();
        h.click(Point::new(30.0, 40.0), Point::new(30.0, 40.0));

        let (_, shape) = h.doc.iter().next().expect("no text placed");
        let b = shape.bounds().expect("bounds");
        assert!((b.x0 - 30.0).abs() < 1e-6, "{b:?}");
        assert!((b.y0 - 40.0).abs() < 1e-6, "{b:?}");
    }

    #[test]
    fn the_placed_text_is_selected_and_undoable_in_one_step() {
        let mut h = Harness::new();
        h.tool.spec.text = "Hi".to_string();
        h.click(Point::new(0.0, 0.0), Point::new(0.0, 0.0));

        assert_eq!(h.selection.len(), 1);
        h.history.undo(&mut h.doc);
        assert_eq!(h.doc.iter().count(), 0, "one undo did not remove it");
    }

    #[test]
    fn a_drag_does_not_place_text() {
        // Dragging on the canvas is a pan or a mis-click; dropping text at the
        // end of it is not what was asked for.
        let mut h = Harness::new();
        h.tool.spec.text = "Hello".to_string();
        h.click(Point::new(0.0, 0.0), Point::new(60.0, 60.0));
        assert_eq!(h.doc.iter().count(), 0);
    }

    #[test]
    fn empty_text_places_nothing() {
        // An empty shape is invisible and unselectable — a permanent ghost in
        // the layer list.
        let mut h = Harness::new();
        h.tool.spec.text = "   ".to_string();
        h.click(Point::new(0.0, 0.0), Point::new(0.0, 0.0));
        assert_eq!(h.doc.iter().count(), 0);
        assert!(!h.history.can_undo());
    }

    #[test]
    fn text_stays_editable_after_placement() {
        // The whole reason text is its own geometry kind rather than contours.
        let mut h = Harness::new();
        h.tool.spec.text = "Editable".to_string();
        h.click(Point::new(0.0, 0.0), Point::new(0.0, 0.0));

        let (_, shape) = h.doc.iter().next().expect("shape");
        assert_eq!(shape.text_spec().expect("is text").text, "Editable");
    }

    #[test]
    fn the_shape_is_named_after_its_text() {
        let mut h = Harness::new();
        h.tool.spec.text = "Front panel".to_string();
        h.click(Point::new(0.0, 0.0), Point::new(0.0, 0.0));

        let (_, shape) = h.doc.iter().next().expect("shape");
        assert_eq!(shape.name, "Front panel");
    }

    #[test]
    fn long_text_gets_a_short_name() {
        let long = "a".repeat(80);
        let name = preview_name(&long);
        assert!(name.chars().count() <= 25, "{name}");
        assert!(name.ends_with('…'));
    }

    #[test]
    fn a_multiline_name_uses_only_the_first_line() {
        assert_eq!(preview_name("first\nsecond"), "first");
        assert_eq!(preview_name("  \n  "), "Text");
    }
}
