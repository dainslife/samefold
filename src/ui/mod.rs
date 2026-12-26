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
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use eframe::egui::{self, CentralPanel, Context, Event, Key, Modifiers, Panel, RichText, Ui};

use dialogs::{Dialog, HistoryView, Shared, add_folder};
pub use session::{Detail, Session};
use widgets::ListState;

use crate::cleanup::{self, Executed, Plan, Restored};
use crate::db::{self, Baseline, Cancelled, EXTENSION, Kind};
use crate::history::History;
use crate::jobs::{Job, JobState, Unit};
use crate::previews::Previews;
use crate::rules::{Applied, Rule};
use crate::safety::Protection;
use crate::scan;
use crate::settings::{self, Mode, Settings};
use crate::similar;
use crate::trash::Trash;
use crate::{format, paths};

/// 화면이 요청하는 일
pub enum Action {
    PickRoots,
    StartScan,
    ShowWarnings,
    ShowProtected,
    ShowRules,
    ShowHistory,
    CloseDialog,
    PickProtected,
    ProtectedChanged,
    PickPreferred,
    ApplyRule(Rule),
    /// 미리 보기를 만들어 보여 준다.
    Preview,
    /// 미리 보기에 나온 파일을 휴지통으로 보낸다.
    Execute,
    /// 기록 id
    Restore(Vec<i64>),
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
    Ruled(Applied),
    Planned(Plan),
    Executed(Executed),
    Restored(Restored),
}

struct Notice {
    text: String,
    error: bool,
    since: Instant,
    /// 되돌릴 수 있는 작업
    undo: Option<i64>,
}

pub struct App {
    data_dir: PathBuf,
    pub settings: Settings,
    pub session: Option<Session>,
    previews: Previews,
    pub protection: Protection,
    /// 다른 스레드에서 심볼릭 링크를 풀고 있는 보호 폴더
    resolving: Option<Receiver<Protection>>,
    /// 비슷한 이미지를 찾을 때 들어가지 않을 곳
    pub skip: Protection,
    pub trash: Arc<dyn Trash>,
    history: Option<History>,
    job: Option<Job<Outcome>>,
    dialog: Option<Dialog>,
    notice: Option<Notice>,
}

impl App {
    pub fn new(ctx: &Context, data_dir: PathBuf, trash: Arc<dyn Trash>) -> Self {
        fonts::install(ctx);
        ctx.all_styles_mut(|style| {
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.button_padding = egui::vec2(10.0, 5.0);
            style.spacing.interact_size.y = 26.0;
        });
        let (settings, problem) = Settings::load(&data_dir);
        let mut app = Self {
            protection: Protection::unresolved(&settings.protected),
            resolving: None,
            skip: Protection::new(&[]),
            previews: Previews::new(ctx),
            settings,
            trash,
            history: None,
            data_dir,
            session: None,
            job: None,
            dialog: None,
            notice: problem.map(|text| Notice {
                text,
                error: true,
                since: Instant::now(),
                undo: None,
            }),
        };
        app.resolve_protection(ctx);
        app
    }

    /// 보내기 직전에도 다시 풀지만, 화면의 보호 표시도 맞아야 한다.
    fn resolve_protection(&mut self, ctx: &Context) {
        let (tx, rx) = channel();
        let (protection, ctx) = (self.protection.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(protection.refreshed());
            ctx.request_repaint();
        });
        self.resolving = Some(rx);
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
        if !path.exists() {
            // 디스크가 빠져 있는 것뿐이면 목록에 남겨 둔다.
            if path.parent().is_some_and(Path::is_dir) {
                self.settings.recent.retain(|p| p != path);
            }
            let error = anyhow::anyhow!("결과 파일을 열 수 없음: 없는 파일 {}", path.display());
            self.report(Err(error));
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
        add_folder(&mut self.settings.roots, folder);
    }

    pub fn start_scan(&mut self, ctx: &Context) -> Result<()> {
        self.settings.save(&self.data_dir)?;
        let target = settings::new_scan_path(&self.data_dir);
        if self.settings.mode == Mode::Similar {
            let options = similar::Options {
                roots: self.settings.roots.clone(),
                min_size: format::parse_bytes(&self.settings.picture_min_size)
                    .context("최소 크기를 읽을 수 없음")?,
                hidden: self.settings.hidden,
                level: self.settings.level,
                skip: self.skip.clone(),
            };
            let cache = self.data_dir.join("similar.sqlite");
            self.start(ctx, "비슷한 이미지 찾는 중", move |state| {
                let warnings = similar::run(&options, &cache, &target, state)?;
                Ok(Outcome::Scanned(target, warnings))
            });
            return Ok(());
        }
        let options = scan::Options {
            roots: self.settings.roots.clone(),
            min_size: format::parse_bytes(&self.settings.min_size)
                .context("최소 크기를 읽을 수 없음")?,
            hidden: self.settings.hidden,
        };
        self.start(ctx, "스캔 중", move |state| {
            let fclones = scan::find_fclones()?;
            let warnings = scan::run(&fclones, &options, &target, state)?;
            Ok(Outcome::Scanned(target, warnings))
        });
        Ok(())
    }

    fn open_session(&mut self, ctx: &Context, path: &Path) -> Result<()> {
        self.session = Some(Session::open(path)?);
        // 열려 있던 창은 이전 결과의 것이다. 미리 보기를 새 결과에 실행하면 안 된다.
        self.dialog = None;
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
        // 취소하거나 실패해도 그때까지 한 일은 결과 파일에 남아 있다.
        if result.is_err() {
            let _ = self.with_session(Session::reload);
        }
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
                Outcome::Ruled(applied) => {
                    self.with_session(Session::reload)?;
                    self.notify(format!(
                        "묶음 {}개에서 남길 파일을 골랐습니다. 그대로 둔 묶음 {}개.",
                        format::count(applied.chosen),
                        format::count(applied.skipped)
                    ));
                }
                Outcome::Planned(plan) => {
                    self.dialog = Some(Dialog::Plan {
                        plan,
                        list: ListState::default(),
                    });
                }
                // 무엇을 옮겼는지부터 알린다. 결과 파일을 다시 읽지 못해도 되돌릴 수 있어야 한다.
                Outcome::Executed(done) => {
                    self.executed(done);
                    self.reload_after_moving();
                }
                Outcome::Restored(done) => {
                    let mut text = format!("{}개를 되돌렸습니다.", format::count(done.files));
                    if let Some(first) = done.errors.first() {
                        text += &format!(
                            " {}개는 되돌리지 못했습니다. {first}",
                            format::count(done.failed)
                        );
                    }
                    if done.untouched > 0 {
                        let n = format::count(done.untouched);
                        text += &format!(" {n}개는 옮겨진 적이 없어 원래 자리에 그대로 있습니다.");
                    }
                    if let Some(reason) = &done.unrecorded {
                        text += &format!(" 되돌린 것을 기록하지 못했습니다: {reason}");
                    }
                    self.notify(text);
                    if let Some(notice) = &mut self.notice {
                        notice.error = done.failed > 0 || done.unrecorded.is_some();
                    }
                    self.reload_after_moving();
                    if matches!(self.dialog, Some(Dialog::History(_)))
                        && let Err(error) = self.show_history()
                    {
                        self.add_problem(&format!("기록을 읽지 못했습니다: {error:#}"));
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

    fn reload_after_moving(&mut self) {
        if let Err(error) = self.with_session(Session::reload) {
            self.add_problem(&format!("결과를 다시 읽지 못했습니다: {error:#}"));
        }
    }

    /// 무엇을 옮겼는지 알리는 글을 지우지 않고 뒤에 덧붙인다.
    fn add_problem(&mut self, text: &str) {
        if let Some(notice) = &mut self.notice {
            notice.text += &format!(" {text}");
            notice.error = true;
        }
    }

    fn executed(&mut self, done: Executed) {
        let mut text = format!(
            "{}개({})를 휴지통으로 보냈습니다.",
            format::count(done.files),
            format::bytes(done.bytes)
        );
        if done.cancelled {
            text.insert_str(0, "중간에 멈췄습니다. ");
        }
        if done.skipped > 0 {
            text += &format!(
                " 바뀌었거나 남길 파일을 확인할 수 없어 {}개는 건너뛰었습니다.",
                format::count(done.skipped)
            );
        }
        if done.unseen > 0 {
            text += &format!(
                " 그중 {}개는 폴더를 볼 수 없었습니다. 디스크 연결을 확인하세요.",
                format::count(done.unseen)
            );
        }
        if let Some(first) = done.errors.first() {
            text += &format!(" {}개는 실패했습니다. {first}", format::count(done.failed));
        }
        if let Some(reason) = &done.stopped {
            text += &format!(" 오류로 멈췄습니다: {reason}");
        }
        self.notify(text);
        if let Some(notice) = &mut self.notice {
            notice.undo = done.run.filter(|_| done.files > 0);
            notice.error = done.stopped.is_some() || done.failed > 0 || done.unseen > 0;
        }
    }

    fn history(&mut self) -> Result<&History> {
        if self.history.is_none() {
            self.history = Some(History::open(&self.data_dir)?);
        }
        self.history.as_ref().context("기록을 열 수 없음")
    }

    fn show_history(&mut self) -> Result<()> {
        self.history()?;
        let previous = match &self.dialog {
            Some(Dialog::History(view)) => Some(view),
            _ => None,
        };
        if let Some(history) = &self.history {
            self.dialog = Some(Dialog::History(HistoryView::load(history, previous)?));
        }
        Ok(())
    }

    fn apply_rule(&mut self, ctx: &Context, rule: Rule) -> Result<()> {
        self.dialog = None;
        self.settings.save(&self.data_dir)?;
        let Some(session) = self.session.as_ref().filter(|s| s.settled()) else {
            return Ok(());
        };
        let (path, ids) = (session.db.path().to_owned(), session.ids.clone());
        self.start(ctx, "자동 고르기", move |state| {
            state.set_stage("남길 파일 고르기", Unit::Items);
            let db = db::Db::open(&path)?;
            Ok(Outcome::Ruled(rule.apply(&db, &ids, &state.progress)?))
        });
        Ok(())
    }

    fn preview(&mut self, ctx: &Context) {
        let Some(session) = &self.session else { return };
        if session.totals.decided_groups == 0 {
            return;
        }
        let (path, protection) = (session.db.path().to_owned(), self.protection.clone());
        let trash = self.trash.clone();
        self.start(ctx, "미리 보기", move |state| {
            state.set_stage("고른 묶음 확인", Unit::Items);
            let db = db::Db::open(&path)?;
            Ok(Outcome::Planned(cleanup::plan(
                &db,
                trash.as_ref(),
                &protection,
                &state.progress,
            )?))
        });
    }

    fn execute(&mut self, ctx: &Context) {
        self.dialog = None;
        let Some(session) = &self.session else { return };
        let (path, protection) = (session.db.path().to_owned(), self.protection.clone());
        let (trash, data_dir) = (self.trash.clone(), self.data_dir.clone());
        self.start(ctx, "휴지통으로 보내는 중", move |state| {
            state.set_stage("파일마다 다시 확인하고 보내기", Unit::Items);
            let (db, history) = (db::Db::open(&path)?, History::open(&data_dir)?);
            let done =
                cleanup::execute(&db, &history, trash.as_ref(), &protection, &state.progress)?;
            Ok(Outcome::Executed(done))
        });
    }

    fn restore(&mut self, ctx: &Context, items: Vec<i64>) {
        self.notice = None;
        let (trash, data_dir) = (self.trash.clone(), self.data_dir.clone());
        self.start(ctx, "되돌리는 중", move |state| {
            state.set_stage("원래 자리로 옮기기", Unit::Items);
            let history = History::open(&data_dir)?;
            let done = cleanup::restore(&history, trash.as_ref(), &items, &state.progress)?;
            Ok(Outcome::Restored(done))
        });
    }

    fn notify(&mut self, text: String) {
        self.notice = Some(Notice {
            text,
            error: false,
            since: Instant::now(),
            undo: None,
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
                undo: None,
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
            Action::ShowProtected => {
                self.dialog = Some(Dialog::Protected);
                Ok(())
            }
            Action::ShowRules => {
                self.dialog = Some(Dialog::Rules(Rule::default()));
                Ok(())
            }
            Action::ShowHistory => self.show_history(),
            Action::PickProtected => {
                for folder in rfd::FileDialog::new().pick_folders().unwrap_or_default() {
                    add_folder(&mut self.settings.protected, folder);
                }
                self.protection_changed(ctx)
            }
            Action::ProtectedChanged => self.protection_changed(ctx),
            Action::PickPreferred => {
                for folder in rfd::FileDialog::new().pick_folders().unwrap_or_default() {
                    add_folder(&mut self.settings.preferred, folder);
                }
                self.settings.save(&self.data_dir)
            }
            Action::ApplyRule(rule) => self.apply_rule(ctx, rule),
            Action::Preview => {
                self.preview(ctx);
                Ok(())
            }
            Action::Execute => {
                self.execute(ctx);
                Ok(())
            }
            Action::Restore(items) => {
                self.restore(ctx, items);
                Ok(())
            }
            Action::CloseDialog => {
                self.dialog = None;
                Ok(())
            }
            Action::PickOpen => {
                let dialog = rfd::FileDialog::new()
                    .add_filter("Falclone 결과, fclones JSON", &[EXTENSION, "json"]);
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
            // 보호된 파일도 고를 수 있어야 그 사본을 정리할 수 있다.
            Action::ToggleKeep(n) => self.with_session(|s| s.toggle_keep(n)),
            Action::ClearKeeps => self.with_session(Session::clear_keeps),
            Action::AcceptAndNext => self.with_session(Session::accept_and_next),
            Action::Reveal(path) => paths::decode(&path).and_then(|p| platform::reveal(&p)),
            Action::OpenFile(path) => paths::decode(&path).and_then(|p| platform::open(&p)),
            Action::Error(text) => Err(anyhow::anyhow!(text)),
        };
        self.report(result);
    }

    fn protection_changed(&mut self, ctx: &Context) -> Result<()> {
        self.protection = Protection::unresolved(&self.settings.protected);
        self.resolve_protection(ctx);
        self.settings.save(&self.data_dir)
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
            .add_filter("Falclone 결과", &[EXTENSION]);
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

    /// 누른 순서대로 바로 처리한다. 한 프레임에 여러 키가 들어와도 `2` 다음의 엔터가
    /// 다음 묶음에 적용되는 일이 없다. 아직 화면에 나오지 않은 묶음에서는 고르지 않는다.
    fn shortcuts(&mut self, ctx: &Context) {
        let current = |app: &Self| Some(app.session.as_ref()?.detail.as_ref()?.group.id);
        let seen = current(self);
        loop {
            if self.busy() || self.dialog.is_some() {
                return;
            }
            let typing = ctx.egui_wants_keyboard_input() || ctx.any_popup_open();
            let open = self.session.is_some();
            let action = ctx.input_mut(|input| {
                let mut found = None;
                input.events.retain(|event| {
                    if found.is_some() {
                        return true;
                    }
                    if let Event::Key {
                        key,
                        modifiers,
                        pressed: true,
                        ..
                    } = event
                    {
                        found = shortcut(*key, *modifiers, open, typing);
                    }
                    found.is_none()
                });
                found
            });
            let decides = matches!(
                action,
                Some(
                    Shortcut::Toggle
                        | Shortcut::Action(
                            Action::ToggleKeep(_) | Action::AcceptAndNext | Action::ClearKeeps
                        )
                )
            );
            if decides && current(self) != seen {
                continue;
            }
            match action {
                Some(Shortcut::Action(action)) => self.handle(ctx, action),
                Some(Shortcut::Toggle) => {
                    let detail = self.session.as_ref().and_then(|s| s.detail.as_ref());
                    if let Some(cursor) = detail.map(|d| d.cursor) {
                        self.handle(ctx, Action::ToggleKeep(cursor));
                    }
                }
                Some(Shortcut::File(delta)) => {
                    if let Some(session) = &mut self.session {
                        session.move_focus(delta);
                    }
                }
                Some(Shortcut::Group(delta)) => {
                    let result = self.with_session(|s| s.move_selection(delta));
                    self.report(result);
                }
                Some(Shortcut::Search) => {
                    if let Some(session) = &mut self.session {
                        session.focus_search = true;
                    }
                }
                None => return,
            }
        }
    }

    pub fn draw(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let mut actions = vec![];

        // 키는 방금까지 화면에 보이던 묶음에 대한 것이다. 목록이나 결과가 바뀌기 전에 처리한다.
        self.shortcuts(&ctx);
        if let Some(resolved) = self.resolving.as_ref().and_then(|r| r.try_recv().ok()) {
            self.resolving = None;
            if resolved.same_given(&self.protection) {
                self.protection = resolved;
            }
        }
        if let Some(result) = self.job.as_ref().and_then(Job::poll) {
            self.job = None;
            self.finish(&ctx, result);
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        // 창이 떠 있는 동안에는 그 뒤의 화면을 바꾸지 않는다.
        for file in if self.dialog.is_none() {
            dropped
        } else {
            vec![]
        } {
            if file.path().is_file() {
                actions.push(Action::Open(file.path().to_owned()));
            } else if self.session.is_none() {
                self.add_root(file.path().to_owned());
            }
        }
        self.previews.poll(&ctx);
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
            let shared = Shared {
                settings: &mut self.settings,
                session: self.session.as_ref(),
                history: self.history.as_ref(),
            };
            dialog.show(&ctx, shared, &mut actions);
        }
        self.job_dialog(&ctx);

        for action in actions {
            self.handle(&ctx, action);
        }
    }

    fn notice_bar(&mut self, ui: &mut Ui) {
        let Some(notice) = &self.notice else { return };
        let left = Duration::from_secs(6).saturating_sub(notice.since.elapsed());
        // 되돌리기 단추가 있으면 닫을 때까지 둔다.
        if !notice.error && notice.undo.is_none() {
            if left.is_zero() {
                self.notice = None;
                return;
            }
            ui.ctx().request_repaint_after(left);
        }
        let (mut close, mut undo) = (false, None);
        Panel::bottom("notice").show(ui, |ui| {
            ui.add_space(4.0);
            // 경로가 길면 여러 줄로. 뒤에 어떻게 해야 하는지가 적혀 있다.
            ui.horizontal_wrapped(|ui| {
                close = ui.button("닫기").clicked();
                if let Some(run) = notice.undo
                    && ui.button("되돌리기").clicked()
                {
                    undo = Some(run);
                }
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
        if let Some(run) = undo {
            let items = self.history().and_then(|h| h.item_ids(run));
            match items {
                Ok(items) => self.restore(&ui.ctx().clone(), items),
                Err(error) => self.report(Err(error)),
            }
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

enum Shortcut {
    Action(Action),
    /// 가리킨 파일을 남기거나 취소
    Toggle,
    /// 파일 사이를 이동
    File(isize),
    /// 묶음 사이를 이동
    Group(isize),
    Search,
}

/// `open`: 결과가 열려 있음. `typing`: 글자를 입력하는 중이라 글자 키는 쓰지 않는다.
fn shortcut(key: Key, modifiers: Modifiers, open: bool, typing: bool) -> Option<Shortcut> {
    if modifiers.matches_logically(Modifiers::COMMAND) {
        return match key {
            Key::O => Some(Shortcut::Action(Action::PickOpen)),
            Key::S if open => Some(Shortcut::Action(Action::PickSaveAs)),
            Key::F if open => Some(Shortcut::Search),
            Key::Backspace if open && !typing => Some(Shortcut::Action(Action::Preview)),
            _ => None,
        };
    }
    if typing || !open || !modifiers.matches_logically(Modifiers::NONE) {
        return None;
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
    if let Some(n) = digits.iter().position(|d| *d == key) {
        return Some(Shortcut::Action(Action::ToggleKeep(n)));
    }
    Some(match key {
        Key::Space => Shortcut::Toggle,
        Key::Enter => Shortcut::Action(Action::AcceptAndNext),
        Key::X => Shortcut::Action(Action::ClearKeeps),
        Key::ArrowRight => Shortcut::File(1),
        Key::ArrowLeft => Shortcut::File(-1),
        Key::ArrowDown | Key::J => Shortcut::Group(1),
        Key::ArrowUp | Key::K => Shortcut::Group(-1),
        Key::PageDown => Shortcut::Group(10),
        Key::PageUp => Shortcut::Group(-10),
        Key::Home => Shortcut::Group(isize::MIN + 1),
        Key::End => Shortcut::Group(isize::MAX),
        _ => return None,
    })
}

fn toolbar(ui: &mut Ui, session: &Session, actions: &mut Vec<Action>) {
    let totals = session.totals;
    let similar = session.db.kind() == Kind::Similar;
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        for (label, action) in [
            ("처음으로", Action::CloseSession),
            ("다른 이름으로 저장…", Action::PickSaveAs),
            ("기록…", Action::ShowHistory),
            ("보호 폴더…", Action::ShowProtected),
            ("자동 고르기…", Action::ShowRules),
        ] {
            // 비슷한 이미지는 묶음마다 직접 고른다.
            if similar && matches!(action, Action::ShowRules) {
                continue;
            }
            if ui.button(label).clicked() {
                actions.push(action);
            }
        }
        let send = egui::Button::new(RichText::new("휴지통으로 보내기…").strong());
        let send = ui.add_enabled(totals.decided_groups > 0, send);
        if send
            .on_hover_text("먼저 미리 보기를 보여 줍니다.")
            .clicked()
        {
            actions.push(Action::Preview);
        }
    });
    ui.horizontal(|ui| {
        ui.label(format!(
            "{} 묶음 {}개 · 파일 {}개 · 되찾을 수 있는 용량",
            if similar {
                "비슷한 이미지"
            } else {
                "중복"
            },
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
