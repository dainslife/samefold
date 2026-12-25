//! 여러 화면이 함께 쓰는 부품

use std::sync::Arc;

use eframe::egui::{
    Color32, CornerRadius, FontId, Galley, Id, Pos2, Rect, Sense, Ui, UiBuilder, Vec2,
    text::LayoutJob,
};

const BAR_WIDTH: f32 = 10.0;

/// 줄 높이가 같은 긴 목록의 스크롤 위치.
///
/// egui의 `show_rows`는 위치를 f32로 계산해 줄이 수십만 개면 픽셀이 어긋난다. 여기서는 f64로
/// 계산하고 화면 좌표로 바꾼 뒤에만 f32를 쓴다.
#[derive(Default)]
pub struct ListState {
    offset: f64,
    reveal: Option<usize>,
    grab: Option<f32>,
}

impl ListState {
    /// 다음에 그릴 때 이 줄이 보이게 한다.
    pub fn reveal(&mut self, row: usize) {
        self.reveal = Some(row);
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// 보이는 줄만 `draw(ui, 줄 번호, 영역)`으로 그린다. 남은 영역을 모두 쓴다.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        id: Id,
        row_height: f32,
        rows: usize,
        mut draw: impl FnMut(&mut Ui, usize, Rect),
    ) {
        let outer = ui.available_rect_before_wrap();
        ui.allocate_rect(outer, Sense::hover());
        let (height, row) = (f64::from(outer.height()), f64::from(row_height));
        let content = row * rows as f64;
        let max_offset = (content - height).max(0.0);

        if ui.rect_contains_pointer(outer) {
            let delta = ui.input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta.y));
            self.offset -= f64::from(delta);
        }
        if let Some(target) = self.reveal.take() {
            let top = target as f64 * row;
            self.offset = self
                .offset
                .clamp(top + row - height, top.max(top + row - height));
        }

        let mut inner = outer;
        if max_offset > 0.0 {
            inner.max.x -= BAR_WIDTH;
            self.scroll_bar(ui, id, outer, content, max_offset);
        } else {
            self.grab = None;
        }
        self.offset = self.offset.clamp(0.0, max_offset);

        let mut child = ui.new_child(UiBuilder::new().id_salt(id).max_rect(inner));
        child.set_clip_rect(inner.intersect(ui.clip_rect()));
        let first = (self.offset / row) as usize;
        let last = (((self.offset + height) / row).ceil() as usize).min(rows);
        for n in first..last {
            let y = outer.top() + (n as f64 * row - self.offset) as f32;
            let min = Pos2::new(inner.left(), y.round());
            draw(
                &mut child,
                n,
                Rect::from_min_size(min, Vec2::new(inner.width(), row_height)),
            );
        }
    }

    fn scroll_bar(&mut self, ui: &Ui, id: Id, outer: Rect, content: f64, max_offset: f64) {
        let track =
            Rect::from_min_max(Pos2::new(outer.right() - BAR_WIDTH, outer.top()), outer.max);
        let length = ((f64::from(track.height()) / content) as f32 * track.height())
            .clamp(28.0_f32.min(track.height()), track.height());
        let travel = track.height() - length;
        let handle_top = |offset: f64| track.top() + (offset / max_offset) as f32 * travel;
        let response = ui.interact(track, id.with("bar"), Sense::click_and_drag());
        if let Some(pointer) = response.interact_pointer_pos()
            && travel > 0.0
        {
            let top = handle_top(self.offset.clamp(0.0, max_offset));
            let grab = *self.grab.get_or_insert_with(|| {
                let inside = pointer.y - top;
                if (0.0..=length).contains(&inside) {
                    inside
                } else {
                    length / 2.0
                }
            });
            let fraction = (pointer.y - grab - track.top()) / travel;
            self.offset = f64::from(fraction.clamp(0.0, 1.0)) * max_offset;
        } else {
            self.grab = None;
        }
        let top = handle_top(self.offset.clamp(0.0, max_offset));
        let handle = Rect::from_min_size(
            Pos2::new(track.left() + 2.0, top),
            Vec2::new(BAR_WIDTH - 4.0, length),
        );
        let color = ui
            .style()
            .interact(&response)
            .fg_stroke
            .color
            .gamma_multiply(0.45);
        ui.painter().rect_filled(handle, 3.0, color);
    }
}

/// 폭과 줄 수에 맞춰 끝을 …로 줄인 글자
pub fn elided(
    ui: &Ui,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
    rows: usize,
) -> Arc<Galley> {
    let mut job = LayoutJob::simple(text.to_owned(), font, color, width.max(1.0));
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = true;
    ui.painter().layout_job(job)
}

/// 경로처럼 끝이 중요한 글자: 길면 앞을 줄인다.
pub fn elide_start(text: &str, max_chars: usize) -> String {
    let len = text.chars().count();
    if len <= max_chars {
        return text.to_owned();
    }
    let tail: String = text.chars().skip(len - max_chars + 1).collect();
    format!("…{tail}")
}

/// 색 배경의 작은 표시. `pos`는 왼쪽 위. 그린 영역을 돌려준다.
pub fn badge(ui: &Ui, pos: Pos2, text: &str, color: Color32) -> Rect {
    draw_badge(ui, pos, 0.0, text, color)
}

/// `pos`가 오른쪽 위인 [`badge`]
pub fn badge_right(ui: &Ui, pos: Pos2, text: &str, color: Color32) -> Rect {
    draw_badge(ui, pos, 1.0, text, color)
}

fn draw_badge(ui: &Ui, pos: Pos2, align: f32, text: &str, color: Color32) -> Rect {
    let font = FontId::proportional(12.0);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, Color32::WHITE);
    let size = galley.size() + Vec2::new(12.0, 4.0);
    let rect = Rect::from_min_size(pos - Vec2::new(size.x * align, 0.0), size);
    ui.painter().rect_filled(rect, CornerRadius::same(4), color);
    ui.painter()
        .galley(rect.min + Vec2::new(6.0, 2.0), galley, Color32::WHITE);
    rect
}

pub fn keep_color() -> Color32 {
    Color32::from_rgb(38, 132, 78)
}

pub fn trash_color() -> Color32 {
    Color32::from_rgb(178, 62, 52)
}

pub fn muted_color() -> Color32 {
    Color32::from_rgb(110, 110, 118)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui;

    fn visible(state: &mut ListState, rows: usize) -> Vec<(usize, f32)> {
        let ctx = egui::Context::default();
        let mut seen = vec![];
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 500.0))),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            seen.clear();
            state.show(ui, Id::unique("t"), 50.0, rows, |_, n, rect| {
                seen.push((n, rect.top()))
            });
        });
        output.textures_delta.clear();
        seen
    }

    #[test]
    fn draws_only_visible_rows() {
        let mut state = ListState::default();
        assert!(visible(&mut state, 100_000).len() <= 11);
        assert!(visible(&mut state, 0).is_empty());
        assert_eq!(visible(&mut state, 3).len(), 3);
    }

    #[test]
    fn stays_exact_at_the_end_of_ten_million_rows() {
        let mut state = ListState::default();
        state.reveal(9_999_999);
        let rows = visible(&mut state, 10_000_000);
        assert_eq!(rows.last().unwrap().0, 9_999_999);
        for pair in rows.windows(2) {
            assert_eq!(pair[1].1 - pair[0].1, 50.0);
        }
    }

    #[test]
    fn elides_from_the_start() {
        assert_eq!(elide_start("/사진/바다.jpg", 7), "…바다.jpg");
        assert_eq!(elide_start("짧음", 7), "짧음");
    }
}
