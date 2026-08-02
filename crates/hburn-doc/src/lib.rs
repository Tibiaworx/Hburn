//! Document model for Hburn.
//!
//! Owns what the user is designing: shapes, the layers that decide how each is
//! burned, and the project file format.
//!
//! # Current scope
//!
//! This is the subset needed for the vertical slice to first cut — enough to
//! hold imported paths and assign cut settings. Still to come:
//!
//! - Undo/redo via an `Edit` command trait with drag coalescing (M1)
//! - Groups, live text and live images (M1/M2)
//! - A zip container replacing plain JSON, once images need embedding (M2)
//!
//! # Why generational IDs
//!
//! Shapes are keyed by [`ShapeId`] from a `SlotMap`, never by index. Undo/redo
//! resurrects deleted shapes, and a bare `usize` would silently alias a
//! resurrected slot to an unrelated object.

pub mod document;
pub mod edit;
pub mod image;
pub mod layer;
pub mod material;
pub mod select;

pub use select::{SelectMode, Selection};

pub use edit::{
    AddShapes, DeleteShapes, Edit, History, SetCutSettingsEdit, SetImageAdjustments, SetShapeGroup,
    SetShapeLayer, SetText, TransformShapes,
};

/// Re-exported so callers get the text types without depending on the crate
/// directly — text is part of the document model from their point of view.
pub use hburn_text::{FontLibrary, TextSpec};

pub use document::{
    Document, DocumentMeta, Geometry, GroupId, ImageAdjustments, ImageId, SCHEMA_VERSION, Shape,
    ShapeId,
};
pub use image::ImageData;
pub use layer::{
    CUT_LAYER_COUNT, CutSettings, DitherMode, Layer, LayerMode, TOOL_LAYER_COUNT, TOTAL_LAYERS,
    default_layer_color, default_layers,
};
pub use material::{
    LIBRARY_VERSION, Material, MaterialLibrary, default_library_path, machine_differs,
};

/// Errors from document operations.
#[derive(Debug, thiserror::Error)]
pub enum DocError {
    #[error("could not serialize document: {0}")]
    Serialize(serde_json::Error),
    #[error("could not parse document: {0}")]
    Deserialize(serde_json::Error),
    #[error(
        "project was written by a newer version of Hburn (schema {found}, this build supports {supported})"
    )]
    UnsupportedVersion { found: u32, supported: u32 },
    #[error("{0}")]
    Io(#[source] std::io::Error),
}
