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

/// The window and taskbar icon; `assets/icon.ico` is the same picture for
/// the desktop shortcut.
const ICON: &[u8] = include_bytes!("../assets/icon-256.png");

/// The window title.
pub const TITLE: &str = "Rust-IDE PHP";

/// The icon for the IDE's windows: the main one, the diff and the search
/// window. Decoded once: the extra windows ask for it every frame.
pub fn window_icon() -> Option<std::sync::Arc<egui::IconData>> {
    static DECODED: std::sync::OnceLock<Option<std::sync::Arc<egui::IconData>>> =
        std::sync::OnceLock::new();
    DECODED
        .get_or_init(|| {
            eframe::icon_data::from_png_bytes(ICON)
                .ok()
                .map(std::sync::Arc::new)
        })
        .clone()
}

/// Gives a window the IDE's icon.
pub fn with_icon(builder: egui::ViewportBuilder) -> egui::ViewportBuilder {
    match window_icon() {
        Some(icon) => builder.with_icon(icon),
        None => builder,
    }
}

fn main() -> eframe::Result<()> {
    let initial = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: with_icon(
            egui::ViewportBuilder::default()
                .with_inner_size([1200.0, 760.0])
                .with_title(TITLE),
        ),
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
