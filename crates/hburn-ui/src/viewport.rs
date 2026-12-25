//! The design canvas.
//!
//! An egui widget that allocates a rect, handles pan/zoom, and hands the frame's
//! line geometry to a wgpu paint callback rendered inside egui's own render
//! pass.

use crate::icons::{Icon, IconButton};
use crate::tool::{Modifiers, Tool, ToolAction, ToolContext, ToolKey};
use egui_wgpu::{CallbackTrait, wgpu};
use hburn_doc::{Document, Selection};
use hburn_geom::{Point, Rect, Vec2};
use hburn_render::{Camera, CameraUniform, CanvasTheme, LineBatch, SceneRenderer, build_bed};
use hburn_toolpath::Toolpath;

/// Everything the canvas needs from the application for one frame.
///
/// Passed as a struct rather than as seven arguments, and holding `&mut` only
/// for what the tool genuinely mutates.
pub struct CanvasState<'a> {
    pub doc: &'a Document,
    pub selection: &'a mut Selection,
    pub tool: &'a mut dyn Tool,
    /// When set, the canvas shows this instead of the document.
    pub toolpath: Option<&'a Toolpath>,
    pub preview_limit: Option<usize>,
    pub show_travels: bool,
    pub snap: &'a crate::snap::SnapSettings,
    /// Where the job's anchor sits, when it has one.
    pub origin_marker: Option<Point>,
    /// System fonts, for tools that create text.
    pub fonts: &'a hburn_text::FontLibrary,
    /// Geometry a dialog is proposing but has not committed.
    ///
    /// Drawn over the document so a setting can be judged against the artwork
    /// it came from. Empty whenever no dialog is offering anything.
    pub ghost: &'a [hburn_geom::BezPath],
}

/// Zoom sensitivity per unit of scroll delta.
///
/// Tuned so one notch of a typical mouse wheel is a comfortable step rather
/// than a lurch.
const ZOOM_PER_SCROLL_UNIT: f64 = 0.0015;

/// How far a snap guide extends past the selection box, in screen pixels.
///
/// In pixels rather than millimetres so the guide reads the same at any zoom
/// instead of shrinking to nothing when you zoom out.
const GUIDE_OVERHANG_PX: f64 = 40.0;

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
    /// Adjusted image pixels, recomputed only when adjustments change.
    images: crate::image_cache::ImageCache,
    /// Last frame's snap targets, kept so the guides can be drawn from the same
    /// set the drag was actually snapped against.
    snap_targets: crate::snap::SnapTargets,
    /// Modifiers as of the last interaction pass.
    ///
    /// The preview has to agree with what release will produce, and Shift
    /// changes that — so drawing reads the same modifiers the tool did.
    last_modifiers: Modifiers,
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
            images: crate::image_cache::ImageCache::new(),
            snap_targets: crate::snap::SnapTargets::default(),
            last_modifiers: Modifiers::default(),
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
    /// When a toolpath is given the canvas shows the generated job instead of
    /// the document, so the operator is looking at what will actually run
    /// rather than at what they drew. Editing is suppressed in that mode: the
    /// preview is a report, not something to drag around.
    ///
    /// Returns whatever the active tool wants done, for the caller to route
    /// through the history stack.
    pub fn ui(&mut self, ui: &mut egui::Ui, state: &mut CanvasState<'_>) -> Vec<ToolAction> {
        let available = ui.available_size();
        if available.x < 1.0 || available.y < 1.0 {
            return Vec::new();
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
        // Editing is disabled while previewing a generated job: the preview is
        // a report of what will run, and dragging it would only desynchronise
        // it from the document it came from.
        let mut actions = if state.toolpath.is_some() {
            Vec::new()
        } else {
            self.handle_tool(ui, &response, rect, ppp, state)
        };

        // Suppressed in preview for the same reason as editing: the menu's
        // entries all change the document, which the preview no longer reflects.
        if state.toolpath.is_none() {
            self.context_menu(&response, state, &mut actions);
        }

        self.paint_backdrop(ui, rect, ppp);

        // Rebuild geometry for this frame. Cheap because it is clipped to the
        // visible region.
        self.batch.clear();
        build_bed(
            &mut self.batch,
            self.bed,
            &self.camera,
            viewport_px,
            &self.theme,
        );

        match state.toolpath {
            Some(toolpath) => {
                hburn_render::build_job_bounds(&mut self.batch, toolpath, self.theme.out_of_bounds);
                let head = hburn_render::build_toolpath(
                    &mut self.batch,
                    toolpath,
                    state.doc,
                    state.preview_limit,
                    state.show_travels,
                    &self.theme,
                    // The anchor in the relative modes, `None` in absolute —
                    // exactly the question of whether the head's starting point
                    // is known before the job runs.
                    state.origin_marker,
                );
                // Only mark the head while scrubbing; at full extent it would
                // just sit on the last vertex and add noise.
                if let Some(head) = head
                    && state.preview_limit.is_some()
                {
                    hburn_render::build_head_marker(&mut self.batch, head, self.camera.px_per_mm);
                }
            }
            None => {
                hburn_render::build_document(
                    &mut self.batch,
                    state.doc,
                    self.camera.px_per_mm,
                    &self.theme,
                );
                // Over the document, under the selection furniture: the ghost
                // is the thing being judged, and handles are just controls.
                self.draw_ghost(state);
                self.draw_selection(state);
            }
        }

        // Drawn in both modes and last, so it sits on top of the artwork it
        // refers to. Where the job starts is worth seeing while arranging, not
        // only while previewing.
        if let Some(at) = state.origin_marker {
            hburn_render::build_origin_marker(&mut self.batch, at, self.camera.px_per_mm);
        }

        self.last_vertex_count = self.batch.len();

        // Images are only shown while editing. In preview the canvas is a
        // report of the toolpath, and the picture underneath would obscure the
        // scan lines that report is made of.
        let images = if state.toolpath.is_some() {
            Vec::new()
        } else {
            self.images.draws(state.doc)
        };

        let uniform = self.camera.uniform(viewport_px);
        ui.painter().add(egui_wgpu::Callback::new_paint_callback(
            rect,
            CanvasCallback {
                batch: self.batch.clone(),
                images,
                uniform,
            },
        ));

        actions
    }

    /// Fill in the canvas and the bed, underneath everything else.
    ///
    /// The bed is a different shade from its surroundings so that artwork
    /// hanging off the edge is obvious without having to find the outline.
    fn paint_backdrop(&self, ui: &egui::Ui, rect: egui::Rect, ppp: f64) {
        let palette = crate::theme::Palette::of(ui);
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0.0, palette.canvas);

        #[allow(clippy::cast_possible_truncation)]
        let corner = |x: f64, y: f64| {
            let px = self.camera.world_to_screen(Point::new(x, y)) / ppp;
            rect.center() + egui::vec2(px.x as f32, px.y as f32)
        };
        painter.rect_filled(
            egui::Rect::from_two_pos(
                corner(self.bed.x0, self.bed.y0),
                corner(self.bed.x1, self.bed.y1),
            ),
            0.0,
            palette.bed,
        );
    }

    /// The canvas context menu.
    ///
    /// Opened by a right *click*. Right *drag* still pans — egui distinguishes
    /// the two, so the existing pan gesture is unaffected and only a press that
    /// never moved opens the menu.
    ///
    /// Everything here is expressed as a [`ToolAction`], so the app routes it
    /// through the history stack exactly like a drag. Nothing mutates the
    /// document from inside the menu closure.
    fn context_menu(
        &mut self,
        response: &egui::Response,
        state: &mut CanvasState<'_>,
        actions: &mut Vec<ToolAction>,
    ) {
        // Right-clicking a shape that is not selected selects it first,
        // otherwise the menu silently acts on whatever was selected before —
        // which is somewhere else on the canvas.
        if response.secondary_clicked()
            && let Some(world) = self.cursor_world
        {
            let tolerance = crate::tool::PICK_TOLERANCE_PX / self.camera.px_per_mm;
            if let Some(hit) = state.doc.hit_test(world, tolerance)
                && !state.selection.contains(hit)
            {
                state.selection.set(vec![hit]);
                state.selection.expand_to_groups(state.doc);
            }
        }

        response.context_menu(|ui| {
            let ids: Vec<_> = state.selection.ids().to_vec();
            let groups = state.selection.groups(state.doc);

            if ids.is_empty() {
                ui.label("Nothing selected");
                ui.separator();
                if ui
                    .add(IconButton::new(
                        Icon::MoveToOrigin,
                        "Move artwork to bed origin",
                    ))
                    .clicked()
                {
                    Self::push_move_to_origin_impl(state.doc, actions);
                    ui.close();
                }
                return;
            }

            // Grouping needs at least two shapes; one shape "grouped" with
            // nothing behaves identically to no group and just adds state.
            let can_group = ids.len() > 1;
            if ui
                .add_enabled(can_group, IconButton::new(Icon::Group, "Group"))
                .on_hover_text("Select and move these together.")
                .on_disabled_hover_text("Select two or more shapes to group them.")
                .clicked()
            {
                actions.push(ToolAction::Edit(Box::new(hburn_doc::SetShapeGroup::group(
                    ids.clone(),
                    state.doc.next_group_id(),
                ))));
                ui.close();
            }

            if ui
                .add_enabled(
                    !groups.is_empty(),
                    IconButton::new(Icon::Ungroup, "Ungroup"),
                )
                .on_disabled_hover_text("The selection is not grouped.")
                .clicked()
            {
                actions.push(ToolAction::Edit(Box::new(
                    hburn_doc::SetShapeGroup::ungroup(ids.clone()),
                )));
                ui.close();
            }

            ui.separator();

            // Only for a single image: threshold and despeckle describe one
            // picture, and one set of them across several would be wrong for
            // most of them.
            let image = match ids.as_slice() {
                [only] if state.doc.get(*only).is_some_and(hburn_doc::Shape::is_image) => {
                    Some(*only)
                }
                _ => None,
            };
            if ui
                .add_enabled(
                    image.is_some(),
                    IconButton::new(Icon::Trace, "Trace image to outlines…"),
                )
                .on_disabled_hover_text("Select a single image to trace it.")
                .clicked()
                && let Some(id) = image
            {
                actions.push(ToolAction::OpenTrace(id));
                ui.close();
            }

            // Indented by an empty icon, to line up with its neighbours.
            let indent = egui::Atom::custom(egui::Id::NULL, egui::vec2(18.0, 1.0));
            ui.menu_button((indent, "Send to layer"), |ui| {
                // Only layers that already carry work, plus the first free one.
                // Thirty rows would be a wall of numbers to scroll past.
                let mut offered: Vec<u8> =
                    state.doc.iter().map(|(_, s)| s.layer).collect::<Vec<_>>();
                offered.push(state.doc.first_free_layer());
                offered.sort_unstable();
                offered.dedup();

                for layer in offered {
                    if ui.button(format!("Layer {layer:02}")).clicked() {
                        actions.push(ToolAction::Edit(Box::new(hburn_doc::SetShapeLayer::new(
                            ids.clone(),
                            layer,
                        ))));
                        ui.close();
                    }
                }
            });

            if ui
                .add(IconButton::new(
                    Icon::MoveToOrigin,
                    "Move artwork to bed origin",
                ))
                .clicked()
            {
                Self::push_move_to_origin_impl(state.doc, actions);
                ui.close();
            }

            ui.separator();

            if ui
                .add(IconButton::new(Icon::Trash, "Delete").shortcut("Del"))
                .clicked()
            {
                actions.push(ToolAction::Edit(Box::new(hburn_doc::DeleteShapes::new(
                    ids.clone(),
                ))));
                ui.close();
            }
        });
    }

    /// Shift every shape so the artwork's lower-left corner sits at X0 Y0.
    ///
    /// Whole document rather than the selection: it exists to get artwork out
    /// of negative coordinates, which is where a soft-limit alarm mid-cut comes
    /// from, and moving only part of it would just break the arrangement.
    fn push_move_to_origin_impl(doc: &Document, actions: &mut Vec<ToolAction>) {
        let Some(bounds) = doc.bounds() else {
            return;
        };
        let (dx, dy) = (-bounds.x0, -bounds.y0);
        if dx.abs() < 1e-6 && dy.abs() < 1e-6 {
            return;
        }
        let ids: Vec<_> = doc.iter().map(|(id, _)| id).collect();
        if ids.is_empty() {
            return;
        }
        actions.push(ToolAction::Edit(Box::new(
            hburn_doc::TransformShapes::translate(ids, dx, dy),
        )));
    }

    /// Draw geometry a dialog is proposing, before it exists in the document.
    fn draw_ghost(&mut self, state: &CanvasState<'_>) {
        if state.ghost.is_empty() {
            return;
        }
        // Same tolerance as the document, so the preview is not smoother than
        // what gets added — the point is to judge the real result.
        let tolerance = hburn_geom::render_tolerance(self.camera.px_per_mm);
        for path in state.ghost {
            for poly in hburn_geom::flatten_bezpath(path, tolerance) {
                self.batch.polyline(&poly, hburn_render::GHOST_COLOR);
            }
        }
    }

    /// Draw the selection box, handles and any rubber band.
    fn draw_selection(&mut self, state: &CanvasState<'_>) {
        if let Some(band) = state.tool.band() {
            hburn_render::build_band(&mut self.batch, band);
        }

        // What a creation tool is about to make. Drawn as the actual outline,
        // not a rectangle: judging an ellipse against a bounding box is guessing.
        if let Some(path) = state.tool.preview(self.last_modifiers) {
            let tolerance = hburn_geom::render_tolerance(self.camera.px_per_mm);
            for poly in hburn_geom::flatten_bezpath(&path, tolerance) {
                self.batch.polyline(&poly, hburn_render::SELECTION_COLOR);
            }
        }

        let Some(bounds) = state.selection.bounds(state.doc) else {
            return;
        };
        let offset = crate::tool::ROTATE_OFFSET_PX / self.camera.px_per_mm;
        let mut handles: Vec<Point> = crate::tool::Handle::SCALE
            .into_iter()
            .map(|h| h.position(bounds, offset))
            .collect();
        handles.push(crate::tool::Handle::Rotate.position(bounds, offset));

        hburn_render::build_selection(
            &mut self.batch,
            bounds,
            self.camera.px_per_mm,
            crate::tool::ROTATE_OFFSET_PX,
            &handles,
        );
        hburn_render::build_move_marker(
            &mut self.batch,
            crate::tool::Handle::Move.position(bounds, offset),
            self.camera.px_per_mm,
        );

        // Only during a drag: a permanently-lit guide wherever a shape happens
        // to line up would be noise, and the question the guide answers — "why
        // did it stop there?" — is only asked while dragging.
        if state.tool.is_dragging() && state.snap.enabled {
            // Half a screen pixel: a snapped edge sits exactly on its target,
            // so this only has to absorb floating-point dust. Anything looser
            // lights guides for edges that merely happen to be nearby.
            let tolerance = 0.5 / self.camera.px_per_mm;
            let guides = crate::snap::active_guides(
                bounds,
                &self.snap_targets,
                tolerance,
                GUIDE_OVERHANG_PX / self.camera.px_per_mm,
            );
            hburn_render::build_guides(&mut self.batch, &guides);
        }
    }

    /// Route pointer events to the active tool.
    fn handle_tool(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        rect: egui::Rect,
        ppp: f64,
        state: &mut CanvasState<'_>,
    ) -> Vec<ToolAction> {
        let center = rect.center();
        let to_world = |pos: egui::Pos2| -> Point {
            self.camera.screen_to_world(Vec2::new(
                f64::from(pos.x - center.x) * ppp,
                f64::from(pos.y - center.y) * ppp,
            ))
        };

        let modifiers = ui.input(|i| Modifiers {
            shift: i.modifiers.shift,
            ctrl: i.modifiers.command,
            alt: i.modifiers.alt,
        });

        let world = response
            .interact_pointer_pos()
            .or_else(|| response.hover_pos())
            .map_or_else(|| Point::new(0.0, 0.0), to_world);

        // Where the button actually went down, which is *not* where the pointer
        // is when egui reports a drag: egui only calls it a drag once the
        // pointer has moved past its own threshold, by which point it has left
        // whatever thin outline the user was aiming at. Hit-testing at the
        // current position instead means you can never grab a line and drag it
        // in one motion — it would rubber-band past it every time.
        let press = ui
            .input(|i| i.pointer.press_origin())
            .map_or(world, to_world);

        // Targets are rebuilt each frame from the unselected shapes. Cheap
        // relative to everything else the frame does, and it means a shape
        // deleted or hidden mid-drag stops being a target immediately.
        let targets =
            crate::snap::SnapTargets::build(state.doc, state.selection, self.bed, state.snap);

        let mut ctx = ToolContext {
            doc: state.doc,
            selection: state.selection,
            world,
            modifiers,
            px_per_mm: self.camera.px_per_mm,
            snap: state.snap,
            snap_targets: &targets,
            fonts: state.fonts,
        };

        let mut actions = Vec::new();

        // A click and a drag are separate egui events; the tool needs a
        // down/up pair either way.
        if response.drag_started_by(egui::PointerButton::Primary) {
            log::debug!("tool: drag from {press:?} (pointer now {world:?})");
            ctx.world = press;
            actions.extend(state.tool.on_pointer_down(&mut ctx));
            ctx.world = world;
        }
        if response.dragged_by(egui::PointerButton::Primary) {
            actions.extend(state.tool.on_pointer_move(&mut ctx));
        }
        if response.drag_stopped_by(egui::PointerButton::Primary) {
            actions.extend(state.tool.on_pointer_up(&mut ctx));
            log::debug!("tool: drag ended, {} selected", ctx.selection.len());
        }
        if response.clicked() {
            ctx.world = press;
            actions.extend(state.tool.on_pointer_down(&mut ctx));
            actions.extend(state.tool.on_pointer_up(&mut ctx));
            ctx.world = world;
        }

        // Keys only apply when the canvas has focus, so Delete in a text field
        // does not wipe the selection.
        // Not while a text field has the keyboard. Hovering the canvas is
        // enough to reach this, so typing "Delete" into the text box with the
        // pointer resting over the artwork would delete the shape instead.
        if (response.hovered() || response.has_focus()) && !ui.ctx().egui_wants_keyboard_input() {
            let keys = ui.input(|i| {
                let mut keys = Vec::new();
                if i.key_pressed(egui::Key::Escape) {
                    keys.push(ToolKey::Escape);
                }
                if i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace) {
                    keys.push(ToolKey::Delete);
                }
                for (key, dx, dy) in [
                    (egui::Key::ArrowLeft, -1, 0),
                    (egui::Key::ArrowRight, 1, 0),
                    // Screen up is world +Y.
                    (egui::Key::ArrowUp, 0, 1),
                    (egui::Key::ArrowDown, 0, -1),
                ] {
                    if i.key_pressed(key) {
                        keys.push(ToolKey::Nudge(dx, dy));
                    }
                }
                keys
            });
            for key in keys {
                actions.extend(state.tool.on_key(key, &mut ctx));
            }
        }

        self.snap_targets = targets;
        self.last_modifiers = modifiers;
        actions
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

        // Primary belongs to the select tool now, so panning is middle or
        // right drag. Space-drag would be the third convention but conflicts
        // with using space as a shortcut later.
        if response.dragged_by(egui::PointerButton::Middle)
            || response.dragged_by(egui::PointerButton::Secondary)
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
    images: Vec<hburn_render::ImageDraw>,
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
        if let Some(renderer) = resources.get_mut::<hburn_render::ImageRenderer>() {
            renderer.prepare(device, queue, &self.images, self.uniform);
        }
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

        // Images first: the bed grid, cut outlines and selection handles all
        // need to read on top of the picture, not under it.
        if let Some(images) = resources.get::<hburn_render::ImageRenderer>() {
            images.paint(pass);
        }
        renderer.paint(pass);
    }
}
