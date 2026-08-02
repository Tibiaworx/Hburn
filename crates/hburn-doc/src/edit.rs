//! Undo/redo.
//!
//! Every mutation the user can make goes through an [`Edit`] rather than
//! touching the [`Document`] directly. That is the only way undo/redo stays
//! correct: a code path that mutates the document behind history's back leaves
//! the stack describing a state that no longer exists, and the next undo
//! corrupts the document rather than restoring it.
//!
//! egui gives none of this — immediate mode has no retained model to diff — so
//! the command pattern is doing real work here rather than being ceremony.

use crate::{CutSettings, Document, ImageAdjustments, Shape, ShapeId};
use hburn_geom::Affine;

/// One reversible change to the document.
///
/// `Any` is a supertrait so that [`Edit::coalesce`] can downcast and check
/// whether the incoming edit is the same kind as the one on top of the stack.
/// Merging edits of different kinds would be wrong, so the type check is load
/// bearing rather than convenience.
pub trait Edit: std::fmt::Debug + Send + std::any::Any {
    /// Perform the change.
    fn apply(&mut self, doc: &mut Document);

    /// Undo the change, restoring the previous state exactly.
    fn revert(&mut self, doc: &mut Document);

    /// Short description, for an Undo menu item.
    fn label(&self) -> String;

    /// Absorb a following edit into this one, if they belong together.
    ///
    /// This is what keeps a mouse drag from filling the undo stack with two
    /// hundred one-pixel nudges. Returns whether `next` was absorbed; if it was,
    /// the caller discards it.
    fn coalesce(&mut self, _next: &dyn Edit) -> bool {
        false
    }
}

/// Bounded undo/redo stacks.
#[derive(Debug, Default)]
pub struct History {
    undo: Vec<Box<dyn Edit>>,
    redo: Vec<Box<dyn Edit>>,
    /// Undo-stack depth when the current gesture began, if one is open.
    ///
    /// A plain "gesture is open" flag is not enough: at the start of a second
    /// drag the flag is true again while the top of the stack still belongs to
    /// the *first* drag, so the two would merge. Recording the depth lets
    /// `push` tell whether the top entry was created within this gesture.
    gesture_start: Option<usize>,
}

/// How many edits to retain.
///
/// Each transform edit is a handful of bytes, so this is cheap; the reason for
/// a bound at all is that image add/delete edits carry whole shapes.
const HISTORY_LIMIT: usize = 200;

impl History {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply an edit and record it.
    ///
    /// Doing anything new discards the redo stack — the classic linear-history
    /// model. Branching histories are more powerful and much more confusing.
    pub fn push(&mut self, doc: &mut Document, mut edit: Box<dyn Edit>) {
        edit.apply(doc);
        self.redo.clear();

        // Only merge into an entry this gesture created.
        if let Some(start) = self.gesture_start
            && self.undo.len() > start
            && let Some(top) = self.undo.last_mut()
            && top.coalesce(edit.as_ref())
        {
            return;
        }

        self.undo.push(edit);
        if self.undo.len() > HISTORY_LIMIT {
            self.undo.remove(0);
            // Trimming shifts every index down, including the gesture marker.
            if let Some(start) = self.gesture_start.as_mut() {
                *start = start.saturating_sub(1);
            }
        }
    }

    /// Begin a gesture, during which related edits merge into one entry.
    pub fn begin_gesture(&mut self) {
        self.gesture_start = Some(self.undo.len());
    }

    /// End a gesture. The next edit starts a fresh undo entry.
    pub fn end_gesture(&mut self) {
        self.gesture_start = None;
    }

    /// Undo the most recent edit. Returns whether anything happened.
    pub fn undo(&mut self, doc: &mut Document) -> bool {
        // A gesture left open would let the next edit merge into an entry the
        // user has already stepped past.
        self.gesture_start = None;
        match self.undo.pop() {
            Some(mut edit) => {
                edit.revert(doc);
                self.redo.push(edit);
                true
            }
            None => false,
        }
    }

    /// Redo the most recently undone edit. Returns whether anything happened.
    pub fn redo(&mut self, doc: &mut Document) -> bool {
        self.gesture_start = None;
        match self.redo.pop() {
            Some(mut edit) => {
                edit.apply(doc);
                self.undo.push(edit);
                true
            }
            None => false,
        }
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Label of the edit undo would reverse.
    #[must_use]
    pub fn undo_label(&self) -> Option<String> {
        self.undo.last().map(|e| e.label())
    }

    /// Label of the edit redo would replay.
    #[must_use]
    pub fn redo_label(&self) -> Option<String> {
        self.redo.last().map(|e| e.label())
    }

    /// Forget all history, e.g. after loading a new document.
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.gesture_start = None;
    }
}

/// Apply an affine transform to a set of shapes.
#[derive(Debug)]
pub struct TransformShapes {
    pub ids: Vec<ShapeId>,
    /// Accumulated transform, in world space.
    pub delta: Affine,
}

impl TransformShapes {
    #[must_use]
    pub fn new(ids: Vec<ShapeId>, delta: Affine) -> Self {
        Self { ids, delta }
    }

    /// A pure translation.
    #[must_use]
    pub fn translate(ids: Vec<ShapeId>, dx: f64, dy: f64) -> Self {
        Self::new(ids, Affine::translate((dx, dy)))
    }
}

impl Edit for TransformShapes {
    fn apply(&mut self, doc: &mut Document) {
        for &id in &self.ids {
            if let Some(shape) = doc.get_mut(id) {
                shape.transform = self.delta * shape.transform;
            }
        }
    }

    fn revert(&mut self, doc: &mut Document) {
        // Inverting the accumulated transform, rather than storing every
        // original, keeps a drag's memory cost constant no matter how far it
        // goes. A degenerate transform (scale to zero) has no inverse, which is
        // why scaling is clamped before it ever reaches here.
        let inverse = self.delta.inverse();
        for &id in &self.ids {
            if let Some(shape) = doc.get_mut(id) {
                shape.transform = inverse * shape.transform;
            }
        }
    }

    fn label(&self) -> String {
        if self.ids.len() == 1 {
            "Move".to_string()
        } else {
            format!("Move {} shapes", self.ids.len())
        }
    }

    fn coalesce(&mut self, next: &dyn Edit) -> bool {
        // Only merge with another transform over exactly the same shapes.
        // Different selections are different user intentions.
        let Some(other) = (next as &dyn std::any::Any).downcast_ref::<Self>() else {
            return false;
        };
        if other.ids != self.ids {
            return false;
        }
        self.delta = other.delta * self.delta;
        true
    }
}

/// Delete shapes, remembering enough to put them back.
#[derive(Debug)]
pub struct DeleteShapes {
    ids: Vec<ShapeId>,
    /// Removed shapes with their index in the draw order, ascending.
    removed: Vec<(usize, Shape)>,
}

impl DeleteShapes {
    #[must_use]
    pub fn new(ids: Vec<ShapeId>) -> Self {
        Self {
            ids,
            removed: Vec::new(),
        }
    }

    /// Ids the shapes have after the most recent revert.
    ///
    /// Undo re-inserts into the arena and therefore mints *new* generational
    /// keys — the old ones must stay dead, or a stale handle would resolve to a
    /// resurrected shape. Callers holding a selection need these to refresh it.
    #[must_use]
    pub fn current_ids(&self) -> &[ShapeId] {
        &self.ids
    }
}

impl Edit for DeleteShapes {
    fn apply(&mut self, doc: &mut Document) {
        self.removed.clear();
        // Record draw-order positions before removing anything, so undo can
        // restore z-order rather than dumping everything on top.
        let mut found: Vec<(usize, Shape)> = self
            .ids
            .iter()
            .filter_map(|id| {
                let index = doc.order.iter().position(|o| o == id)?;
                Some((index, doc.get(*id)?.clone()))
            })
            .collect();
        found.sort_by_key(|(index, _)| *index);

        for &id in &self.ids {
            doc.remove(id);
        }
        self.removed = found;
    }

    fn revert(&mut self, doc: &mut Document) {
        let mut restored = Vec::with_capacity(self.removed.len());
        // Ascending order so each recorded index is still valid as we go.
        // Insert into the arena directly rather than through `Document::add`,
        // which appends to the draw order; the point here is to splice each
        // shape back where it was so z-order survives the round trip.
        for (index, shape) in std::mem::take(&mut self.removed) {
            let id = doc.shapes.insert(shape);
            let at = index.min(doc.order.len());
            doc.order.insert(at, id);
            restored.push(id);
        }
        self.ids = restored;
    }

    fn label(&self) -> String {
        if self.ids.len() == 1 {
            "Delete".to_string()
        } else {
            format!("Delete {} shapes", self.ids.len())
        }
    }
}

/// Add shapes to the document.
#[derive(Debug)]
pub struct AddShapes {
    /// Shapes to insert; taken on first apply.
    pending: Vec<Shape>,
    ids: Vec<ShapeId>,
}

impl AddShapes {
    #[must_use]
    pub fn new(shapes: Vec<Shape>) -> Self {
        Self {
            pending: shapes,
            ids: Vec::new(),
        }
    }

    /// Ids of the shapes as currently inserted.
    #[must_use]
    pub fn current_ids(&self) -> &[ShapeId] {
        &self.ids
    }
}

impl Edit for AddShapes {
    fn apply(&mut self, doc: &mut Document) {
        // On redo `pending` is empty and the shapes live in `restore` instead.
        let shapes = std::mem::take(&mut self.pending);
        self.ids = shapes.into_iter().map(|s| doc.add(s)).collect();
    }

    fn revert(&mut self, doc: &mut Document) {
        self.pending = self.ids.iter().filter_map(|id| doc.remove(*id)).collect();
        self.ids.clear();
    }

    fn label(&self) -> String {
        if self.pending.len().max(self.ids.len()) == 1 {
            "Add shape".to_string()
        } else {
            "Add shapes".to_string()
        }
    }
}

/// Replace a text run's content, font or size.
///
/// Carries the resolved outline alongside the spec because shaping needs a font
/// library, which the document deliberately does not own — the caller resolves
/// it once and hands both over together, so the two can never disagree.
#[derive(Debug)]
pub struct SetText {
    id: ShapeId,
    /// The state this edit installs; swapped with the shape's on every
    /// apply/revert, which makes the two directions the same operation.
    staged: (hburn_text::TextSpec, hburn_geom::BezPath),
}

impl SetText {
    #[must_use]
    pub fn new(id: ShapeId, spec: hburn_text::TextSpec, outline: hburn_geom::BezPath) -> Self {
        Self {
            id,
            staged: (spec, outline),
        }
    }

    /// Exchange the shape's text with the staged one.
    fn swap(&mut self, doc: &mut Document) {
        let Some(shape) = doc.get_mut(self.id) else {
            return;
        };
        let Some(current) = shape.text_spec().cloned() else {
            return;
        };
        let previous_outline = match &shape.geometry {
            crate::Geometry::Text { outline, .. } => outline.clone(),
            _ => return,
        };
        let (spec, outline) = std::mem::replace(&mut self.staged, (current, previous_outline));
        shape.set_text(spec, outline);
    }
}

impl Edit for SetText {
    fn apply(&mut self, doc: &mut Document) {
        self.swap(doc);
    }

    fn revert(&mut self, doc: &mut Document) {
        self.swap(doc);
    }

    fn label(&self) -> String {
        "Edit text".to_string()
    }

    fn coalesce(&mut self, next: &dyn Edit) -> bool {
        // Typing is a stream of one-character edits; without merging, undo
        // would walk back through the text letter by letter.
        let Some(next) = (next as &dyn std::any::Any).downcast_ref::<Self>() else {
            return false;
        };
        next.id == self.id
    }
}

/// Move shapes to a different layer.
#[derive(Debug)]
pub struct SetShapeLayer {
    ids: Vec<ShapeId>,
    new_layer: u8,
    previous: Vec<u8>,
}

impl SetShapeLayer {
    #[must_use]
    pub fn new(ids: Vec<ShapeId>, layer: u8) -> Self {
        Self {
            ids,
            new_layer: layer,
            previous: Vec::new(),
        }
    }
}

impl Edit for SetShapeLayer {
    fn apply(&mut self, doc: &mut Document) {
        self.previous = self
            .ids
            .iter()
            .map(|id| doc.get(*id).map_or(0, |s| s.layer))
            .collect();
        for &id in &self.ids {
            if let Some(shape) = doc.get_mut(id) {
                shape.layer = self.new_layer;
            }
        }
    }

    fn revert(&mut self, doc: &mut Document) {
        for (&id, &layer) in self.ids.iter().zip(&self.previous) {
            if let Some(shape) = doc.get_mut(id) {
                shape.layer = layer;
            }
        }
    }

    fn label(&self) -> String {
        format!("Move to layer {:02}", self.new_layer)
    }
}

/// Put shapes into a group, or take them out of one.
///
/// Both directions are the same edit because they are the same change — a
/// group id being set or cleared. Two edit types would duplicate the revert
/// logic and give undo two labels for one concept.
#[derive(Debug)]
pub struct SetShapeGroup {
    ids: Vec<ShapeId>,
    new_group: Option<crate::GroupId>,
    previous: Vec<Option<crate::GroupId>>,
}

impl SetShapeGroup {
    /// Gather `ids` into `group`.
    #[must_use]
    pub fn group(ids: Vec<ShapeId>, group: crate::GroupId) -> Self {
        Self {
            ids,
            new_group: Some(group),
            previous: Vec::new(),
        }
    }

    /// Release `ids` from whatever group they were in.
    #[must_use]
    pub fn ungroup(ids: Vec<ShapeId>) -> Self {
        Self {
            ids,
            new_group: None,
            previous: Vec::new(),
        }
    }
}

impl Edit for SetShapeGroup {
    fn apply(&mut self, doc: &mut Document) {
        // Captured per apply rather than at construction: redo runs this again
        // after other edits may have moved shapes between groups.
        self.previous = self
            .ids
            .iter()
            .map(|id| doc.get(*id).and_then(|s| s.group))
            .collect();
        for &id in &self.ids {
            if let Some(shape) = doc.get_mut(id) {
                shape.group = self.new_group;
            }
        }
    }

    fn revert(&mut self, doc: &mut Document) {
        for (&id, &group) in self.ids.iter().zip(&self.previous) {
            if let Some(shape) = doc.get_mut(id) {
                shape.group = group;
            }
        }
    }

    fn label(&self) -> String {
        if self.new_group.is_some() {
            "Group".to_string()
        } else {
            "Ungroup".to_string()
        }
    }
}

/// Replace a layer's cut settings.
#[derive(Debug)]
pub struct SetCutSettingsEdit {
    layer: u8,
    new: Box<CutSettings>,
    previous: Option<Box<CutSettings>>,
}

impl SetCutSettingsEdit {
    #[must_use]
    pub fn new(layer: u8, settings: CutSettings) -> Self {
        Self {
            layer,
            new: Box::new(settings),
            previous: None,
        }
    }
}

impl Edit for SetCutSettingsEdit {
    fn apply(&mut self, doc: &mut Document) {
        if let Some(layer) = doc.layer_mut(self.layer) {
            self.previous = Some(Box::new(layer.settings.clone()));
            layer.settings = (*self.new).clone();
        }
    }

    fn revert(&mut self, doc: &mut Document) {
        if let (Some(layer), Some(previous)) = (doc.layer_mut(self.layer), self.previous.take()) {
            layer.settings = *previous;
        }
    }

    fn label(&self) -> String {
        format!("Cut settings, layer {:02}", self.layer)
    }

    fn coalesce(&mut self, next: &dyn Edit) -> bool {
        // Dragging a speed spinner must not fill the stack with one entry per
        // pixel of mouse movement.
        let Some(other) = (next as &dyn std::any::Any).downcast_ref::<Self>() else {
            return false;
        };
        if other.layer != self.layer {
            return false;
        }
        self.new = other.new.clone();
        true
    }
}

/// Replace an image shape's tonal adjustments.
#[derive(Debug)]
pub struct SetImageAdjustments {
    id: ShapeId,
    new: ImageAdjustments,
    previous: Option<ImageAdjustments>,
}

impl SetImageAdjustments {
    #[must_use]
    pub fn new(id: ShapeId, adjustments: ImageAdjustments) -> Self {
        Self {
            id,
            new: adjustments,
            previous: None,
        }
    }
}

impl Edit for SetImageAdjustments {
    fn apply(&mut self, doc: &mut Document) {
        if let Some(current) = doc.get_mut(self.id).and_then(Shape::adjustments_mut) {
            self.previous = Some(*current);
            *current = self.new;
        }
    }

    fn revert(&mut self, doc: &mut Document) {
        if let (Some(current), Some(previous)) = (
            doc.get_mut(self.id).and_then(Shape::adjustments_mut),
            self.previous,
        ) {
            *current = previous;
        }
    }

    fn label(&self) -> String {
        "Image adjustments".to_string()
    }

    fn coalesce(&mut self, next: &dyn Edit) -> bool {
        let Some(other) = (next as &dyn std::any::Any).downcast_ref::<Self>() else {
            return false;
        };
        if other.id != self.id {
            return false;
        }
        self.new = other.new;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_geom::{Rect, Shape as _};

    fn square_doc() -> (Document, ShapeId) {
        let mut doc = Document::new();
        let id = doc.add(Shape::path(Rect::new(0.0, 0.0, 10.0, 10.0).to_path(0.01)));
        (doc, id)
    }

    fn origin(doc: &Document, id: ShapeId) -> (f64, f64) {
        let b = doc.get(id).expect("shape").bounds().expect("bounds");
        (b.x0, b.y0)
    }

    /// Two squares, ungrouped.
    fn two_squares() -> (Document, ShapeId, ShapeId) {
        let mut doc = Document::new();
        let a = doc.add(Shape::path(Rect::new(0.0, 0.0, 10.0, 10.0).to_path(0.01)));
        let b = doc.add(Shape::path(Rect::new(20.0, 0.0, 30.0, 10.0).to_path(0.01)));
        (doc, a, b)
    }

    fn group_of(doc: &Document, id: ShapeId) -> Option<crate::GroupId> {
        doc.get(id).expect("shape").group
    }

    #[test]
    fn grouping_applies_and_undoes() {
        let (mut doc, a, b) = two_squares();
        let mut history = History::new();
        let group = doc.next_group_id();

        history.push(&mut doc, Box::new(SetShapeGroup::group(vec![a, b], group)));
        assert_eq!(group_of(&doc, a), Some(group));
        assert_eq!(group_of(&doc, b), Some(group));

        assert!(history.undo(&mut doc));
        assert_eq!(group_of(&doc, a), None, "undo left the group behind");
        assert_eq!(group_of(&doc, b), None);

        assert!(history.redo(&mut doc));
        assert_eq!(group_of(&doc, a), Some(group));
    }

    #[test]
    fn ungrouping_restores_the_previous_group_on_undo() {
        // Undoing an Ungroup has to put the shapes back in the group they were
        // in, not merely leave them ungrouped.
        let (mut doc, a, b) = two_squares();
        let mut history = History::new();
        let group = doc.next_group_id();
        history.push(&mut doc, Box::new(SetShapeGroup::group(vec![a, b], group)));

        history.push(&mut doc, Box::new(SetShapeGroup::ungroup(vec![a, b])));
        assert_eq!(group_of(&doc, a), None);

        assert!(history.undo(&mut doc));
        assert_eq!(group_of(&doc, a), Some(group), "the group was not restored");
        assert_eq!(group_of(&doc, b), Some(group));
    }

    #[test]
    fn regrouping_remembers_which_group_each_shape_left() {
        // A shape moved from one group to another must go back to its original
        // on undo — not to whichever group the other shapes came from.
        let (mut doc, a, b) = two_squares();
        let mut history = History::new();

        let first = doc.next_group_id();
        history.push(&mut doc, Box::new(SetShapeGroup::group(vec![a], first)));
        let second = doc.next_group_id();
        assert_ne!(first, second);

        history.push(&mut doc, Box::new(SetShapeGroup::group(vec![a, b], second)));
        assert!(history.undo(&mut doc));

        assert_eq!(
            group_of(&doc, a),
            Some(first),
            "a came from the first group"
        );
        assert_eq!(group_of(&doc, b), None, "b was never grouped");
    }

    #[test]
    fn the_undo_label_says_which_direction() {
        let group = crate::GroupId(0);
        assert_eq!(SetShapeGroup::group(vec![], group).label(), "Group");
        assert_eq!(SetShapeGroup::ungroup(vec![]).label(), "Ungroup");
    }

    #[test]
    fn transform_applies_and_reverts_exactly() {
        let (mut doc, id) = square_doc();
        let mut history = History::new();

        history.push(
            &mut doc,
            Box::new(TransformShapes::translate(vec![id], 25.0, 40.0)),
        );
        let (x, y) = origin(&doc, id);
        assert!((x - 25.0).abs() < 1e-9 && (y - 40.0).abs() < 1e-9);

        assert!(history.undo(&mut doc));
        let (x, y) = origin(&doc, id);
        assert!(x.abs() < 1e-9 && y.abs() < 1e-9, "undo left it at {x},{y}");

        assert!(history.redo(&mut doc));
        let (x, _) = origin(&doc, id);
        assert!((x - 25.0).abs() < 1e-9);
    }

    #[test]
    fn a_drag_collapses_to_one_undo_entry() {
        // The whole point of coalescing: without it, 200 mouse-move events
        // become 200 undo steps and Ctrl-Z becomes useless.
        let (mut doc, id) = square_doc();
        let mut history = History::new();

        history.begin_gesture();
        for _ in 0..200 {
            history.push(
                &mut doc,
                Box::new(TransformShapes::translate(vec![id], 0.5, 0.0)),
            );
        }
        history.end_gesture();

        let (x, _) = origin(&doc, id);
        assert!((x - 100.0).abs() < 1e-9, "drag ended at {x}");

        assert!(history.undo(&mut doc));
        let (x, _) = origin(&doc, id);
        assert!(
            x.abs() < 1e-9,
            "one undo should return to the start, got {x}"
        );
        assert!(!history.can_undo(), "should have been a single entry");
    }

    #[test]
    fn separate_gestures_do_not_merge() {
        let (mut doc, id) = square_doc();
        let mut history = History::new();

        for _ in 0..2 {
            history.begin_gesture();
            history.push(
                &mut doc,
                Box::new(TransformShapes::translate(vec![id], 10.0, 0.0)),
            );
            history.end_gesture();
        }

        assert!(history.undo(&mut doc));
        let (x, _) = origin(&doc, id);
        assert!((x - 10.0).abs() < 1e-9, "should undo only the second drag");
        assert!(history.can_undo());
    }

    #[test]
    fn transforms_over_different_selections_never_merge() {
        let mut doc = Document::new();
        let a = doc.add(Shape::path(Rect::new(0.0, 0.0, 10.0, 10.0).to_path(0.01)));
        let b = doc.add(Shape::path(Rect::new(50.0, 0.0, 60.0, 10.0).to_path(0.01)));
        let mut history = History::new();

        history.begin_gesture();
        history.push(
            &mut doc,
            Box::new(TransformShapes::translate(vec![a], 5.0, 0.0)),
        );
        history.push(
            &mut doc,
            Box::new(TransformShapes::translate(vec![b], 5.0, 0.0)),
        );
        history.end_gesture();

        // Different shapes are different intentions, so two entries.
        assert!(history.undo(&mut doc));
        assert!(history.undo(&mut doc));
        assert!(!history.can_undo());
    }

    #[test]
    fn delete_and_undo_restores_draw_order() {
        // Restoring a shape on top of the stack instead of where it was would
        // silently change which layer's geometry draws over which.
        let mut doc = Document::new();
        let a = doc.add(Shape::path(Rect::new(0.0, 0.0, 1.0, 1.0).to_path(0.01)).with_name("a"));
        let b = doc.add(Shape::path(Rect::new(0.0, 0.0, 1.0, 1.0).to_path(0.01)).with_name("b"));
        let c = doc.add(Shape::path(Rect::new(0.0, 0.0, 1.0, 1.0).to_path(0.01)).with_name("c"));
        let _ = (a, c);

        let mut history = History::new();
        history.push(&mut doc, Box::new(DeleteShapes::new(vec![b])));
        assert_eq!(doc.len(), 2);

        assert!(history.undo(&mut doc));
        assert_eq!(doc.len(), 3);
        let names: Vec<String> = doc.iter().map(|(_, s)| s.name.clone()).collect();
        assert_eq!(names, vec!["a", "b", "c"], "z-order not restored");
    }

    #[test]
    fn a_deleted_shape_gets_a_fresh_id_on_undo() {
        // Generational keys must not be reused: a stale handle has to stay dead
        // rather than resolving to a resurrected shape.
        let (mut doc, id) = square_doc();

        let mut edit = DeleteShapes::new(vec![id]);
        edit.apply(&mut doc);
        edit.revert(&mut doc);

        assert!(doc.get(id).is_none(), "old id resolved after resurrection");
        assert_eq!(edit.current_ids().len(), 1);
        assert!(doc.get(edit.current_ids()[0]).is_some());
    }

    #[test]
    fn add_shapes_round_trips() {
        let mut doc = Document::new();
        let mut history = History::new();
        let shape = Shape::path(Rect::new(0.0, 0.0, 10.0, 10.0).to_path(0.01));

        history.push(&mut doc, Box::new(AddShapes::new(vec![shape])));
        assert_eq!(doc.len(), 1);

        assert!(history.undo(&mut doc));
        assert_eq!(doc.len(), 0);

        assert!(history.redo(&mut doc));
        assert_eq!(doc.len(), 1, "redo did not re-add the shape");
    }

    #[test]
    fn doing_something_new_discards_the_redo_stack() {
        let (mut doc, id) = square_doc();
        let mut history = History::new();

        history.push(
            &mut doc,
            Box::new(TransformShapes::translate(vec![id], 10.0, 0.0)),
        );
        history.undo(&mut doc);
        assert!(history.can_redo());

        history.push(
            &mut doc,
            Box::new(TransformShapes::translate(vec![id], 0.0, 5.0)),
        );
        assert!(!history.can_redo(), "redo should have been discarded");
    }

    #[test]
    fn cut_settings_round_trip_and_coalesce() {
        let mut doc = Document::new();
        let mut history = History::new();
        let original = doc.layer(0).expect("layer").settings.speed;

        history.begin_gesture();
        for speed in [700.0, 800.0, 900.0] {
            let mut settings = doc.layer(0).expect("layer").settings.clone();
            settings.speed = speed;
            history.push(&mut doc, Box::new(SetCutSettingsEdit::new(0, settings)));
        }
        history.end_gesture();

        assert_eq!(doc.layer(0).expect("layer").settings.speed, 900.0);
        assert!(history.undo(&mut doc));
        assert_eq!(
            doc.layer(0).expect("layer").settings.speed,
            original,
            "a spinner drag should undo in one step"
        );
    }

    #[test]
    fn image_adjustments_round_trip() {
        let mut doc = Document::new();
        let data = crate::ImageData::new(2, 2, vec![0, 1, 2, 3], "a.png".into()).expect("valid");
        let id = doc.add_image(data, Rect::new(0.0, 0.0, 10.0, 10.0));
        let mut history = History::new();

        let mut adjusted = doc.get(id).expect("shape").adjustments().expect("image");
        adjusted.invert = true;
        history.push(&mut doc, Box::new(SetImageAdjustments::new(id, adjusted)));
        assert!(
            doc.get(id)
                .expect("shape")
                .adjustments()
                .expect("image")
                .invert
        );

        assert!(history.undo(&mut doc));
        assert!(
            !doc.get(id)
                .expect("shape")
                .adjustments()
                .expect("image")
                .invert
        );
    }

    #[test]
    fn undo_on_an_empty_history_is_a_no_op() {
        let (mut doc, _) = square_doc();
        let mut history = History::new();
        assert!(!history.undo(&mut doc));
        assert!(!history.redo(&mut doc));
    }

    #[test]
    fn the_stack_is_bounded() {
        let (mut doc, id) = square_doc();
        let mut history = History::new();
        // Not a gesture, so each is its own entry.
        for _ in 0..(HISTORY_LIMIT + 50) {
            history.push(
                &mut doc,
                Box::new(TransformShapes::translate(vec![id], 0.1, 0.0)),
            );
        }
        assert_eq!(history.undo.len(), HISTORY_LIMIT);
    }

    #[test]
    fn labels_describe_what_undo_would_do() {
        let (mut doc, id) = square_doc();
        let mut history = History::new();
        history.push(
            &mut doc,
            Box::new(TransformShapes::translate(vec![id], 1.0, 0.0)),
        );
        assert_eq!(history.undo_label().as_deref(), Some("Move"));

        history.undo(&mut doc);
        assert_eq!(history.redo_label().as_deref(), Some("Move"));
    }

    #[test]
    fn undoing_closes_an_open_gesture() {
        // Otherwise the next edit would merge into an entry the user has
        // already stepped past.
        let (mut doc, id) = square_doc();
        let mut history = History::new();

        history.begin_gesture();
        history.push(
            &mut doc,
            Box::new(TransformShapes::translate(vec![id], 10.0, 0.0)),
        );
        history.undo(&mut doc);
        history.push(
            &mut doc,
            Box::new(TransformShapes::translate(vec![id], 3.0, 0.0)),
        );

        assert!(history.undo(&mut doc));
        let (x, _) = origin(&doc, id);
        assert!(x.abs() < 1e-9, "expected a clean entry, ended at {x}");
    }
}
