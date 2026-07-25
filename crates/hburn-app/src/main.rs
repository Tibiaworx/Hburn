//! Hburn — laser design and control for GRBL-class controllers.

// Windows: don't pop a console window behind the GUI in release builds. Debug
// builds keep it, because that is where log output goes.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::Context as _;

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,wgpu_core=warn,wgpu_hal=warn,naga=warn"),
    )
    .init();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Hburn")
            .with_inner_size([1400.0, 900.0])
            .with_min_inner_size([900.0, 600.0]),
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
