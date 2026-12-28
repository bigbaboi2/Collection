#![windows_subsystem = "windows"]

mod api;
mod archive;
mod art;
mod audio;
mod audius;
mod auth;
mod diagnostics;
mod engine;
mod jamendo;
mod lyrics;
mod media;
mod model;
mod net;
mod provider;
mod queue;
mod recommend;
mod spotify;
mod spotify_sink;
mod store;
mod stream;
mod tray;
mod ui;
mod websearch;
mod ytdlp;

use eframe::egui;

fn main() -> eframe::Result {
    // Remove stream files left by an earlier run and cap the cache.
    if let Ok(dir) = std::fs::read_dir(store::cache_dir()) {
        for e in dir.flatten() {
            if e.path().extension().is_some_and(|x| x == "part") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    ytdlp::trim_cache(300 * 1024 * 1024);

    let settings: store::Settings = store::load("settings.json");
    let start_hidden = settings.start_minimized
        || std::env::args().any(|a| a == "--minimized" || a == "-m");

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("DuckTune")
        .with_icon(std::sync::Arc::new(ui::icons::app_icon_data()))
        .with_inner_size([1320.0, 840.0])
        .with_min_inner_size([1000.0, 640.0]);
    if start_hidden {
        viewport = viewport.with_visible(false);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "DuckTune",
        options,
        Box::new(move |cc| Ok(Box::new(ui::App::new(cc, start_hidden)))),
    )
}
