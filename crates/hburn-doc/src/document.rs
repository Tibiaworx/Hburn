//! The document: shapes, layers, and the operations over them.

use crate::image::ImageData;
use crate::layer::{Layer, default_layers};
use hburn_geom::{Affine, BezPath, Point, Rect, Shape as _};
use serde::{Deserialize, Serialize};
use slotmap::{SlotMap, new_key_type};

new_key_type! {
    /// Stable handle to a shape.
    ///
    /// Generational, not a bare index. Undo/redo resurrects deleted shapes, and
    /// a plain `usize` would silently alias a resurrected slot to an unrelated
    /// shape — the sort of bug that shows up as one object mysteriously
    /// inheriting another's cut settings.
    pub struct ShapeId;
}

new_key_type! {
    /// Stable handle to an image's pixels.
    pub struct ImageId;
}

/// What a shape actually is.
///
/// Images stay *live*: the source pixels and the adjustment parameters are held
/// separately and only combined at toolpath time, so contrast, dither mode and
/// inversion stay re-tunable without reimporting. Text joins this in M6 on the
/// same principle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Geometry {
    Path(BezPath),
    Image {
        /// Reference into [`Document::images`].
        ///
        /// Pixels live once in the document rather than inside each shape, so
        /// duplicating an image costs a handle instead of another copy of a
        /// multi-megabyte buffer — in memory and in the saved project.
        image: ImageId,
        /// Tonal adjustments, applied before dithering. Per-shape, so two
        /// copies of one photo can be tuned differently.
        adjustments: ImageAdjustments,
    },
    /// Live text, still editable as a string.
    ///
    /// The outline is a cache, not the source of truth, and is deliberately not
    /// serialized: fonts differ between machines, so a project opened elsewhere
    /// must re-shape against whatever is installed there rather than replay
    /// contours from a font that is missing. [`Document::rebuild_text`] does
    /// that after loading.
    Text {
        spec: hburn_text::TextSpec,
        #[serde(skip)]
        outline: BezPath,
    },
}

/// Tonal adjustments for an image.
///
/// Mirrors `hburn_raster::Adjustments`. Duplicated rather than shared because
/// `hburn-raster` depends on this crate, not the other way round — and
/// inverting that just to share four numbers would drag image decoding into the
/// document model.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ImageAdjustments {
    /// `-1.0..=1.0`, added to normalized brightness.
    pub brightness: f32,
    /// `-1.0..=1.0`. Positive pushes tones away from mid-grey.
    pub contrast: f32,
    /// `0.1..=5.0`. Below 1 darkens midtones, above 1 lightens them.
    pub gamma: f32,
    /// Swap black and white.
    pub invert: bool,
}

impl Default for ImageAdjustments {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 0.0,
            gamma: 1.0,
            invert: false,
        }
    }
}

/// One object in the document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shape {
    pub geometry: Geometry,
    /// Local-to-world transform. Geometry is stored untransformed so that
    /// scaling a shape never accumulates rounding into its control points.
    pub transform: Affine,
    /// Which layer's cut settings apply.
    pub layer: u8,
    pub name: String,
    pub visible: bool,
    /// Locked shapes are drawn but cannot be selected or edited.
    pub locked: bool,
    /// Which group this shape belongs to, if any.
    ///
    /// Groups are flat and stored per shape rather than as a tree of container
    /// nodes. That is a deliberate limit: it gives the behaviour that matters —
    /// clicking any member selects them all, and transforms already operate on
    /// a selection, so moving and scaling a group needs no new code — without
    /// the transform hierarchy a nested model would require. Nesting can be
    /// added later without invalidating anything saved in the meantime.
    ///
    /// `serde(default)` so projects written before groups existed still load;
    /// their shapes simply arrive ungrouped.
    #[serde(default)]
    pub group: Option<GroupId>,
}

/// Identifies a set of shapes that select and move together.
///
/// Only unique within one document. Allocated by [`Document::next_group_id`],
/// which derives it from what is already in use rather than from a counter —
/// a counter would be one more thing to serialize and to keep correct across
/// undo, and grouping is rare enough that the scan costs nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GroupId(pub u32);

impl Shape {
    /// A path shape on layer 0 with an identity transform.
    #[must_use]
    pub fn path(path: BezPath) -> Self {
        Self {
            geometry: Geometry::Path(path),
            transform: Affine::IDENTITY,
            layer: 0,
            name: String::new(),
            visible: true,
            locked: false,
            group: None,
        }
    }

    #[must_use]
    pub fn with_layer(mut self, layer: u8) -> Self {
        self.layer = layer;
        self
    }

    #[must_use]
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// An image shape placed to fill `area`, with default adjustments.
    ///
    /// Prefer [`Document::add_image`], which registers the pixels and wires up
    /// the handle in one step.
    #[must_use]
    pub fn image(image: ImageId, area: Rect) -> Self {
        // Geometry is the unit square, positioned by the transform, so resizing
        // never touches the pixel data.
        let transform = Affine::translate((area.x0, area.y0))
            * Affine::scale_non_uniform(area.width(), area.height());
        Self {
            geometry: Geometry::Image {
                image,
                adjustments: ImageAdjustments::default(),
            },
            transform,
            layer: 0,
            name: String::new(),
            visible: true,
            locked: false,
            group: None,
        }
    }

    /// The image this shape references, if it is an image.
    #[must_use]
    pub fn image_id(&self) -> Option<ImageId> {
        match self.geometry {
            Geometry::Image { image, .. } => Some(image),
            Geometry::Path(_) | Geometry::Text { .. } => None,
        }
    }

    /// This shape's image adjustments, if it is an image.
    #[must_use]
    pub fn adjustments(&self) -> Option<ImageAdjustments> {
        match self.geometry {
            Geometry::Image { adjustments, .. } => Some(adjustments),
            Geometry::Path(_) | Geometry::Text { .. } => None,
        }
    }

    /// Mutable access to this shape's image adjustments.
    pub fn adjustments_mut(&mut self) -> Option<&mut ImageAdjustments> {
        match &mut self.geometry {
            Geometry::Image { adjustments, .. } => Some(adjustments),
            Geometry::Path(_) | Geometry::Text { .. } => None,
        }
    }

    /// Whether this shape is an image.
    #[must_use]
    pub fn is_image(&self) -> bool {
        matches!(self.geometry, Geometry::Image { .. })
    }

    /// Geometry with the shape's transform applied.
    ///
    /// For an image this is its placement rectangle as a path, which is what
    /// the canvas outlines and what bounds calculations use.
    #[must_use]
    pub fn world_path(&self) -> BezPath {
        match &self.geometry {
            Geometry::Path(p) => self.transform * p.clone(),
            Geometry::Image { .. } => self.transform * unit_square(),
            Geometry::Text { outline, .. } => self.transform * outline.clone(),
        }
    }

    /// The text this shape holds, if it is text.
    #[must_use]
    pub fn text_spec(&self) -> Option<&hburn_text::TextSpec> {
        match &self.geometry {
            Geometry::Text { spec, .. } => Some(spec),
            _ => None,
        }
    }

    /// Replace the text and its cached outline together.
    ///
    /// Both at once, deliberately: the outline is derived from the spec, and
    /// letting them be set separately is how they end up disagreeing.
    pub fn set_text(&mut self, new_spec: hburn_text::TextSpec, new_outline: BezPath) {
        if let Geometry::Text { spec, outline } = &mut self.geometry {
            *spec = new_spec;
            *outline = new_outline;
        }
    }

    /// A text shape with its outline already resolved.
    #[must_use]
    pub fn text(spec: hburn_text::TextSpec, outline: BezPath) -> Self {
        Self {
            geometry: Geometry::Text { spec, outline },
            transform: Affine::IDENTITY,
            layer: 0,
            name: String::new(),
            visible: true,
            locked: false,
            group: None,
        }
    }

    /// World-space rectangle an image occupies.
    ///
    /// `None` for non-image shapes. Rotation is not supported for images yet,
    /// so this is the axis-aligned bound of the transformed unit square.
    #[must_use]
    pub fn image_area(&self) -> Option<Rect> {
        self.is_image()
            .then(|| self.transform * unit_square())
            .map(|p| p.bounding_box())
    }

    /// Bounding box in world space.
    ///
    /// This is the *control point* bound, which can be slightly larger than the
    /// true curve extent. Cheap and conservative — correct for hit testing and
    /// framing. Anything needing exact extents should flatten first.
    #[must_use]
    pub fn bounds(&self) -> Option<Rect> {
        let path = self.world_path();
        (!path.is_empty()).then(|| path.bounding_box())
    }
}

/// The 0..1 square that image placement transforms operate on.
fn unit_square() -> BezPath {
    Rect::new(0.0, 0.0, 1.0, 1.0).to_path(1e-9)
}

/// Document-level metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentMeta {
    /// Machine bed extents in millimetres, origin at front-left.
    pub bed_width: f64,
    pub bed_height: f64,
}

impl Default for DocumentMeta {
    fn default() -> Self {
        Self {
            bed_width: 400.0,
            bed_height: 300.0,
        }
    }
}

/// Schema version, bumped whenever the on-disk format changes incompatibly.
pub const SCHEMA_VERSION: u32 = 1;

/// A complete Hburn project.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    /// Format version, so an old file can be migrated rather than misread.
    pub version: u32,
    pub shapes: SlotMap<ShapeId, Shape>,
    /// Image pixels, stored once and referenced by shapes.
    #[serde(default)]
    pub images: SlotMap<ImageId, ImageData>,
    /// Draw and default cut order. `SlotMap` iteration order is unspecified, so
    /// anything user-visible must be ordered through this.
    pub order: Vec<ShapeId>,
    pub layers: Vec<Layer>,
    pub meta: DocumentMeta,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

/// Compares documents by *content in draw order*, not by internal slot layout.
///
/// `SlotMap` has no `PartialEq`, and deriving one would be wrong even if it
/// did: slot indices and generations differ between a document and its
/// save/load round trip, while the document is unchanged as far as the user is
/// concerned. What matters is the same shapes in the same order.
impl PartialEq for Document {
    fn eq(&self, other: &Self) -> bool {
        if !(self.version == other.version
            && self.meta == other.meta
            && self.layers == other.layers
            && self.order.len() == other.order.len()
            && self.images.len() == other.images.len())
        {
            return false;
        }

        // Image handles differ across a save/load round trip even when the
        // documents are identical to the user, so resolve them to pixels.
        self.iter()
            .zip(other.iter())
            .all(|((_, a), (_, b))| match (&a.geometry, &b.geometry) {
                (
                    Geometry::Image {
                        image: ia,
                        adjustments: adj_a,
                    },
                    Geometry::Image {
                        image: ib,
                        adjustments: adj_b,
                    },
                ) => {
                    adj_a == adj_b
                        && a.transform == b.transform
                        && a.layer == b.layer
                        && a.name == b.name
                        && a.visible == b.visible
                        && a.locked == b.locked
                        && self.images.get(*ia) == other.images.get(*ib)
                }
                _ => a == b,
            })
    }
}

impl Document {
    #[must_use]
    pub fn new() -> Self {
        Self {
            version: SCHEMA_VERSION,
            shapes: SlotMap::with_key(),
            images: SlotMap::with_key(),
            order: Vec::new(),
            layers: default_layers(),
            meta: DocumentMeta::default(),
        }
    }

    /// Register image pixels and add a shape placing them at `area`.
    pub fn add_image(&mut self, data: ImageData, area: Rect) -> ShapeId {
        let name = data.source_name.clone();
        let image = self.images.insert(data);
        self.add(Shape::image(image, area).with_name(name))
    }

    /// Pixels for an image handle.
    #[must_use]
    pub fn image(&self, id: ImageId) -> Option<&ImageData> {
        self.images.get(id)
    }

    /// Drop image data no shape references any more.
    ///
    /// Deleting an image shape leaves its pixels behind, which would otherwise
    /// accumulate in the project file across a session of importing and undoing.
    pub fn prune_images(&mut self) {
        let live: std::collections::HashSet<ImageId> =
            self.shapes.values().filter_map(Shape::image_id).collect();
        self.images.retain(|id, _| live.contains(&id));
    }

    /// Insert a shape, appending it to the draw order.
    pub fn add(&mut self, shape: Shape) -> ShapeId {
        let id = self.shapes.insert(shape);
        self.order.push(id);
        id
    }

    /// Remove a shape and drop it from the draw order.
    pub fn remove(&mut self, id: ShapeId) -> Option<Shape> {
        self.order.retain(|&s| s != id);
        self.shapes.remove(id)
    }

    #[must_use]
    pub fn get(&self, id: ShapeId) -> Option<&Shape> {
        self.shapes.get(id)
    }

    pub fn get_mut(&mut self, id: ShapeId) -> Option<&mut Shape> {
        self.shapes.get_mut(id)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.shapes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shapes.is_empty()
    }

    /// Shapes in draw order.
    pub fn iter(&self) -> impl Iterator<Item = (ShapeId, &Shape)> + '_ {
        self.order
            .iter()
            .filter_map(move |&id| self.shapes.get(id).map(|s| (id, s)))
    }

    /// Layer by index, if it exists.
    #[must_use]
    pub fn layer(&self, index: u8) -> Option<&Layer> {
        self.layers.get(usize::from(index))
    }

    pub fn layer_mut(&mut self, index: u8) -> Option<&mut Layer> {
        self.layers.get_mut(usize::from(index))
    }

    /// Layers that will produce output, with their shapes, in layer order.
    ///
    /// Filters on the layer's `should_output` (which excludes tool layers) and
    /// each shape's own visibility. Toolpath generation goes through here so
    /// the "what actually gets burned" rule lives in exactly one place.
    #[must_use]
    pub fn output_layers(&self) -> Vec<(u8, Vec<ShapeId>)> {
        let mut result = Vec::new();
        for layer in &self.layers {
            if !layer.should_output() {
                continue;
            }
            let shapes: Vec<ShapeId> = self
                .iter()
                .filter(|(_, s)| s.layer == layer.index && s.visible)
                .map(|(id, _)| id)
                .collect();
            if !shapes.is_empty() {
                result.push((layer.index, shapes));
            }
        }
        result
    }

    /// Bounding box of every shape, or `None` when the document is empty.
    #[must_use]
    pub fn bounds(&self) -> Option<Rect> {
        self.iter()
            .filter_map(|(_, s)| s.bounds())
            .reduce(|a, b| a.union(b))
    }

    /// Whether any shape falls outside the bed.
    ///
    /// The UI warns on this before letting a job run: geometry past the limits
    /// either triggers a soft-limit alarm mid-cut or grinds the gantry into a
    /// hard stop, depending on how the machine is configured.
    #[must_use]
    pub fn exceeds_bed(&self) -> bool {
        let Some(b) = self.bounds() else {
            return false;
        };
        b.x0 < 0.0 || b.y0 < 0.0 || b.x1 > self.meta.bed_width || b.y1 > self.meta.bed_height
    }

    /// Lowest cut layer that holds no shapes.
    ///
    /// Where newly drawn work should go. Dropping it on top of imported artwork
    /// means one set of cut settings for the whole job, and settings live on the
    /// layer — so a square added to an engraved face would be engraved with it,
    /// which is never what was wanted.
    ///
    /// Falls back to the last cut layer when every one is occupied: at that
    /// point the user is managing layers deliberately and a wrong guess is
    /// cheaper than refusing to draw.
    #[must_use]
    pub fn first_free_layer(&self) -> u8 {
        let mut used = [false; crate::TOTAL_LAYERS];
        for (_, shape) in self.iter() {
            if let Some(slot) = used.get_mut(usize::from(shape.layer)) {
                *slot = true;
            }
        }
        // Cut layers only; the tool layers are never output, so defaulting new
        // work onto one would silently exclude it from the job.
        (0..crate::CUT_LAYER_COUNT)
            .find(|i| !used[*i])
            .map_or(crate::CUT_LAYER_COUNT as u8 - 1, |i| i as u8)
    }

    /// A group id not currently in use.
    ///
    /// One past the highest in the document, so it cannot collide with a group
    /// that undo is about to restore — reusing the lowest free id would let a
    /// resurrected group silently merge into an unrelated one.
    #[must_use]
    pub fn next_group_id(&self) -> GroupId {
        let highest = self
            .iter()
            .filter_map(|(_, shape)| shape.group)
            .map(|GroupId(n)| n)
            .max();
        GroupId(highest.map_or(0, |n| n.saturating_add(1)))
    }

    /// Every shape in `group`, in document order.
    #[must_use]
    pub fn group_members(&self, group: GroupId) -> Vec<ShapeId> {
        self.iter()
            .filter(|(_, shape)| shape.group == Some(group))
            .map(|(id, _)| id)
            .collect()
    }

    /// Re-shape every text run against the fonts installed here.
    ///
    /// Must be called after loading a project: the outline cache is not saved,
    /// so text arrives with no geometry until this runs. Returns the number of
    /// runs whose requested family was not available, so the caller can say so
    /// rather than letting the substitution pass unnoticed.
    pub fn rebuild_text(&mut self, fonts: &hburn_text::FontLibrary) -> usize {
        let available = fonts.families();
        let mut substituted = 0;

        for id in &self.order {
            let Some(shape) = self.shapes.get_mut(*id) else {
                continue;
            };
            let Geometry::Text { spec, outline } = &mut shape.geometry else {
                continue;
            };
            if !spec.family.is_empty() && !available.iter().any(|f| f == &spec.family) {
                substituted += 1;
            }
            *outline = fonts.outline(spec);
        }

        substituted
    }

    /// Move every shape so the document's lower-left corner lands on `origin`.
    pub fn translate_to(&mut self, origin: Point) {
        let Some(b) = self.bounds() else { return };
        let delta = Affine::translate((origin.x - b.x0, origin.y - b.y0));
        for id in &self.order {
            if let Some(shape) = self.shapes.get_mut(*id) {
                shape.transform = delta * shape.transform;
            }
        }
    }

    /// Serialize to pretty JSON.
    ///
    /// JSON while the schema is still churning: a diffable format makes format
    /// regressions obvious in review. Becomes a zip container once embedded
    /// images arrive in M2.
    ///
    /// # Errors
    ///
    /// Returns an error if serialization fails.
    pub fn to_json(&self) -> Result<String, crate::DocError> {
        serde_json::to_string_pretty(self).map_err(crate::DocError::Serialize)
    }

    /// Parse from JSON, rejecting versions this build cannot read.
    ///
    /// # Errors
    ///
    /// Returns an error if the JSON is malformed or its schema version is newer
    /// than this build understands.
    pub fn from_json(json: &str) -> Result<Self, crate::DocError> {
        let doc: Self = serde_json::from_str(json).map_err(crate::DocError::Deserialize)?;
        if doc.version > SCHEMA_VERSION {
            return Err(crate::DocError::UnsupportedVersion {
                found: doc.version,
                supported: SCHEMA_VERSION,
            });
        }
        Ok(doc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_geom::Rect as GRect;

    fn square(x: f64, y: f64, size: f64) -> BezPath {
        GRect::new(x, y, x + size, y + size).to_path(0.01)
    }

    #[test]
    fn add_and_remove_maintains_draw_order() {
        let mut doc = Document::new();
        let a = doc.add(Shape::path(square(0.0, 0.0, 10.0)));
        let b = doc.add(Shape::path(square(20.0, 0.0, 10.0)));
        let c = doc.add(Shape::path(square(40.0, 0.0, 10.0)));

        assert_eq!(doc.order, vec![a, b, c]);
        doc.remove(b);
        assert_eq!(doc.order, vec![a, c]);
        assert_eq!(doc.len(), 2);
        assert!(doc.get(b).is_none());
    }

    #[test]
    fn ids_are_not_reused_after_removal() {
        // The whole reason for generational keys: a stale id must not resolve
        // to whatever shape later occupies the slot.
        let mut doc = Document::new();
        let a = doc.add(Shape::path(square(0.0, 0.0, 10.0)));
        doc.remove(a);
        let b = doc.add(Shape::path(square(0.0, 0.0, 10.0)));

        assert_ne!(a, b);
        assert!(doc.get(a).is_none(), "stale id resolved to a live shape");
    }

    #[test]
    fn world_path_applies_the_transform() {
        let mut shape = Shape::path(square(0.0, 0.0, 10.0));
        shape.transform = Affine::translate((100.0, 50.0));
        let b = shape.bounds().expect("has bounds");
        assert!((b.x0 - 100.0).abs() < 1e-9);
        assert!((b.y0 - 50.0).abs() < 1e-9);
    }

    #[test]
    fn a_new_document_draws_on_the_first_layer() {
        assert_eq!(Document::new().first_free_layer(), 0);
    }

    #[test]
    fn drawing_moves_past_whatever_is_occupied() {
        // The case this exists for: import artwork, then draw. The new shape
        // must not inherit the imported layer's cut settings.
        let mut doc = Document::new();
        doc.add(Shape::path(square(0.0, 0.0, 10.0)));
        assert_eq!(doc.first_free_layer(), 1);

        doc.add(Shape::path(square(20.0, 0.0, 10.0)).with_layer(1));
        assert_eq!(doc.first_free_layer(), 2);
    }

    #[test]
    fn a_gap_is_reused_before_a_fresh_layer() {
        // Layers are a scarce, numbered resource; skipping a free one strands
        // it and pushes the job toward the 30-layer ceiling for no reason.
        let mut doc = Document::new();
        doc.add(Shape::path(square(0.0, 0.0, 10.0)).with_layer(0));
        doc.add(Shape::path(square(20.0, 0.0, 10.0)).with_layer(2));
        assert_eq!(doc.first_free_layer(), 1);
    }

    #[test]
    fn tool_layers_are_never_offered() {
        // T1 and T2 are never sent to the machine, so defaulting new work onto
        // one would silently drop it from the job.
        let mut doc = Document::new();
        for i in 0..crate::CUT_LAYER_COUNT {
            let index = u8::try_from(i).expect("fits");
            doc.add(Shape::path(square(0.0, 0.0, 1.0)).with_layer(index));
        }
        let chosen = doc.first_free_layer();
        assert!(
            usize::from(chosen) < crate::CUT_LAYER_COUNT,
            "chose tool layer {chosen}"
        );
    }

    #[test]
    fn output_layers_excludes_disabled_and_hidden() {
        let mut doc = Document::new();
        doc.add(Shape::path(square(0.0, 0.0, 10.0)).with_layer(0));
        doc.add(Shape::path(square(20.0, 0.0, 10.0)).with_layer(1));

        // Nothing is opted in yet.
        assert!(doc.output_layers().is_empty());

        doc.layer_mut(0).expect("layer 0").output = true;
        assert_eq!(doc.output_layers().len(), 1);

        // A hidden shape is not burned.
        let id = doc.order[0];
        doc.get_mut(id).expect("shape").visible = false;
        assert!(doc.output_layers().is_empty());
    }

    #[test]
    fn tool_layer_shapes_are_never_output() {
        let mut doc = Document::new();
        let tool_index = u8::try_from(crate::layer::CUT_LAYER_COUNT).expect("fits");
        doc.add(Shape::path(square(0.0, 0.0, 10.0)).with_layer(tool_index));
        doc.layer_mut(tool_index).expect("T1").output = true;

        assert!(
            doc.output_layers().is_empty(),
            "registration marks must never reach the laser"
        );
    }

    #[test]
    fn bed_overrun_is_detected() {
        let mut doc = Document::new();
        doc.add(Shape::path(square(10.0, 10.0, 50.0)));
        assert!(!doc.exceeds_bed());

        doc.add(Shape::path(square(380.0, 10.0, 50.0))); // runs past x=400
        assert!(doc.exceeds_bed());
    }

    #[test]
    fn negative_coordinates_count_as_overrun() {
        let mut doc = Document::new();
        doc.add(Shape::path(square(-5.0, 10.0, 20.0)));
        assert!(doc.exceeds_bed(), "negative X is off the bed too");
    }

    #[test]
    fn translate_to_moves_the_lower_left_corner() {
        let mut doc = Document::new();
        doc.add(Shape::path(square(37.0, 91.0, 10.0)));
        doc.translate_to(Point::new(0.0, 0.0));

        let b = doc.bounds().expect("has bounds");
        assert!(b.x0.abs() < 1e-9 && b.y0.abs() < 1e-9, "got {b:?}");
    }

    fn tiny_image() -> ImageData {
        // A 4x2 gradient.
        ImageData::new(
            4,
            2,
            vec![0, 85, 170, 255, 255, 170, 85, 0],
            "test.png".into(),
        )
        .expect("valid")
    }

    #[test]
    fn images_are_stored_once_and_referenced() {
        let mut doc = Document::new();
        let id = doc.add_image(tiny_image(), GRect::new(0.0, 0.0, 40.0, 20.0));

        let shape = doc.get(id).expect("shape");
        assert!(shape.is_image());
        assert_eq!(shape.name, "test.png");
        assert_eq!(doc.images.len(), 1);

        let image_id = shape.image_id().expect("has image");
        assert_eq!(doc.image(image_id).expect("pixels").width, 4);
    }

    #[test]
    fn duplicating_an_image_shape_shares_the_pixels() {
        // The reason images live in the document rather than in the shape: a
        // copy must cost a handle, not another multi-megabyte buffer.
        let mut doc = Document::new();
        let first = doc.add_image(tiny_image(), GRect::new(0.0, 0.0, 40.0, 20.0));
        let copy = doc.get(first).expect("shape").clone();
        doc.add(copy);

        assert_eq!(doc.len(), 2);
        assert_eq!(doc.images.len(), 1, "pixels were duplicated");
    }

    #[test]
    fn image_placement_comes_from_the_transform() {
        let mut doc = Document::new();
        let id = doc.add_image(tiny_image(), GRect::new(10.0, 5.0, 50.0, 25.0));

        let area = doc.get(id).expect("shape").image_area().expect("is image");
        assert!(
            (area.x0 - 10.0).abs() < 1e-9 && (area.y0 - 5.0).abs() < 1e-9,
            "{area:?}"
        );
        assert!((area.width() - 40.0).abs() < 1e-9, "{area:?}");
        assert!((area.height() - 20.0).abs() < 1e-9, "{area:?}");
    }

    #[test]
    fn image_shapes_contribute_to_document_bounds() {
        let mut doc = Document::new();
        doc.add_image(tiny_image(), GRect::new(100.0, 100.0, 200.0, 150.0));
        let b = doc.bounds().expect("has bounds");
        assert!((b.x1 - 200.0).abs() < 1e-9, "{b:?}");
    }

    #[test]
    fn adjustments_are_per_shape_not_per_image() {
        // Two copies of one photo must be tunable independently.
        let mut doc = Document::new();
        let first = doc.add_image(tiny_image(), GRect::new(0.0, 0.0, 40.0, 20.0));
        let copy = doc.get(first).expect("shape").clone();
        let second = doc.add(copy);

        doc.get_mut(first)
            .expect("shape")
            .adjustments_mut()
            .expect("is image")
            .invert = true;

        assert!(
            doc.get(first)
                .expect("shape")
                .adjustments()
                .expect("image")
                .invert
        );
        assert!(
            !doc.get(second)
                .expect("shape")
                .adjustments()
                .expect("image")
                .invert
        );
    }

    #[test]
    fn pruning_drops_pixels_nothing_references() {
        let mut doc = Document::new();
        let id = doc.add_image(tiny_image(), GRect::new(0.0, 0.0, 40.0, 20.0));
        assert_eq!(doc.images.len(), 1);

        doc.remove(id);
        doc.prune_images();
        assert_eq!(doc.images.len(), 0, "orphaned pixels were retained");
    }

    #[test]
    fn pruning_keeps_pixels_that_are_still_used() {
        let mut doc = Document::new();
        let first = doc.add_image(tiny_image(), GRect::new(0.0, 0.0, 40.0, 20.0));
        let copy = doc.get(first).expect("shape").clone();
        doc.add(copy);

        doc.remove(first);
        doc.prune_images();
        assert_eq!(doc.images.len(), 1, "still referenced by the copy");
    }

    #[test]
    fn a_document_with_an_image_round_trips_through_json() {
        let mut doc = Document::new();
        doc.add_image(tiny_image(), GRect::new(10.0, 10.0, 50.0, 30.0));
        doc.layer_mut(0).expect("layer 0").output = true;

        let json = doc.to_json().expect("serializes");
        let back = Document::from_json(&json).expect("deserializes");

        assert_eq!(doc, back);
        let id = back.order[0];
        let image_id = back.get(id).expect("shape").image_id().expect("is image");
        assert_eq!(
            back.image(image_id).expect("pixels").pixels,
            tiny_image().pixels
        );
    }

    #[test]
    fn json_round_trip_preserves_the_document() {
        let mut doc = Document::new();
        doc.add(Shape::path(square(10.0, 10.0, 50.0)).with_name("outline"));
        doc.layer_mut(0).expect("layer 0").output = true;
        doc.layer_mut(0).expect("layer 0").settings.speed = 1234.0;

        let json = doc.to_json().expect("serializes");
        let back = Document::from_json(&json).expect("deserializes");
        assert_eq!(doc, back);
    }

    #[test]
    fn groups_survive_a_save_and_reload() {
        let mut doc = Document::new();
        let a = doc.add(Shape::path(square(0.0, 0.0, 10.0)));
        let b = doc.add(Shape::path(square(20.0, 0.0, 10.0)));
        let group = doc.next_group_id();
        for id in [a, b] {
            doc.get_mut(id).expect("shape").group = Some(group);
        }

        let back = Document::from_json(&doc.to_json().expect("serializes")).expect("deserializes");
        assert_eq!(doc, back);
        assert_eq!(back.group_members(group).len(), 2);
    }

    #[test]
    fn a_project_saved_before_groups_existed_still_opens() {
        // `group` is `serde(default)`, so no schema bump was needed. If that
        // attribute is ever dropped, every existing .hburn file stops loading —
        // this is what catches it.
        let mut doc = Document::new();
        doc.add(Shape::path(square(10.0, 10.0, 50.0)).with_name("outline"));
        let json = doc.to_json().expect("serializes");

        // Strip the field the way a file written by the previous build would
        // have it: absent entirely. Done structurally rather than by string
        // replacement, which is at the mercy of how serde formats the output.
        // Recursive so it does not depend on how the slot map nests its
        // entries, which is an implementation detail of the storage rather
        // than of the format.
        fn strip_group(value: &mut serde_json::Value, removed: &mut usize) {
            match value {
                serde_json::Value::Object(map) => {
                    if map.remove("group").is_some() {
                        *removed += 1;
                    }
                    for (_, child) in map.iter_mut() {
                        strip_group(child, removed);
                    }
                }
                serde_json::Value::Array(items) => {
                    for item in items {
                        strip_group(item, removed);
                    }
                }
                _ => {}
            }
        }

        let mut value: serde_json::Value = serde_json::from_str(&json).expect("valid json");
        let mut removed = 0;
        strip_group(&mut value, &mut removed);
        assert_eq!(
            removed, 1,
            "the field moved or was renamed; update this test"
        );

        let stripped = serde_json::to_string(&value).expect("re-serializes");
        let back = Document::from_json(&stripped).expect("an older project must still open");
        assert_eq!(back.len(), 1);
        assert!(
            back.iter().all(|(_, s)| s.group.is_none()),
            "shapes from before groups existed arrive ungrouped"
        );
    }

    #[test]
    fn future_schema_versions_are_rejected_not_misread() {
        let mut doc = Document::new();
        doc.version = SCHEMA_VERSION + 1;
        let json = doc.to_json().expect("serializes");

        let err = Document::from_json(&json);
        assert!(
            matches!(err, Err(crate::DocError::UnsupportedVersion { .. })),
            "a newer file must fail loudly, not load with fields silently missing"
        );
    }
}
