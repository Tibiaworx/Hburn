//! The design canvas.
//!
//! An egui widget that allocates a rect, handles pan/zoom, and hands the frame's
//! line geometry to a wgpu paint callback rendered inside egui's own render
//! pass.

use egui_wgpu::{CallbackTrait, wgpu};
use hburn_geom::{Point, Rect, Vec2};
use hburn_render::{Camera, CameraUniform, CanvasTheme, LineBatch, SceneRenderer, build_bed};

/// Zoom sensitivity per unit of scroll delta.
///
/// Tuned so one notch of a typical mouse wheel is a comfortable step rather
/// than a lurch.
const ZOOM_PER_SCROLL_UNIT: f64 = 0.0015;

/// Canvas state owned by the app and persisted across frames.
pub struct Viewport {
    pub camera: Camera,
    /// Machine bed extents in millimetres, origin at front-left.
    pub bed: Rect,
    pub theme: CanvasTheme,
    /// World position under the pointer, for the status bar.
    pub cursor_world: Option<Point>,
    /// Vertices submitted last frame, for the status bar.
    pub last_vertex_count: usize,
    /// Reused across frames so steady-state rendering does not allocate.
    batch: LineBatch,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            camera: Camera::default(),
            // A 400x300mm bed: a common small diode machine, and a sane default
            // until device profiles arrive in M3.
            bed: Rect::new(0.0, 0.0, 400.0, 300.0),
            theme: CanvasTheme::dark(),
            cursor_world: None,
            last_vertex_count: 0,
            batch: LineBatch::new(),
        }
    }
}

impl Viewport {
    /// Frame the whole bed.
    pub fn zoom_to_fit(&mut self, viewport_px: Vec2) {
        self.camera.fit(self.bed, viewport_px, 0.9);
    }

    /// Draw the canvas and process interaction.
    ///
    /// When `toolpath` is given the canvas shows the generated job instead of
    /// the document, so the operator is looking at what will actually run
    /// rather than at what they drew.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        doc: &hburn_doc::Document,
        toolpath: Option<&hburn_toolpath::Toolpath>,
        preview_limit: Option<usize>,
        show_travels: bool,
    ) {
        let available = ui.available_size();
        if available.x < 1.0 || available.y < 1.0 {
            return;
        }
        let (rect, response) = ui.allocate_exact_size(available, egui::Sense::click_and_drag());

        self.theme = if ui.visuals().dark_mode {
            CanvasTheme::dark()
        } else {
            CanvasTheme::light()
        };

        let ppp = f64::from(ui.ctx().pixels_per_point());
        let viewport_px = Vec2::new(
            f64::from(rect.width()) * ppp,
            f64::from(rect.height()) * ppp,
        );

        self.handle_input(ui, &response, rect, ppp);

        // Rebuild geometry for this frame. Cheap because it is clipped to the
        // visible region; when the document model lands in M1 this is where the
        // cached per-shape tessellation gets appended.
        self.batch.clear();
        build_bed(
            &mut self.batch,
            self.bed,
            &self.camera,
            viewport_px,
            &self.theme,
        );

        match toolpath {
            Some(toolpath) => {
                hburn_render::build_job_bounds(&mut self.batch, toolpath, self.theme.out_of_bounds);
                let head = hburn_render::build_toolpath(
                    &mut self.batch,
                    toolpath,
                    doc,
                    preview_limit,
                    show_travels,
                );
                // Only mark the head while scrubbing; at full extent it would
                // just sit on the last vertex and add noise.
                if let Some(head) = head
                    && preview_limit.is_some()
                {
                    hburn_render::build_head_marker(&mut self.batch, head, self.camera.px_per_mm);
                }
            }
            None => hburn_render::build_document(&mut self.batch, doc, self.camera.px_per_mm),
        }

        self.last_vertex_count = self.batch.len();

        let uniform = self.camera.uniform(viewport_px);
        ui.painter().add(egui_wgpu::Callback::new_paint_callback(
            rect,
            CanvasCallback {
                batch: self.batch.clone(),
                uniform,
            },
        ));
    }

    fn handle_input(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        rect: egui::Rect,
        ppp: f64,
    ) {
        let center = rect.center();

        // Screen offset from the widget centre, in physical pixels — the space
        // the camera's helpers work in.
        let offset_of = |pos: egui::Pos2| -> Vec2 {
            Vec2::new(
                f64::from(pos.x - center.x) * ppp,
                f64::from(pos.y - center.y) * ppp,
            )
        };

        // Pan: middle-drag always, primary-drag until a selection tool exists
        // in M1, at which point primary belongs to the tool.
        if response.dragged_by(egui::PointerButton::Middle)
            || response.dragged_by(egui::PointerButton::Primary)
        {
            let d = response.drag_delta();
            self.camera
                .pan_by_screen(Vec2::new(f64::from(d.x) * ppp, f64::from(d.y) * ppp));
        }

        if let Some(pos) = response.hover_pos() {
            self.cursor_world = Some(self.camera.screen_to_world(offset_of(pos)));

            // Zoom anchored on the pointer. Only when hovered, so scrolling
            // over a docked panel does not zoom the canvas underneath.
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > f32::EPSILON {
                let factor = (f64::from(scroll) * ZOOM_PER_SCROLL_UNIT).exp();
                self.camera.zoom_at(factor, offset_of(pos));
            }
        } else {
            self.cursor_world = None;
        }
    }
}

/// Per-frame payload handed to the wgpu render callback.
///
/// Holds a snapshot of the geometry rather than a borrow: the callback outlives
/// the frame's `&mut self` borrow and must be `Send + Sync + 'static`.
struct CanvasCallback {
    batch: LineBatch,
    uniform: CameraUniform,
}

impl CallbackTrait for CanvasCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen: &egui_wgpu::ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(renderer) = resources.get_mut::<SceneRenderer>() {
            renderer.prepare(device, queue, &self.batch, self.uniform);
        } else {
            log::error!("SceneRenderer missing from callback resources");
        }
        Vec::new()
    }

    fn paint(
        &self,
        info: egui::epaint::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &egui_wgpu::CallbackResources,
    ) {
        let Some(renderer) = resources.get::<SceneRenderer>() else {
            return;
        };

        // egui sets the viewport for us, but not necessarily a scissor matching
        // this widget. Without one, geometry would bleed over neighbouring
        // docked panels when the canvas is partially scrolled out of view.
        //
        // The clip rect is signed and can go negative when the widget is
        // partly off-screen, so clamp rather than cast — a wrapping conversion
        // here would produce an enormous scissor and a validation error.
        let clip = info.clip_rect_in_pixels();
        let left = u32::try_from(clip.left_px).unwrap_or(0);
        let top = u32::try_from(clip.top_px).unwrap_or(0);
        let width = u32::try_from(clip.width_px).unwrap_or(0);
        let height = u32::try_from(clip.height_px).unwrap_or(0);
        if width == 0 || height == 0 {
            return;
        }
        pass.set_scissor_rect(left, top, width, height);

        renderer.paint(pass);
    }
}
