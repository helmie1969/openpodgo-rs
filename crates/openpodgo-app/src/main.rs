//! openpodgo — Linux desktop editor for the Line 6 POD Go.

mod app;
mod artwork;
mod assets;
mod i18n;
mod theme;
mod worker;
mod zoom;

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().filter_or("PODGO_LOGLEVEL", "info")).init();
    // Window icon (X11). On Wayland the compositor takes the icon from the
    // .desktop entry matching the app id, see packaging/.
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png"))
        .expect("embedded icon is a valid PNG");
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("openpodgo")
            .with_app_id("openpodgo")
            .with_icon(icon)
            .with_inner_size([1360.0, 900.0])
            .with_min_inner_size([960.0, 600.0]),
        ..Default::default()
    };
    // `openpodgo [preset.pgp]`: open a preset file in the editor at startup.
    let initial = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    eframe::run_native("openpodgo", options, Box::new(|cc| Ok(Box::new(app::PodGoApp::new(cc, initial)))))
}
