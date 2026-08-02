//! Hit testing and the selection set.

use crate::{Document, Shape, ShapeId};
use hburn_geom::{MACHINE_TOLERANCE_MM, Point, Rect, flatten_bezpath};

/// What a click should do to the current selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectMode {
    /// Discard the old selection and take the new one.
    Replace,
    /// Add to the selection.
    Add,
    /// Add if absent, remove if present. The shift/ctrl-click behaviour.
    Toggle,
}

/// The set of selected shapes.
///
/// Order is preserved so that operations with an anchor — align-to-first, for
/// instance — have a stable notion of which shape was picked first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    ids: Vec<ShapeId>,
}

impl Selection {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn ids(&self) -> &[ShapeId] {
        &self.ids
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    #[must_use]
    pub fn contains(&self, id: ShapeId) -> bool {
        self.ids.contains(&id)
    }

    /// First selected shape, the anchor for align operations.
    #[must_use]
    pub fn primary(&self) -> Option<ShapeId> {
        self.ids.first().copied()
    }

    pub fn clear(&mut self) {
        self.ids.clear();
    }

    pub fn set(&mut self, ids: Vec<ShapeId>) {
        self.ids = ids;
        self.dedup();
    }

    pub fn add(&mut self, id: ShapeId) {
        if !self.ids.contains(&id) {
            self.ids.push(id);
        }
    }

    pub fn remove(&mut self, id: ShapeId) {
        self.ids.retain(|&i| i != id);
    }

    pub fn toggle(&mut self, id: ShapeId) {
        if self.contains(id) {
            self.remove(id);
        } else {
            self.add(id);
        }
    }

    /// Apply a click result according to `mode`.
    pub fn apply(&mut self, hit: Option<ShapeId>, mode: SelectMode) {
        match (hit, mode) {
            (Some(id), SelectMode::Replace) => self.set(vec![id]),
            (Some(id), SelectMode::Add) => self.add(id),
            (Some(id), SelectMode::Toggle) => self.toggle(id),
            // Clicking empty space clears, but only for a plain click —
            // shift-clicking nothing should not throw away the selection the
            // user is in the middle of building.
            (None, SelectMode::Replace) => self.clear(),
            (None, _) => {}
        }
    }

    /// Pull in every other member of any group already represented.
    ///
    /// This is what makes a group a group: clicking one member takes the whole
    /// set, so a subsequent move or scale carries all of it. Applied after
    /// [`Self::apply`] rather than inside it, because a rubber band and a click
    /// both need it and neither has the document in hand at that point.
    ///
    /// Idempotent, so calling it every frame costs nothing but a scan.
    pub fn expand_to_groups(&mut self, doc: &Document) {
        let groups: std::collections::BTreeSet<crate::GroupId> = self
            .ids
            .iter()
            .filter_map(|&id| doc.get(id)?.group)
            .collect();
        if groups.is_empty() {
            return;
        }
        for (id, shape) in doc.iter() {
            if shape.group.is_some_and(|g| groups.contains(&g)) {
                self.add(id);
            }
        }
    }

    /// Group ids represented in the selection.
    #[must_use]
    pub fn groups(&self, doc: &Document) -> Vec<crate::GroupId> {
        let mut seen: Vec<crate::GroupId> = self
            .ids
            .iter()
            .filter_map(|&id| doc.get(id)?.group)
            .collect();
        seen.sort_unstable();
        seen.dedup();
        seen
    }

    /// Drop ids that no longer exist.
    ///
    /// Undoing a deletion re-inserts shapes under *new* generational keys, so a
    /// selection held across that boundary would otherwise keep pointing at
    /// dead handles.
    pub fn retain_live(&mut self, doc: &Document) {
        self.ids.retain(|&id| doc.get(id).is_some());
    }

    fn dedup(&mut self) {
        let mut seen = std::collections::HashSet::new();
        self.ids.retain(|id| seen.insert(*id));
    }

    /// Combined bounding box of the selection.
    #[must_use]
    pub fn bounds(&self, doc: &Document) -> Option<Rect> {
        self.ids
            .iter()
            .filter_map(|&id| doc.get(id)?.bounds())
            .reduce(|a, b| a.union(b))
    }
}

impl Document {
    /// Topmost shape within `tolerance` of `point`, if any.
    ///
    /// Searches in reverse draw order so the shape drawn on top wins, which is
    /// what the user sees and therefore what they expect to grab. Locked and
    /// hidden shapes are skipped, as are shapes on hidden layers.
    #[must_use]
    pub fn hit_test(&self, point: Point, tolerance: f64) -> Option<ShapeId> {
        self.order
            .iter()
            .rev()
            .copied()
            .find(|&id| match self.get(id) {
                Some(shape) => self.is_pickable(shape) && hits(shape, point, tolerance),
                None => false,
            })
    }

    /// Every selectable shape fully inside `rect`.
    ///
    /// Fully inside, not merely touching: a rubber band that grabbed everything
    /// it brushed would make it impossible to select one shape out of a dense
    /// drawing.
    #[must_use]
    pub fn shapes_within(&self, rect: Rect) -> Vec<ShapeId> {
        self.iter()
            .filter(|(_, shape)| self.is_pickable(shape))
            .filter(|(_, shape)| {
                shape.bounds().is_some_and(|b| {
                    b.x0 >= rect.x0 && b.y0 >= rect.y0 && b.x1 <= rect.x1 && b.y1 <= rect.y1
                })
            })
            .map(|(id, _)| id)
            .collect()
    }

    /// Whether a shape can be picked: visible, unlocked, on a visible layer.
    fn is_pickable(&self, shape: &Shape) -> bool {
        shape.visible && !shape.locked && self.layer(shape.layer).is_some_and(|layer| layer.visible)
    }
}

/// Whether `point` is within `tolerance` of this shape.
fn hits(shape: &Shape, point: Point, tolerance: f64) -> bool {
    // An image is a filled region — anywhere inside it is a hit. A path is an
    // outline to cut, so only proximity to the outline counts.
    if let Some(area) = shape.image_area() {
        return point.x >= area.x0 - tolerance
            && point.x <= area.x1 + tolerance
            && point.y >= area.y0 - tolerance
            && point.y <= area.y1 + tolerance;
    }

    let path = shape.world_path();
    // Cheap reject on the bounding box before flattening.
    if let Some(bounds) = shape.bounds()
        && (point.x < bounds.x0 - tolerance
            || point.x > bounds.x1 + tolerance
            || point.y < bounds.y0 - tolerance
            || point.y > bounds.y1 + tolerance)
    {
        return false;
    }

    flatten_bezpath(&path, MACHINE_TOLERANCE_MM)
        .iter()
        .any(|poly| poly.distance_to_point(point) <= tolerance)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_geom::{Rect as GRect, Shape as _};

    fn square(x: f64, y: f64, size: f64) -> Shape {
        Shape::path(GRect::new(x, y, x + size, y + size).to_path(0.01))
    }

    /// Three squares, the first two grouped.
    fn doc_with_a_group() -> (Document, crate::GroupId, [ShapeId; 3]) {
        let mut doc = Document::new();
        let a = doc.add(square(0.0, 0.0, 10.0));
        let b = doc.add(square(20.0, 0.0, 10.0));
        let loner = doc.add(square(40.0, 0.0, 10.0));

        let group = doc.next_group_id();
        for id in [a, b] {
            doc.get_mut(id).expect("shape").group = Some(group);
        }
        (doc, group, [a, b, loner])
    }

    #[test]
    fn selecting_one_member_takes_the_whole_group() {
        // The entire point of a group: the move that follows must carry both.
        let (doc, _, [a, b, _]) = doc_with_a_group();
        let mut selection = Selection::new();
        selection.set(vec![a]);
        selection.expand_to_groups(&doc);

        assert_eq!(selection.len(), 2);
        assert!(selection.contains(a) && selection.contains(b));
    }

    #[test]
    fn expanding_leaves_ungrouped_shapes_alone() {
        let (doc, _, [_, _, loner]) = doc_with_a_group();
        let mut selection = Selection::new();
        selection.set(vec![loner]);
        selection.expand_to_groups(&doc);

        assert_eq!(selection.ids(), &[loner], "pulled in unrelated shapes");
    }

    #[test]
    fn expanding_is_idempotent() {
        // Called on every click, so a second pass must not duplicate ids.
        let (doc, _, [a, _, _]) = doc_with_a_group();
        let mut selection = Selection::new();
        selection.set(vec![a]);
        selection.expand_to_groups(&doc);
        let once = selection.clone();
        selection.expand_to_groups(&doc);

        assert_eq!(selection, once);
    }

    #[test]
    fn a_selection_spanning_two_groups_takes_both_whole() {
        let (mut doc, first, [a, _, loner]) = doc_with_a_group();
        let second = doc.next_group_id();
        assert_ne!(first, second, "a fresh id must not collide");
        doc.get_mut(loner).expect("shape").group = Some(second);
        let extra = doc.add(square(60.0, 0.0, 10.0));
        doc.get_mut(extra).expect("shape").group = Some(second);

        let mut selection = Selection::new();
        selection.set(vec![a, loner]);
        selection.expand_to_groups(&doc);

        assert_eq!(selection.len(), 4);
    }

    #[test]
    fn groups_reports_what_is_represented() {
        let (doc, group, [a, _, loner]) = doc_with_a_group();
        let mut selection = Selection::new();

        selection.set(vec![a]);
        assert_eq!(selection.groups(&doc), vec![group]);

        selection.set(vec![loner]);
        assert!(
            selection.groups(&doc).is_empty(),
            "ungrouped shapes report no group"
        );
    }

    #[test]
    fn a_new_group_id_does_not_reuse_a_live_one() {
        // Reusing the lowest free id would let a group restored by undo merge
        // into an unrelated one that had taken its number in the meantime.
        let (doc, group, _) = doc_with_a_group();
        assert!(doc.next_group_id() > group);
    }

    #[test]
    fn group_members_finds_everything_in_it() {
        let (doc, group, [a, b, _]) = doc_with_a_group();
        assert_eq!(doc.group_members(group), vec![a, b]);
    }

    #[test]
    fn clicking_an_outline_selects_it() {
        let mut doc = Document::new();
        let id = doc.add(square(0.0, 0.0, 20.0));

        assert_eq!(doc.hit_test(Point::new(0.0, 10.0), 0.5), Some(id));
        assert_eq!(doc.hit_test(Point::new(20.0, 10.0), 0.5), Some(id));
    }

    #[test]
    fn clicking_inside_an_unfilled_shape_misses() {
        // An unfilled shape on a laser canvas is a path to cut, not a region.
        let mut doc = Document::new();
        doc.add(square(0.0, 0.0, 20.0));
        assert_eq!(doc.hit_test(Point::new(10.0, 10.0), 0.5), None);
    }

    #[test]
    fn clicking_anywhere_in_an_image_selects_it() {
        // Images are filled regions, so the interior counts.
        let mut doc = Document::new();
        let data = crate::ImageData::new(2, 2, vec![0; 4], "a.png".into()).expect("valid");
        let id = doc.add_image(data, GRect::new(0.0, 0.0, 40.0, 20.0));

        assert_eq!(doc.hit_test(Point::new(20.0, 10.0), 0.5), Some(id));
        assert_eq!(doc.hit_test(Point::new(100.0, 10.0), 0.5), None);
    }

    #[test]
    fn the_topmost_shape_wins() {
        // Whatever is drawn on top is what the user sees, so it is what they
        // expect to grab.
        let mut doc = Document::new();
        let _under = doc.add(square(0.0, 0.0, 20.0));
        let over = doc.add(square(0.0, 0.0, 20.0));
        assert_eq!(doc.hit_test(Point::new(0.0, 10.0), 0.5), Some(over));
    }

    #[test]
    fn locked_and_hidden_shapes_are_not_pickable() {
        let mut doc = Document::new();
        let id = doc.add(square(0.0, 0.0, 20.0));

        doc.get_mut(id).expect("shape").locked = true;
        assert_eq!(doc.hit_test(Point::new(0.0, 10.0), 0.5), None);

        doc.get_mut(id).expect("shape").locked = false;
        doc.get_mut(id).expect("shape").visible = false;
        assert_eq!(doc.hit_test(Point::new(0.0, 10.0), 0.5), None);
    }

    #[test]
    fn shapes_on_a_hidden_layer_are_not_pickable() {
        let mut doc = Document::new();
        doc.add(square(0.0, 0.0, 20.0));
        doc.layer_mut(0).expect("layer").visible = false;
        assert_eq!(doc.hit_test(Point::new(0.0, 10.0), 0.5), None);
    }

    #[test]
    fn tolerance_scales_the_grab_radius() {
        let mut doc = Document::new();
        let id = doc.add(square(0.0, 0.0, 20.0));

        assert_eq!(doc.hit_test(Point::new(-2.0, 10.0), 0.5), None);
        assert_eq!(doc.hit_test(Point::new(-2.0, 10.0), 3.0), Some(id));
    }

    #[test]
    fn rubber_band_takes_only_fully_enclosed_shapes() {
        // Grabbing everything the band merely brushed would make it impossible
        // to pick one shape out of a dense drawing.
        let mut doc = Document::new();
        let inside = doc.add(square(10.0, 10.0, 10.0));
        let straddling = doc.add(square(45.0, 10.0, 20.0));
        let _outside = doc.add(square(200.0, 200.0, 10.0));

        let picked = doc.shapes_within(GRect::new(0.0, 0.0, 50.0, 50.0));
        assert_eq!(picked, vec![inside]);
        assert!(!picked.contains(&straddling));
    }

    #[test]
    fn selection_modes_behave() {
        let mut doc = Document::new();
        let a = doc.add(square(0.0, 0.0, 10.0));
        let b = doc.add(square(50.0, 0.0, 10.0));
        let mut selection = Selection::new();

        selection.apply(Some(a), SelectMode::Replace);
        assert_eq!(selection.ids(), &[a]);

        selection.apply(Some(b), SelectMode::Add);
        assert_eq!(selection.len(), 2);

        selection.apply(Some(b), SelectMode::Toggle);
        assert_eq!(selection.ids(), &[a], "toggle should have removed b");

        selection.apply(Some(a), SelectMode::Add);
        assert_eq!(selection.len(), 1, "adding twice must not duplicate");
    }

    #[test]
    fn clicking_empty_space_clears_only_a_plain_click() {
        let mut doc = Document::new();
        let a = doc.add(square(0.0, 0.0, 10.0));
        let mut selection = Selection::new();
        selection.set(vec![a]);

        // Shift-clicking nothing must not throw away a selection in progress.
        selection.apply(None, SelectMode::Add);
        assert_eq!(selection.len(), 1);
        selection.apply(None, SelectMode::Toggle);
        assert_eq!(selection.len(), 1);

        selection.apply(None, SelectMode::Replace);
        assert!(selection.is_empty());
    }

    #[test]
    fn selection_drops_dead_handles() {
        // Undo of a deletion re-inserts under new keys, so a stale selection
        // would otherwise point at handles that no longer resolve.
        let mut doc = Document::new();
        let a = doc.add(square(0.0, 0.0, 10.0));
        let b = doc.add(square(50.0, 0.0, 10.0));
        let mut selection = Selection::new();
        selection.set(vec![a, b]);

        doc.remove(a);
        selection.retain_live(&doc);
        assert_eq!(selection.ids(), &[b]);
    }

    #[test]
    fn selection_bounds_cover_every_member() {
        let mut doc = Document::new();
        let a = doc.add(square(0.0, 0.0, 10.0));
        let b = doc.add(square(90.0, 40.0, 10.0));
        let mut selection = Selection::new();
        selection.set(vec![a, b]);

        let bounds = selection.bounds(&doc).expect("has bounds");
        assert!(
            bounds.x0.abs() < 1e-9 && (bounds.x1 - 100.0).abs() < 1e-9,
            "{bounds:?}"
        );
        assert!((bounds.y1 - 50.0).abs() < 1e-9, "{bounds:?}");
    }

    #[test]
    fn an_empty_selection_has_no_bounds() {
        let doc = Document::new();
        assert_eq!(Selection::new().bounds(&doc), None);
    }
}
