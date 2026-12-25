//! 왼쪽: 필터와 묶음 목록

use eframe::egui::{
    self, Align2, ComboBox, CursorIcon, FontId, Id, Pos2, Role, Sense, Stroke, StrokeKind,
    TextEdit, Ui, Vec2, WidgetInfo,
};

use super::widgets::{badge_right, elided, keep_color};
use super::{Action, Session};
use crate::db::{Decision, Kind, Sort};
use crate::{format, paths};

const ROW_HEIGHT: f32 = 54.0;

/// 확장자를 한꺼번에 고르는 묶음
const KINDS: &[(&str, &[&str])] = &[
    (
        "사진",
        &[
            "jpg", "jpeg", "png", "heic", "heif", "gif", "webp", "tif", "tiff", "bmp", "dng",
            "cr2", "cr3", "nef", "arw", "raf", "orf", "rw2",
        ],
    ),
    ("동영상", format::VIDEO),
    (
        "음악",
        &[
            "mp3", "m4a", "aac", "flac", "wav", "aif", "aiff", "ogg", "opus",
        ],
    ),
    (
        "문서",
        &[
            "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "hwp", "hwpx", "pages", "numbers",
            "key", "txt", "md", "csv", "rtf", "epub",
        ],
    ),
    (
        "압축",
        &[
            "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst", "dmg", "iso",
        ],
    ),
];

pub fn show(ui: &mut Ui, session: &mut Session, actions: &mut Vec<Action>) {
    ui.add_space(6.0);
    filters(ui, session, actions);
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        let text = format!("묶음 {}개", format::count(session.ids.len() as u64));
        ui.label(text);
        if session.listing() {
            ui.add(egui::Spinner::new().size(14.0));
        }
    });
    ui.separator();
    rows(ui, session, actions);
}

fn filters(ui: &mut Ui, session: &mut Session, actions: &mut Vec<Action>) {
    let search = TextEdit::singleline(&mut session.filter.text)
        .hint_text("이름이나 경로에서 찾기")
        .desired_width(f32::INFINITY);
    let search = ui.add(search);
    if std::mem::take(&mut session.focus_search) {
        search.request_focus();
    }
    ui.horizontal(|ui| {
        let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
        kind_filter(ui, session, width);
        let sort = &mut session.filter.sort;
        ComboBox::from_id_salt("sort")
            .width(width)
            .selected_text(sort_name(*sort))
            .show_ui(ui, |ui| {
                for value in [Sort::Waste, Sort::FileSize, Sort::Count] {
                    ui.selectable_value(sort, value, sort_name(value));
                }
            });
    });
    ui.horizontal(|ui| {
        let decision = &mut session.filter.decision;
        ui.selectable_value(decision, Decision::All, "모두");
        ui.selectable_value(decision, Decision::Undecided, "안 고름");
        ui.selectable_value(decision, Decision::Decided, "고름");
        ui.separator();
        if session.filter.folder.is_empty() {
            if ui
                .button("폴더…")
                .on_hover_text("이 폴더 안의 파일이 있는 묶음만")
                .clicked()
            {
                actions.push(Action::PickFilterFolder);
            }
        } else {
            let full = paths::display(&session.filter.folder);
            let name = paths::display(paths::split(&session.filter.folder).1);
            let button = egui::Button::new(format!("× {name}")).truncate();
            if ui.add(button).on_hover_text(full).clicked() {
                session.filter.folder.clear();
            }
        }
    });
}

fn sort_name(sort: Sort) -> &'static str {
    match sort {
        Sort::Waste => "낭비 용량 순",
        Sort::FileSize => "파일 크기 순",
        Sort::Count => "파일 수 순",
    }
}

fn kind_filter(ui: &mut Ui, session: &mut Session, width: f32) {
    let chosen = &session.filter.extensions;
    let title = if chosen.is_empty() {
        "모든 종류".to_owned()
    } else if let Some((name, _)) = KINDS.iter().find(|(_, exts)| exts == chosen) {
        (*name).to_owned()
    } else {
        extension_name(&chosen[0])
    };
    let mut pick = None;
    ComboBox::from_id_salt("kind")
        .width(width)
        .height(420.0)
        .selected_text(title)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(chosen.is_empty(), "모든 종류")
                .clicked()
            {
                pick = Some(vec![]);
            }
            for (name, exts) in KINDS {
                if ui.selectable_label(exts == chosen, *name).clicked() {
                    pick = Some(exts.iter().map(|e| (*e).to_owned()).collect());
                }
            }
            ui.separator();
            for (ext, count) in &session.extensions {
                let label = format!("{}  ({})", extension_name(ext), format::count(*count));
                let selected = chosen.len() == 1 && chosen[0] == *ext;
                if ui.selectable_label(selected, label).clicked() {
                    pick = Some(vec![ext.clone()]);
                }
            }
        });
    if let Some(extensions) = pick {
        session.filter.extensions = extensions;
    }
}

fn extension_name(ext: &str) -> String {
    if ext.is_empty() {
        "확장자 없음".into()
    } else {
        format!(".{}", paths::display(ext))
    }
}

fn rows(ui: &mut Ui, session: &mut Session, actions: &mut Vec<Action>) {
    if session.ids.is_empty() {
        if !session.listing() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| ui.weak("조건에 맞는 묶음이 없습니다."));
        }
        return;
    }
    let ids = session.ids.clone();
    let mut state = std::mem::take(&mut session.list_state);
    state.show(
        ui,
        Id::unique("groups"),
        ROW_HEIGHT,
        ids.len(),
        |ui, n, rect| {
            let id = ids[n];
            let row = match session.group_row(id) {
                Ok(row) => row.clone(),
                Err(error) => {
                    actions.push(Action::Error(format!("{error:#}")));
                    return;
                }
            };
            let response = ui.interact(rect, Id::unique(("group", id)), Sense::click());
            let selected = session.selected == Some(n);
            let visuals = ui.visuals();
            let (strong, weak) = (visuals.strong_text_color(), visuals.weak_text_color());
            let area = rect.shrink2(Vec2::new(2.0, 1.0));
            if selected {
                let fill = visuals.selection.bg_fill.gamma_multiply(0.45);
                ui.painter().rect_filled(area, 5.0, fill);
                let stroke = Stroke::new(1.0, visuals.selection.bg_fill);
                ui.painter()
                    .rect_stroke(area, 5.0, stroke, StrokeKind::Inside);
            } else if response.hovered() {
                ui.painter().rect_filled(area, 5.0, visuals.faint_bg_color);
            }

            let left = area.left() + 8.0;
            let size = ui.painter().text(
                Pos2::new(area.right() - 8.0, area.top() + 7.0),
                Align2::RIGHT_TOP,
                format::bytes(row.waste),
                FontId::proportional(14.0),
                strong,
            );
            let name = paths::display(paths::split(&row.path).1);
            let galley = elided(
                ui,
                &name,
                FontId::proportional(14.0),
                strong,
                size.left() - left - 10.0,
                1,
            );
            ui.painter()
                .galley(Pos2::new(left, area.top() + 7.0), galley, strong);
            let each = match session.db.kind() {
                Kind::Same => "하나에",
                Kind::Similar => "큰 것",
            };
            let detail = format!("{}개 · {each} {}", row.active, format::bytes(row.file_len));
            ui.painter().text(
                Pos2::new(left, area.bottom() - 7.0),
                Align2::LEFT_BOTTOM,
                &detail,
                FontId::proportional(12.0),
                weak,
            );
            if row.keeps > 0 {
                let text = format!("남길 것 {}", row.keeps);
                badge_right(
                    ui,
                    Pos2::new(area.right() - 8.0, area.bottom() - 25.0),
                    &text,
                    keep_color(),
                );
            }
            response.widget_info(|| {
                let label = format!("{name}, {detail}, 낭비 {}", format::bytes(row.waste));
                WidgetInfo::selected(Role::ListItem, true, selected, label)
            });
            if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                actions.push(Action::Select(n));
            }
        },
    );
    session.list_state = state;
}
