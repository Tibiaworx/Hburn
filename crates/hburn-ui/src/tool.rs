//! Interactive canvas tools.
//!
//! egui is immediate mode: it retains no widget state between frames, so every
//! multi-frame interaction has to be an explicit state machine that the tool
//! owns. Doing that ad-hoc per tool is how a canvas becomes unmaintainable, so
//! all of them go through [`Tool`] and report what they did as
//! [`ToolAction`]s — never by mutating the document directly, which would
//! bypass undo.

use hburn_doc::{DeleteShapes, Document, Edit, SelectMode, Selection, ShapeId, TransformShapes};
use hburn_geom::{Affine, Point, Rect};

/// Modifier keys, as the tools care about them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    /// Extend the selection, and constrain drags.
    pub shift: bool,
    /// Toggle selection membership.
    pub ctrl: bool,
    /// Scale about the centre rather than the opposite corner.
    pub alt: bool,
}

impl Modifiers {
    /// How a click with these modifiers should affect the selection.
    #[must_use]
    pub fn select_mode(self) -> SelectMode {
        if self.shift {
            SelectMode::Add
        } else if self.ctrl {
            SelectMode::Toggle
        } else {
            SelectMode::Replace
        }
    }
}

/// What a tool wants done as a result of an event.
///
/// Returned rather than performed, so that every document change goes through
/// the history stack and nothing can quietly escape undo.
#[derive(Debug)]
pub enum ToolAction {
    /// Apply and record this edit.
    Edit(Box<dyn Edit>),
    /// Start merging subsequent edits into a single undo entry.
    BeginGesture,
    /// Stop merging.
    EndGesture,
    /// Redraw is needed even though nothing changed in the document.
    Repaint,
    /// Select the last `n` shapes in draw order.
    ///
    /// Creation tools cannot name what they made: ids are assigned when the
    /// edit is applied, which happens after the tool has returned. The newly
    /// added shapes are the last in draw order, so the app resolves it there.
    SelectAdded(usize),
    /// Open the trace dialog for this image.
    ///
    /// Not an [`Edit`]: the dialog is app state, and nothing changes in the
    /// document until the user presses Add.
    OpenTrace(hburn_doc::ShapeId),
}

/// Everything a tool needs to interpret an event.
pub struct ToolContext<'a> {
    pub doc: &'a Document,
    pub selection: &'a mut Selection,
    /// Pointer position in world millimetres.
    pub world: Point,
    pub modifiers: Modifiers,
    /// Current zoom, for converting screen-space tolerances to world units.
    pub px_per_mm: f64,
    pub snap: &'a crate::snap::SnapSettings,
    /// Coordinates a drag may latch onto, rebuilt when the selection changes.
    pub snap_targets: &'a crate::snap::SnapTargets,
    /// System fonts, for tools that create text.
    ///
    /// Here rather than passed through a side channel: shaping needs it at the
    /// moment of the event, and `ToolContext` is already the answer to "what
    /// does a tool need to interpret this?".
    pub fonts: &'a hburn_text::FontLibrary,
}

impl ToolContext<'_> {
    /// Convert a screen-pixel distance to world millimetres.
    pub(crate) fn world_distance(&self, pixels: f64) -> f64 {
        if self.px_per_mm > 0.0 {
            pixels / self.px_per_mm
        } else {
            pixels
        }
    }
}

/// An interactive canvas tool.
pub trait Tool {
    fn name(&self) -> &'static str;

    fn on_pointer_down(&mut self, ctx: &mut ToolContext<'_>) -> Vec<ToolAction>;
    fn on_pointer_move(&mut self, ctx: &mut ToolContext<'_>) -> Vec<ToolAction>;
    fn on_pointer_up(&mut self, ctx: &mut ToolContext<'_>) -> Vec<ToolAction>;

    /// Escape, Delete and friends.
    fn on_key(&mut self, key: ToolKey, ctx: &mut ToolContext<'_>) -> Vec<ToolAction>;

    /// Rubber-band rectangle to draw, if one is in progress.
    fn band(&self) -> Option<Rect> {
        None
    }

    /// Outline of the shape a creation tool would produce right now.
    ///
    /// Separate from [`Tool::band`] because a rectangle is not what an ellipse
    /// tool is about to make, and showing one would misrepresent the result at
    /// exactly the moment the user is judging it.
    fn preview(&self, _modifiers: Modifiers) -> Option<hburn_geom::BezPath> {
        None
    }

    /// Whether a drag is in progress, so the viewport can suppress panning.
    fn is_dragging(&self) -> bool {
        false
    }
}

/// Keys the tools respond to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKey {
    Escape,
    Delete,
    /// Arrow-key nudge, in world millimetres.
    Nudge(i8, i8),
}

/// The eight scale handles, plus rotate and move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handle {
    NorthWest,
    North,
    NorthEast,
    East,
    SouthEast,
    South,
    SouthWest,
    West,
    Rotate,
    /// Grab point at the selection's centre.
    ///
    /// Moving is done from here rather than by dragging the artwork itself. A
    /// cut path is a one-pixel line, and starting a drag on one is a coin
    /// flip — the pointer has already moved off it by the time a drag is
    /// recognised. A marker in the middle is a target you cannot miss, and it
    /// makes the rule uniform: handles transform, everywhere else selects.
    Move,
}

impl Handle {
    /// The eight scale handles.
    pub const SCALE: [Self; 8] = [
        Self::NorthWest,
        Self::North,
        Self::NorthEast,
        Self::East,
        Self::SouthEast,
        Self::South,
        Self::SouthWest,
        Self::West,
    ];

    /// Every handle. Move is tested first so it wins over anything drawn
    /// under it when a selection is small enough for them to overlap.
    pub const ALL: [Self; 10] = [
        Self::Move,
        Self::NorthWest,
        Self::North,
        Self::NorthEast,
        Self::East,
        Self::SouthEast,
        Self::South,
        Self::SouthWest,
        Self::West,
        Self::Rotate,
    ];

    /// Where this handle sits for the given selection bounds.
    ///
    /// The rotate handle floats above the box by a fixed *screen* distance, so
    /// it stays reachable at any zoom instead of disappearing into the shape.
    #[must_use]
    pub fn position(self, bounds: Rect, rotate_offset: f64) -> Point {
        let (cx, cy) = (bounds.center().x, bounds.center().y);
        match self {
            Self::NorthWest => Point::new(bounds.x0, bounds.y1),
            Self::North => Point::new(cx, bounds.y1),
            Self::NorthEast => Point::new(bounds.x1, bounds.y1),
            Self::East => Point::new(bounds.x1, cy),
            Self::SouthEast => Point::new(bounds.x1, bounds.y0),
            Self::South => Point::new(cx, bounds.y0),
            Self::SouthWest => Point::new(bounds.x0, bounds.y0),
            Self::West => Point::new(bounds.x0, cy),
            Self::Rotate => Point::new(cx, bounds.y1 + rotate_offset),
            Self::Move => Point::new(cx, cy),
        }
    }

    /// The point that stays fixed while dragging this handle.
    #[must_use]
    fn anchor(self, bounds: Rect) -> Point {
        let (cx, cy) = (bounds.center().x, bounds.center().y);
        match self {
            Self::NorthWest => Point::new(bounds.x1, bounds.y0),
            Self::North => Point::new(cx, bounds.y0),
            Self::NorthEast => Point::new(bounds.x0, bounds.y0),
            Self::East => Point::new(bounds.x0, cy),
            Self::SouthEast => Point::new(bounds.x0, bounds.y1),
            Self::South => Point::new(cx, bounds.y1),
            Self::SouthWest => Point::new(bounds.x1, bounds.y1),
            Self::West => Point::new(bounds.x1, cy),
            Self::Rotate | Self::Move => Point::new(cx, cy),
        }
    }

    /// Which axes this handle scales.
    #[must_use]
    fn axes(self) -> (bool, bool) {
        match self {
            Self::North | Self::South => (false, true),
            Self::East | Self::West => (true, false),
            Self::Rotate | Self::Move => (false, false),
            _ => (true, true),
        }
    }
}

/// Handle hit radius, in screen pixels.
const HANDLE_RADIUS_PX: f64 = 6.0;

/// How close to a shape's outline a click counts as hitting it, in screen
/// pixels.
///
/// Deliberately more generous than the handle radius. A cut path is drawn one
/// pixel wide, and asking someone to land on that exactly is unreasonable —
/// especially while starting a drag, when the pointer is already in motion.
pub const PICK_TOLERANCE_PX: f64 = 8.0;

/// How far above the selection the rotate handle floats, in screen pixels.
pub const ROTATE_OFFSET_PX: f64 = 24.0;

/// Movement needed before a press becomes a drag, in screen pixels.
///
/// Without this every click jitters the selection by a pixel, because no hand
/// presses and releases a mouse button at exactly the same coordinate.
pub(crate) const DRAG_THRESHOLD_PX: f64 = 3.0;

/// Smallest scale factor a drag may produce.
///
/// A zero scale collapses the shape *and* produces a non-invertible transform,
/// which `TransformShapes::revert` could not undo. Negative factors are fine —
/// that is mirroring — so only the magnitude is clamped.
const MIN_SCALE: f64 = 0.01;

/// Rotation snap when shift is held, in degrees.
const ROTATE_SNAP_DEGREES: f64 = 15.0;

/// What the tool is currently doing.
#[derive(Debug, Clone)]
enum DragState {
    Idle,
    /// Pressed, not yet moved far enough to count as a drag.
    Pending {
        origin: Point,
        /// The shape under the press, if any.
        hit: Option<ShapeId>,
    },
    /// Rubber-band selection.
    Band {
        origin: Point,
        current: Point,
    },
    /// Moving the selection.
    Moving {
        origin: Point,
        /// Transform applied so far, so each frame can emit only the delta.
        applied: Affine,
    },
    /// Scaling from a handle.
    Scaling {
        handle: Handle,
        start_bounds: Rect,
        applied: Affine,
    },
    /// Rotating about the selection centre.
    Rotating {
        center: Point,
        start_angle: f64,
        applied: Affine,
    },
}

/// Select, move, scale and rotate.
pub struct SelectTool {
    state: DragState,
}

impl Default for SelectTool {
    fn default() -> Self {
        Self {
            state: DragState::Idle,
        }
    }
}

impl SelectTool {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Handle under the pointer, if the selection has one there.
    #[must_use]
    pub fn handle_at(
        selection_bounds: Option<Rect>,
        world: Point,
        px_per_mm: f64,
    ) -> Option<Handle> {
        let bounds = selection_bounds?;
        if px_per_mm <= 0.0 {
            return None;
        }
        let radius = HANDLE_RADIUS_PX / px_per_mm;
        let offset = ROTATE_OFFSET_PX / px_per_mm;

        Handle::ALL.into_iter().find(|h| {
            let p = h.position(bounds, offset);
            (p - world).hypot() <= radius
        })
    }

    /// Transform for the current scaling drag.
    fn scale_transform(handle: Handle, start: Rect, world: Point, modifiers: Modifiers) -> Affine {
        // Alt scales about the centre; otherwise the opposite corner stays put,
        // which is what makes dragging a corner feel like resizing rather than
        // like moving.
        let anchor = if modifiers.alt {
            start.center()
        } else {
            handle.anchor(start)
        };
        let origin = handle.position(start, 0.0);

        let (scale_x, scale_y) = handle.axes();
        let mut sx = if scale_x {
            safe_ratio(world.x - anchor.x, origin.x - anchor.x)
        } else {
            1.0
        };
        let mut sy = if scale_y {
            safe_ratio(world.y - anchor.y, origin.y - anchor.y)
        } else {
            1.0
        };

        // Shift keeps the aspect ratio, on the axis that moved most.
        if modifiers.shift && scale_x && scale_y {
            let uniform = if sx.abs() > sy.abs() { sx } else { sy };
            sx = uniform.copysign(sx);
            sy = uniform.copysign(sy);
        }

        Affine::translate((anchor.x, anchor.y))
            * Affine::scale_non_uniform(sx, sy)
            * Affine::translate((-anchor.x, -anchor.y))
    }

    /// Emit the incremental edit that moves from `applied` to `desired`.
    ///
    /// Each frame reports only the delta, so the coalesced undo entry ends up
    /// holding the whole gesture exactly once rather than compounding it.
    fn step(ids: Vec<ShapeId>, applied: &mut Affine, desired: Affine) -> Option<Box<dyn Edit>> {
        let increment = desired * applied.inverse();
        *applied = desired;

        // Skip no-op frames so a stationary pointer does not fill the stack.
        let c = increment.as_coeffs();
        let identity = (c[0] - 1.0).abs() < 1e-12
            && c[1].abs() < 1e-12
            && c[2].abs() < 1e-12
            && (c[3] - 1.0).abs() < 1e-12
            && c[4].abs() < 1e-12
            && c[5].abs() < 1e-12;
        if identity {
            return None;
        }

        Some(Box::new(TransformShapes::new(ids, increment)))
    }
}

/// Apply an affine to a rectangle, keeping it axis-aligned.
///
/// Only correct for transforms without rotation, which is all this is used for:
/// recovering a drag's starting bounds from its accumulated translation.
fn transform_rect(transform: Affine, rect: Rect) -> Rect {
    let a = transform * Point::new(rect.x0, rect.y0);
    let b = transform * Point::new(rect.x1, rect.y1);
    Rect::new(a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y))
}

/// `numerator / denominator`, clamped away from zero and never NaN.
fn safe_ratio(numerator: f64, denominator: f64) -> f64 {
    if denominator.abs() < 1e-9 {
        return 1.0;
    }
    let ratio = numerator / denominator;
    if !ratio.is_finite() {
        return 1.0;
    }
    if ratio.abs() < MIN_SCALE {
        MIN_SCALE.copysign(if ratio == 0.0 { 1.0 } else { ratio })
    } else {
        ratio
    }
}

impl SelectTool {
    /// Advance whichever drag is in progress. No-op when idle or pending.
    fn continue_drag(&mut self, ctx: &mut ToolContext<'_>) -> Vec<ToolAction> {
        match &mut self.state {
            DragState::Idle | DragState::Pending { .. } => Vec::new(),

            DragState::Band { current, .. } => {
                *current = ctx.world;
                vec![ToolAction::Repaint]
            }

            DragState::Moving { origin, applied } => {
                let mut delta = ctx.world - *origin;
                // Shift constrains to the dominant axis.
                if ctx.modifiers.shift {
                    if delta.x.abs() > delta.y.abs() {
                        delta.y = 0.0;
                    } else {
                        delta.x = 0.0;
                    }
                }

                // Snap the *undragged* bounds by the accumulated delta, so the
                // result depends only on where the pointer is — not on the path
                // it took. Snapping the current bounds instead would compound
                // each frame's correction into a drift.
                if !ctx.modifiers.ctrl
                    && let Some(bounds) = ctx.selection.bounds(ctx.doc)
                {
                    let inverse = applied.inverse();
                    let start = transform_rect(inverse, bounds);
                    delta = crate::snap::snap_translation(
                        start,
                        delta,
                        ctx.snap_targets,
                        ctx.snap,
                        ctx.px_per_mm,
                    );
                }

                let desired = Affine::translate((delta.x, delta.y));
                Self::step(ctx.selection.ids().to_vec(), applied, desired)
                    .map(|e| vec![ToolAction::Edit(e)])
                    .unwrap_or_default()
            }

            DragState::Scaling {
                handle,
                start_bounds,
                applied,
            } => {
                // The dragged edge follows the pointer, so snapping the pointer
                // is what puts the edge on the target. Only the axes this
                // handle actually scales: the East handle ignores Y entirely,
                // and snapping it would move nothing while looking like a bug.
                let mut world = ctx.world;
                if !ctx.modifiers.ctrl {
                    let (scales_x, scales_y) = handle.axes();
                    if scales_x {
                        world.x = crate::snap::snap_coordinate(
                            world.x,
                            &ctx.snap_targets.xs,
                            ctx.snap,
                            ctx.px_per_mm,
                        );
                    }
                    if scales_y {
                        world.y = crate::snap::snap_coordinate(
                            world.y,
                            &ctx.snap_targets.ys,
                            ctx.snap,
                            ctx.px_per_mm,
                        );
                    }
                }
                let desired = Self::scale_transform(*handle, *start_bounds, world, ctx.modifiers);
                Self::step(ctx.selection.ids().to_vec(), applied, desired)
                    .map(|e| vec![ToolAction::Edit(e)])
                    .unwrap_or_default()
            }

            DragState::Rotating {
                center,
                start_angle,
                applied,
            } => {
                let current = (ctx.world.y - center.y).atan2(ctx.world.x - center.x);
                let mut angle = current - *start_angle;
                if ctx.modifiers.shift {
                    let snap = ROTATE_SNAP_DEGREES.to_radians();
                    angle = (angle / snap).round() * snap;
                }
                let desired = Affine::translate((center.x, center.y))
                    * Affine::rotate(angle)
                    * Affine::translate((-center.x, -center.y));
                Self::step(ctx.selection.ids().to_vec(), applied, desired)
                    .map(|e| vec![ToolAction::Edit(e)])
                    .unwrap_or_default()
            }
        }
    }
}

impl Tool for SelectTool {
    fn name(&self) -> &'static str {
        "Select"
    }

    fn on_pointer_down(&mut self, ctx: &mut ToolContext<'_>) -> Vec<ToolAction> {
        let bounds = ctx.selection.bounds(ctx.doc);

        // A handle takes priority over whatever shape is beneath it.
        if let Some(handle) = Self::handle_at(bounds, ctx.world, ctx.px_per_mm)
            && let Some(start) = bounds
        {
            self.state = match handle {
                Handle::Move => DragState::Moving {
                    origin: ctx.world,
                    applied: Affine::IDENTITY,
                },
                Handle::Rotate => {
                    let center = start.center();
                    DragState::Rotating {
                        center,
                        start_angle: (ctx.world.y - center.y).atan2(ctx.world.x - center.x),
                        applied: Affine::IDENTITY,
                    }
                }
                _ => DragState::Scaling {
                    handle,
                    start_bounds: start,
                    applied: Affine::IDENTITY,
                },
            };
            return vec![ToolAction::BeginGesture];
        }

        // Not a handle, so this is a selection gesture: a click picks whatever
        // is under it, a drag rubber-bands. Transforms only ever start from a
        // handle, which keeps the rule simple and means no interaction depends
        // on landing precisely on a one-pixel line.
        let tolerance = ctx.world_distance(PICK_TOLERANCE_PX);
        let hit = ctx.doc.hit_test(ctx.world, tolerance);

        self.state = DragState::Pending {
            origin: ctx.world,
            hit,
        };
        vec![ToolAction::Repaint]
    }

    fn on_pointer_move(&mut self, ctx: &mut ToolContext<'_>) -> Vec<ToolAction> {
        let mut actions = Vec::new();

        // Promote a pending press into a drag, then fall through and handle the
        // drag in this same event. Returning early here would swallow the very
        // frame that started the gesture, so a drag made of a single move event
        // would do nothing at all.
        if let DragState::Pending { origin, .. } = self.state {
            let threshold = ctx.world_distance(DRAG_THRESHOLD_PX);
            if (ctx.world - origin).hypot() < threshold {
                return actions;
            }
            self.state = DragState::Band {
                origin,
                current: ctx.world,
            };
            actions.push(ToolAction::BeginGesture);
        }

        actions.extend(self.continue_drag(ctx));
        actions
    }

    fn on_pointer_up(&mut self, ctx: &mut ToolContext<'_>) -> Vec<ToolAction> {
        let state = std::mem::replace(&mut self.state, DragState::Idle);
        match state {
            DragState::Idle => Vec::new(),

            // A press that never became a drag is a click.
            DragState::Pending { hit, .. } => {
                ctx.selection.apply(hit, ctx.modifiers.select_mode());
                // Clicking one member takes the whole group, so the move that
                // usually follows carries all of it.
                ctx.selection.expand_to_groups(ctx.doc);
                vec![ToolAction::Repaint]
            }

            DragState::Band { origin, current } => {
                let rect = Rect::from_points(origin, current);
                let found = ctx.doc.shapes_within(rect);
                match ctx.modifiers.select_mode() {
                    SelectMode::Replace => ctx.selection.set(found),
                    _ => {
                        for id in found {
                            ctx.selection.add(id);
                        }
                    }
                }
                // A band that catches part of a group takes all of it: dragging
                // half a group apart from the other half is never the intent.
                ctx.selection.expand_to_groups(ctx.doc);
                vec![ToolAction::EndGesture, ToolAction::Repaint]
            }

            DragState::Moving { .. } | DragState::Scaling { .. } | DragState::Rotating { .. } => {
                vec![ToolAction::EndGesture, ToolAction::Repaint]
            }
        }
    }

    fn on_key(&mut self, key: ToolKey, ctx: &mut ToolContext<'_>) -> Vec<ToolAction> {
        match key {
            ToolKey::Escape => {
                // Put back whatever the drag has applied so far, so an aborted
                // gesture leaves no trace rather than a half-finished one.
                let state = std::mem::replace(&mut self.state, DragState::Idle);
                let applied = match state {
                    DragState::Moving { applied, .. }
                    | DragState::Scaling { applied, .. }
                    | DragState::Rotating { applied, .. } => Some(applied),
                    _ => None,
                };
                match applied {
                    Some(applied) => vec![
                        ToolAction::Edit(Box::new(TransformShapes::new(
                            ctx.selection.ids().to_vec(),
                            applied.inverse(),
                        ))),
                        ToolAction::EndGesture,
                    ],
                    None => vec![ToolAction::Repaint],
                }
            }

            ToolKey::Delete => {
                if ctx.selection.is_empty() {
                    return Vec::new();
                }
                let ids = ctx.selection.ids().to_vec();
                ctx.selection.clear();
                vec![ToolAction::Edit(Box::new(DeleteShapes::new(ids)))]
            }

            ToolKey::Nudge(dx, dy) => {
                if ctx.selection.is_empty() {
                    return Vec::new();
                }
                // A larger step with shift, the usual convention.
                let step = if ctx.modifiers.shift { 10.0 } else { 1.0 };
                vec![ToolAction::Edit(Box::new(TransformShapes::translate(
                    ctx.selection.ids().to_vec(),
                    f64::from(dx) * step,
                    f64::from(dy) * step,
                )))]
            }
        }
    }

    fn band(&self) -> Option<Rect> {
        match &self.state {
            DragState::Band { origin, current } => Some(Rect::from_points(*origin, *current)),
            _ => None,
        }
    }

    fn is_dragging(&self) -> bool {
        !matches!(self.state, DragState::Idle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_doc::{History, Shape};
    use hburn_geom::{Shape as _, Vec2};

    fn doc_with_two() -> (Document, ShapeId, ShapeId) {
        let mut doc = Document::new();
        let a = doc.add(Shape::path(Rect::new(0.0, 0.0, 20.0, 20.0).to_path(0.01)));
        let b = doc.add(Shape::path(Rect::new(50.0, 0.0, 70.0, 20.0).to_path(0.01)));
        (doc, a, b)
    }

    /// Run a tool interaction, applying its actions to a real history stack.
    struct Harness {
        doc: Document,
        selection: Selection,
        history: History,
        tool: SelectTool,
        snap: crate::snap::SnapSettings,
        snap_targets: crate::snap::SnapTargets,
    }

    impl Harness {
        fn new(doc: Document) -> Self {
            Self {
                doc,
                selection: Selection::new(),
                history: History::new(),
                tool: SelectTool::new(),
                // Off by default in tests: every assertion here is about the
                // transform maths, and a snap would quietly round the answers.
                snap: crate::snap::SnapSettings {
                    enabled: false,
                    ..Default::default()
                },
                snap_targets: crate::snap::SnapTargets::default(),
            }
        }

        fn run(&mut self, world: Point, modifiers: Modifiers, phase: Phase) {
            let actions = {
                let mut ctx = ToolContext {
                    doc: &self.doc,
                    selection: &mut self.selection,
                    world,
                    modifiers,
                    px_per_mm: 2.0,
                    snap: &self.snap,
                    snap_targets: &self.snap_targets,
                    fonts: fonts(),
                };
                match phase {
                    Phase::Down => self.tool.on_pointer_down(&mut ctx),
                    Phase::Move => self.tool.on_pointer_move(&mut ctx),
                    Phase::Up => self.tool.on_pointer_up(&mut ctx),
                }
            };
            self.dispatch(actions);
        }

        fn key(&mut self, key: ToolKey, modifiers: Modifiers) {
            let actions = {
                let mut ctx = ToolContext {
                    doc: &self.doc,
                    selection: &mut self.selection,
                    world: Point::new(0.0, 0.0),
                    modifiers,
                    px_per_mm: 2.0,
                    snap: &self.snap,
                    snap_targets: &self.snap_targets,
                    fonts: fonts(),
                };
                self.tool.on_key(key, &mut ctx)
            };
            self.dispatch(actions);
        }

        fn dispatch(&mut self, actions: Vec<ToolAction>) {
            for action in actions {
                match action {
                    ToolAction::Edit(edit) => self.history.push(&mut self.doc, edit),
                    ToolAction::BeginGesture => self.history.begin_gesture(),
                    ToolAction::EndGesture => self.history.end_gesture(),
                    ToolAction::SelectAdded(_) | ToolAction::Repaint | ToolAction::OpenTrace(_) => {
                    }
                }
            }
        }

        /// Turn snapping on, targeting only the unselected shapes.
        ///
        /// Grid and bed are left off so a test asserts against one known target
        /// rather than whichever of three happened to be nearest.
        fn with_shape_snapping(mut self) -> Self {
            self.snap = crate::snap::SnapSettings {
                enabled: true,
                to_grid: false,
                to_bed: false,
                to_shapes: true,
                ..Default::default()
            };
            self.rebuild_snap_targets();
            self
        }

        fn rebuild_snap_targets(&mut self) {
            self.snap_targets = crate::snap::SnapTargets::build(
                &self.doc,
                &self.selection,
                Rect::new(0.0, 0.0, 400.0, 300.0),
                &self.snap,
            );
        }

        /// World position of the move marker for the current selection.
        fn move_marker(&self) -> Point {
            let bounds = self.selection.bounds(&self.doc).expect("selection bounds");
            Handle::Move.position(bounds, 0.0)
        }

        fn bounds_of(&self, id: ShapeId) -> Rect {
            self.doc.get(id).expect("shape").bounds().expect("bounds")
        }
    }

    #[derive(Clone, Copy)]
    enum Phase {
        Down,
        Move,
        Up,
    }

    /// No fonts: the select tool never shapes text, and scanning several
    /// hundred installed faces to then not use them is pure cost.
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
    const CTRL: Modifiers = Modifiers {
        shift: false,
        ctrl: true,
        alt: false,
    };

    /// Drag the selection's move marker by `offset`, in `steps` move events.
    ///
    /// Returns the marker's starting position so callers can compute where the
    /// pointer ended up.
    fn drag_selection(h: &mut Harness, offset: Vec2, steps: u32, modifiers: Modifiers) -> Point {
        let grab = h.move_marker();
        h.run(grab, modifiers, Phase::Down);
        for step in 1..=steps {
            let t = f64::from(step) / f64::from(steps);
            h.run(grab + offset * t, modifiers, Phase::Move);
        }
        h.run(grab + offset, modifiers, Phase::Up);
        grab
    }

    /// 2 px/mm and an 8px threshold, so a snap reaches 4mm.
    ///
    /// `a` is 0..20 and `b` starts at x=50, so moving `a` right by 28.5mm puts
    /// its right edge at 48.5 — 1.5mm short, within reach.
    const NEAR_MISS: f64 = 28.5;

    #[test]
    fn a_near_miss_drag_lands_flush_against_the_other_shape() {
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);
        let mut h = h.with_shape_snapping();

        drag_selection(&mut h, Vec2::new(NEAR_MISS, 0.0), 5, PLAIN);

        // Flush, not merely close: the gap is what the snap exists to remove.
        assert!(
            (h.bounds_of(a).x1 - 50.0).abs() < 1e-9,
            "did not snap: {:?}",
            h.bounds_of(a)
        );
    }

    #[test]
    fn ctrl_suspends_snapping() {
        // Sometimes 48.5 is the number you actually wanted.
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);
        let mut h = h.with_shape_snapping();

        drag_selection(&mut h, Vec2::new(NEAR_MISS, 0.0), 5, CTRL);

        assert!(
            (h.bounds_of(a).x1 - (20.0 + NEAR_MISS)).abs() < 1e-9,
            "ctrl did not suspend the snap: {:?}",
            h.bounds_of(a)
        );
    }

    #[test]
    fn dragging_through_a_snap_and_out_again_leaves_no_residue() {
        // The regression this guards: correcting the *current* bounds each frame
        // bakes every frame's correction into the next one, so a drag that
        // brushes past a target arrives permanently offset by 1.5mm.
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);
        let mut h = h.with_shape_snapping();

        let grab = h.move_marker();
        h.run(grab, PLAIN, Phase::Down);
        // Pass through the snap zone...
        h.run(grab + Vec2::new(NEAR_MISS, 0.0), PLAIN, Phase::Move);
        // ...then well clear of every target.
        h.run(grab + Vec2::new(200.0, 0.0), PLAIN, Phase::Move);
        h.run(grab + Vec2::new(200.0, 0.0), PLAIN, Phase::Up);

        assert!(
            (h.bounds_of(a).x0 - 200.0).abs() < 1e-9,
            "snap residue carried out of the zone: {:?}",
            h.bounds_of(a)
        );
    }

    #[test]
    fn dragging_a_handle_snaps_the_edge_it_moves() {
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);
        let mut h = h.with_shape_snapping();

        // Drag a's East handle out to 48.5 — 1.5mm short of b's left edge.
        let bounds = h.bounds_of(a);
        let grab = Handle::East.position(bounds, 0.0);
        h.run(grab, PLAIN, Phase::Down);
        h.run(Point::new(48.5, grab.y), PLAIN, Phase::Move);
        h.run(Point::new(48.5, grab.y), PLAIN, Phase::Up);

        assert!(
            (h.bounds_of(a).x1 - 50.0).abs() < 1e-9,
            "resize did not snap: {:?}",
            h.bounds_of(a)
        );
        // The anchored edge must not have moved: a resize is not a move.
        assert!(
            (h.bounds_of(a).x0 - 0.0).abs() < 1e-9,
            "anchor drifted: {:?}",
            h.bounds_of(a)
        );
    }

    #[test]
    fn a_side_handle_ignores_the_axis_it_does_not_scale() {
        // The East handle only moves X. Snapping its Y would change nothing
        // while still consuming the drag, which reads as a stuck handle.
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);
        let mut h = h.with_shape_snapping();
        let before = h.bounds_of(a);

        let grab = Handle::East.position(before, 0.0);
        // Pointer well off in Y, close to b's y1 = 20.
        h.run(grab, PLAIN, Phase::Down);
        h.run(Point::new(40.0, 18.5), PLAIN, Phase::Move);
        h.run(Point::new(40.0, 18.5), PLAIN, Phase::Up);

        let after = h.bounds_of(a);
        assert!(
            (after.y0 - before.y0).abs() < 1e-9 && (after.y1 - before.y1).abs() < 1e-9,
            "East handle changed height: {before:?} -> {after:?}"
        );
    }

    #[test]
    fn a_shape_does_not_snap_to_itself() {
        // Its own edges sit exactly under it, so if the selection contributed
        // targets every small drag would be pulled straight back to zero and
        // the shape could not be nudged at all.
        //
        // The document holds *only* the selected shape, so a self-snap is the
        // one thing that could move it off the expected position.
        let mut doc = Document::new();
        let a = doc.add(Shape::path(Rect::new(0.0, 0.0, 20.0, 20.0).to_path(0.01)));
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);
        let mut h = h.with_shape_snapping();
        assert!(
            h.snap_targets.xs.is_empty() && h.snap_targets.ys.is_empty(),
            "the selection offered itself as a target"
        );

        // 2mm — inside the 4mm snap radius, so a self-snap would swallow it.
        drag_selection(&mut h, Vec2::new(0.0, 2.0), 3, PLAIN);

        assert!(
            (h.bounds_of(a).y0 - 2.0).abs() < 1e-9,
            "pinned by its own edges: {:?}",
            h.bounds_of(a)
        );
    }

    #[test]
    fn clicking_an_outline_selects_it() {
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);

        h.run(Point::new(0.0, 10.0), PLAIN, Phase::Down);
        h.run(Point::new(0.0, 10.0), PLAIN, Phase::Up);
        assert_eq!(h.selection.ids(), &[a]);
    }

    #[test]
    fn clicking_empty_space_clears_the_selection() {
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);

        h.run(Point::new(300.0, 300.0), PLAIN, Phase::Down);
        h.run(Point::new(300.0, 300.0), PLAIN, Phase::Up);
        assert!(h.selection.is_empty());
    }

    #[test]
    fn a_press_that_barely_moves_is_a_click_not_a_drag() {
        // No hand presses and releases at exactly one coordinate, so without a
        // threshold every click would nudge the selection.
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        let before = h.bounds_of(a);

        h.run(Point::new(0.0, 10.0), PLAIN, Phase::Down);
        h.run(Point::new(0.2, 10.1), PLAIN, Phase::Move);
        h.run(Point::new(0.2, 10.1), PLAIN, Phase::Up);

        assert_eq!(h.bounds_of(a), before, "a click moved the shape");
        assert_eq!(h.selection.ids(), &[a]);
        assert!(!h.history.can_undo(), "a click created an undo entry");
    }

    #[test]
    fn dragging_a_selected_shape_moves_it_in_one_undo_step() {
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);

        h.selection.set(vec![a]);
        let grab = h.move_marker();
        h.run(grab, PLAIN, Phase::Down);
        // Several move events, as a real drag produces.
        for step in 1..=10 {
            h.run(
                Point::new(grab.x + f64::from(step) * 3.0, grab.y),
                PLAIN,
                Phase::Move,
            );
        }
        h.run(Point::new(grab.x + 30.0, grab.y), PLAIN, Phase::Up);

        let after = h.bounds_of(a);
        assert!((after.x0 - 30.0).abs() < 1e-6, "moved to {:?}", after);

        assert!(h.history.undo(&mut h.doc));
        let restored = h.bounds_of(a);
        assert!(restored.x0.abs() < 1e-6, "one undo should restore it fully");
        assert!(!h.history.can_undo(), "drag should be a single entry");
    }

    #[test]
    fn shift_constrains_a_move_to_one_axis() {
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);

        h.selection.set(vec![a]);
        let grab = h.move_marker();
        h.run(grab, PLAIN, Phase::Down);
        h.run(Point::new(grab.x + 30.0, grab.y + 8.0), SHIFT, Phase::Move);
        h.run(Point::new(grab.x + 30.0, grab.y + 8.0), SHIFT, Phase::Up);

        let after = h.bounds_of(a);
        assert!((after.x0 - 30.0).abs() < 1e-6, "{after:?}");
        assert!(after.y0.abs() < 1e-6, "Y should not have moved: {after:?}");
    }

    #[test]
    fn dragging_empty_space_rubber_bands() {
        let (doc, a, b) = doc_with_two();
        let mut h = Harness::new(doc);

        h.run(Point::new(-10.0, -10.0), PLAIN, Phase::Down);
        h.run(Point::new(30.0, 30.0), PLAIN, Phase::Move);
        assert!(h.tool.band().is_some(), "no band while dragging");
        h.run(Point::new(30.0, 30.0), PLAIN, Phase::Up);

        assert_eq!(
            h.selection.ids(),
            &[a],
            "band should take only the enclosed shape"
        );
        assert!(!h.selection.contains(b));
        assert!(h.tool.band().is_none(), "band should clear on release");
    }

    #[test]
    fn a_corner_handle_scales_about_the_opposite_corner() {
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);

        // Grab the north-east corner of the 0..20 box and drag it to 40,40.
        let handle = Handle::NorthEast.position(h.bounds_of(a), 0.0);
        h.run(handle, PLAIN, Phase::Down);
        h.run(Point::new(40.0, 40.0), PLAIN, Phase::Move);
        h.run(Point::new(40.0, 40.0), PLAIN, Phase::Up);

        let after = h.bounds_of(a);
        assert!(
            after.x0.abs() < 1e-6 && after.y0.abs() < 1e-6,
            "anchor moved: {after:?}"
        );
        assert!((after.width() - 40.0).abs() < 1e-6, "{after:?}");
        assert!((after.height() - 40.0).abs() < 1e-6, "{after:?}");
    }

    #[test]
    fn an_edge_handle_scales_only_one_axis() {
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);

        let handle = Handle::East.position(h.bounds_of(a), 0.0);
        h.run(handle, PLAIN, Phase::Down);
        h.run(Point::new(60.0, 10.0), PLAIN, Phase::Move);
        h.run(Point::new(60.0, 10.0), PLAIN, Phase::Up);

        let after = h.bounds_of(a);
        assert!((after.width() - 60.0).abs() < 1e-6, "{after:?}");
        assert!(
            (after.height() - 20.0).abs() < 1e-6,
            "height changed: {after:?}"
        );
    }

    #[test]
    fn scaling_cannot_collapse_a_shape_to_nothing() {
        // A zero scale is not invertible, so TransformShapes::revert could not
        // undo it — the shape would be gone for good.
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);

        let handle = Handle::NorthEast.position(h.bounds_of(a), 0.0);
        h.run(handle, PLAIN, Phase::Down);
        // Drag the handle exactly onto its anchor.
        h.run(Point::new(0.0, 0.0), PLAIN, Phase::Move);
        h.run(Point::new(0.0, 0.0), PLAIN, Phase::Up);

        let after = h.bounds_of(a);
        assert!(
            after.width() > 0.0 && after.height() > 0.0,
            "collapsed: {after:?}"
        );

        assert!(h.history.undo(&mut h.doc));
        let restored = h.bounds_of(a);
        assert!(
            (restored.width() - 20.0).abs() < 1e-6,
            "undo failed: {restored:?}"
        );
    }

    #[test]
    fn rotating_preserves_size_and_undoes_cleanly() {
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);

        let bounds = h.bounds_of(a);
        let handle = Handle::Rotate.position(bounds, ROTATE_OFFSET_PX / 2.0);
        h.run(handle, PLAIN, Phase::Down);
        // Quarter turn: from straight up to straight right of the centre.
        let center = bounds.center();
        h.run(Point::new(center.x + 40.0, center.y), PLAIN, Phase::Move);
        h.run(Point::new(center.x + 40.0, center.y), PLAIN, Phase::Up);

        let after = h.bounds_of(a);
        assert!(
            (after.width() - 20.0).abs() < 1e-6 && (after.height() - 20.0).abs() < 1e-6,
            "rotation changed the size: {after:?}"
        );

        assert!(h.history.undo(&mut h.doc));
        assert_eq!(h.bounds_of(a), bounds, "rotation did not undo cleanly");
    }

    #[test]
    fn escape_abandons_a_drag_without_a_trace() {
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        let before = h.bounds_of(a);

        h.selection.set(vec![a]);
        h.run(h.move_marker(), PLAIN, Phase::Down);
        h.run(Point::new(80.0, 60.0), PLAIN, Phase::Move);
        h.key(ToolKey::Escape, PLAIN);

        let after = h.bounds_of(a);
        assert!(
            (after.x0 - before.x0).abs() < 1e-6 && (after.y0 - before.y0).abs() < 1e-6,
            "escape left the shape at {after:?}"
        );
        assert!(!h.tool.is_dragging());
    }

    #[test]
    fn delete_removes_the_selection_and_undo_brings_it_back() {
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);

        h.key(ToolKey::Delete, PLAIN);
        assert_eq!(h.doc.len(), 1);
        assert!(h.selection.is_empty());

        assert!(h.history.undo(&mut h.doc));
        assert_eq!(h.doc.len(), 2);
    }

    #[test]
    fn arrow_keys_nudge_by_a_millimetre_and_shift_by_ten() {
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);

        h.key(ToolKey::Nudge(1, 0), PLAIN);
        assert!((h.bounds_of(a).x0 - 1.0).abs() < 1e-6);

        h.key(ToolKey::Nudge(0, 1), SHIFT);
        assert!((h.bounds_of(a).y0 - 10.0).abs() < 1e-6);
    }

    #[test]
    fn the_move_marker_sits_at_the_selection_centre() {
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);

        let marker = h.move_marker();
        let bounds = h.bounds_of(a);
        assert!(
            (marker.x - bounds.center().x).abs() < 1e-9
                && (marker.y - bounds.center().y).abs() < 1e-9,
            "marker at {marker:?} for bounds {bounds:?}"
        );
    }

    #[test]
    fn dragging_artwork_bands_rather_than_moving_it() {
        // Transforms only ever start from a handle. Dragging from the artwork
        // itself was unreliable — a cut path is a one-pixel line and the
        // pointer has already left it by the time a drag is recognised — so it
        // now does the one thing that cannot be ambiguous: select.
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);
        let before = h.bounds_of(a);

        // Start on a's top edge, clear of the corner and midpoint handles.
        h.run(Point::new(5.0, 20.0), PLAIN, Phase::Down);
        h.run(Point::new(200.0, 200.0), PLAIN, Phase::Move);
        assert!(h.tool.band().is_some(), "should have started a band");
        h.run(Point::new(200.0, 200.0), PLAIN, Phase::Up);

        assert_eq!(h.bounds_of(a), before, "artwork drag must not move it");
    }

    #[test]
    fn clicking_still_selects_without_moving() {
        // The marker only exists once something is selected, so a plain click
        // has to remain the way to select in the first place.
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        let before = h.bounds_of(a);

        h.run(Point::new(0.0, 10.0), PLAIN, Phase::Down);
        h.run(Point::new(0.0, 10.0), PLAIN, Phase::Up);

        assert_eq!(h.selection.ids(), &[a]);
        assert_eq!(h.bounds_of(a), before);
        assert!(!h.history.can_undo(), "selecting is not an edit");
    }

    #[test]
    fn the_marker_wins_over_a_scale_handle_on_a_tiny_selection() {
        // Shrink far enough and the centre coincides with the corners. Move is
        // tested first precisely so the common action stays reachable.
        let mut doc = Document::new();
        let tiny = doc.add(Shape::path(Rect::new(0.0, 0.0, 0.5, 0.5).to_path(0.01)));
        let mut h = Harness::new(doc);
        h.selection.set(vec![tiny]);

        let bounds = h.bounds_of(tiny);
        assert_eq!(
            SelectTool::handle_at(Some(bounds), bounds.center(), 2.0),
            Some(Handle::Move)
        );
    }

    #[test]
    fn dragging_a_multi_selection_moves_all_of_it() {
        // Pressing an already-selected shape must not reduce the selection to
        // that one shape, or multi-shape drags would be impossible.
        let (doc, a, b) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a, b]);

        let grab = h.move_marker();
        h.run(grab, PLAIN, Phase::Down);
        assert_eq!(h.selection.len(), 2, "press collapsed the selection");

        h.run(Point::new(grab.x + 25.0, grab.y), PLAIN, Phase::Move);
        h.run(Point::new(grab.x + 25.0, grab.y), PLAIN, Phase::Up);

        assert!(
            (h.bounds_of(a).x0 - 25.0).abs() < 1e-6,
            "a at {:?}",
            h.bounds_of(a)
        );
        assert!(
            (h.bounds_of(b).x0 - 75.0).abs() < 1e-6,
            "b at {:?}",
            h.bounds_of(b)
        );
    }

    #[test]
    fn a_handle_takes_priority_over_the_shape_beneath_it() {
        // Handles sit on the selection's edge, which is exactly where the
        // shape's own outline is. If the shape won, the edge handles would be
        // unreachable and only corners would work.
        let (doc, a, _) = doc_with_two();
        let mut h = Harness::new(doc);
        h.selection.set(vec![a]);

        // The west handle of a 0..20 box sits at (0, 10) — right on the
        // outline, so a hit test would find the shape there too.
        h.run(Point::new(0.0, 10.0), PLAIN, Phase::Down);
        h.run(Point::new(-20.0, 10.0), PLAIN, Phase::Move);
        h.run(Point::new(-20.0, 10.0), PLAIN, Phase::Up);

        let after = h.bounds_of(a);
        assert!(
            (after.width() - 40.0).abs() < 1e-6,
            "should have scaled: {after:?}"
        );
        assert!(
            (after.x1 - 20.0).abs() < 1e-6,
            "east edge should be pinned: {after:?}"
        );
    }

    #[test]
    fn shift_click_extends_the_selection() {
        let (doc, a, b) = doc_with_two();
        let mut h = Harness::new(doc);

        h.run(Point::new(0.0, 10.0), PLAIN, Phase::Down);
        h.run(Point::new(0.0, 10.0), PLAIN, Phase::Up);
        h.run(Point::new(50.0, 10.0), SHIFT, Phase::Down);
        h.run(Point::new(50.0, 10.0), SHIFT, Phase::Up);

        assert_eq!(h.selection.len(), 2);
        assert!(h.selection.contains(a) && h.selection.contains(b));
    }

    #[test]
    fn handles_are_only_found_near_the_selection() {
        let bounds = Rect::new(0.0, 0.0, 20.0, 20.0);
        assert_eq!(
            SelectTool::handle_at(Some(bounds), Point::new(20.0, 20.0), 2.0),
            Some(Handle::NorthEast)
        );
        assert_eq!(
            SelectTool::handle_at(Some(bounds), Point::new(10.0, 10.0), 2.0),
            Some(Handle::Move),
            "the centre is the move marker"
        );
        assert_eq!(
            SelectTool::handle_at(Some(bounds), Point::new(5.0, 5.0), 2.0),
            None,
            "open space inside the box is not a handle"
        );
        assert_eq!(SelectTool::handle_at(None, Point::new(0.0, 0.0), 2.0), None);
    }

    #[test]
    fn handle_hit_radius_follows_zoom() {
        // Handles are a fixed size on screen, so their world-space radius has
        // to shrink as you zoom in or they would swallow the whole shape.
        let bounds = Rect::new(0.0, 0.0, 20.0, 20.0);
        let near_corner = Point::new(22.0, 22.0);
        assert!(
            SelectTool::handle_at(Some(bounds), near_corner, 1.0).is_some(),
            "should hit when zoomed out"
        );
        assert!(
            SelectTool::handle_at(Some(bounds), near_corner, 50.0).is_none(),
            "should miss when zoomed in"
        );
    }
}
