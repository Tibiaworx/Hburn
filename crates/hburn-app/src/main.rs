//! Hburn — laser design and control for GRBL-class controllers.

// Windows: don't pop a console window behind the GUI in release builds. Debug
// builds keep it, because that is where log output goes.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::Context as _;

/// The application icon, kept as its source SVG.
///
/// Rasterized at startup rather than shipped as a pre-rendered PNG, so the
/// drawing stays the single source of truth and the size can follow whatever
/// the platform asks for instead of being fixed at export time.
const ICON_SVG: &[u8] = include_bytes!("../../../icons/HCADicon.svg");

/// Square edge, in pixels, to rasterize the icon at.
///
/// Windows picks 16/32/48 from this and Wayland wants something large; 256 is
/// comfortably above all of them and downscales cleanly.
const ICON_PX: u32 = 256;

/// Render the icon to the RGBA buffer eframe wants.
///
/// Returns `None` rather than failing the launch: a missing icon is cosmetic,
/// and refusing to start a laser controller over it would not be.
fn load_icon() -> Option<egui::IconData> {
    let tree = usvg::Tree::from_data(ICON_SVG, &usvg::Options::default())
        .map_err(|e| log::warn!("could not parse the app icon: {e}"))
        .ok()?;

    let mut pixmap = resvg::tiny_skia::Pixmap::new(ICON_PX, ICON_PX)?;
    // Fit the drawing to the square, whatever aspect it was authored at.
    let size = tree.size();
    let scale = f32::from(u16::try_from(ICON_PX).ok()?) / size.width().max(size.height());
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );

    Some(egui::IconData {
        rgba: pixmap.take(),
        width: ICON_PX,
        height: ICON_PX,
    })
}

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,wgpu_core=warn,wgpu_hal=warn,naga=warn"),
    )
    .init();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Hburn")
        .with_inner_size([1400.0, 900.0])
        .with_min_inner_size([900.0, 600.0]);
    if let Some(icon) = load_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        // Must match hburn_ui::MSAA_SAMPLES: the canvas render pipeline is
        // built for that sample count and a mismatch panics at draw time.
        multisampling: hburn_ui::MSAA_SAMPLES as u16,
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };

    // Accept a file to open, so "Open with Hburn" and drag-onto-exe work.
    let open: Option<std::path::PathBuf> = std::env::args_os().nth(1).map(Into::into);

    eframe::run_native(
        "Hburn",
        options,
        Box::new(move |cc| {
            let mut app = hburn_ui::HburnApp::new(cc);
            if let Some(path) = open {
                app.open_path(&path);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
    .context("failed to start the Hburn window")
}
