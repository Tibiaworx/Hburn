//! Application shell: docked layout, frame loop and event routing.

use crate::MSAA_SAMPLES;
use crate::confirm::{Choice, ConfirmPrompt, PendingAction};
use crate::console::Console;
use crate::device_worker::{DeviceCommand, DeviceEvent, DeviceHandle};
use crate::icons::{Icon, IconButton};
use crate::job::JobPanel;
use crate::layers::LayersPanel;
use crate::tool::{SelectTool, ToolAction};
use crate::viewport::Viewport;
use egui_dock::{DockArea, DockState, NodeIndex};
use hburn_device::{MachineState, MachineStatus};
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
    Control,
    Console,
}

impl Tab {
    fn title(self) -> &'static str {
        match self {
            Self::Canvas => "Canvas",
            Self::Shape => "Shape",
            Self::Layers => "Cuts & Layers",
            Self::Job => "Job",
            Self::Control => "Control",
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

/// Storage key for the machine profile.
///
/// The profile describes the *machine* — whether it has a Z axis, what its $30
/// is, where its zero is measured from. None of that changes between sessions,
/// and making the operator re-enter it every launch is how a job gets posted
/// against the wrong settings. The document is saved separately; this is the
/// bench the document is cut on.
const PROFILE_KEY: &str = "hburn-device-profile";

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
    /// Gates the actions that would throw away unsaved work.
    confirm: ConfirmPrompt,
    trace: crate::trace_panel::TracePanel,
    material_test: crate::material_test_panel::MaterialTestPanel,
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
        crate::theme::install(&cc.egui_ctx);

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

        // Restored before the panel is built, so the first frame already
        // reflects the machine rather than briefly showing stock defaults.
        let profile: Option<hburn_post::DeviceProfile> = cc
            .storage
            .and_then(|storage| eframe::get_value(storage, PROFILE_KEY));

        let mut dock = DockState::new(vec![Tab::Canvas]);
        let [canvas, right] = dock.main_surface_mut().split_right(
            NodeIndex::root(),
            0.66,
            vec![Tab::Shape, Tab::Layers, Tab::Job],
        );
        dock.main_surface_mut()
            .split_below(right, 0.51, vec![Tab::Control]);
        dock.main_surface_mut()
            .split_below(canvas, 0.82, vec![Tab::Console]);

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
            confirm: ConfirmPrompt::default(),
            trace: crate::trace_panel::TracePanel::default(),
            material_test: crate::material_test_panel::MaterialTestPanel::default(),
            transform: crate::transform_panel::TransformPanel::new(),
            viewport: Viewport::default(),
            layers: LayersPanel::default(),
            job: {
                let mut panel = JobPanel::default();
                if let Some(profile) = profile {
                    panel.profile = profile;
                }
                panel
            },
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
                DeviceEvent::JobRefused(why) => self.job.refused(why),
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

    /// Gate an action behind a confirmation if there is unsaved work.
    ///
    /// Returns `true` when the caller may proceed immediately. Otherwise the
    /// action is parked in [`Self::pending`] and the modal asks; whichever
    /// button the user presses runs or drops it from [`Self::confirm_dialog`].
    ///
    /// This used to call `rfd::MessageDialog` and act on the answer inline,
    /// which was simpler to read and had one fatal property: on Linux rfd
    /// implements message dialogs by shelling out to `zenity`, with no desktop
    /// portal fallback — the portal has no message-dialog interface to fall
    /// back *to*. On a machine without zenity every call returned
    /// `MessageDialogResult::Cancel`, which is indistinguishable from the user
    /// declining. New, Open and Import silently did nothing, and closing the
    /// window cancelled its own close request forever, leaving no way out but
    /// killing the process.
    ///
    /// Asking in-process removes the external dependency, so the question can
    /// always be put. It also lets the buttons say what they do, which rfd only
    /// allows behind a non-default feature.
    fn confirm_first(&mut self, action: PendingAction) -> bool {
        let dirty = self.project.needs_confirmation();
        self.confirm.gate(action, dirty)
    }

    /// The unsaved-changes modal, and the action it gates.
    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(action) = self.confirm.pending() else {
            return;
        };

        let document = self
            .project
            .path()
            .map_or_else(|| "This document".to_string(), |p| p.display().to_string());

        let mut choice = None;
        egui::Modal::new(egui::Id::new("hburn-confirm-discard")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.heading("Save before continuing?");
            ui.add_space(4.0);
            ui.label(format!("{document} has unsaved changes."));
            ui.add_space(2.0);
            ui.weak(action.describe());
            ui.add_space(10.0);

            ui.horizontal(|ui| {
                // Labelled with what they do. The old rfd dialog could only
                // offer Yes/No/Cancel, where "Yes" to "discard your changes?"
                // reads as "yes, discard" but actually meant "save first".
                if ui
                    .add(IconButton::new(Icon::Save, "Save").filled(crate::theme::PRIMARY_FILL))
                    .clicked()
                {
                    choice = Some(Choice::Save);
                }
                if ui.button("Discard").clicked() {
                    choice = Some(Choice::Discard);
                }
                if ui.button("Cancel").clicked() {
                    choice = Some(Choice::Cancel);
                }
            });
        });

        // Escape is the conventional way out of a modal, and one that ignores
        // it is the same trap in a smaller form.
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            choice = Some(Choice::Cancel);
        }

        let Some(choice) = choice else {
            return;
        };

        // Moved out so the save closure can borrow the rest of `self`. Saving
        // has to happen inside `resolve` rather than before it, because
        // `save_project` may open a Save As dialog and only Save should.
        let mut prompt = std::mem::take(&mut self.confirm);
        let outcome = prompt.resolve(choice, || self.save_project());
        self.confirm = prompt;

        if let Some(action) = outcome {
            self.run_pending(ctx, action);
        }
    }

    /// Carry out an action the user has now confirmed.
    ///
    /// Each arm calls the *ungated* half of its action. Calling the gated half
    /// would re-enter [`Self::confirm_first`], find the document still dirty,
    /// and park the same action again — the dialog would reappear forever.
    fn run_pending(&mut self, ctx: &egui::Context, action: PendingAction) {
        match action {
            PendingAction::New => self.reset_document(),
            PendingAction::Open => self.pick_and_open_project(),
            PendingAction::Import => self.pick_and_import_artwork(),
            PendingAction::OpenDropped => {
                if let Some(path) = self.confirm.take_dropped() {
                    self.open_path(&path);
                }
            }
            PendingAction::Quit => {
                self.closing = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// Start over with an empty document, asking first if there is work to lose.
    fn new_document(&mut self) {
        if self.confirm_first(PendingAction::New) {
            self.reset_document();
        }
    }

    fn reset_document(&mut self) {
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
        if self.confirm_first(PendingAction::Open) {
            self.pick_and_open_project();
        }
    }

    fn pick_and_open_project(&mut self) {
        if let Err(problem) = crate::file_dialog::precheck() {
            self.console.push_notice_error(problem);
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
        if let Err(problem) = crate::file_dialog::precheck() {
            self.console.push_notice_error(problem);
            return false;
        }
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
        // Take back the close while the dialog is up. `confirm_dialog` re-issues
        // it once the user has answered.
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        self.confirm_first(PendingAction::Quit);
    }

    /// Load artwork, replacing the current document.
    ///
    /// One item for every format rather than one per format: the importer
    /// already dispatches on extension, and a menu that offered SVG but not PNG
    /// implied the raster pipeline did not exist.
    fn import_artwork(&mut self) {
        if self.confirm_first(PendingAction::Import) {
            self.pick_and_import_artwork();
        }
    }

    fn pick_and_import_artwork(&mut self) {
        if let Err(problem) = crate::file_dialog::precheck() {
            self.console.push_notice_error(problem);
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Artwork", hburn_import::SUPPORTED_EXTENSIONS)
            .add_filter("Vector", &["svg"])
            // Listed from the importer rather than repeated here, so the filter
            // cannot fall behind what can actually be read.
            .add_filter("Images", hburn_import::RASTER_EXTENSIONS)
            // An escape hatch, and it does more than show the file: the importer
            // falls back to identifying the contents, so a renamed or
            // extensionless image picked here still opens.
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
        // Parked alongside the pending action: the drop event is gone by the
        // time the user answers, so the path has to outlive this frame.
        self.confirm.hold_dropped(path);
        if self.confirm_first(PendingAction::OpenDropped)
            && let Some(path) = self.confirm.take_dropped()
        {
            self.open_path(&path);
        }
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
                ToolAction::OpenTrace(id) => self.trace.open(id, &self.doc),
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
            .exact_size(52.0)
            .resizable(false)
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

    /// The row of common actions under the menus, with the machine at its end.
    fn toolbar(&mut self, ui: &mut egui::Ui) {
        const SIDE: f32 = 32.0;

        egui::Panel::top("hburn-toolbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let button = |ui: &mut egui::Ui, icon, name: &str, keys: &str, enabled| {
                    let hint = if keys.is_empty() {
                        name.to_string()
                    } else {
                        format!("{name}  ({keys})")
                    };
                    ui.add_enabled(enabled, IconButton::square(icon, name, SIDE).quiet())
                        .on_hover_text(&hint)
                        .on_disabled_hover_text(&hint)
                        .clicked()
                };

                if button(ui, Icon::New, "New", "Ctrl+N", true) {
                    self.new_document();
                }
                if button(ui, Icon::Open, "Open", "Ctrl+O", true) {
                    self.open_project();
                }
                if button(ui, Icon::Save, "Save", "Ctrl+S", true) {
                    self.save_project();
                }
                if button(ui, Icon::Import, "Import artwork", "", true) {
                    self.import_artwork();
                }
                ui.separator();
                if button(ui, Icon::Undo, "Undo", "Ctrl+Z", self.history.can_undo()) {
                    self.undo();
                }
                if button(ui, Icon::Redo, "Redo", "Ctrl+Y", self.history.can_redo()) {
                    self.redo();
                }
                ui.separator();
                if button(ui, Icon::ZoomFit, "Zoom to fit", "", true) {
                    self.needs_fit = true;
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    self.machine_corner(ui);
                });
            });
        });
    }

    /// What the machine is doing, and the way to stop it.
    ///
    /// Stop is also on the Job panel, but that is one tab of several: with Cuts
    /// & Layers in front there was no Stop on screen at all. This one is at the
    /// same spot in the window whatever else is open.
    fn machine_corner(&mut self, ui: &mut egui::Ui) {
        let connected = self.console.is_connected();
        let stop = IconButton::new(Icon::Stop, "Stop").min_size(egui::vec2(88.0, 32.0));
        if ui
            .add_enabled(
                connected,
                if connected {
                    stop.filled(crate::theme::STOP_FILL)
                } else {
                    stop
                },
            )
            .on_hover_text(crate::job::STOP_HINT)
            .on_disabled_hover_text("Not connected")
            .clicked()
        {
            self.device.send(DeviceCommand::AbortJob);
        }

        let state = match &self.status {
            Some(status) if connected => status.state,
            _ if connected => MachineState::Connecting,
            _ => MachineState::Disconnected,
        };
        let (label, color) = crate::theme::machine_state(state, crate::theme::Palette::of(ui));
        crate::theme::chip(ui, label, color);

        if let Some(progress) = &self.job.progress
            && progress.state.is_active()
        {
            ui.monospace(format!("{:.0}%", progress.fraction() * 100.0))
                .on_hover_text("Lines of the job the machine has accepted");
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("hburn-menu").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui
                        .add(IconButton::new(Icon::New, "New").shortcut("Ctrl+N"))
                        .clicked()
                    {
                        ui.close();
                        self.new_document();
                    }
                    if ui
                        .add(IconButton::new(Icon::Open, "Open…").shortcut("Ctrl+O"))
                        .clicked()
                    {
                        ui.close();
                        self.open_project();
                    }
                    if ui
                        .add(IconButton::new(Icon::Save, "Save").shortcut("Ctrl+S"))
                        .clicked()
                    {
                        ui.close();
                        self.save_project();
                    }
                    if ui
                        .add(IconButton::new(Icon::Blank, "Save As…").shortcut("Ctrl+Shift+S"))
                        .clicked()
                    {
                        ui.close();
                        self.save_project_as();
                    }
                    ui.separator();
                    if ui
                        .add(IconButton::new(Icon::Import, "Import artwork…"))
                        .on_hover_text(
                            "SVG, or a bitmap: PNG, JPEG, WebP, BMP, GIF, TIFF, \
                             TGA, QOI, PNM. Dropping a file on the window works \
                             too. A bitmap can be engraved by setting its layer \
                             to Image mode, or traced into outlines from Edit.",
                        )
                        .clicked()
                    {
                        ui.close();
                        self.import_artwork();
                    }
                    ui.separator();
                    if ui.add(IconButton::new(Icon::Blank, "Quit")).clicked() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
                ui.menu_button("Edit", |ui| {
                    let undo = self
                        .history
                        .undo_label()
                        .map_or_else(|| "Undo".to_string(), |l| format!("Undo {l}"));
                    if ui
                        .add_enabled(
                            self.history.can_undo(),
                            IconButton::new(Icon::Undo, &undo).shortcut("Ctrl+Z"),
                        )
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
                        .add_enabled(
                            self.history.can_redo(),
                            IconButton::new(Icon::Redo, &redo).shortcut("Ctrl+Y"),
                        )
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
                        .add_enabled(
                            offset.is_some(),
                            IconButton::new(Icon::MoveToOrigin, "Move to bed origin"),
                        )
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

                    ui.separator();

                    // Enabled only for a single image: tracing several at once
                    // would need one threshold per image, and one shared slider
                    // would be wrong for all of them.
                    let image = self.selected_image();
                    let response = ui
                        .add_enabled(
                            image.is_some(),
                            IconButton::new(Icon::Trace, "Trace image to outlines…"),
                        )
                        .on_hover_text(
                            "Find the edges in a bitmap and produce outlines to cut. \
                             Engraving an image instead is a layer mode, set in \
                             Cuts & Layers.",
                        )
                        .on_disabled_hover_text("Select a single image on the canvas to trace it.");
                    if response.clicked()
                        && let Some(id) = image
                    {
                        self.trace.open(id, &self.doc);
                        ui.close();
                    }
                });

                ui.menu_button("View", |ui| {
                    if ui
                        .add(IconButton::new(Icon::ZoomFit, "Zoom to fit"))
                        .clicked()
                    {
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
                    // Every setting below changes the G-code, so a job that
                    // is already generated is re-posted rather than left to
                    // run with the old values.
                    let mut machine_changed = ui
                        .add(
                            egui::DragValue::new(&mut self.job.profile.max_spindle_value)
                                .range(1.0..=100_000.0),
                        )
                        .changed();

                    ui.separator();

                    // This gates every Z word the post-processor emits. Off, a
                    // layer's Z offset and per-pass step are computed and then
                    // silently dropped — which reads as the settings not
                    // working rather than as the axis being disabled.
                    machine_changed |= ui
                        .checkbox(&mut self.job.profile.has_z_axis, "Z axis fitted")
                        .on_hover_text(
                            "Enable if the machine has a motorised Z. Off, the \
                             per-layer Z offset and step in Cuts & Layers are \
                             ignored and no Z words are sent.",
                        )
                        .changed();
                    machine_changed |= ui
                        .checkbox(&mut self.job.profile.fit_arcs, "Send curves as arcs")
                        .on_hover_text(
                            "Write curves as G2/G3 arcs instead of hundreds of \
                             tiny straight moves, so the head doesn't hesitate \
                             on fast cuts. Turn off only if the controller \
                             mishandles arcs.",
                        )
                        .changed();
                    if machine_changed {
                        self.job.repost();
                    }

                    ui.separator();
                    if ui
                        .add(IconButton::new(Icon::Grid, "Material test…"))
                        .on_hover_text(
                            "Burn a grid of squares across a range of speeds and \
                             powers, to find the right setting for a material.",
                        )
                        .clicked()
                    {
                        self.material_test.open();
                        ui.close();
                    }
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
                let count = self.doc.len();
                ui.weak(format!(
                    "{count} shape{}",
                    if count == 1 { "" } else { "s" }
                ));

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak(format!(
                        "bed {:.0} × {:.0} mm",
                        self.doc.meta.bed_width, self.doc.meta.bed_height
                    ));
                });
            });
        });
    }

    /// The selected shape, if it is exactly one image.
    ///
    /// Tracing needs a single subject: threshold and despeckle are properties
    /// of one picture, and applying one set of them across a mixed selection
    /// would be wrong for most of it.
    fn selected_image(&self) -> Option<hburn_doc::ShapeId> {
        let [id] = self.selection.ids() else {
            return None;
        };
        self.doc.get(*id).filter(|s| s.is_image()).map(|_| *id)
    }

    /// Run the material test dialog, and make its card the current job.
    fn material_test_dialog(&mut self, ctx: &egui::Context) {
        if !self.material_test.is_open() {
            return;
        }
        let fonts = self.fonts.get_or_init(hburn_text::FontLibrary::system);
        let bed =
            hburn_geom::Rect::new(0.0, 0.0, self.doc.meta.bed_width, self.doc.meta.bed_height);
        let absolute = self.job.profile.start_from == hburn_post::StartFrom::Absolute;

        if let crate::material_test_panel::MaterialTestAction::Create(toolpath) =
            self.material_test.show(ctx, fonts, bed, absolute)
        {
            self.job.load_toolpath(toolpath);
            log::info!("material test card loaded as the current job");
        }
    }

    /// Run the trace dialog and add whatever it produced.
    fn trace_dialog(&mut self, ctx: &egui::Context) {
        if !self.trace.is_open() {
            return;
        }
        if let crate::trace_panel::TraceAction::Apply(shapes) = self.trace.show(ctx, &self.doc) {
            if shapes.is_empty() {
                return;
            }
            let count = shapes.len();
            // One edit for the whole trace. A detailed image yields hundreds of
            // contours, and undoing them one at a time would not be usable.
            self.history
                .push(&mut self.doc, Box::new(hburn_doc::AddShapes::new(shapes)));
            self.project.touch();
            log::info!("traced {count} outlines");
        }
    }
}

impl eframe::App for HburnApp {
    /// Persist the machine profile.
    ///
    /// Called by eframe on its own schedule and at shutdown. Only the machine
    /// description goes here — the artwork belongs in a project file the user
    /// named, and quietly restoring a document they never saved would be worse
    /// than losing it.
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, PROFILE_KEY, &self.job.profile);
    }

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
        self.toolbar(ui);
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

        let style = crate::theme::dock_style(ui.style());
        let mut actions = Vec::new();
        let mut material_actions = Vec::new();
        let fonts = self.fonts.get_or_init(hburn_text::FontLibrary::system);
        // Copied out before the struct below borrows `job` mutably. Only used
        // to label presets from another machine, so a clone per frame of a
        // short string is not worth restructuring for.
        let machine_name = self.job.profile.name.clone();
        // Copied out for the same reason as the name: `job` is borrowed
        // mutably by the struct below.
        let has_z_axis = self.job.profile.has_z_axis;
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
            has_z_axis,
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
            // Borrowed from the panel, which the dock pass does not touch.
            ghost: self.trace.ghost(),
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

        // After the dock pass: these read the document, which `Viewer` borrows
        // mutably above. The confirmation goes last so it draws over everything
        // — it is modal, and a trace dialog on top of it would be reachable
        // while the app is meant to be blocked.
        self.trace_dialog(&ctx);
        self.material_test_dialog(&ctx);
        self.confirm_dialog(&ctx);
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
    /// Whether the machine has a motorised Z, for the layer panel's Z rows.
    has_z_axis: bool,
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
    /// Geometry an open dialog is proposing, drawn over the document.
    ghost: &'a [hburn_geom::BezPath],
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
                    ghost: self.ghost,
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
                    self.has_z_axis,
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

            Tab::Console => self.console.log_ui(ui, self.device, self.job.is_running()),

            Tab::Control => self.console.control_ui(
                ui,
                self.device,
                self.status,
                self.has_z_axis,
                self.job.is_running(),
            ),
        }
    }

    /// The Job panel scrolls itself, around a pinned row of machine controls.
    fn scroll_bars(&self, tab: &Self::Tab) -> [bool; 2] {
        let own = matches!(tab, Tab::Canvas | Tab::Job | Tab::Console);
        [!own, !own]
    }

    /// The canvas runs to the edges of its panel; everything else is inset.
    fn tab_style_override(
        &self,
        tab: &Self::Tab,
        global: &egui_dock::TabStyle,
    ) -> Option<egui_dock::TabStyle> {
        (*tab == Tab::Canvas).then(|| {
            let mut style = global.clone();
            style.tab_body.inner_margin = egui::Margin::ZERO;
            style
        })
    }

    fn closeable(&mut self, _tab: &mut Self::Tab) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::PROFILE_KEY;
    use hburn_post::{DeviceProfile, JobOrigin, StartFrom};
    use std::collections::HashMap;

    /// eframe's storage, minus the disk. `HburnApp` itself cannot be built in a
    /// test, but saving goes through `eframe::set_value`/`get_value`, and those
    /// are the part that can actually fail — a field that does not survive RON.
    #[derive(Default)]
    struct MemoryStorage(HashMap<String, String>);

    impl eframe::Storage for MemoryStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_string(), value);
        }
        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }
        fn flush(&mut self) {}
    }

    #[test]
    fn the_machine_profile_survives_a_restart() {
        // The reason this exists: "Z axis fitted" reset to off every launch,
        // which hid the Z jog controls and greyed the layer Z fields until it
        // was ticked again — so a machine with a Z axis looked like it had no
        // Z support at all.
        let mut profile = DeviceProfile::grbl_default();
        profile.has_z_axis = true;
        profile.max_spindle_value = 255.0;
        profile.start_from = StartFrom::UserOrigin;
        profile.job_origin = JobOrigin::Center;

        let mut storage = MemoryStorage::default();
        eframe::set_value(&mut storage, PROFILE_KEY, &profile);
        let restored: DeviceProfile =
            eframe::get_value(&storage, PROFILE_KEY).expect("profile should load back");

        assert!(restored.has_z_axis, "Z axis setting was lost");
        assert_eq!(restored.max_spindle_value, 255.0);
        assert_eq!(restored.start_from, StartFrom::UserOrigin);
        assert_eq!(restored.job_origin, JobOrigin::Center);
    }

    #[test]
    fn a_first_launch_with_nothing_stored_falls_back_to_defaults() {
        // No entry is the normal state on a fresh install, and must not be an
        // error — `new` treats `None` as "use the stock profile".
        let storage = MemoryStorage::default();
        let restored: Option<DeviceProfile> = eframe::get_value(&storage, PROFILE_KEY);
        assert!(restored.is_none());
    }

    #[test]
    fn a_corrupt_entry_falls_back_rather_than_failing_to_start() {
        // A hand-edited or truncated app.ron must not stop the app opening.
        let mut storage = MemoryStorage::default();
        eframe::Storage::set_string(&mut storage, PROFILE_KEY, "not ron at all {".into());
        let restored: Option<DeviceProfile> = eframe::get_value(&storage, PROFILE_KEY);
        assert!(restored.is_none());
    }
}
