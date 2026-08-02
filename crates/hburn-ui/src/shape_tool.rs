//! Drawing rectangles, ellipses and polygons.
//!
//! One tool with a shape kind rather than three tools: the gesture is identical
//! — drag out a rectangle, get the shape inscribed in it — and the modifiers
//! mean the same thing in every case. Splitting them would triple the state
//! machine to vary one constructor call.

use crate::tool::{Modifiers, Tool, ToolAction, ToolContext, ToolKey};
use hburn_doc::{AddShapes, Shape};
use hburn_geom::{BezPath, Point, Rect};

/// Which primitive the tool draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeKind {
    Rectangle,
    Ellipse,
    Polygon,
}

impl ShapeKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rectangle => "Rectangle",
            Self::Ellipse => "Ellipse",
            Self::Polygon => "Polygon",
        }
    }

    #[must_use]
    pub const fn hint(self) -> &'static str {
        match self {
            Self::Rectangle => "Drag to draw. Shift for a square, Alt from the centre.",
            Self::Ellipse => "Drag to draw. Shift for a circle, Alt from the centre.",
            Self::Polygon => "Drag to draw. Shift to keep it regular, Alt from the centre.",
        }
    }
}

/// Smallest shape the tool will create, in world millimetres.
///
/// Below this the drag was almost certainly a click, and a sub-tenth-millimetre
/// shape is invisible on the canvas but still selectable — a permanent
/// mystery obstacle for anything that lands on it.
const MIN_SIZE_MM: f64 = 0.1;

/// Draws a primitive by dragging out its bounding box.
pub struct ShapeTool {
    pub kind: ShapeKind,
    /// Sides for [`ShapeKind::Polygon`].
    pub sides: u32,
    /// Layer new shapes land on.
    pub layer: u8,
    drag: Option<Drag>,
}

#[derive(Debug, Clone, Copy)]
struct Drag {
    /// Where the button went down, in world millimetres.
    anchor: Point,
    current: Point,
}

impl ShapeTool {
    #[must_use]
    pub fn new(kind: ShapeKind) -> Self {
        Self {
            kind,
            sides: 6,
            layer: 0,
            drag: None,
        }
    }

    /// The rectangle the current drag describes, after modifiers.
    fn bounds(&self, modifiers: Modifiers) -> Option<Rect> {
        let drag = self.drag?;
        Some(drag_bounds(drag.anchor, drag.current, modifiers))
    }

    /// The path this drag would produce.
    fn path_for(&self, bounds: Rect) -> BezPath {
        match self.kind {
            ShapeKind::Rectangle => hburn_geom::rect_path(bounds),
            ShapeKind::Ellipse => hburn_geom::ellipse_path(bounds),
            ShapeKind::Polygon => hburn_geom::regular_polygon_path(bounds, self.sides, 0.0),
        }
    }
}

/// Turn a press point and a drag point into a rectangle.
///
/// Shift squares it off the longer axis rather than the shorter, so the shape
/// always covers the ground the pointer has actually crossed — squaring down
/// makes the shape shrink away from the cursor, which feels like a glitch.
/// Alt treats the press point as the centre instead of a corner.
fn drag_bounds(anchor: Point, current: Point, modifiers: Modifiers) -> Rect {
    let (mut dx, mut dy) = (current.x - anchor.x, current.y - anchor.y);

    if modifiers.shift {
        let size = dx.abs().max(dy.abs());
        dx = size.copysign(if dx == 0.0 { 1.0 } else { dx });
        dy = size.copysign(if dy == 0.0 { 1.0 } else { dy });
    }

    if modifiers.alt {
        Rect::new(anchor.x - dx, anchor.y - dy, anchor.x + dx, anchor.y + dy).abs()
    } else {
        Rect::new(anchor.x, anchor.y, anchor.x + dx, anchor.y + dy).abs()
    }
}

impl Tool for ShapeTool {
    fn name(&self) -> &'static str {
        self.kind.label()
    }

    fn on_pointer_down(&mut self, ctx: &mut ToolContext<'_>) -> Vec<ToolAction> {
        self.drag = Some(Drag {
            anchor: snapped(ctx, ctx.world),
            current: ctx.world,
        });
        vec![ToolAction::Repaint]
    }

    fn on_pointer_move(&mut self, ctx: &mut ToolContext<'_>) -> Vec<ToolAction> {
        let Some(drag) = &mut self.drag else {
            return Vec::new();
        };
        drag.current = snapped(ctx, ctx.world);
        vec![ToolAction::Repaint]
    }

    fn on_pointer_up(&mut self, ctx: &mut ToolContext<'_>) -> Vec<ToolAction> {
        let Some(drag) = self.drag.take() else {
            return Vec::new();
        };
        let bounds = drag_bounds(drag.anchor, snapped(ctx, ctx.world), ctx.modifiers);

        // A click is not a shape. Discarding rather than substituting a default
        // size: an unasked-for shape appearing under the cursor is worse than
        // nothing happening.
        if bounds.width() < MIN_SIZE_MM || bounds.height() < MIN_SIZE_MM {
            return vec![ToolAction::Repaint];
        }

        let shape = Shape::path(self.path_for(bounds))
            .with_layer(self.layer)
            .with_name(self.kind.label());

        vec![
            ToolAction::Edit(Box::new(AddShapes::new(vec![shape]))),
            // Selected so it can be sized or moved immediately, which is what
            // the numeric panel is for and what people reach for next.
            ToolAction::SelectAdded(1),
            ToolAction::Repaint,
        ]
    }

    fn on_key(&mut self, key: ToolKey, _ctx: &mut ToolContext<'_>) -> Vec<ToolAction> {
        if key == ToolKey::Escape && self.drag.take().is_some() {
            return vec![ToolAction::Repaint];
        }
        Vec::new()
    }

    fn preview(&self, modifiers: Modifiers) -> Option<BezPath> {
        let bounds = self.bounds(modifiers)?;
        (bounds.width() > 0.0 || bounds.height() > 0.0).then(|| self.path_for(bounds))
    }

    fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }
}

/// Apply grid and object snapping to a corner being dragged.
fn snapped(ctx: &ToolContext<'_>, point: Point) -> Point {
    if ctx.modifiers.ctrl {
        return point;
    }
    Point::new(
        crate::snap::snap_coordinate(point.x, &ctx.snap_targets.xs, ctx.snap, ctx.px_per_mm),
        crate::snap::snap_coordinate(point.y, &ctx.snap_targets.ys, ctx.snap, ctx.px_per_mm),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_doc::{Document, History, Selection};
    use hburn_geom::Shape as _;

    /// No fonts: this tool never shapes text, and scanning several hundred
    /// installed faces to then not use them is pure cost.
    fn fonts() -> &'static hburn_text::FontLibrary {
        static FONTS: std::sync::OnceLock<hburn_text::FontLibrary> = std::sync::OnceLock::new();
        FONTS.get_or_init(hburn_text::FontLibrary::empty)
    }

    const PLAIN: Modifiers = Modifiers {
        shift: false,
        ctrl: false,
        alt: false,
    };
    const SHIFT: Modifiers = Modifiers {
        shift: true,
        ctrl: false,
        alt: false,
    };
    const ALT: Modifiers = Modifiers {
        shift: false,
        ctrl: false,
        alt: true,
    };

    struct Harness {
        doc: Document,
        selection: Selection,
        history: History,
        tool: ShapeTool,
        snap: crate::snap::SnapSettings,
        targets: crate::snap::SnapTargets,
    }

    impl Harness {
        fn new(kind: ShapeKind) -> Self {
            Self {
                doc: Document::new(),
                selection: Selection::new(),
                history: History::new(),
                tool: ShapeTool::new(kind),
                // Off: these tests are about the drag maths, and a snap would
                // quietly round every assertion.
                snap: crate::snap::SnapSettings {
                    enabled: false,
                    ..Default::default()
                },
                targets: crate::snap::SnapTargets::default(),
            }
        }

        fn draw(&mut self, from: Point, to: Point, modifiers: Modifiers) {
            for (world, phase) in [(from, 0), (to, 1), (to, 2)] {
                let actions = {
                    let mut ctx = ToolContext {
                        doc: &self.doc,
                        selection: &mut self.selection,
                        world,
                        modifiers,
                        px_per_mm: 2.0,
                        snap: &self.snap,
                        snap_targets: &self.targets,
                        fonts: fonts(),
                    };
                    match phase {
                        0 => self.tool.on_pointer_down(&mut ctx),
                        1 => self.tool.on_pointer_move(&mut ctx),
                        _ => self.tool.on_pointer_up(&mut ctx),
                    }
                };
                self.dispatch(actions);
            }
        }

        fn dispatch(&mut self, actions: Vec<ToolAction>) {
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

        fn only_shape(&self) -> Rect {
            assert_eq!(self.doc.iter().count(), 1, "expected exactly one shape");
            self.doc
                .iter()
                .next()
                .expect("shape")
                .1
                .bounds()
                .expect("bounds")
        }
    }

    #[test]
    fn dragging_creates_a_shape_of_that_size() {
        let mut h = Harness::new(ShapeKind::Rectangle);
        h.draw(Point::new(10.0, 20.0), Point::new(50.0, 60.0), PLAIN);

        let b = h.only_shape();
        assert!((b.x0 - 10.0).abs() < 1e-6, "{b:?}");
        assert!((b.y0 - 20.0).abs() < 1e-6, "{b:?}");
        assert!((b.width() - 40.0).abs() < 1e-6, "{b:?}");
        assert!((b.height() - 40.0).abs() < 1e-6, "{b:?}");
    }

    #[test]
    fn dragging_backwards_works_the_same() {
        // Right-to-left, bottom-to-top. Nothing about the result should differ.
        let mut h = Harness::new(ShapeKind::Rectangle);
        h.draw(Point::new(50.0, 60.0), Point::new(10.0, 20.0), PLAIN);

        let b = h.only_shape();
        assert!((b.x0 - 10.0).abs() < 1e-6, "{b:?}");
        assert!((b.width() - 40.0).abs() < 1e-6, "{b:?}");
    }

    #[test]
    fn shift_squares_off_the_longer_axis() {
        // Squaring down would shrink the shape away from the cursor, which
        // reads as the tool fighting the drag.
        let mut h = Harness::new(ShapeKind::Rectangle);
        h.draw(Point::new(0.0, 0.0), Point::new(60.0, 20.0), SHIFT);

        let b = h.only_shape();
        assert!((b.width() - 60.0).abs() < 1e-6, "{b:?}");
        assert!((b.height() - 60.0).abs() < 1e-6, "{b:?}");
    }

    #[test]
    fn shift_squares_in_the_direction_of_the_drag() {
        // Dragging up-left must stay up-left, not flip across the anchor.
        let mut h = Harness::new(ShapeKind::Rectangle);
        h.draw(Point::new(100.0, 100.0), Point::new(60.0, 90.0), SHIFT);

        let b = h.only_shape();
        assert!((b.x1 - 100.0).abs() < 1e-6, "flipped: {b:?}");
        assert!((b.y1 - 100.0).abs() < 1e-6, "flipped: {b:?}");
        assert!((b.width() - 40.0).abs() < 1e-6, "{b:?}");
    }

    #[test]
    fn alt_draws_from_the_centre() {
        let mut h = Harness::new(ShapeKind::Ellipse);
        h.draw(Point::new(50.0, 50.0), Point::new(70.0, 60.0), ALT);

        let b = h.only_shape();
        assert!((b.center().x - 50.0).abs() < 1e-6, "{b:?}");
        assert!((b.center().y - 50.0).abs() < 1e-6, "{b:?}");
        assert!((b.width() - 40.0).abs() < 1e-6, "{b:?}");
        assert!((b.height() - 20.0).abs() < 1e-6, "{b:?}");
    }

    #[test]
    fn a_click_creates_nothing() {
        // Press and release without moving. A default-sized shape appearing
        // under the cursor is worse than nothing happening.
        let mut h = Harness::new(ShapeKind::Rectangle);
        h.draw(Point::new(10.0, 10.0), Point::new(10.0, 10.0), PLAIN);

        assert_eq!(h.doc.iter().count(), 0);
        assert!(!h.history.can_undo(), "a click created an undo entry");
    }

    #[test]
    fn a_hairline_drag_creates_nothing() {
        // Invisible on the canvas but still selectable: a permanent mystery
        // obstacle for anything that lands on it.
        let mut h = Harness::new(ShapeKind::Rectangle);
        h.draw(Point::new(10.0, 10.0), Point::new(10.05, 40.0), PLAIN);
        assert_eq!(h.doc.iter().count(), 0);
    }

    #[test]
    fn the_new_shape_is_selected() {
        // Drawing then immediately sizing is the normal flow; making the user
        // click what they just drew is a wasted step.
        let mut h = Harness::new(ShapeKind::Ellipse);
        h.draw(Point::new(0.0, 0.0), Point::new(30.0, 30.0), PLAIN);
        assert_eq!(h.selection.len(), 1, "new shape not selected");
    }

    #[test]
    fn drawing_is_one_undo_step() {
        let mut h = Harness::new(ShapeKind::Polygon);
        h.draw(Point::new(0.0, 0.0), Point::new(30.0, 30.0), PLAIN);

        assert_eq!(h.doc.iter().count(), 1);
        h.history.undo(&mut h.doc);
        assert_eq!(h.doc.iter().count(), 0, "one undo did not remove it");
    }

    #[test]
    fn escape_abandons_the_drag() {
        let mut h = Harness::new(ShapeKind::Rectangle);
        let mut ctx = ToolContext {
            doc: &h.doc,
            selection: &mut h.selection,
            world: Point::new(10.0, 10.0),
            modifiers: PLAIN,
            px_per_mm: 2.0,
            snap: &h.snap,
            snap_targets: &h.targets,
            fonts: fonts(),
        };
        h.tool.on_pointer_down(&mut ctx);
        assert!(h.tool.is_dragging());
        h.tool.on_key(ToolKey::Escape, &mut ctx);
        assert!(!h.tool.is_dragging());

        // And the abandoned drag must not then create a shape on release.
        let actions = h.tool.on_pointer_up(&mut ctx);
        assert!(
            actions.is_empty(),
            "cancelled drag still produced {actions:?}"
        );
    }

    #[test]
    fn a_preview_appears_while_dragging_and_not_before() {
        let mut h = Harness::new(ShapeKind::Ellipse);
        assert!(h.tool.preview(PLAIN).is_none(), "preview before any drag");

        let mut ctx = ToolContext {
            doc: &h.doc,
            selection: &mut h.selection,
            world: Point::new(0.0, 0.0),
            modifiers: PLAIN,
            px_per_mm: 2.0,
            snap: &h.snap,
            snap_targets: &h.targets,
            fonts: fonts(),
        };
        h.tool.on_pointer_down(&mut ctx);
        ctx.world = Point::new(20.0, 20.0);
        h.tool.on_pointer_move(&mut ctx);

        let preview = h.tool.preview(PLAIN).expect("no preview mid-drag");
        let b = preview.bounding_box();
        assert!((b.width() - 20.0).abs() < 0.01, "{b:?}");
    }

    #[test]
    fn the_polygon_side_count_is_honoured() {
        let mut h = Harness::new(ShapeKind::Polygon);
        h.tool.sides = 3;
        h.draw(Point::new(0.0, 0.0), Point::new(40.0, 40.0), PLAIN);

        let (_, shape) = h.doc.iter().next().expect("shape");
        let hburn_doc::Geometry::Path(path) = &shape.geometry else {
            panic!("not a path");
        };
        let corners = path
            .elements()
            .iter()
            .filter(|e| matches!(e, hburn_geom::PathEl::LineTo(_)))
            .count();
        assert_eq!(corners, 2, "a triangle has 3 vertices");
    }

    #[test]
    fn new_shapes_land_on_the_chosen_layer() {
        let mut h = Harness::new(ShapeKind::Rectangle);
        h.tool.layer = 3;
        h.draw(Point::new(0.0, 0.0), Point::new(20.0, 20.0), PLAIN);

        let (_, shape) = h.doc.iter().next().expect("shape");
        assert_eq!(shape.layer, 3);
    }
}
