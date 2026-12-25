//! 화면 전체. 부품은 [`Action`]을 돌려주고, 실제 처리는 [`App`]이 한곳에서 한다.

mod detail;
mod dialogs;
pub mod fonts;
mod home;
mod list;
mod platform;
mod session;
pub mod widgets;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use eframe::egui::{self, CentralPanel, Context, Key, Modifiers, Panel, RichText, Ui};

use dialogs::Dialog;
pub use session::{Detail, Session};
use widgets::ListState;

use crate::db::{self, Baseline, Cancelled, EXTENSION};
use crate::jobs::{Job, JobState, Unit};
use crate::previews::Previews;
use crate::safety::Protection;
use crate::scan;
use crate::settings::{self, Settings};
use crate::{format, paths};

/// 화면이 요청하는 일
pub enum Action {
    PickRoots,
    StartScan,
    ShowWarnings,
    CloseDialog,
    PickOpen,
    Open(PathBuf),
    PickSaveAs,
    CloseSession,
    PickFilterFolder,
    Select(usize),
    Focus(usize),
    ToggleKeep(usize),
    ClearKeeps,
    AcceptAndNext,
    /// 이스케이프된 경로
    Reveal(String),
    OpenFile(String),
    Error(String),
}

/// 다른 스레드에서 끝난 일의 결과
enum Outcome {
    Opened(PathBuf),
    Scanned(PathBuf, scan::Warnings),
    Saved(PathBuf),
}

struct Notice {
    text: String,
    error: bool,
    since: Instant,
}

pub struct App {
    data_dir: PathBuf,
    pub settings: Settings,
    pub session: Option<Session>,
    previews: Previews,
    protection: Protection,
    job: Option<Job<Outcome>>,
    dialog: Option<Dialog>,
    notice: Option<Notice>,
}

impl App {
    pub fn new(ctx: &Context, data_dir: PathBuf) -> Self {
        fonts::install(ctx);
        ctx.all_styles_mut(|style| {
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.button_padding = egui::vec2(10.0, 5.0);
            style.spacing.interact_size.y = 26.0;
        });
        let settings = Settings::load(&data_dir);
        Self {
            protection: Protection::new(&settings.protected),
            previews: Previews::new(ctx),
            settings,
            data_dir,
            session: None,
            job: None,
            dialog: None,
            notice: None,
        }
    }

    /// 창을 닫을 때: 하던 일을 멈추고 끝나기를 기다린다. fclones를 남기거나
    /// 휴지통으로 옮기는 도중에 끊기지 않게 한다.
    pub fn stop(&mut self) {
        let Some(job) = self.job.take() else { return };
        job.cancel();
        let start = Instant::now();
        while job.poll().is_none() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// 결과 파일은 바로 열고, fclones JSON 보고서는 가져와서 연다.
    pub fn open_path(&mut self, ctx: &Context, path: &Path) {
        if self.busy() {
            return;
        }
        if path.extension().is_some_and(|e| e == EXTENSION) {
            self.finish(ctx, Ok(Outcome::Opened(path.to_owned())));
            return;
        }
        let (report, target) = (path.to_owned(), settings::new_scan_path(&self.data_dir));
        self.start(ctx, "보고서 여는 중", move |state| {
            state.set_stage("보고서를 읽고 파일 확인", Unit::Bytes);
            db::import(&report, &target, Baseline::ReportTime, &state.progress)?;
            Ok(Outcome::Opened(target))
        });
    }

    /// 끌어다 놓거나 고른 폴더를 스캔 목록에 더한다.
    pub fn add_root(&mut self, folder: PathBuf) {
        if !self.settings.roots.contains(&folder) {
            self.settings.roots.push(folder);
        }
    }

    pub fn start_scan(&mut self, ctx: &Context) -> Result<()> {
        self.settings.save(&self.data_dir)?;
        let options = scan::Options {
            roots: self.settings.roots.clone(),
            min_size: format::parse_bytes(&self.settings.min_size)
                .context("최소 크기를 읽을 수 없음")?,
            hidden: self.settings.hidden,
        };
        let target = settings::new_scan_path(&self.data_dir);
        self.start(ctx, "스캔 중", move |state| {
            let fclones = scan::find_fclones()?;
            let warnings = scan::run(&fclones, &options, &target, state)?;
            Ok(Outcome::Scanned(target, warnings))
        });
        Ok(())
    }

    fn open_session(&mut self, ctx: &Context, path: &Path) -> Result<()> {
        self.session = Some(Session::open(path)?);
        // 묶음 번호의 뜻이 달라지므로 새로 시작한다.
        self.previews = Previews::new(ctx);
        self.settings.add_recent(path);
        self.settings.save(&self.data_dir)
    }

    fn start(
        &mut self,
        ctx: &Context,
        title: &str,
        work: impl FnOnce(&Arc<JobState>) -> Result<Outcome> + Send + 'static,
    ) {
        if !self.busy() {
            self.job = Some(Job::spawn(ctx, title, work));
        }
    }

    fn finish(&mut self, ctx: &Context, result: Result<Outcome>) {
        let result = result.and_then(|outcome| {
            match outcome {
                Outcome::Opened(path) => self.open_session(ctx, &path)?,
                Outcome::Scanned(path, warnings) => {
                    self.open_session(ctx, &path)?;
                    if warnings.count > 0 {
                        let count = format::count(warnings.count as u64);
                        self.notify(format!(
                            "스캔을 마쳤습니다. 읽지 못한 항목이 {count}개 있습니다."
                        ));
                    }
                }
                Outcome::Saved(path) => {
                    self.settings.add_recent(&path);
                    self.settings.save(&self.data_dir)?;
                    self.notify(format!("저장했습니다: {}", path.display()));
                }
            }
            Ok(())
        });
        self.report(result);
    }

    fn notify(&mut self, text: String) {
        self.notice = Some(Notice {
            text,
            error: false,
            since: Instant::now(),
        });
    }

    fn report(&mut self, result: Result<()>) {
        if let Err(error) = result {
            let cancelled = error.is::<Cancelled>();
            self.notice = Some(Notice {
                text: if cancelled {
                    "취소했습니다.".into()
                } else {
                    format!("{error:#}")
                },
                error: !cancelled,
                since: Instant::now(),
            });
        }
    }

    fn handle(&mut self, ctx: &Context, action: Action) {
        let result = match action {
            Action::PickRoots => {
                for folder in rfd::FileDialog::new().pick_folders().unwrap_or_default() {
                    self.add_root(folder);
                }
                self.settings.save(&self.data_dir)
            }
            Action::StartScan => self.start_scan(ctx),
            Action::ShowWarnings => self.with_session(|s| s.warnings()).map(|(count, lines)| {
                self.dialog = Some(Dialog::Warnings {
                    count,
                    lines,
                    list: ListState::default(),
                });
            }),
            Action::CloseDialog => {
                self.dialog = None;
                Ok(())
            }
            Action::PickOpen => {
                let dialog = rfd::FileDialog::new()
                    .add_filter("Samefold 결과, fclones JSON", &[EXTENSION, "json"]);
                if let Some(path) = dialog.pick_file() {
                    self.open_path(ctx, &path);
                }
                Ok(())
            }
            Action::Open(path) => {
                self.open_path(ctx, &path);
                Ok(())
            }
            Action::PickSaveAs => {
                self.pick_save_as(ctx);
                Ok(())
            }
            Action::CloseSession => {
                self.session = None;
                Ok(())
            }
            Action::PickFilterFolder => {
                if let Some(folder) = rfd::FileDialog::new().pick_folder()
                    && let Some(session) = &mut self.session
                {
                    session.filter.folder = paths::encode(&folder);
                }
                Ok(())
            }
            Action::Select(n) => self.with_session(|s| s.select(n)),
            Action::Focus(n) => self.with_session(|s| {
                s.focus(n);
                Ok(())
            }),
            Action::ToggleKeep(n) => {
                let file = self
                    .session
                    .as_ref()
                    .and_then(|s| s.detail.as_ref()?.files.get(n));
                // 보호된 파일은 언제나 남으므로 고를 필요가 없다.
                if file.is_some_and(|f| self.protection.covers_encoded(&f.path)) {
                    self.with_session(|s| {
                        s.focus(n);
                        Ok(())
                    })
                } else {
                    self.with_session(|s| s.toggle_keep(n))
                }
            }
            Action::ClearKeeps => self.with_session(Session::clear_keeps),
            Action::AcceptAndNext => self.with_session(Session::accept_and_next),
            Action::Reveal(path) => paths::decode(&path).and_then(|p| platform::reveal(&p)),
            Action::OpenFile(path) => paths::decode(&path).and_then(|p| platform::open(&p)),
            Action::Error(text) => Err(anyhow::anyhow!(text)),
        };
        self.report(result);
    }

    fn with_session<T: Default>(
        &mut self,
        work: impl FnOnce(&mut Session) -> Result<T>,
    ) -> Result<T> {
        self.session.as_mut().map_or(Ok(T::default()), work)
    }

    fn pick_save_as(&mut self, ctx: &Context) {
        let Some(session) = &self.session else { return };
        let name = session.db.path().file_name().unwrap_or_default();
        let dialog = rfd::FileDialog::new()
            .set_file_name(name.to_string_lossy())
            .add_filter("Samefold 결과", &[EXTENSION]);
        let Some(mut target) = dialog.save_file() else {
            return;
        };
        if target.extension().is_none_or(|e| e != EXTENSION) {
            let mut name = target.into_os_string();
            name.push(format!(".{EXTENSION}"));
            target = name.into();
            if target.exists() {
                self.report(Err(anyhow::anyhow!(
                    "이미 있는 파일입니다: {}",
                    target.display()
                )));
                return;
            }
        }
        let source = session.db.path().to_owned();
        self.start(ctx, "저장 중", move |state| {
            state.set_stage("결과 파일 저장", Unit::Items);
            db::Db::open(&source)?.save_as(&target)?;
            Ok(Outcome::Saved(target))
        });
    }

    fn shortcuts(&mut self, ctx: &Context, actions: &mut Vec<Action>) {
        if self.busy() || self.dialog.is_some() {
            return;
        }
        let pressed = |modifiers, key| ctx.input_mut(|i| i.consume_key(modifiers, key));
        if pressed(Modifiers::COMMAND, Key::O) {
            actions.push(Action::PickOpen);
        }
        let Some(session) = &mut self.session else {
            return;
        };
        if pressed(Modifiers::COMMAND, Key::S) {
            actions.push(Action::PickSaveAs);
        }
        if pressed(Modifiers::COMMAND, Key::F) {
            session.focus_search = true;
        }
        if ctx.egui_wants_keyboard_input() || ctx.any_popup_open() {
            return;
        }
        for (key, delta) in [(Key::ArrowRight, 1), (Key::ArrowLeft, -1)] {
            if pressed(Modifiers::NONE, key) {
                session.move_focus(delta);
            }
        }
        let cursor = session.detail.as_ref().map_or(0, |d| d.cursor);
        if pressed(Modifiers::NONE, Key::Space) {
            actions.push(Action::ToggleKeep(cursor));
        }
        if pressed(Modifiers::NONE, Key::Enter) {
            actions.push(Action::AcceptAndNext);
        }
        if pressed(Modifiers::NONE, Key::X) {
            actions.push(Action::ClearKeeps);
        }
        let digits = [
            Key::Num1,
            Key::Num2,
            Key::Num3,
            Key::Num4,
            Key::Num5,
            Key::Num6,
            Key::Num7,
            Key::Num8,
            Key::Num9,
        ];
        for (n, key) in digits.into_iter().enumerate() {
            if pressed(Modifiers::NONE, key) {
                actions.push(Action::ToggleKeep(n));
            }
        }
        let steps = [
            (Key::ArrowDown, 1),
            (Key::J, 1),
            (Key::ArrowUp, -1),
            (Key::K, -1),
            (Key::PageDown, 10),
            (Key::PageUp, -10),
            (Key::Home, isize::MIN + 1),
            (Key::End, isize::MAX),
        ];
        for (key, delta) in steps {
            if pressed(Modifiers::NONE, key)
                && let Err(error) = session.move_selection(delta)
            {
                actions.push(Action::Error(format!("{error:#}")));
            }
        }
    }

    pub fn draw(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let mut actions = vec![];

        if let Some(result) = self.job.as_ref().and_then(Job::poll) {
            self.job = None;
            self.finish(&ctx, result);
        }
        for file in ctx.input(|i| i.raw.dropped_files.clone()) {
            if file.path().is_file() {
                actions.push(Action::Open(file.path().to_owned()));
            } else if self.session.is_none() {
                self.add_root(file.path().to_owned());
            }
        }
        self.previews.poll(&ctx);
        self.shortcuts(&ctx, &mut actions);
        if let Some(session) = &mut self.session
            && let Err(error) = session.update_list(&ctx)
        {
            actions.push(Action::Error(format!("{error:#}")));
        }

        self.notice_bar(ui);
        if let Some(session) = &mut self.session {
            Panel::top("toolbar").show(ui, |ui| toolbar(ui, session, &mut actions));
            Panel::left("groups")
                .default_size(340.0)
                .size_range(260.0..=620.0)
                .show(ui, |ui| list::show(ui, session, &mut actions));
            CentralPanel::default().show(ui, |ui| {
                detail::show(
                    ui,
                    session,
                    &mut self.previews,
                    &self.protection,
                    &mut actions,
                );
            });
        } else {
            CentralPanel::default().show(ui, |ui| home::show(ui, &mut self.settings, &mut actions));
        }
        if let Some(dialog) = &mut self.dialog {
            dialog.show(&ctx, &mut actions);
        }
        self.job_dialog(&ctx);

        for action in actions {
            self.handle(&ctx, action);
        }
    }

    fn notice_bar(&mut self, ui: &mut Ui) {
        let Some(notice) = &self.notice else { return };
        let left = Duration::from_secs(6).saturating_sub(notice.since.elapsed());
        if !notice.error {
            if left.is_zero() {
                self.notice = None;
                return;
            }
            ui.ctx().request_repaint_after(left);
        }
        let mut close = false;
        Panel::bottom("notice").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                close = ui.button("닫기").clicked();
                let text = RichText::new(&notice.text);
                let color = ui.visuals().error_fg_color;
                ui.label(if notice.error {
                    text.color(color)
                } else {
                    text
                });
            });
            ui.add_space(4.0);
        });
        if close {
            self.notice = None;
        }
    }

    fn job_dialog(&self, ctx: &Context) {
        let Some(job) = &self.job else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        egui::Modal::new(egui::Id::unique("job")).show(ctx, |ui| {
            use std::sync::atomic::Ordering::Relaxed;
            ui.set_width(420.0);
            ui.heading(&job.title);
            let (stage, unit) = job.state.stage();
            ui.label(stage);
            let done = job.state.progress.done.load(Relaxed);
            let total = job.state.progress.total.load(Relaxed);
            let show = |n| match unit {
                Unit::Items => format::count(n),
                Unit::Bytes => format::bytes(n),
            };
            if total > 0 {
                let fraction = (done as f64 / total as f64).min(1.0) as f32;
                ui.add(egui::ProgressBar::new(fraction));
                ui.weak(format!("{} / {}", show(done), show(total)));
            } else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    if done > 0 {
                        ui.weak(show(done));
                    }
                });
            }
            ui.add_space(8.0);
            if job.cancelling() {
                ui.label("멈추는 중…");
            } else if ui.button("취소").clicked() {
                job.cancel();
            }
        });
    }
}

fn toolbar(ui: &mut Ui, session: &Session, actions: &mut Vec<Action>) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui.button("처음으로").clicked() {
            actions.push(Action::CloseSession);
        }
        if ui.button("다른 이름으로 저장…").clicked() {
            actions.push(Action::PickSaveAs);
        }
        ui.separator();
        let totals = session.totals;
        ui.label(format!(
            "중복 묶음 {}개 · 파일 {}개 · 되찾을 수 있는 용량",
            format::count(totals.groups),
            format::count(totals.files),
        ));
        ui.strong(format::bytes(totals.waste));
        if totals.decided_groups > 0 {
            ui.label(format!(
                "· 고른 묶음 {}개",
                format::count(totals.decided_groups)
            ));
        }
        if totals.skipped_files > 0 {
            ui.weak(format!("(제외 {}개)", format::count(totals.skipped_files)))
                .on_hover_text("없어졌거나, 읽을 수 없거나, 스캔 뒤에 바뀐 파일입니다.");
        }
        if session.warning_count > 0 {
            let text = format!(
                "읽지 못한 항목 {}개",
                format::count(session.warning_count as u64)
            );
            if ui.link(text).clicked() {
                actions.push(Action::ShowWarnings);
            }
        }
    });
    ui.add_space(4.0);
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.stop();
        let _ = self.settings.save(&self.data_dir);
    }
}
