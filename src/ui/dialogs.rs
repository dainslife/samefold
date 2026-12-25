//! 떠 있는 창

use std::path::PathBuf;

use anyhow::Result;
use eframe::egui::{Align2, Button, Context, FontId, Id, Modal, Pos2, RichText, Ui, Vec2};

use super::home::folder_list;
use super::widgets::{ListState, elide_start, elided, muted_color, trash_color};
use super::{Action, Session};
use crate::cleanup::Plan;
use crate::history::{History, Item, ItemState, Run};
use crate::rules::{Age, Rule};
use crate::safety::Skip;
use crate::settings::Settings;
use crate::{format, paths};

const WIDTH: f32 = 760.0;
const LIST_HEIGHT: f32 = 330.0;
const ROW: f32 = 22.0;

pub enum Dialog {
    Warnings {
        count: usize,
        lines: Vec<String>,
        list: ListState,
    },
    Protected,
    Rules(Rule),
    Plan {
        plan: Plan,
        list: ListState,
    },
    History(HistoryView),
}

/// 창 하나를 그리는 데 필요한 것
pub struct Shared<'a> {
    pub settings: &'a mut Settings,
    pub session: Option<&'a Session>,
    pub history: Option<&'a History>,
}

impl Dialog {
    pub fn show(&mut self, ctx: &Context, shared: Shared, actions: &mut Vec<Action>) {
        let response = Modal::new(Id::unique("dialog")).show(ctx, |ui| {
            ui.set_width(WIDTH);
            match self {
                Self::Warnings { count, lines, list } => warnings(ui, *count, lines, list),
                Self::Protected => protected(ui, shared.settings, actions),
                Self::Rules(rule) => {
                    let ready = shared.session.filter(|s| s.settled());
                    let count = ready.map(|s| s.ids.len());
                    rules(ui, rule, shared.settings, count, actions);
                }
                Self::Plan { plan, list } => {
                    if let Some(session) = shared.session {
                        plan_view(ui, plan, list, session, actions);
                    }
                }
                Self::History(view) => {
                    if let Some(history) = shared.history {
                        view.show(ui, history, actions);
                    }
                }
            }
            ui.add_space(4.0);
            if ui.button("닫기").clicked() {
                actions.push(Action::CloseDialog);
            }
        });
        if response.should_close() {
            actions.push(Action::CloseDialog);
        }
    }
}

/// 정해진 높이의 목록 영역
fn list_area(
    ui: &mut Ui,
    list: &mut ListState,
    id: &str,
    rows: usize,
    draw: impl FnMut(&mut Ui, usize, eframe::egui::Rect),
) {
    ui.separator();
    ui.allocate_ui(Vec2::new(WIDTH, LIST_HEIGHT), |ui| {
        ui.set_min_size(Vec2::new(WIDTH, LIST_HEIGHT));
        list.show(ui, Id::unique(id), ROW, rows, draw);
    });
    ui.separator();
}

fn warnings(ui: &mut Ui, count: usize, lines: &[String], list: &mut ListState) {
    ui.heading(format!("읽지 못한 항목 {}개", format::count(count as u64)));
    ui.label("이 항목은 비교하지 않았습니다.");
    if cfg!(target_os = "macos") {
        ui.label(
            "권한 문제라면 시스템 설정 > 개인정보 보호 및 보안 > 전체 디스크 접근 권한에서 \
             Falclone을 켠 뒤 다시 스캔하세요.",
        );
    }
    if count > lines.len() {
        ui.weak(format!(
            "처음 {}개만 보여 줍니다.",
            format::count(lines.len() as u64)
        ));
    }
    list_area(ui, list, "warnings", lines.len(), |ui, n, rect| {
        let color = ui.visuals().text_color();
        let galley = elided(
            ui,
            &lines[n],
            FontId::proportional(12.0),
            color,
            rect.width(),
            1,
        );
        ui.painter().galley(rect.min, galley, color);
    });
}

fn protected(ui: &mut Ui, settings: &mut Settings, actions: &mut Vec<Action>) {
    ui.heading("보호 폴더");
    ui.label("이 폴더 안의 파일은 비교에는 나오지만 휴지통으로 보내지 않습니다.");
    ui.weak("시스템 폴더, 홈의 Library, 앱과 사진 보관함 같은 패키지 안쪽은 언제나 보호됩니다.");
    ui.add_space(6.0);
    if folder_list(ui, &mut settings.protected, "추가한 폴더가 없습니다.") {
        actions.push(Action::ProtectedChanged);
    }
    if ui.button("폴더 추가…").clicked() {
        actions.push(Action::PickProtected);
    }
}

fn rules(
    ui: &mut Ui,
    rule: &mut Rule,
    settings: &mut Settings,
    count: Option<usize>,
    actions: &mut Vec<Action>,
) {
    ui.heading("자동 고르기");
    ui.label("묶음마다 남길 파일을 하나씩 고릅니다. 아직 아무것도 옮기지 않습니다.");
    ui.add_space(8.0);
    ui.strong("1. 우선 폴더에 있는 파일 (위에 있을수록 먼저)");
    folder_list(
        ui,
        &mut settings.preferred,
        "정하지 않으면 수정일만 봅니다.",
    );
    ui.horizontal(|ui| {
        if ui.button("폴더 추가…").clicked() {
            actions.push(Action::PickPreferred);
        }
        if settings.preferred.len() > 1 && ui.button("맨 아래를 맨 위로").clicked() {
            settings.preferred.rotate_right(1);
        }
    });
    let has_folders = !settings.preferred.is_empty();
    ui.add_enabled_ui(has_folders, |ui| {
        ui.checkbox(
            &mut rule.only_preferred,
            "우선 폴더에 없는 묶음은 고르지 않기",
        );
    });
    ui.add_space(8.0);
    ui.strong("2. 그다음 수정일");
    ui.horizontal(|ui| {
        ui.radio_value(&mut rule.age, Age::Oldest, "가장 오래된 것");
        ui.radio_value(&mut rule.age, Age::Newest, "가장 새것");
    });
    ui.add_space(8.0);
    ui.checkbox(&mut rule.overwrite, "이미 고른 묶음도 다시 고르기");
    ui.add_space(8.0);
    let label = match count {
        Some(count) => format!("지금 목록의 묶음 {}개에 적용", format::count(count as u64)),
        None => "목록을 만드는 중…".into(),
    };
    if ui
        .add_enabled(
            count.is_some_and(|n| n > 0),
            Button::new(RichText::new(label).strong()),
        )
        .clicked()
    {
        actions.push(Action::ApplyRule(Rule {
            preferred: settings.preferred.clone(),
            only_preferred: rule.only_preferred && has_folders,
            ..*rule
        }));
    }
}

fn plan_view(
    ui: &mut Ui,
    plan: &Plan,
    list: &mut ListState,
    session: &Session,
    actions: &mut Vec<Action>,
) {
    ui.heading("미리 보기");
    ui.label(format!(
        "휴지통으로 보낼 파일 {}개, {}. 필터와 관계없이 고른 묶음 전체입니다.",
        format::count(plan.files),
        format::bytes(plan.bytes)
    ));
    for (reason, count) in &plan.skipped {
        ui.weak(format!(
            "건너뜀 {}개: {}",
            format::count(*count),
            reason.text()
        ));
    }
    list_area(ui, list, "plan", plan.rows() as usize, |ui, n, rect| {
        let Ok((file, reason)) = session.db.plan_row(n as i64 + 1) else {
            return;
        };
        let (text, color) = match Skip::from_i64(reason) {
            None => ("휴지통으로", trash_color()),
            Some(skip) => (skip.text(), muted_color()),
        };
        file_line(ui, rect, &file.path, file.size, text, color);
    });
    ui.weak("보내기 직전에 크기와 수정일을 다시 확인하고, 달라진 파일은 건너뜁니다.");
    if session.compares {
        ui.weak(
            "다른 곳에서 만든 보고서라 남길 파일과 내용까지 비교합니다. 오래 걸릴 수 있습니다.",
        );
    }
    let label = format!("{}개 파일을 휴지통으로 보내기", format::count(plan.files));
    let button = Button::new(RichText::new(label).strong());
    if ui.add_enabled(plan.files > 0, button).clicked() {
        actions.push(Action::Execute);
    }
}

fn file_line(
    ui: &Ui,
    rect: eframe::egui::Rect,
    path: &str,
    size: u64,
    status: &str,
    color: eframe::egui::Color32,
) {
    let font = FontId::proportional(12.0);
    let y = rect.center().y;
    let text = ui.visuals().text_color();
    let status = ui.painter().text(
        Pos2::new(rect.right() - 8.0, y),
        Align2::RIGHT_CENTER,
        status,
        font.clone(),
        color.lerp_to_gamma(text, 0.35),
    );
    let size = ui.painter().text(
        Pos2::new(status.left().min(rect.right() - 170.0) - 10.0, y),
        Align2::RIGHT_CENTER,
        format::bytes(size),
        font.clone(),
        ui.visuals().weak_text_color(),
    );
    let width = size.left() - rect.left() - 12.0;
    // 경로는 끝이 중요하다. 한글 폭을 기준으로 앞을 줄인다.
    let path = elide_start(&paths::display(path), (width / 7.5) as usize);
    let galley = elided(ui, &path, font, text, width, 1);
    let height = galley.size().y;
    ui.painter()
        .galley(Pos2::new(rect.left(), y - height / 2.0), galley, text);
}

pub struct HistoryView {
    runs: Vec<Run>,
    selected: usize,
    items: Vec<i64>,
    list: ListState,
}

impl HistoryView {
    pub fn load(history: &History, keep: Option<&HistoryView>) -> Result<Self> {
        let runs = history.runs()?;
        let current = keep.and_then(|v| v.runs.get(v.selected)).map(|r| r.id);
        let selected = runs.iter().position(|r| Some(r.id) == current).unwrap_or(0);
        let items = match runs.get(selected) {
            Some(run) => history.item_ids(run.id)?,
            None => vec![],
        };
        Ok(Self {
            runs,
            selected,
            items,
            list: ListState::default(),
        })
    }

    fn show(&mut self, ui: &mut Ui, history: &History, actions: &mut Vec<Action>) {
        ui.heading("휴지통 기록");
        if self.runs.is_empty() {
            ui.label("아직 휴지통으로 보낸 파일이 없습니다.");
            return;
        }
        let mut select = self.selected;
        eframe::egui::ComboBox::from_id_salt("run")
            .width(WIDTH - 20.0)
            .selected_text(run_name(&self.runs[self.selected]))
            .show_ui(ui, |ui| {
                for (n, run) in self.runs.iter().enumerate() {
                    ui.selectable_value(&mut select, n, run_name(run));
                }
            });
        if select != self.selected {
            match history.item_ids(self.runs[select].id) {
                Ok(items) => {
                    self.selected = select;
                    self.items = items;
                    self.list.reset();
                }
                Err(error) => actions.push(Action::Error(format!("{error:#}"))),
            }
        }
        list_area(
            ui,
            &mut self.list,
            "history",
            self.items.len(),
            |ui, n, rect| {
                let Ok(item) = history.item(self.items[n]) else {
                    return;
                };
                let button =
                    eframe::egui::Rect::from_min_size(rect.min, Vec2::new(64.0, ROW - 2.0));
                if matches!(item.state, ItemState::Trashed | ItemState::Pending) {
                    let restore = Button::new(RichText::new("되돌리기").size(11.0));
                    if ui.put(button, restore.min_size(button.size())).clicked() {
                        actions.push(Action::Restore(vec![item.id]));
                    }
                }
                let line = rect.with_min_x(button.right() + 8.0);
                file_line(
                    ui,
                    line,
                    &item.original,
                    item.size,
                    &item_status(&item),
                    muted_color(),
                );
                let hover = ui.interact(
                    line,
                    Id::unique(("item", item.id)),
                    eframe::egui::Sense::hover(),
                );
                hover.on_hover_ui(|ui| {
                    ui.label(format!("원래 위치: {}", paths::display(&item.original)));
                    if let Some(place) = &item.trash_path {
                        ui.label(format!("휴지통: {}", paths::display(place)));
                    }
                    if let Some(error) = &item.error {
                        ui.label(error);
                    }
                });
            },
        );
        let run = &self.runs[self.selected];
        let waiting = run.trashed + run.pending;
        let label = format!("이 작업의 {}개 모두 되돌리기", format::count(waiting));
        if ui.add_enabled(waiting > 0, Button::new(label)).clicked() {
            actions.push(Action::Restore(self.items.clone()));
        }
    }
}

fn run_name(run: &Run) -> String {
    let mut text = format!(
        "{} · 휴지통 {}개, {}",
        format::time(Some(run.started)),
        format::count(run.trashed),
        format::bytes(run.trashed_bytes)
    );
    for (name, count) in [
        ("되돌림", run.restored),
        ("실패", run.failed),
        ("확인 필요", run.pending),
    ] {
        if count > 0 {
            text += &format!(" · {name} {}개", format::count(count));
        }
    }
    text
}

fn item_status(item: &Item) -> String {
    let short = |error: &str| error.chars().take(24).collect::<String>();
    match (&item.error, item.state) {
        (Some(error), ItemState::Trashed) => format!("되돌리지 못함: {}", short(error)),
        // 보내다 난 오류일 수도, 되돌리다 난 오류일 수도 있다.
        (Some(error), ItemState::Pending) => format!("확인 필요: {}", short(error)),
        (_, ItemState::Pending) => "확인 필요".into(),
        (_, ItemState::Trashed) => "휴지통".into(),
        (_, ItemState::Failed) => "보내지 못함".into(),
        (_, ItemState::Restored) => "되돌림".into(),
    }
}

/// 고른 폴더를 목록에 더한다.
pub fn add_folder(list: &mut Vec<PathBuf>, folder: PathBuf) {
    if !list.contains(&folder) {
        list.push(folder);
    }
}
