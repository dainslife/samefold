//! 첫 화면: 새 스캔과 이전 결과

use std::path::PathBuf;

use eframe::egui::{Button, RichText, ScrollArea, TextEdit, Ui, Vec2};

use super::Action;
use crate::format;
use crate::settings::{Mode, Settings};
use crate::similar::Level;

pub fn show(ui: &mut Ui, settings: &mut Settings, actions: &mut Vec<Action>) {
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        ui.add_space(20.0);
        ui.label(RichText::new("Falclone").size(28.0).strong());
        ui.weak("fclones GUI");
        ui.label("중복 파일을 나란히 보고, 남길 것을 고르고, 나머지는 휴지통으로 보냅니다.");
        ui.add_space(20.0);
        scan_section(ui, settings, actions);
        ui.add_space(24.0);
        open_section(ui, settings, actions);
        ui.add_space(24.0);
        ui.horizontal(|ui| {
            if ui.button("휴지통 기록…").clicked() {
                actions.push(Action::ShowHistory);
            }
            if ui.button("보호 폴더…").clicked() {
                actions.push(Action::ShowProtected);
            }
        });
    });
}

fn scan_section(ui: &mut Ui, settings: &mut Settings, actions: &mut Vec<Action>) {
    ui.heading("새 스캔");
    folder_list(
        ui,
        &mut settings.roots,
        "비교할 폴더를 추가하거나 창에 끌어다 놓으세요.",
    );
    if ui.button("폴더 추가…").clicked() {
        actions.push(Action::PickRoots);
    }
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.radio_value(&mut settings.mode, Mode::Same, "완전히 같은 파일");
        ui.radio_value(&mut settings.mode, Mode::Similar, "비슷한 이미지");
    });
    if settings.mode == Mode::Similar {
        ui.weak("크기·압축·형식만 다른 같은 사진을 찾습니다. 묶음마다 직접 보고 고릅니다.");
        ui.horizontal(|ui| {
            ui.label("비슷한 정도");
            ui.radio_value(&mut settings.level, Level::Strict, "엄격하게");
            ui.radio_value(&mut settings.level, Level::Normal, "조금 넓게")
                .on_hover_text("조금 고치거나 잘라 낸 사진도 찾지만, 연속 촬영한 다른 사진이 섞일 수 있습니다.");
        });
    }
    let min_size = format::parse_bytes(settings.min_size_text());
    ui.horizontal(|ui| {
        let label = ui.label("최소 크기");
        ui.add(TextEdit::singleline(settings.min_size_text()).desired_width(90.0))
            .labelled_by(label.id)
            .on_hover_text("예: 0, 500KB, 1MB, 2GB");
        if min_size.is_none() {
            ui.colored_label(
                ui.visuals().error_fg_color,
                "크기를 읽을 수 없습니다. 예: 1MB",
            );
        }
        ui.add_space(12.0);
        ui.checkbox(&mut settings.hidden, "숨김 파일 포함");
    });
    ui.add_space(8.0);
    let ready = min_size.is_some() && !settings.roots.is_empty();
    let start = Button::new(RichText::new("스캔 시작").strong()).min_size(Vec2::new(140.0, 34.0));
    if ui.add_enabled(ready, start).clicked() {
        actions.push(Action::StartScan);
    }
}

fn open_section(ui: &mut Ui, settings: &Settings, actions: &mut Vec<Action>) {
    ui.heading("이전 결과");
    if ui
        .button("결과 파일 열기…")
        .on_hover_text(".falclone 또는 fclones JSON")
        .clicked()
    {
        actions.push(Action::PickOpen);
    }
    // 연결이 끊긴 네트워크 폴더에서 화면이 멈추지 않도록, 있는지는 누를 때 확인한다.
    for path in &settings.recent {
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

/// 폴더 목록과 "빼기" 단추. 바뀌었으면 true.
pub fn folder_list(ui: &mut Ui, folders: &mut Vec<PathBuf>, empty: &str) -> bool {
    if folders.is_empty() {
        ui.weak(empty);
    }
    let mut remove = None;
    for (n, folder) in folders.iter().enumerate() {
        ui.horizontal(|ui| {
            if ui.small_button("빼기").clicked() {
                remove = Some(n);
            }
            ui.label(crate::paths::display(&crate::paths::encode(folder)));
        });
    }
    remove.map(|n| folders.remove(n)).is_some()
}
