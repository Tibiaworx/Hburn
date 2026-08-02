//! wgpu scene renderer for the Hburn canvas.
//!
//! Rendering is split so that geometry building stays testable on the CPU with
//! no GPU present:
//!
//! - [`LineBatch`] accumulates world-space line geometry — pure data, fully
//!   unit-testable
//! - [`SceneRenderer`] owns the wgpu pipeline and does nothing but upload and
//!   draw that geometry
//! - [`Camera`] maps millimetres to pixels and produces the shader uniform
//!
//! The split matters: the interesting bugs (grid spacing, clipping, zoom
//! anchoring) are all in the first and third, and none of those tests need a
//! graphics device.

pub mod bed;
pub mod camera;
pub mod image_pipeline;
pub mod line_batch;
pub mod overlay;
pub mod scene;

pub use image_pipeline::{ImageDraw, ImageRenderer};

pub use bed::{CanvasTheme, build_bed, nice_grid_spacing};
pub use camera::{Camera, CameraUniform, MAX_PX_PER_MM, MIN_PX_PER_MM};
pub use line_batch::{LineBatch, Vertex};
pub use overlay::{
    BAND_COLOR, GHOST_COLOR, GUIDE_COLOR, HEAD_COLOR, ORIGIN_COLOR, SELECTION_COLOR, TRAVEL_COLOR,
    build_band, build_document, build_guides, build_head_marker, build_job_bounds,
    build_move_marker, build_origin_marker, build_selection, build_toolpath, legible,
};
pub use scene::SceneRenderer;
