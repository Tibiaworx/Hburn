//! egui front-end for Hburn.
//!
//! Layering, from the bottom up:
//!
//! - [`device_worker`] — owns the transport on a dedicated thread and talks to
//!   the UI over channels. Nothing here ever blocks the frame loop.
//! - [`viewport`] — the design canvas: pan/zoom, and a wgpu paint callback that
//!   draws into egui's own render pass.
//! - [`console`] — connection, jogging, real-time control and scrollback.
//! - [`theme`] and [`icons`] — colours, spacing and the drawn icon set.
//! - [`app`] — the docked shell that owns and wires the above.

pub mod app;
pub mod confirm;
pub mod console;
pub mod device_worker;
pub mod file_dialog;
pub mod glyphs;
pub mod icons;
pub mod image_cache;
pub mod job;
pub mod layers;
pub mod material_test_panel;
pub mod project;
pub mod shape_tool;
pub mod snap;
pub mod text_tool;
pub mod theme;
pub mod tool;
pub mod tool_strip;
pub mod trace_panel;
pub mod transform_panel;
pub mod viewport;

pub use shape_tool::{ShapeKind, ShapeTool};
pub use tool::{Handle, Modifiers, SelectTool, Tool, ToolAction, ToolContext, ToolKey};

/// Multisampling level for the window.
///
/// The canvas is line geometry, which aliases badly without MSAA. This is the
/// single source of truth: `hburn-app` passes it to `eframe`, and
/// [`app::HburnApp::new`] uses it to build a render pipeline compatible with
/// egui's render pass. `egui-wgpu` does not expose the value back through
/// `RenderState`, and a mismatch is a hard panic at draw time, so the two must
/// be kept in step from here rather than configured independently.
pub const MSAA_SAMPLES: u32 = 4;

pub use app::HburnApp;
pub use console::Console;
pub use device_worker::{DeviceCommand, DeviceEvent, DeviceHandle};
pub use viewport::Viewport;
