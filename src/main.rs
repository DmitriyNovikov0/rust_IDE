// A Windows console-subsystem binary opens a cmd window beside the GUI.
// `debug_assertions` is set for `cargo build` and cleared for `--release`,
// so the debug exe keeps a console and the release exe is a GUI app.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod analysis;
mod app;
mod artisan;
mod db;
mod editor;
mod format;
mod fs;
mod fuzzy;
mod git;
mod highlight;
mod languages;
mod laravel;
mod lsp;
mod module;
mod php_class;
mod plugin;
mod pty;
mod session;
mod settings;
mod text;
mod tools;
mod xdebug;

/// Wakes the window from another thread. Worker threads call it after they
/// produce something to draw, so the window can sleep while nothing changes.
pub type Waker = std::sync::Arc<dyn Fn() + Send + Sync>;

fn main() -> eframe::Result<()> {
    let initial = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1200.0, 760.0])
            .with_title("rust-ide"),
        ..Default::default()
    };
    eframe::run_native(
        "rust-ide",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_theme(egui::Theme::Dark);
            let mut visuals = egui::Visuals::dark();
            visuals.window_fill = egui::Color32::from_rgb(24, 24, 28);
            visuals.panel_fill = egui::Color32::from_rgb(28, 28, 32);
            visuals.extreme_bg_color = egui::Color32::from_rgb(18, 18, 20);
            cc.egui_ctx.set_visuals(visuals);
            // Ctrl+− / Ctrl+= fold code, as in PhpStorm; egui would zoom.
            cc.egui_ctx
                .options_mut(|options| options.zoom_with_keyboard = false);
            Ok(Box::new(app::IdeApp::new(&cc.egui_ctx, initial)))
        }),
    )
}
