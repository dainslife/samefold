//! 오른쪽: 묶음의 파일을 나란히 비교

use eframe::egui::{
    Align2, Button, Color32, FontId, Id, Pos2, Rect, Role, Sense, Shape, Stroke, StrokeKind, Ui,
    Vec2, WidgetInfo,
};

use super::widgets::{badge, elided, keep_color, muted_color, trash_color};
use super::{Action, Session};
use crate::db::{FileRow, FileState, Kind, Photo};
use crate::previews::{Preview, Previews};
use crate::safety::Protection;
use crate::{format, paths, photo};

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

    let similar = session.db.kind() == Kind::Similar;
    let common = (!similar).then(|| {
        previews.get(detail.group.id, || {
            let present = detail
                .files
                .iter()
                .filter(|f| f.state == FileState::Present);
            present
                .take(3)
                .filter_map(|f| paths::decode(&f.path).ok())
                .collect()
        })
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
                // 비슷한 이미지는 저마다 다르므로 보이는 파일마다 따로 만든다.
                let own;
                let preview = match &common {
                    Some(preview) => preview.as_ref(),
                    None => {
                        own = previews
                            .get(file.id, || paths::decode(&file.path).into_iter().collect());
                        own.as_ref()
                    }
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
                    preview,
                    photo: detail.photos.get(n),
                    recommended: detail.recommended == Some(n),
                };
                card.show(ui, actions);
            }
        });
    session.columns = columns;
}

fn header(ui: &mut Ui, detail: &super::Detail, actions: &mut Vec<Action>) {
    let group = &detail.group;
    ui.horizontal(|ui| {
        if detail.photos.is_empty() {
            ui.strong(format!("같은 파일 {}개", detail.files.len()));
            ui.label(format!(
                "하나에 {} · 되찾을 수 있는 용량 {}",
                format::bytes(group.file_len),
                format::bytes(group.waste)
            ));
            ui.weak(group.hash.get(..12).unwrap_or(&group.hash))
                .on_hover_text(&group.hash);
        } else {
            ui.strong(format!("비슷한 이미지 {}개", detail.files.len()));
            ui.label("내용이 서로 다른 파일입니다. 남길 것을 직접 고르세요.");
        }
        if group.keeps > 0 && ui.button("선택 지우기").clicked() {
            actions.push(Action::ClearKeeps);
        }
    });
    ui.weak(if detail.photos.is_empty() {
        "↑↓ 묶음 · ←→ 파일 · 스페이스 남기기 · 1–9 번호로 남기기 · 엔터 이 파일을 남기고 다음 · X 선택 지우기"
    } else {
        "↑↓ 묶음 · ←→ 파일 · 스페이스 남기기 · 1–9 번호로 남기기 · 엔터 다음 묶음 · X 선택 지우기"
    });
    if let Some(text) = resolution_note(detail) {
        ui.colored_label(ui.visuals().warn_fg_color, text);
    }
    ui.add_space(4.0);
}

/// 비손실이라 추천했지만 해상도는 더 낮을 때. 작은 PNG가 큰 원본보다 나은 것은 아니다.
fn resolution_note(detail: &super::Detail) -> Option<String> {
    let best = detail.photos.get(detail.recommended?)?.pixels();
    let present = |n: &usize| detail.files[*n].state == FileState::Present;
    let (n, larger) = (0..detail.photos.len())
        .filter(present)
        .map(|n| (n, detail.photos[n].pixels()))
        .max_by_key(|(n, pixels)| (*pixels, std::cmp::Reverse(*n)))?;
    (best > 0 && larger > best).then(|| {
        format!(
            "추천한 파일은 비손실 형식이지만 해상도는 {}번이 더 높습니다.",
            n + 1
        )
    })
}

/// "4,032 × 3,024 · 비손실 · 촬영 시각·위치"
fn photo_line(photo: &Photo) -> String {
    let mut parts = vec![];
    if photo.pixels() > 0 {
        parts.push(format!("{} × {}", photo.width, photo.height));
    }
    parts.push(
        if photo.lossless {
            "비손실"
        } else {
            "손실 압축"
        }
        .to_owned(),
    );
    let kept: Vec<_> = [
        (photo::TIME, "시각"),
        (photo::CAMERA, "카메라"),
        (photo::PLACE, "위치"),
    ]
    .into_iter()
    .filter(|(bit, _)| photo.details & bit != 0)
    .map(|(_, name)| name)
    .collect();
    if !kept.is_empty() {
        parts.push(format!("촬영 {}", kept.join("·")));
    }
    parts.join(" · ")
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
    photo: Option<&'a Photo>,
    recommended: bool,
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
        if self.recommended {
            let at = Pos2::new(frame.right() - 44.0, frame.top());
            badge(ui, at, "추천", ui.visuals().selection.bg_fill);
        }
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
        if let Some(photo) = self.photo {
            lines.push((photo_line(photo), FontId::proportional(12.0), text, 1));
        }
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
