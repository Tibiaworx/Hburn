//! Application shell: docked layout, frame loop and event routing.

use crate::MSAA_SAMPLES;
use crate::console::Console;
use crate::device_worker::{DeviceEvent, DeviceHandle};
use crate::job::JobPanel;
use crate::layers::LayersPanel;
use crate::tool::{SelectTool, ToolAction};
use crate::viewport::Viewport;
use egui_dock::{DockArea, DockState, NodeIndex};
use hburn_device::MachineStatus;
use hburn_doc::{Document, History, Selection, TransformShapes};
use hburn_geom::{Unit, Vec2};
use hburn_import::SvgOptions;
use hburn_render::SceneRenderer;
use std::time::Duration;

/// Panels that can be docked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Canvas,
    Shape,
    Layers,
    Job,
    Console,
}

impl Tab {
    fn title(self) -> &'static str {
        match self {
            Self::Canvas => "Canvas",
            Self::Shape => "Shape",
            Self::Layers => "Cuts & Layers",
            Self::Job => "Job",
            Self::Console => "Console",
        }
    }
}

/// Redraw interval while a machine is connected.
///
/// Status arrives at 5 Hz but the position readout and the head marker want to
/// look continuous, so repaint faster than the data rate. egui is otherwise
/// fully reactive and idles at zero CPU when nothing is attached.
const CONNECTED_REPAINT: Duration = Duration::from_millis(33);

/// Reference DPI for the zoom percentage: 96 dpi = 3.7795 px/mm.
const PX_PER_MM_AT_100_PERCENT: f64 = 96.0 / 25.4;

pub struct HburnApp {
    dock: DockState<Tab>,
    doc: Document,
    history: History,
    selection: Selection,
    tool: SelectTool,
    snap: crate::snap::SnapSettings,
    transform: crate::transform_panel::TransformPanel,
    viewport: Viewport,
    layers: LayersPanel,
    job: JobPanel,
    console: Console,
    device: DeviceHandle,
    status: Option<MachineStatus>,
    unit: Unit,
    svg_options: SvgOptions,
    raster_options: hburn_import::RasterOptions,
    needs_fit: bool,
}

impl HburnApp {
    /// Build the app and register GPU resources with egui's renderer.
    ///
    /// # Panics
    ///
    /// Panics if eframe was not initialised with the wgpu backend. That is a
    /// build configuration error rather than a runtime condition — the canvas
    /// cannot work without it, so failing loudly at startup beats presenting a
    /// permanently blank viewport.
    #[must_use]
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let render_state = cc
            .wgpu_render_state
            .as_ref()
            .expect("Hburn requires the wgpu backend; eframe was built without it");

        let renderer = SceneRenderer::new(
            &render_state.device,
            render_state.target_format,
            MSAA_SAMPLES,
        );
        let images = hburn_render::ImageRenderer::new(
            &render_state.device,
            render_state.target_format,
            MSAA_SAMPLES,
        );

        {
            let mut egui_renderer = render_state.renderer.write();
            egui_renderer.callback_resources.insert(renderer);
            egui_renderer.callback_resources.insert(images);
        }

        let mut dock = DockState::new(vec![Tab::Canvas]);
        let [_, right] = dock.main_surface_mut().split_right(
            NodeIndex::root(),
            0.66,
            vec![Tab::Shape, Tab::Layers, Tab::Job],
        );
        dock.main_surface_mut()
            .split_below(right, 0.55, vec![Tab::Console]);

        Self {
            dock,
            doc: Document::new(),
            history: History::new(),
            selection: Selection::new(),
            tool: SelectTool::new(),
            snap: crate::snap::SnapSettings::default(),
            transform: crate::transform_panel::TransformPanel::new(),
            viewport: Viewport::default(),
            layers: LayersPanel::default(),
            job: JobPanel::default(),
            console: Console::default(),
            // Wake the frame loop whenever the machine says something.
            // Without this the UI never notices a connection completing.
            device: DeviceHandle::spawn_with_waker({
                let ctx = cc.egui_ctx.clone();
                move || ctx.request_repaint()
            }),
            status: None,
            unit: Unit::Millimeters,
            svg_options: SvgOptions::default(),
            raster_options: hburn_import::RasterOptions::default(),
            needs_fit: true,
        }
    }

    /// Drain the device thread into the console, readout and job progress.
    fn pump_device(&mut self) {
        for event in self.device.poll() {
            self.console.handle_event(&event);
            match &event {
                DeviceEvent::Status(status) => self.status = Some((**status).clone()),
                DeviceEvent::JobProgress(progress) => {
                    self.job.progress = Some((**progress).clone());
                }
                DeviceEvent::Disconnected => {
                    // Otherwise the readout keeps showing the last known
                    // position of a machine that is no longer attached.
                    self.status = None;
                    self.job.progress = None;
                }
                _ => {}
            }
        }
    }

    /// Load a file given on the command line, or dropped onto the window.
    ///
    /// Also what makes "Open with Hburn" work from the file manager.
    pub fn open_path(&mut self, path: &std::path::Path) {
        self.import_path(path);
    }

    /// Load an SVG, replacing the current document.
    fn import_svg(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("SVG", &["svg"])
            .pick_file()
        else {
            return;
        };
        self.import_path(&path);
    }

    fn import_path(&mut self, path: &std::path::Path) {
        match hburn_import::import_file(path, &self.svg_options, &self.raster_options) {
            Ok(mut doc) => {
                // Preserve the bed size the user is working with; only the
                // artwork comes from the file.
                doc.meta = self.doc.meta.clone();
                self.doc = doc;
                // History describes edits to the document that just went away.
                self.history.clear();
                self.job.invalidate();
                self.job.progress = None;
                self.needs_fit = true;
                log::info!("imported {}", path.display());

                if self.doc.exceeds_bed() {
                    let hint = self.origin_offset().map_or_else(
                        || "artwork extends beyond the bed".to_string(),
                        |(dx, dy)| {
                            format!(
                                "artwork extends beyond the bed — Edit > Move to bed origin \
                                 would shift it by {dx:.1}, {dy:.1} mm"
                            )
                        },
                    );
                    self.console.push_notice_error(hint);
                }
            }
            Err(e) => {
                log::error!("import failed: {e}");
                self.console
                    .push_notice_error(format!("import failed: {e}"));
            }
        }
    }

    /// Translation that would put the artwork's lower-left corner on the bed
    /// origin, or `None` if it is already there or the document is empty.
    fn origin_offset(&self) -> Option<(f64, f64)> {
        let bounds = self.doc.bounds()?;
        let (dx, dy) = (-bounds.x0, -bounds.y0);
        (dx.abs() > 1e-6 || dy.abs() > 1e-6).then_some((dx, dy))
    }

    /// Translate every shape, recorded so it can be undone.
    fn move_all(&mut self, dx: f64, dy: f64) {
        let ids: Vec<_> = self.doc.iter().map(|(id, _)| id).collect();
        if ids.is_empty() {
            return;
        }
        self.history.push(
            &mut self.doc,
            Box::new(TransformShapes::translate(ids, dx, dy)),
        );
        self.after_edit();
    }

    fn undo(&mut self) {
        if self.history.undo(&mut self.doc) {
            self.after_edit();
        }
    }

    fn redo(&mut self) {
        if self.history.redo(&mut self.doc) {
            self.after_edit();
        }
    }

    /// Route what the tool asked for through the history stack.
    ///
    /// Applied here rather than inside the dock pass, where the document is
    /// already mutably borrowed by the panel viewer.
    fn apply_tool_actions(&mut self, ctx: &egui::Context, actions: Vec<ToolAction>) {
        let mut changed = false;
        // Selection changes and drag-end are invisible to egui's reactive
        // scheduler: it only knows the pointer moved, and by the time the tool
        // has decided what that meant the frame is already drawn. Without an
        // explicit repaint the new selection is not painted until the user
        // happens to move the mouse again.
        let repaint = !actions.is_empty();

        for action in actions {
            match action {
                ToolAction::Edit(edit) => {
                    self.history.push(&mut self.doc, edit);
                    changed = true;
                }
                ToolAction::BeginGesture => self.history.begin_gesture(),
                ToolAction::EndGesture => self.history.end_gesture(),
                ToolAction::Repaint => {}
            }
        }

        if repaint {
            ctx.request_repaint();
        }
        if changed {
            // Deleting shapes and undoing that mints new ids, so a stale
            // selection would keep pointing at handles that no longer resolve.
            self.selection.retain_live(&self.doc);
            self.after_edit();
        }
    }

    /// Invalidate anything derived from the document.
    ///
    /// A generated toolpath that no longer matches the geometry is worse than
    /// none: the preview would show a job that is not the one that would run.
    fn after_edit(&mut self) {
        self.job.invalidate();
    }

    /// Keyboard shortcuts that apply regardless of which panel has focus.
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        // Skip while a text field is active, or typing "z" into the console
        // would undo instead.
        if ctx.egui_wants_keyboard_input() {
            return;
        }

        let (undo, redo) = ctx.input_mut(|i| {
            (
                i.consume_shortcut(&egui::KeyboardShortcut::new(
                    egui::Modifiers::COMMAND,
                    egui::Key::Z,
                )),
                i.consume_shortcut(&egui::KeyboardShortcut::new(
                    egui::Modifiers::COMMAND,
                    egui::Key::Y,
                )) || i.consume_shortcut(&egui::KeyboardShortcut::new(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::Z,
                )),
            )
        });

        if undo {
            self.undo();
        }
        if redo {
            self.redo();
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("hburn-menu").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("Import SVG…").clicked() {
                        ui.close();
                        self.import_svg();
                    }
                    ui.separator();
                    if ui.button("Quit").clicked() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
                ui.menu_button("Edit", |ui| {
                    let undo = self
                        .history
                        .undo_label()
                        .map_or_else(|| "Undo".to_string(), |l| format!("Undo {l}"));
                    if ui
                        .add_enabled(self.history.can_undo(), egui::Button::new(undo))
                        .clicked()
                    {
                        self.undo();
                        ui.close();
                    }

                    let redo = self
                        .history
                        .redo_label()
                        .map_or_else(|| "Redo".to_string(), |l| format!("Redo {l}"));
                    if ui
                        .add_enabled(self.history.can_redo(), egui::Button::new(redo))
                        .clicked()
                    {
                        self.redo();
                        ui.close();
                    }

                    ui.separator();

                    // Artwork routinely arrives partly in negative coordinates —
                    // Inkscape places relative to its own page, not to a bed —
                    // and GRBL answers that with a soft-limit alarm mid-cut or a
                    // gantry crash. Until the move tool lands this is the way
                    // out, so it belongs in the menu rather than in a tooltip.
                    let offset = self.origin_offset();
                    if ui
                        .add_enabled(offset.is_some(), egui::Button::new("Move to bed origin"))
                        .on_hover_text(
                            "Shift everything so the lower-left corner of the artwork \
                             sits at X0 Y0.",
                        )
                        .clicked()
                        && let Some((dx, dy)) = offset
                    {
                        self.move_all(dx, dy);
                        ui.close();
                    }
                });

                ui.menu_button("View", |ui| {
                    if ui.button("Zoom to fit").clicked() {
                        self.needs_fit = true;
                        ui.close();
                    }
                    ui.separator();
                    ui.radio_value(&mut self.unit, Unit::Millimeters, "Millimeters");
                    ui.radio_value(&mut self.unit, Unit::Inches, "Inches");
                });
                ui.menu_button("Machine", |ui| {
                    ui.label("Bed size");
                    ui.add(
                        egui::DragValue::new(&mut self.doc.meta.bed_width)
                            .range(10.0..=2000.0)
                            .prefix("W "),
                    );
                    ui.add(
                        egui::DragValue::new(&mut self.doc.meta.bed_height)
                            .range(10.0..=2000.0)
                            .prefix("H "),
                    );
                    ui.separator();
                    ui.label("Max power value ($30)").on_hover_text(
                        "Must match the machine's $30 setting. A mismatch is the \
                             most common cause of a laser that barely marks, or one \
                             that runs everything at full power.",
                    );
                    ui.add(
                        egui::DragValue::new(&mut self.job.profile.max_spindle_value)
                            .range(1.0..=100_000.0),
                    );
                });
                ui.menu_button("Help", |ui| {
                    ui.label("Hburn — laser design and control");
                    ui.label(format!("version {}", env!("CARGO_PKG_VERSION")));
                });
            });
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("hburn-status").show(ui, |ui| {
            ui.horizontal(|ui| {
                match self.viewport.cursor_world {
                    Some(p) => ui.monospace(format!(
                        "{:>8.2}, {:>8.2} {}",
                        self.unit.from_mm(p.x),
                        self.unit.from_mm(p.y),
                        self.unit.suffix()
                    )),
                    None => ui.monospace("       —,        —"),
                };
                ui.separator();
                ui.monospace(format!(
                    "{:.0}%",
                    self.viewport.camera.px_per_mm * 100.0 / PX_PER_MM_AT_100_PERCENT
                ));
                ui.separator();
                ui.weak(format!("{} shapes", self.doc.len()));

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak(format!(
                        "bed {:.0} × {:.0} mm",
                        self.doc.meta.bed_width, self.doc.meta.bed_height
                    ));
                });
            });
        });
    }
}

impl eframe::App for HburnApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump_device();
        self.handle_shortcuts(ctx);
        if self.console.is_connected() {
            ctx.request_repaint_after(CONNECTED_REPAINT);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        crate::glyphs::check_once(ui.ctx());
        self.menu_bar(ui);
        self.status_bar(ui);

        // Keep the canvas bed in step with the machine profile.
        self.viewport.bed =
            hburn_geom::Rect::new(0.0, 0.0, self.doc.meta.bed_width, self.doc.meta.bed_height);

        let style = egui_dock::Style::from_egui(ui.style().as_ref());
        let mut actions = Vec::new();
        let mut viewer = Viewer {
            doc: &mut self.doc,
            selection: &mut self.selection,
            tool: &mut self.tool,
            snap: &mut self.snap,
            transform: &mut self.transform,
            unit: &self.unit,
            viewport: &mut self.viewport,
            layers: &mut self.layers,
            job: &mut self.job,
            console: &mut self.console,
            device: &self.device,
            status: self.status.as_ref(),
            needs_fit: &mut self.needs_fit,
            actions: &mut actions,
        };

        DockArea::new(&mut self.dock)
            .style(style)
            // No close or collapse affordances: there is no UI yet for
            // reopening a closed panel, so offering to close one is a trap.
            .show_close_buttons(false)
            .show_leaf_close_all_buttons(false)
            .show_leaf_collapse_buttons(false)
            .show_inside(ui, &mut viewer);

        let ctx = ui.ctx().clone();
        self.apply_tool_actions(&ctx, actions);
    }
}

/// Borrows the app's state for the duration of one `DockArea` pass.
struct Viewer<'a> {
    doc: &'a mut Document,
    selection: &'a mut Selection,
    tool: &'a mut SelectTool,
    snap: &'a mut crate::snap::SnapSettings,
    transform: &'a mut crate::transform_panel::TransformPanel,
    unit: &'a Unit,
    viewport: &'a mut Viewport,
    layers: &'a mut LayersPanel,
    job: &'a mut JobPanel,
    console: &'a mut Console,
    device: &'a DeviceHandle,
    status: Option<&'a MachineStatus>,
    needs_fit: &'a mut bool,
    /// Tool output, drained by the app after the dock pass.
    ///
    /// The tool cannot touch history directly from in here: `Viewer` borrows
    /// the document mutably, and applying an edit needs both at once.
    actions: &'a mut Vec<ToolAction>,
}

impl egui_dock::TabViewer for Viewer<'_> {
    type Tab = Tab;

    fn title(&mut self, tab: &mut Self::Tab) -> egui::WidgetText {
        tab.title().into()
    }

    fn ui(&mut self, ui: &mut egui::Ui, tab: &mut Self::Tab) {
        match tab {
            Tab::Canvas => {
                // A frame inside the canvas tab is the earliest point at which
                // the real viewport size is known, so deferred fitting happens
                // here rather than in `HburnApp::new`.
                if *self.needs_fit {
                    let size = ui.available_size();
                    let ppp = f64::from(ui.ctx().pixels_per_point());
                    if size.x > 1.0 && size.y > 1.0 {
                        self.viewport.zoom_to_fit(Vec2::new(
                            f64::from(size.x) * ppp,
                            f64::from(size.y) * ppp,
                        ));
                        *self.needs_fit = false;
                    }
                }

                let preview = if self.job.show_preview {
                    self.job.toolpath.as_ref()
                } else {
                    None
                };
                let mut state = crate::viewport::CanvasState {
                    doc: self.doc,
                    selection: self.selection,
                    tool: self.tool,
                    toolpath: preview,
                    preview_limit: self.job.preview_limit(),
                    show_travels: self.job.show_travels,
                    snap: self.snap,
                };
                self.actions.extend(self.viewport.ui(ui, &mut state));
            }

            Tab::Shape => {
                self.actions.extend(self.transform.ui(
                    ui,
                    self.doc,
                    self.selection,
                    self.snap,
                    *self.unit,
                ));
            }

            Tab::Layers => {
                // Changing a cut setting invalidates any generated toolpath:
                // showing a preview that no longer matches what would be cut is
                // worse than showing none.
                if self.layers.ui(ui, self.doc) {
                    self.job.invalidate();
                }
            }

            Tab::Job => {
                self.job.ui(
                    ui,
                    self.doc,
                    self.device,
                    self.status,
                    self.console.is_connected(),
                );
            }

            Tab::Console => self.console.ui(ui, self.device, self.status),
        }
    }

    fn closeable(&mut self, _tab: &mut Self::Tab) -> bool {
        false
    }
}
