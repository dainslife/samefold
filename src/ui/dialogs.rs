//! 떠 있는 창

use eframe::egui::{Context, FontId, Id, Modal, Ui, Vec2};

use super::Action;
use super::widgets::{ListState, elided};
use crate::format;

pub enum Dialog {
    Warnings {
        count: usize,
        lines: Vec<String>,
        list: ListState,
    },
}

impl Dialog {
    pub fn show(&mut self, ctx: &Context, actions: &mut Vec<Action>) {
        let response = Modal::new(Id::unique("dialog")).show(ctx, |ui| match self {
            Self::Warnings { count, lines, list } => warnings(ui, *count, lines, list, actions),
        });
        if response.should_close() {
            actions.push(Action::CloseDialog);
        }
    }
}

fn warnings(
    ui: &mut Ui,
    count: usize,
    lines: &[String],
    list: &mut ListState,
    actions: &mut Vec<Action>,
) {
    ui.set_width(720.0);
    ui.heading(format!("읽지 못한 항목 {}개", format::count(count as u64)));
    ui.label("이 항목은 비교하지 않았습니다.");
    if cfg!(target_os = "macos") {
        ui.label(
            "권한 문제라면 시스템 설정 > 개인정보 보호 및 보안 > 전체 디스크 접근 권한에서 \
             Samefold를 켠 뒤 다시 스캔하세요.",
        );
    }
    if count > lines.len() {
        ui.weak(format!(
            "처음 {}개만 보여 줍니다.",
            format::count(lines.len() as u64)
        ));
    }
    ui.separator();
    ui.allocate_ui(Vec2::new(720.0, 320.0), |ui| {
        list.show(
            ui,
            Id::unique("warnings"),
            20.0,
            lines.len(),
            |ui, n, rect| {
                let color = ui.visuals().text_color();
                let font = FontId::proportional(12.0);
                let galley = elided(ui, &lines[n], font, color, rect.width(), 1);
                ui.painter().galley(rect.min, galley, color);
            },
        );
    });
    ui.add_space(8.0);
    if ui.button("닫기").clicked() {
        actions.push(Action::CloseDialog);
    }
}
