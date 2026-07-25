//! Application shell: docked layout, frame loop and event routing.

use crate::MSAA_SAMPLES;
use crate::console::Console;
use crate::device_worker::{DeviceEvent, DeviceHandle};
use crate::viewport::Viewport;
use egui_dock::{DockArea, DockState, NodeIndex};
use hburn_device::MachineStatus;
use hburn_geom::{Unit, Vec2};
use hburn_render::SceneRenderer;
use std::time::Duration;

/// Panels that can be docked. Later milestones add Layers, Properties, Preview
/// and Library here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Canvas,
    Console,
}

impl Tab {
    fn title(self) -> &'static str {
        match self {
            Self::Canvas => "Canvas",
            Self::Console => "Console",
        }
    }
}

/// Redraw interval while a machine is connected.
///
/// Status arrives at 5 Hz but position readouts, and the head-position marker
/// that arrives in M3, want to look continuous — so repaint faster than the
/// data rate. egui is otherwise fully reactive and idles at zero CPU when
/// nothing is connected.
const CONNECTED_REPAINT: Duration = Duration::from_millis(33);

/// Reference DPI used to express zoom as a percentage in the status bar.
/// 96 dpi = 3.7795 px/mm, the CSS reference pixel.
const PX_PER_MM_AT_100_PERCENT: f64 = 96.0 / 25.4;

pub struct HburnApp {
    dock: DockState<Tab>,
    viewport: Viewport,
    console: Console,
    device: DeviceHandle,
    status: Option<MachineStatus>,
    unit: Unit,
    /// Deferred until a frame knows the real viewport size.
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

        // egui owns the resource for the renderer's lifetime; paint callbacks
        // borrow it back out of this type map each frame.
        render_state
            .renderer
            .write()
            .callback_resources
            .insert(renderer);

        let mut dock = DockState::new(vec![Tab::Canvas]);
        dock.main_surface_mut()
            .split_right(NodeIndex::root(), 0.68, vec![Tab::Console]);

        Self {
            dock,
            viewport: Viewport::default(),
            console: Console::default(),
            // Wake the frame loop whenever the machine says something.
            // Without this the UI never notices a connection completing.
            device: DeviceHandle::spawn_with_waker({
                let ctx = cc.egui_ctx.clone();
                move || ctx.request_repaint()
            }),
            status: None,
            unit: Unit::Millimeters,
            needs_fit: true,
        }
    }

    /// Drain the device thread into the console and status readout.
    fn pump_device(&mut self) {
        for event in self.device.poll() {
            let disconnected = matches!(event, DeviceEvent::Disconnected);
            if let Some(status) = self.console.handle_event(event) {
                self.status = Some(*status);
            }
            if disconnected {
                // Otherwise the readout would keep showing the last known
                // position of a machine that is no longer attached.
                self.status = None;
            }
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("hburn-menu").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("Quit").clicked() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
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
                ui.weak(format!("{} verts", self.viewport.last_vertex_count));

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let bed = self.viewport.bed;
                    ui.weak(format!(
                        "bed {:.0} × {:.0} mm",
                        bed.x1 - bed.x0,
                        bed.y1 - bed.y0
                    ));
                });
            });
        });
    }
}

impl eframe::App for HburnApp {
    /// Runs before every `ui` call, and also when the window is hidden but a
    /// repaint was requested. Draining the device thread here means machine
    /// state stays current even when nothing is being drawn.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump_device();

        // Keep the frame loop alive while a machine is attached; otherwise let
        // egui idle so a disconnected Hburn costs no CPU.
        if self.console.is_connected() {
            ctx.request_repaint_after(CONNECTED_REPAINT);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.menu_bar(ui);
        self.status_bar(ui);

        let style = egui_dock::Style::from_egui(ui.style().as_ref());
        let mut viewer = Viewer {
            viewport: &mut self.viewport,
            console: &mut self.console,
            device: &self.device,
            status: self.status.as_ref(),
            needs_fit: &mut self.needs_fit,
        };

        DockArea::new(&mut self.dock)
            .style(style)
            // No close or collapse affordances: there is no UI yet for
            // reopening a closed panel, so offering to close one is a trap.
            .show_close_buttons(false)
            .show_leaf_close_all_buttons(false)
            .show_leaf_collapse_buttons(false)
            .show_inside(ui, &mut viewer);
    }
}

/// Borrows the app's panels for the duration of one `DockArea` pass.
struct Viewer<'a> {
    viewport: &'a mut Viewport,
    console: &'a mut Console,
    device: &'a DeviceHandle,
    status: Option<&'a MachineStatus>,
    needs_fit: &'a mut bool,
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
                self.viewport.ui(ui);
            }
            Tab::Console => self.console.ui(ui, self.device, self.status),
        }
    }

    fn closeable(&mut self, _tab: &mut Self::Tab) -> bool {
        false
    }
}
