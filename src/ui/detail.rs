//! 오른쪽: 묶음의 파일을 나란히 비교

use eframe::egui::{
    Align2, Button, Color32, FontId, Id, Pos2, Rect, Role, Sense, Shape, Stroke, StrokeKind, Ui,
    Vec2, WidgetInfo,
};

use super::widgets::{badge, elided, keep_color, muted_color, trash_color};
use super::{Action, Session};
use crate::db::{FileRow, FileState};
use crate::previews::{Preview, Previews};
use crate::safety::Protection;
use crate::{format, paths};

const CARD: Vec2 = Vec2::new(250.0, 390.0);
const GAP: f32 = 10.0;
const PREVIEW_HEIGHT: f32 = 190.0;

pub fn show(
    ui: &mut Ui,
    session: &mut Session,
    previews: &mut Previews,
    protection: &Protection,
    actions: &mut Vec<Action>,
) {
    let Some(detail) = &session.detail else {
        ui.centered_and_justified(|ui| ui.weak("왼쪽에서 묶음을 고르세요."));
        return;
    };
    header(ui, detail, actions);
    let columns = ((ui.available_width() + GAP) / (CARD.x + GAP))
        .floor()
        .max(1.0) as usize;
    let rows = detail.files.len().div_ceil(columns);
    let oldest = detail
        .files
        .iter()
        .filter(|f| f.state == FileState::Present)
        .filter_map(|f| f.mtime)
        .min();
    let newest = detail.files.iter().filter_map(|f| f.mtime).max();

    let preview = previews.get(detail.group.id, || {
        let present = detail
            .files
            .iter()
            .filter(|f| f.state == FileState::Present);
        present
            .take(3)
            .filter_map(|f| paths::decode(&f.path).ok())
            .collect()
    });
    let id = Id::unique(("cards", detail.group.id));
    session
        .detail_state
        .show(ui, id, CARD.y + GAP, rows, |ui, row, rect| {
            for column in 0..columns {
                let n = row * columns + column;
                let Some(file) = detail.files.get(n) else {
                    break;
                };
                let left = rect.left() + column as f32 * (CARD.x + GAP);
                let card = Card {
                    rect: Rect::from_min_size(Pos2::new(left, rect.top()), CARD),
                    number: n,
                    file,
                    focused: detail.cursor == n,
                    decided: detail.group.keeps > 0,
                    protected: protection.covers_encoded(&file.path),
                    oldest: file.mtime.is_some() && file.mtime == oldest && oldest != newest,
                    preview: preview.as_ref(),
                };
                card.show(ui, actions);
            }
        });
    session.columns = columns;
}

fn header(ui: &mut Ui, detail: &super::Detail, actions: &mut Vec<Action>) {
    let group = &detail.group;
    ui.horizontal(|ui| {
        ui.strong(format!("같은 파일 {}개", detail.files.len()));
        ui.label(format!(
            "하나에 {} · 되찾을 수 있는 용량 {}",
            format::bytes(group.file_len),
            format::bytes(group.waste)
        ));
        ui.weak(group.hash.get(..12).unwrap_or(&group.hash))
            .on_hover_text(&group.hash);
        if group.keeps > 0 && ui.button("선택 지우기").clicked() {
            actions.push(Action::ClearKeeps);
        }
    });
    ui.weak("↑↓ 묶음 · ←→ 파일 · 스페이스 남기기 · 1–9 번호로 남기기 · 엔터 이 파일을 남기고 다음 · X 선택 지우기");
    ui.add_space(4.0);
}

struct Card<'a> {
    rect: Rect,
    number: usize,
    file: &'a FileRow,
    focused: bool,
    decided: bool,
    protected: bool,
    oldest: bool,
    preview: Option<&'a Preview>,
}

impl Card<'_> {
    fn show(&self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let present = self.file.state == FileState::Present;
        let going = self.decided && present && !self.file.keep && !self.protected;
        let id = Id::unique(("card", self.file.id));
        let response = ui.interact(self.rect, id, Sense::click());
        let name = paths::display(paths::split(&self.file.path).1);
        response.widget_info(|| {
            WidgetInfo::selected(
                Role::ListItem,
                present,
                self.file.keep,
                format!("파일 {name}"),
            )
        });
        if response.clicked() {
            actions.push(Action::Focus(self.number));
        }
        if response.double_clicked() {
            actions.push(Action::OpenFile(self.file.path.clone()));
        }

        let visuals = ui.visuals().clone();
        ui.painter()
            .rect_filled(self.rect, 8.0, visuals.faint_bg_color);
        let stroke = if self.focused {
            Stroke::new(2.0, visuals.selection.bg_fill)
        } else if self.file.keep {
            Stroke::new(2.0, keep_color())
        } else {
            Stroke::new(1.0, visuals.widgets.noninteractive.bg_stroke.color)
        };
        ui.painter()
            .rect_stroke(self.rect, 8.0, stroke, StrokeKind::Inside);

        let inner = self.rect.shrink(10.0);
        let frame = Rect::from_min_size(inner.min, Vec2::new(inner.width(), PREVIEW_HEIGHT));
        self.draw_preview(ui, frame, if going || !present { 0.35 } else { 1.0 });
        let number = badge(ui, frame.min, &(self.number + 1).to_string(), muted_color());
        let status = match self.file.state {
            FileState::Missing => Some(("없음", muted_color())),
            FileState::Changed => Some(("바뀜 · 제외", muted_color())),
            FileState::Trashed => Some(("휴지통에 있음", muted_color())),
            FileState::Present if self.file.keep => Some(("남김", keep_color())),
            FileState::Present if self.protected => Some(("보호됨 · 남김", keep_color())),
            FileState::Present if going => Some(("휴지통으로", trash_color())),
            FileState::Present => None,
        };
        if let Some((text, color)) = status {
            badge(
                ui,
                Pos2::new(number.right() + 4.0, frame.top()),
                text,
                color,
            );
        }

        let (strong, text, weak) = (
            visuals.strong_text_color(),
            visuals.text_color(),
            visuals.weak_text_color(),
        );
        let mut y = frame.bottom() + 8.0;
        let folder = paths::display(paths::split(&self.file.path).0);
        let mut lines = vec![
            (name, FontId::proportional(14.0), strong, 2),
            (folder, FontId::proportional(12.0), text, 4),
            (
                format::time(self.file.mtime),
                FontId::proportional(12.0),
                text,
                1,
            ),
        ];
        let size = format!(
            "{} ({} 바이트)",
            format::bytes(self.file.size),
            format::count(self.file.size)
        );
        lines.push((size, FontId::proportional(12.0), weak, 1));
        for (i, (line, font, color, rows)) in lines.into_iter().enumerate() {
            let galley = elided(ui, &line, font, color, inner.width(), rows);
            let rect = Rect::from_min_size(Pos2::new(inner.left(), y), galley.size());
            y = rect.bottom() + 4.0;
            ui.painter().galley(rect.min, galley, color);
            if i == 2 && self.oldest {
                badge(
                    ui,
                    Pos2::new(rect.right() + 6.0, rect.top() - 2.0),
                    "가장 오래됨",
                    muted_color(),
                );
            }
        }

        let buttons = Rect::from_min_max(Pos2::new(inner.left(), inner.bottom() - 28.0), inner.max);
        let (keep, reveal) = buttons.split_left_right_at_fraction(0.55);
        let keep = keep.with_max_x(keep.right() - 3.0);
        let reveal = reveal.with_min_x(reveal.left() + 3.0);
        ui.add_enabled_ui(present && !self.protected, |ui| {
            let label = if self.file.keep {
                "남김"
            } else {
                "남기기"
            };
            if ui
                .put(keep, Button::new(label).selected(self.file.keep))
                .clicked()
            {
                actions.push(Action::ToggleKeep(self.number));
            }
        });
        if ui.put(reveal, Button::new("위치 보기")).clicked() {
            actions.push(Action::Reveal(self.file.path.clone()));
        }
        response.on_hover_text(paths::display(&self.file.path));
    }

    fn draw_preview(&self, ui: &Ui, frame: Rect, opacity: f32) {
        let painter = ui.painter().with_clip_rect(frame.intersect(ui.clip_rect()));
        painter.rect_filled(frame, 5.0, ui.visuals().extreme_bg_color);
        let weak = ui.visuals().weak_text_color();
        let ext = paths::extension(&self.file.path);
        let video = format::is_video(&ext);
        match self.preview {
            Some(Preview::Image { texture, original }) => {
                let size = texture.resolution_vec2();
                let scale = (frame.width() / size.x)
                    .min(frame.height() / size.y)
                    .min(1.0);
                let rect = Rect::from_center_size(frame.center(), size * scale);
                let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                painter.image(
                    texture.id(),
                    rect,
                    uv,
                    Color32::WHITE.gamma_multiply(opacity),
                );
                if video {
                    let center = frame.left_bottom() + Vec2::new(18.0, -18.0);
                    painter.circle_filled(center, 12.0, Color32::from_black_alpha(150));
                    painter.add(play(center, 6.0, Color32::WHITE));
                }
                if let Some([w, h]) = original {
                    let text = format!("{w} × {h}");
                    let font = FontId::proportional(11.0);
                    let galley = painter.layout_no_wrap(text, font, Color32::WHITE);
                    let area = galley.size() + Vec2::new(8.0, 2.0);
                    let area = Rect::from_min_size(frame.right_bottom() - area, area);
                    painter.rect_filled(area, 3.0, Color32::from_black_alpha(150));
                    painter.galley(area.min + Vec2::new(4.0, 1.0), galley, Color32::WHITE);
                }
            }
            Some(Preview::Text(text)) => {
                let color = ui.visuals().text_color().gamma_multiply(opacity);
                let width = frame.width() - 16.0;
                let galley = elided(ui, text, FontId::monospace(10.0), color, width, 11);
                painter.galley(frame.min + Vec2::new(8.0, 28.0), galley, color);
            }
            Some(Preview::None) => {
                let mut center = frame.center();
                if video {
                    painter.add(play(center - Vec2::new(0.0, 18.0), 22.0, weak));
                    center.y += 28.0;
                }
                let ext = ext.to_uppercase();
                let text = if ext.is_empty() {
                    "미리보기 없음".into()
                } else {
                    ext
                };
                painter.text(
                    center,
                    Align2::CENTER_CENTER,
                    text,
                    FontId::proportional(22.0),
                    weak,
                );
            }
            None => {
                painter.text(
                    frame.center(),
                    Align2::CENTER_CENTER,
                    "불러오는 중…",
                    FontId::proportional(13.0),
                    weak,
                );
            }
        }
    }
}

/// 동영상 표시(재생 삼각형)
fn play(center: Pos2, radius: f32, color: Color32) -> Shape {
    let points = [(-0.6, -0.9), (1.0, 0.0), (-0.6, 0.9)];
    let points = points.map(|(x, y)| center + Vec2::new(x, y) * radius);
    Shape::convex_polygon(points.to_vec(), color, Stroke::NONE)
}
