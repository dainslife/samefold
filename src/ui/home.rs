//! 첫 화면

use eframe::egui::{RichText, Ui};

use super::Action;
use crate::settings::Settings;

pub fn show(ui: &mut Ui, settings: &mut Settings, actions: &mut Vec<Action>) {
    ui.add_space(24.0);
    ui.label(RichText::new("Samefold").size(28.0).strong());
    ui.label("중복 파일을 나란히 보고, 남길 것을 고르고, 나머지는 휴지통으로 보냅니다.");
    ui.add_space(16.0);
    open_section(ui, settings, actions);
}

fn open_section(ui: &mut Ui, settings: &Settings, actions: &mut Vec<Action>) {
    ui.heading("이전 결과");
    if ui
        .button("결과 파일 열기…")
        .on_hover_text(".samefold 또는 fclones JSON")
        .clicked()
    {
        actions.push(Action::PickOpen);
    }
    for path in settings.recent.iter().filter(|p| p.exists()) {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        if ui
            .link(name)
            .on_hover_text(path.display().to_string())
            .clicked()
        {
            actions.push(Action::Open(path.clone()));
        }
    }
}
