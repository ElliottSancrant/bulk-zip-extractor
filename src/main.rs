// Hide the console window on Windows release builds. Keep the console in debug
// builds so `println!`/`eprintln!` are visible while developing.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod extractor;
mod state;
mod utils;

use app::BulkZipApp;
use state::AppConfig;

fn main() -> Result<(), eframe::Error> {
    let config = AppConfig::load();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Bulk ZIP Extractor")
        .with_inner_size(config.window_size())
        .with_min_inner_size([560.0, 420.0])
        .with_drag_and_drop(true);

    if let Some(pos) = config.window_pos() {
        viewport = viewport.with_position(pos);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Bulk ZIP Extractor",
        native_options,
        Box::new(|cc| Box::new(BulkZipApp::new(cc, config))),
    )
}
