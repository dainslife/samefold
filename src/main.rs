#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;

use eframe::egui;
use samefold::settings;
use samefold::ui::App;

fn main() -> anyhow::Result<()> {
    let data_dir = settings::data_dir()?;
    let open = std::env::args_os().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Samefold")
            .with_app_id("samefold")
            .with_inner_size([1240.0, 800.0])
            .with_min_inner_size([820.0, 520.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Samefold",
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
