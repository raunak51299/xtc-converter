mod app;
mod assets;
mod engine;
mod export;
mod preview;
mod worker;

fn main() -> eframe::Result<()> {
    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 760.0])
            .with_min_inner_size([720.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "epub-to-xtc",
        native_options,
        Box::new(|_cc| Ok(Box::new(app::App::new()))),
    )
}
