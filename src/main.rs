#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod model;
mod security;
mod ssh;
mod ui;
mod vt;

use tracing_subscriber::EnvFilter;

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("ghostdeck=info".parse().unwrap()))
        .init();

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("GhostDeck")
            .with_inner_size([1360.0, 840.0])
            .with_min_inner_size([800.0, 520.0]),
        ..Default::default()
    };

    eframe::run_native(
        "GhostDeck",
        native_options,
        Box::new(|cc| Ok(Box::new(ui::GhostDeckApp::new(cc)))),
    )
}
