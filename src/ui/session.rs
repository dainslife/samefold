//! 열려 있는 스캔 결과 하나의 화면 상태

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use anyhow::{Result, bail};
use eframe::egui::Context;

use super::widgets::ListState;
use crate::db::{Db, FileRow, FileState, Filter, GroupRow, Kind, Photo, RowCache, Totals};
use crate::photo;

/// 지금 비교 중인 묶음
pub struct Detail {
    pub group: GroupRow,
    pub files: Vec<FileRow>,
    /// 비슷한 이미지일 때만. `files`와 같은 순서.
    pub photos: Vec<Photo>,
    /// 비슷한 이미지일 때 남기기를 추천하는 파일
    pub recommended: Option<usize>,
    /// 키보드가 가리키는 파일
    pub cursor: usize,
}

pub struct Session {
    pub db: Db,
    pub totals: Totals,
    pub extensions: Vec<(String, u64)>,
    pub filter: Filter,
    /// 지금 목록을 만든 조건
    applied: Filter,
    pub ids: Arc<Vec<i64>>,
    listing: Option<(Filter, Receiver<Result<Vec<i64>>>)>,
    /// 조건은 같아도 내용이 바뀌어 다시 읽어야 함
    stale: bool,
    pub selected: Option<usize>,
    pub detail: Option<Detail>,
    pub list_state: ListState,
    pub detail_state: ListState,
    pub focus_search: bool,
    /// 비교 화면의 한 줄에 놓인 카드 수
    pub columns: usize,
    /// 스캔할 때 읽지 못한 항목 수
    pub warning_count: usize,
    /// 보내기 직전에 내용을 직접 비교하는 결과인지
    pub compares: bool,
    groups: RowCache<GroupRow>,
}

impl Session {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Db::open(path)?;
        let filter = Filter::default();
        let ids = Arc::new(db.list(&filter)?);
        let mut session = Self {
            totals: db.totals()?,
            extensions: db.extensions(200)?,
            applied: filter.clone(),
            filter,
            ids,
            listing: None,
            stale: false,
            selected: None,
            detail: None,
            list_state: ListState::default(),
            detail_state: ListState::default(),
            focus_search: false,
            columns: 1,
            warning_count: db
                .meta("warning_count")?
                .and_then(|n| n.parse().ok())
                .unwrap_or(0),
            compares: db.needs_comparison()?,
            groups: RowCache::new(512),
            db,
        };
        if !session.ids.is_empty() {
            session.select(0)?;
        }
        Ok(session)
    }

    pub fn warnings(&self) -> Result<(usize, Vec<String>)> {
        let lines = self.db.meta("warnings")?.unwrap_or_default();
        Ok((
            self.warning_count,
            lines.lines().map(str::to_owned).collect(),
        ))
    }

    pub fn listing(&self) -> bool {
        self.listing.is_some()
    }

    /// 목록이 지금 보이는 조건과 맞는지. 아니면 목록 전체에 하는 일을 받지 않는다.
    pub fn settled(&self) -> bool {
        self.listing.is_none() && !self.stale && self.applied == self.filter
    }

    pub fn group_row(&mut self, id: i64) -> Result<&GroupRow> {
        self.groups.get(id, || self.db.group(id))
    }

    pub fn select(&mut self, n: usize) -> Result<()> {
        let Some(id) = self.ids.get(n).copied() else {
            return Ok(());
        };
        self.selected = Some(n);
        self.list_state.reveal(n);
        self.detail_state.reset();
        self.load_detail(id, None)
    }

    pub fn move_selection(&mut self, delta: isize) -> Result<()> {
        if self.ids.is_empty() {
            return Ok(());
        }
        let n = match self.selected {
            Some(n) => n.saturating_add_signed(delta).min(self.ids.len() - 1),
            None => 0,
        };
        if self.selected == Some(n) {
            return Ok(());
        }
        self.select(n)
    }

    fn load_detail(&mut self, id: i64, cursor: Option<usize>) -> Result<()> {
        let files = self.db.files(id)?;
        let photos = self.db.photos(id)?;
        let recommended = photo::recommend(&files, &photos);
        self.detail = Some(Detail {
            group: self.db.group(id)?,
            photos,
            recommended,
            cursor: cursor
                .or(recommended)
                .or_else(|| files.iter().position(|f| f.state == FileState::Present))
                .unwrap_or(0)
                .min(files.len().saturating_sub(1)),
            files,
        });
        Ok(())
    }

    /// 비교 화면에서 파일을 가리킨다.
    pub fn focus(&mut self, n: usize) {
        if let Some(detail) = &mut self.detail {
            detail.cursor = n.min(detail.files.len().saturating_sub(1));
            self.detail_state
                .reveal(detail.cursor / self.columns.max(1));
        }
    }

    pub fn move_focus(&mut self, delta: isize) {
        if let Some(detail) = &self.detail {
            self.focus(detail.cursor.saturating_add_signed(delta));
        }
    }

    pub fn toggle_keep(&mut self, n: usize) -> Result<()> {
        self.focus(n);
        let file = self.detail.as_ref().and_then(|d| d.files.get(n));
        let Some(file) = file.filter(|f| f.state == FileState::Present) else {
            return Ok(());
        };
        self.db.set_keep(file, !file.keep)?;
        self.after_choice()
    }

    pub fn clear_keeps(&mut self) -> Result<()> {
        if let Some(detail) = &self.detail {
            self.db.keep_only(detail.group.id, &[])?;
            self.after_choice()?;
        }
        Ok(())
    }

    /// 아직 고르지 않았으면 가리킨 파일을 남기고, 다음 묶음으로 간다.
    /// 비슷한 이미지는 서로 다른 파일이므로 고르지 않고 넘어가기만 한다.
    pub fn accept_and_next(&mut self) -> Result<()> {
        if self.db.kind() == Kind::Same
            && let Some(detail) = &self.detail
            && detail.group.keeps == 0
        {
            let Some(file) = detail.files.get(detail.cursor) else {
                return Ok(());
            };
            if file.state != FileState::Present {
                if detail.files.iter().all(|f| f.state != FileState::Present) {
                    return self.move_selection(1);
                }
                bail!("이 파일은 없거나 바뀌어서 남길 수 없습니다. 다른 파일을 고르세요.");
            }
            self.db.keep_only(detail.group.id, &[file.id])?;
            self.after_choice()?;
        }
        self.move_selection(1)
    }

    fn after_choice(&mut self) -> Result<()> {
        // `Db::totals`와 같은 기준: 이미 정리해서 하나만 남은 묶음은 세지 않는다.
        let counted = |d: &Detail| d.group.keeps > 0 && d.group.active >= 2;
        let before = self.detail.as_ref().is_some_and(counted);
        self.refresh_detail()?;
        let after = self.detail.as_ref().is_some_and(counted);
        match (before, after) {
            (false, true) => self.totals.decided_groups += 1,
            (true, false) => {
                self.totals.decided_groups = self.totals.decided_groups.saturating_sub(1);
            }
            _ => {}
        }
        Ok(())
    }

    /// 선택이나 파일 상태를 바꾼 뒤: 목록 순서는 그대로 두고 숫자만 새로 읽는다.
    pub fn refresh_detail(&mut self) -> Result<()> {
        if let Some(detail) = &self.detail {
            let (id, cursor) = (detail.group.id, detail.cursor);
            self.groups.remove(id);
            self.load_detail(id, Some(cursor))?;
        }
        Ok(())
    }

    /// 여러 묶음이 바뀐 뒤: 모두 다시 읽는다.
    pub fn reload(&mut self) -> Result<()> {
        self.groups.clear();
        self.totals = self.db.totals()?;
        self.stale = true;
        self.refresh_detail()
    }

    /// 조건이 바뀌었으면 다른 스레드에서 목록을 만들고, 끝났으면 받아 온다.
    pub fn update_list(&mut self, ctx: &Context) -> Result<()> {
        if let Some((filter, receiver)) = &self.listing {
            let Ok(result) = receiver.try_recv() else {
                return Ok(());
            };
            let same_filter = self.applied == *filter;
            self.applied = filter.clone();
            self.listing = None;
            self.replace_ids(result?, same_filter)?;
        }
        if self.stale || self.applied != self.filter {
            self.stale = false;
            let (tx, rx) = channel();
            let (path, filter, ctx) = (self.db.path().to_owned(), self.filter.clone(), ctx.clone());
            self.listing = Some((filter.clone(), rx));
            std::thread::spawn(move || {
                let _ = tx.send(Db::open(&path).and_then(|db| db.list(&filter)));
                ctx.request_repaint();
            });
        }
        Ok(())
    }

    /// 보고 있던 묶음이 새 목록에도 있으면 그대로 둔다.
    fn replace_ids(&mut self, ids: Vec<i64>, same_filter: bool) -> Result<()> {
        self.ids = Arc::new(ids);
        self.groups.clear();
        let current = self.detail.as_ref().map(|d| d.group.id);
        let found = current.and_then(|id| self.ids.iter().position(|x| *x == id));
        match found {
            Some(n) => {
                self.selected = Some(n);
                self.list_state.reveal(n);
                Ok(())
            }
            None if self.ids.is_empty() => {
                self.selected = None;
                self.detail = None;
                Ok(())
            }
            None => {
                self.list_state.reset();
                // 처리한 묶음이 목록에서 빠졌다면 그 자리의 다음 묶음으로 간다.
                let next = self.selected.filter(|_| same_filter).unwrap_or(0);
                self.select(next.min(self.ids.len() - 1))
            }
        }
    }
}
