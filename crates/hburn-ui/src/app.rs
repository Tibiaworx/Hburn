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

/// Which tool the canvas is driving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolId {
    Select,
    Shape(crate::shape_tool::ShapeKind),
    Text,
}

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
    /// Which file the document belongs to, and whether it has unsaved work.
    project: crate::project::Project,
    history: History,
    selection: Selection,
    /// Which tool the canvas is driving.
    ///
    /// Both tools are kept alive rather than boxed and swapped, so switching to
    /// Rectangle and back does not forget the polygon's side count or the
    /// select tool's drag state.
    active_tool: ToolId,
    tool: SelectTool,
    shape_tool: crate::shape_tool::ShapeTool,
    text_tool: crate::text_tool::TextTool,
    /// Layer new shapes and text are created on.
    ///
    /// One value shared by both creation tools rather than one each: "which
    /// layer am I drawing on" is a property of the moment, not of the tool, and
    /// two copies would disagree the first time someone switched between them.
    current_layer: u8,
    /// System fonts, loaded once on the first frame.
    ///
    /// Measured at ~50ms for 316 families, which is lost against wgpu adapter
    /// setup, so this is not worth deferring further — the `OnceLock` is here
    /// to keep it to *once*, not to postpone it.
    fonts: std::sync::OnceLock<hburn_text::FontLibrary>,
    /// Saved cut settings, shared across every project.
    materials: hburn_doc::MaterialLibrary,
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
    /// Last title handed to the windowing system, to avoid re-sending it.
    shown_title: String,
    /// Set once the user has agreed to quit, so the re-issued close request is
    /// not intercepted a second time and the window can never be trapped.
    closing: bool,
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
            project: crate::project::Project::new(),
            history: History::new(),
            selection: Selection::new(),
            active_tool: ToolId::Select,
            tool: SelectTool::new(),
            shape_tool: crate::shape_tool::ShapeTool::new(crate::shape_tool::ShapeKind::Rectangle),
            text_tool: crate::text_tool::TextTool::new(),
            current_layer: 0,
            fonts: std::sync::OnceLock::new(),
            // A library that fails to load is reported when the panel is first
            // used rather than here, where there is no console to report into
            // yet. An unreadable file must not stop the app opening.
            materials: hburn_doc::default_library_path()
                .and_then(|path| {
                    hburn_doc::MaterialLibrary::load(&path)
                        .map_err(|e| log::warn!("could not read the material library: {e}"))
                        .ok()
                })
                .unwrap_or_default(),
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
            shown_title: String::new(),
            closing: false,
        }
    }

    /// Carry out what the material row asked for.
    ///
    /// Applying goes through the history stack — it replaces every cut setting
    /// on the layer at once, which is exactly the kind of change someone wants
    /// to take back after seeing the preview.
    fn apply_material_actions(&mut self, actions: Vec<crate::layers::MaterialAction>) {
        use crate::layers::MaterialAction;

        let mut library_changed = false;
        for action in actions {
            match action {
                MaterialAction::Apply { layer, name } => {
                    let Some(material) = self.materials.get(&name) else {
                        continue;
                    };
                    if hburn_doc::machine_differs(material, &self.job.profile.name) {
                        self.console.push_notice_error(format!(
                            "{name} was saved on {} — check the power before running it here",
                            material.machine
                        ));
                    }
                    let settings = material.settings.clone();
                    self.history.push(
                        &mut self.doc,
                        Box::new(hburn_doc::SetCutSettingsEdit::new(layer, settings)),
                    );
                    self.after_edit();
                }

                MaterialAction::Save { layer, name } => {
                    let Some(settings) = self.doc.layer(layer).map(|l| l.settings.clone()) else {
                        continue;
                    };
                    self.materials.insert(hburn_doc::Material::new(
                        name.clone(),
                        self.job.profile.name.clone(),
                        settings,
                    ));
                    library_changed = true;
                    log::info!("saved material {name}");
                }

                MaterialAction::Delete { name } => {
                    library_changed |= self.materials.remove(&name);
                }
            }
        }

        if library_changed {
            self.save_materials();
        }
    }

    /// Write the material library out.
    ///
    /// Immediately on every change rather than at exit: these are numbers found
    /// by burning test grids, and losing them to a crash would mean burning
    /// them again.
    fn save_materials(&mut self) {
        let Some(path) = hburn_doc::default_library_path() else {
            self.console
                .push_notice_error("no config directory — materials cannot be saved".to_string());
            return;
        };
        if let Err(e) = self.materials.save(&path) {
            log::error!("could not save materials: {e}");
            self.console
                .push_notice_error(format!("could not save materials: {e}"));
        }
    }

    /// System fonts, loaded on first use.
    fn fonts(&self) -> &hburn_text::FontLibrary {
        self.fonts.get_or_init(hburn_text::FontLibrary::system)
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
    /// Also what makes "Open with Hburn" work from the file manager, which is
    /// why the project extension is dispatched here rather than only in the
    /// menu: double-clicking a `.hburn` file has to open it, not try to import
    /// it as artwork.
    pub fn open_path(&mut self, path: &std::path::Path) {
        if crate::project::is_project_path(path) {
            self.open_project_path(path);
        } else {
            self.import_path(path);
        }
    }

    /// Ask before throwing away unsaved work.
    ///
    /// Returns whether to go ahead. Save is offered rather than only
    /// yes/no, because "you have unsaved changes, discard them?" with no way to
    /// keep them is a dialog that only ever loses work.
    fn confirm_discard(&mut self, what: &str) -> bool {
        if !self.project.needs_confirmation() {
            return true;
        }
        // Every button spelled out, because the labels cannot be. rfd only
        // supports custom button text behind a non-default feature, so the
        // choices arrive as Yes/No/Cancel — and "Yes" to "this will discard
        // your changes" reads as "yes, go ahead and discard" when it actually
        // means "save first". Choosing it then opened a Save As dialog filtered
        // to .hburn, which looked like Import refusing to show anything else.
        match rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title("Save before continuing?")
            .set_description(format!(
                "{} has unsaved changes.\n\n\
                 Yes — save it first, then continue.\n\
                 No — discard the changes and continue.\n\
                 Cancel — go back, changing nothing.\n\n\
                 ({what})",
                self.project
                    .path()
                    .map_or_else(|| "This document".to_string(), |p| p.display().to_string())
            ))
            .set_buttons(rfd::MessageButtons::YesNoCancel)
            .show()
        {
            // Yes = save first, and only continue if the save actually happened;
            // cancelling the file dialog must not then discard the work.
            rfd::MessageDialogResult::Yes => self.save_project(),
            rfd::MessageDialogResult::No => true,
            _ => false,
        }
    }

    /// Start over with an empty document.
    fn new_document(&mut self) {
        if !self.confirm_discard("Starting a new document") {
            return;
        }
        // Keep the machine profile: the bed does not change because the artwork
        // did.
        let meta = self.doc.meta.clone();
        self.doc = Document::new();
        self.doc.meta = meta;
        self.reset_derived_state();
        self.project.reset();
    }

    /// Everything that describes the old document and would be wrong for a new
    /// one.
    fn reset_derived_state(&mut self) {
        self.history.clear();
        self.selection.clear();
        self.job.invalidate();
        self.job.progress = None;
        self.needs_fit = true;
        // Past whatever arrived with the document. Cut settings live on the
        // layer, so drawing onto the imported artwork's layer would engrave a
        // new square at the face's settings — which is never the intent.
        self.current_layer = self.doc.first_free_layer();
    }

    fn open_project(&mut self) {
        if !self.confirm_discard("Opening another document") {
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Hburn project", &[crate::project::EXTENSION])
            .pick_file()
        else {
            return;
        };
        self.open_project_path(&path);
    }

    fn open_project_path(&mut self, path: &std::path::Path) {
        match crate::project::open(path) {
            Ok(doc) => {
                self.doc = doc;
                // Text outlines are not saved — fonts differ between machines,
                // so text arrives with no geometry and must be re-shaped here.
                let fonts = self.fonts.get_or_init(hburn_text::FontLibrary::system);
                let substituted = self.doc.rebuild_text(fonts);
                if substituted > 0 {
                    // Said out loud rather than silently substituted: the text
                    // will be a different width, which moves things.
                    self.console.push_notice_error(format!(
                        "{substituted} text run{} used a font that is not installed here \
                         and had to be substituted",
                        if substituted == 1 { "" } else { "s" }
                    ));
                }
                self.reset_derived_state();
                self.project.mark_opened(path.to_path_buf());
                log::info!("opened {}", path.display());
            }
            Err(e) => {
                log::error!("open failed: {e}");
                self.console.push_notice_error(format!("open failed: {e}"));
            }
        }
    }

    /// Save to the current path, asking for one if there is none.
    ///
    /// Returns whether the document is now safely on disk — the callers that
    /// are about to discard it need to know.
    fn save_project(&mut self) -> bool {
        let Some(path) = self.project.path().map(std::path::Path::to_path_buf) else {
            return self.save_project_as();
        };
        self.write_project(&path)
    }

    fn save_project_as(&mut self) -> bool {
        let dialog =
            rfd::FileDialog::new().add_filter("Hburn project", &[crate::project::EXTENSION]);
        let dialog = match self.project.path() {
            Some(p) => dialog.set_file_name(p.file_name().unwrap_or_default().to_string_lossy()),
            None => dialog.set_file_name(format!("untitled.{}", crate::project::EXTENSION)),
        };
        let Some(path) = dialog.save_file() else {
            return false;
        };
        self.write_project(&crate::project::with_extension(&path))
    }

    fn write_project(&mut self, path: &std::path::Path) -> bool {
        match crate::project::save(&self.doc, path) {
            Ok(()) => {
                self.project.mark_saved(path.to_path_buf());
                log::info!("saved {}", path.display());
                true
            }
            Err(e) => {
                log::error!("save failed: {e}");
                self.console.push_notice_error(format!("save failed: {e}"));
                false
            }
        }
    }

    /// Keep the window title in step with the file and its dirty state.
    ///
    /// Only sent when it changes: the command goes to the windowing system, and
    /// re-setting the same title every frame is wasted work.
    fn sync_title(&mut self, ctx: &egui::Context) {
        let title = self.project.title();
        if self.shown_title != title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.shown_title = title;
        }
    }

    /// Intercept the window's close button so unsaved work gets a prompt.
    ///
    /// Without this the whole confirm-on-discard flow is bypassed by the one
    /// gesture people actually use to quit.
    fn handle_close_request(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.closing || !self.project.needs_confirmation() {
            return;
        }
        // Take back the close while the dialog is up, then re-issue it if the
        // user is happy to lose the work.
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        if self.confirm_discard("Quitting") {
            self.closing = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Load artwork, replacing the current document.
    ///
    /// One item for every format rather than one per format: the importer
    /// already dispatches on extension, and a menu that offered SVG but not PNG
    /// implied the raster pipeline did not exist.
    fn import_artwork(&mut self) {
        if !self.confirm_discard("Importing") {
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Artwork", hburn_import::SUPPORTED_EXTENSIONS)
            .add_filter("Vector", &["svg"])
            .add_filter(
                "Images",
                &["png", "jpg", "jpeg", "bmp", "gif", "webp", "tif", "tiff"],
            )
            // An escape hatch. The importer dispatches on extension and will
            // say so if it cannot read the file, which is a better failure than
            // a dialog that will not show the file at all.
            .add_filter("All files", &["*"])
            .pick_file()
        else {
            return;
        };
        self.import_path(&path);
    }

    /// Open or import anything dropped onto the window.
    ///
    /// Dragging a photo onto the canvas is how people expect to place one, and
    /// it was the only obvious route that did nothing at all.
    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<std::path::PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            log::debug!("dropped files seen: {dropped:?}");
        }
        // Only the first: importing replaces the document, so a multi-file drop
        // would leave whichever landed last and silently discard the rest.
        let Some(path) = dropped.into_iter().next() else {
            return;
        };
        if !self.confirm_discard("Opening a dropped file") {
            return;
        }
        self.open_path(&path);
    }

    fn import_path(&mut self, path: &std::path::Path) {
        match hburn_import::import_file(path, &self.svg_options, &self.raster_options) {
            Ok(mut doc) => {
                // Preserve the bed size the user is working with; only the
                // artwork comes from the file.
                doc.meta = self.doc.meta.clone();
                self.doc = doc;
                // History describes edits to the document that just went away.
                self.reset_derived_state();
                // Imported artwork is worth saving but has nowhere to go: the
                // SVG is not a project file, so Save must ask for a name rather
                // than overwrite whatever was open before.
                self.project.imported();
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
                ToolAction::SelectAdded(count) => {
                    // Resolved here rather than in the tool: ids only exist
                    // once the edit above has been applied, and the shapes just
                    // added are the last in draw order.
                    let ids: Vec<_> = self.doc.order.iter().rev().take(count).copied().collect();
                    self.selection.set(ids);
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
        self.project.touch();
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

        // Ctrl+S is the gesture people use instead of reading the File menu; a
        // save feature without it is a save feature nobody uses.
        let (save, save_as, open, new) = ctx.input_mut(|i| {
            let mut shortcut =
                |modifiers, key| i.consume_shortcut(&egui::KeyboardShortcut::new(modifiers, key));
            (
                shortcut(egui::Modifiers::COMMAND, egui::Key::S),
                shortcut(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::S,
                ),
                shortcut(egui::Modifiers::COMMAND, egui::Key::O),
                shortcut(egui::Modifiers::COMMAND, egui::Key::N),
            )
        });

        // Save As is checked first: its shortcut includes Save's modifiers, and
        // egui matches modifiers exactly, but relying on that ordering-free is
        // one refactor away from Ctrl+Shift+S silently saving in place.
        if save_as {
            self.save_project_as();
        } else if save {
            self.save_project();
        }
        if open {
            self.open_project();
        }
        if new {
            self.new_document();
        }
    }

    /// The vertical tool strip down the left edge.
    fn tool_strip(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("hburn-tools")
            .exact_size(46.0)
            .show(ui, |ui| {
                if let Some(id) = crate::tool_strip::ui(ui, self.active_tool) {
                    self.active_tool = id;
                    if let ToolId::Shape(kind) = id {
                        self.shape_tool.kind = kind;
                    }
                }
            });
    }

    /// Options for whatever tool is active.
    ///
    /// A separate bar from the strip because these need horizontal room — the
    /// text box especially — and a 42px column has none.
    fn tool_options(&mut self, ui: &mut egui::Ui) {
        use crate::shape_tool::ShapeKind;

        if self.active_tool == ToolId::Select {
            return;
        }

        egui::Panel::top("hburn-tool-options").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if self.active_tool == ToolId::Shape(ShapeKind::Polygon) {
                    ui.label("Sides");
                    ui.add(
                        egui::DragValue::new(&mut self.shape_tool.sides)
                            .range(hburn_geom::MIN_POLYGON_SIDES..=hburn_geom::MAX_POLYGON_SIDES),
                    );
                    ui.separator();
                }

                if self.active_tool == ToolId::Text {
                    let families = self.fonts().families();
                    if self.text_tool.spec.family.is_empty() {
                        self.text_tool.spec.family =
                            self.fonts().fallback_family().unwrap_or_default();
                    }

                    // Typed here, before placing. Previously the only way to
                    // set the string was to place the default text and then go
                    // find the Shape panel, which is a strange way to be asked
                    // to write something.
                    ui.add(
                        egui::TextEdit::singleline(&mut self.text_tool.spec.text)
                            .desired_width(180.0)
                            .hint_text("Text to place"),
                    );

                    egui::ComboBox::from_id_salt("hburn-font")
                        .width(150.0)
                        .selected_text(self.text_tool.spec.family.clone())
                        .show_ui(ui, |ui| {
                            // Hundreds of families on a typical machine, so the
                            // list scrolls rather than covering the window.
                            egui::ScrollArea::vertical()
                                .max_height(320.0)
                                .show(ui, |ui| {
                                    for family in &families {
                                        if ui
                                            .selectable_label(
                                                &self.text_tool.spec.family == family,
                                                family,
                                            )
                                            .clicked()
                                        {
                                            self.text_tool.spec.family = family.clone();
                                        }
                                    }
                                });
                        });

                    ui.add(
                        egui::DragValue::new(&mut self.text_tool.spec.size_mm)
                            .range(0.5..=500.0)
                            .speed(0.5)
                            .max_decimals(2)
                            .suffix(" mm"),
                    )
                    .on_hover_text("Type size on the material, not in points");

                    ui.checkbox(&mut self.text_tool.spec.bold, "B");
                    ui.checkbox(&mut self.text_tool.spec.italic, "I");
                    ui.separator();
                }

                ui.label("Layer");
                ui.add(
                    egui::DragValue::new(&mut self.current_layer)
                        .range(0..=u64::try_from(hburn_doc::CUT_LAYER_COUNT - 1).unwrap_or(29)),
                )
                .on_hover_text(
                    "Cut layer new shapes are created on. Advanced past the \
                     artwork on import, so drawing does not inherit its speed \
                     and power.",
                );
                if let Some(layer) = self.doc.layer(self.current_layer) {
                    let count = self
                        .doc
                        .iter()
                        .filter(|(_, s)| s.layer == self.current_layer)
                        .count();
                    ui.weak(if count == 0 {
                        format!("{} · empty", layer.settings.mode.label())
                    } else {
                        format!("{} · {count} on it", layer.settings.mode.label())
                    });
                }
            });
        });
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("hburn-menu").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("New").clicked() {
                        ui.close();
                        self.new_document();
                    }
                    if ui.button("Open…").clicked() {
                        ui.close();
                        self.open_project();
                    }
                    if ui.button("Save").clicked() {
                        ui.close();
                        self.save_project();
                    }
                    if ui.button("Save As…").clicked() {
                        ui.close();
                        self.save_project_as();
                    }
                    ui.separator();
                    if ui
                        .button("Import artwork…")
                        .on_hover_text(
                            "SVG, or an image to engrave: PNG, JPEG, BMP, GIF, \
                             WebP, TIFF. Dropping a file on the window works too.",
                        )
                        .clicked()
                    {
                        ui.close();
                        self.import_artwork();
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
                    // The bed lives in the document, so changing it is unsaved
                    // work like any other edit. Not undoable, though: it
                    // describes the machine rather than the artwork.
                    let width = ui.add(
                        egui::DragValue::new(&mut self.doc.meta.bed_width)
                            .range(10.0..=2000.0)
                            .prefix("W "),
                    );
                    let height = ui.add(
                        egui::DragValue::new(&mut self.doc.meta.bed_height)
                            .range(10.0..=2000.0)
                            .prefix("H "),
                    );
                    if width.changed() || height.changed() {
                        self.project.touch();
                    }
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
        self.sync_title(ui.ctx());
        self.handle_close_request(ui.ctx());
        self.handle_dropped_files(&ui.ctx().clone());
        self.menu_bar(ui);
        self.tool_options(ui);
        self.status_bar(ui);
        // After the top and bottom bars so it does not push them inward, and
        // before the dock so the canvas fills what is left.
        self.tool_strip(ui);

        // Keep the canvas bed in step with the machine profile.
        self.viewport.bed =
            hburn_geom::Rect::new(0.0, 0.0, self.doc.meta.bed_width, self.doc.meta.bed_height);

        // Both creation tools read their layer from one place, synced here so
        // neither can drift from what the toolbar shows.
        self.shape_tool.layer = self.current_layer;
        self.text_tool.layer = self.current_layer;

        let style = egui_dock::Style::from_egui(ui.style().as_ref());
        let mut actions = Vec::new();
        let mut material_actions = Vec::new();
        let fonts = self.fonts.get_or_init(hburn_text::FontLibrary::system);
        // Copied out before the struct below borrows `job` mutably. Only used
        // to label presets from another machine, so a clone per frame of a
        // short string is not worth restructuring for.
        let machine_name = self.job.profile.name.clone();
        let mut viewer = Viewer {
            doc: &mut self.doc,
            project: &mut self.project,
            selection: &mut self.selection,
            // Matched inline rather than through a helper: a method returning
            // `&mut dyn Tool` would borrow all of `self` and collide with every
            // other field this struct needs.
            tool: match self.active_tool {
                ToolId::Select => &mut self.tool as &mut dyn crate::tool::Tool,
                ToolId::Shape(_) => &mut self.shape_tool,
                ToolId::Text => &mut self.text_tool,
            },
            // Resolved before the borrow above so the library is initialised
            // outside it; `fonts()` takes `&self` and would otherwise clash.
            fonts,
            materials: &self.materials,
            machine_name: &machine_name,
            material_actions: &mut material_actions,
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
        if !material_actions.is_empty() {
            self.apply_material_actions(material_actions);
        }
    }
}

/// Borrows the app's state for the duration of one `DockArea` pass.
struct Viewer<'a> {
    doc: &'a mut Document,
    project: &'a mut crate::project::Project,
    selection: &'a mut Selection,
    tool: &'a mut dyn crate::tool::Tool,
    fonts: &'a hburn_text::FontLibrary,
    materials: &'a hburn_doc::MaterialLibrary,
    /// Device profile name, for warning about presets from another machine.
    machine_name: &'a str,
    material_actions: &'a mut Vec<crate::layers::MaterialAction>,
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
                    origin_marker: self.job.origin_marker(),
                    fonts: self.fonts,
                };
                self.actions.extend(self.viewport.ui(ui, &mut state));
            }

            Tab::Shape => {
                self.actions.extend(self.transform.text_ui(
                    ui,
                    self.doc,
                    self.selection,
                    self.fonts,
                ));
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
                if self.layers.ui(
                    ui,
                    self.doc,
                    self.materials,
                    self.machine_name,
                    self.material_actions,
                ) {
                    self.job.invalidate();
                    self.project.touch();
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
