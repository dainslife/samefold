#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;

use eframe::egui;
use falclone::settings;
use falclone::ui::App;

fn main() -> anyhow::Result<()> {
    let argument = std::env::args_os().nth(1);
    if argument.as_ref().is_some_and(|a| a == "--version") {
        println!("falclone {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let data_dir = settings::data_dir()?;
    let open = argument.map(PathBuf::from);
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Falclone")
            .with_app_id("falclone")
            .with_icon(icon)
            .with_inner_size([1240.0, 800.0])
            .with_min_inner_size([820.0, 520.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Falclone",
        options,
        Box::new(move |cc| {
            let mut app = App::new(&cc.egui_ctx, data_dir);
            if let Some(path) = open {
                app.open_path(&cc.egui_ctx, &path);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("창을 열 수 없음: {e}"))
}
