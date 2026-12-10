// Release builds are GUI-subsystem binaries: without this, double-clicking
// the exe also opens a console window behind the app window. Debug builds
// keep the console so `cargo run` failures stay visible in the terminal.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod assets;
mod engine;
mod export;
mod preview;
mod progress;
mod settings;
mod worker;

fn main() -> eframe::Result<()> {
    // Initial window size from the persisted settings (falling back
    // to the defaults for missing/non-finite values); the app keeps
    // the file updated as the window is resized.
    let persisted = settings::Settings::load();
    let defaults = settings::Settings::default();
    let width = if persisted.window_width.is_finite() && persisted.window_width > 0.0 {
        persisted.window_width
    } else {
        defaults.window_width
    };
    let height = if persisted.window_height.is_finite() && persisted.window_height > 0.0 {
        persisted.window_height
    } else {
        defaults.window_height
    };
    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([width, height])
            .with_maximized(true)
            .with_drag_and_drop(true)
            .with_min_inner_size([720.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "xtc-converter",
        native_options,
        Box::new(|_cc| Ok(Box::new(app::App::new()))),
    )
}
