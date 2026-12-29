// Release builds on Windows are GUI apps: no console window. Debug builds keep it for log output.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod app;
mod book;
mod ecchart;
mod broker;
mod burst;
mod chart;
mod cache;
mod config;
mod demo;
mod dock;
mod enrich;
mod intel;
mod keymap;
mod layout;
mod market;
mod model;
mod orders;
mod scan;
mod theme;
mod timefmt;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default().with_inner_size([1920.0, 1080.0]).with_title("Tradedeck"),
        ..Default::default()
    };
    eframe::run_native("Tradedeck", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}
