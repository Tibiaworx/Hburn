//! The document: shapes, layers, and the operations over them.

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

/// What a shape actually is.
///
/// Text and images will join this in M2/M6 and stay *live* — an image keeps its
/// source pixels and adjustment parameters, lowering to scan lines only at
/// toolpath time, so the user can retune contrast without reimporting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Geometry {
    Path(BezPath),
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
}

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

    /// Geometry with the shape's transform applied.
    #[must_use]
    pub fn world_path(&self) -> BezPath {
        match &self.geometry {
            Geometry::Path(p) => self.transform * p.clone(),
        }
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
        self.version == other.version
            && self.meta == other.meta
            && self.layers == other.layers
            && self.order.len() == other.order.len()
            && self.iter().zip(other.iter()).all(|((_, a), (_, b))| a == b)
    }
}

impl Document {
    #[must_use]
    pub fn new() -> Self {
        Self {
            version: SCHEMA_VERSION,
            shapes: SlotMap::with_key(),
            order: Vec::new(),
            layers: default_layers(),
            meta: DocumentMeta::default(),
        }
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
