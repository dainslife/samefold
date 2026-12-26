//! 미리 보기(계획) → 휴지통 → 되돌리기

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use anyhow::{Result, bail};

use crate::db::{Db, FileRow, FileState, Progress};
use crate::history::{History, Item, ItemState};
use crate::paths;
use crate::safety::{self, Checked, Protection, Skip};
use crate::trash::{self, Trash};

const MAX_ERRORS: usize = 100;
/// 휴지통을 쓸 수 있는지 기억해 둘 폴더 수
const MAX_FOLDERS: usize = 10_000;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// 보낼 파일
    pub files: u64,
    pub bytes: u64,
    /// 건너뛸 파일. 이유별 개수.
    pub skipped: Vec<(Skip, u64)>,
}

impl Plan {
    fn skip(&mut self, reason: Skip) {
        match self.skipped.iter_mut().find(|(r, _)| *r == reason) {
            Some((_, n)) => *n += 1,
            None => self.skipped.push((reason, 1)),
        }
    }

    pub fn rows(&self) -> u64 {
        self.files + self.skipped.iter().map(|(_, n)| n).sum::<u64>()
    }
}

/// 아무것도 옮기지 않고 무엇을 보낼지 정한다. 실제로 보낼 때와 같은 검사를 한다.
pub fn plan(
    db: &Db,
    trash: &dyn Trash,
    protection: &Protection,
    progress: &Progress,
) -> Result<Plan> {
    let protection = &protection.refreshed();
    let groups = db.decided_groups()?;
    progress.total.store(groups.len() as u64, Ordering::Relaxed);
    let mut plan = Plan::default();
    // 같은 디스크라도 연결된 자리에 따라 다르므로 폴더마다 확인한다.
    let mut usable: HashMap<PathBuf, bool> = HashMap::new();
    db.in_transaction(|| {
        db.clear_plan()?;
        let mut seq = 0;
        for id in groups {
            progress.check()?;
            let files = db.files(id)?;
            let mut counted = HashSet::new();
            for file in files
                .iter()
                .filter(|f| !f.keep && f.state == FileState::Present)
            {
                let checked = safety::check(file, &files, protection).and_then(|checked| {
                    let folder = checked.path.parent().unwrap_or(Path::new("/"));
                    if usable.len() >= MAX_FOLDERS {
                        usable.clear();
                    }
                    let ready = usable
                        .entry(folder.to_owned())
                        .or_insert_with(|| trash.ready(&checked.path).is_ok());
                    ready.then_some(checked).ok_or(Skip::NoTrash)
                });
                let reason = match checked {
                    Ok(checked) => {
                        plan.files += 1;
                        // 하드 링크는 여러 개라도 한 파일의 용량이다.
                        if counted.insert(checked.identity()) {
                            plan.bytes += file.size;
                        }
                        0
                    }
                    Err(skip) => {
                        plan.skip(skip);
                        skip as i64
                    }
                };
                seq += 1;
                db.add_plan(seq, file, reason)?;
            }
            progress.done.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    })?;
    Ok(plan)
}

#[derive(Clone, Debug, Default)]
pub struct Executed {
    pub run: Option<i64>,
    pub files: u64,
    pub bytes: u64,
    pub skipped: u64,
    /// 건너뛴 것 가운데, 폴더에 닿을 수 없었던 파일
    pub unseen: u64,
    pub failed: u64,
    /// 처음 몇 개의 실패 이유
    pub errors: Vec<String>,
    pub cancelled: bool,
    /// 기록이나 결과 파일을 쓸 수 없어 도중에 멈춘 이유
    pub stopped: Option<String>,
}

/// 계획에 있는 파일만, 하나씩 다시 확인하고, 기록한 다음 휴지통으로 보낸다.
pub fn execute(
    db: &Db,
    history: &History,
    trash: &dyn Trash,
    protection: &Protection,
    progress: &Progress,
) -> Result<Executed> {
    let protection = &protection.refreshed();
    let compare = db.needs_comparison()?;
    let planned = db.planned()?;
    progress
        .total
        .store(planned.len() as u64, Ordering::Relaxed);
    let started = chrono::Utc::now();
    let started_ns = started.timestamp_nanos_opt().unwrap_or(0);
    let scan = paths::encode(db.path());
    let mut out = Executed::default();
    let mut unknown: Vec<(i64, PathBuf)> = vec![];
    let mut unwritten: Option<(i64, Option<String>)> = None;

    let result = (|| {
        let mut group = (0, vec![]);
        let mut counted = HashSet::new();
        for (file_id, group_id) in planned {
            if progress.cancel.load(Ordering::Relaxed) {
                out.cancelled = true;
                break;
            }
            if group.0 != group_id {
                group = (group_id, db.files(group_id)?);
                counted.clear();
            }
            let Some(index) = group.1.iter().position(|f| f.id == file_id && !f.keep) else {
                out.skipped += 1;
                continue;
            };
            let file = group.1[index].clone();
            let checked = confirm(&file, &group.1, protection, |c| {
                !compare || c.same_content(&progress.cancel)
            });
            // 확인하는 데 오래 걸렸을 수 있다. 그사이 취소했으면 옮기지 않는다.
            if progress.cancel.load(Ordering::Relaxed) {
                out.cancelled = true;
                break;
            }
            let checked = match checked {
                Ok(checked) => checked,
                Err(skip) => {
                    out.skipped += 1;
                    let state = match skip {
                        // 디스크가 빠졌던 것이면 없어졌다고 적지 않는다. 적으면 다시 연결해도 목록에 안 나온다.
                        Skip::Missing => match paths::decode(&file.path).map(|p| look(&p)) {
                            Ok(Look::Gone) => Some(FileState::Missing),
                            Ok(Look::Unknown) => {
                                out.unseen += 1;
                                None
                            }
                            _ => None,
                        },
                        Skip::Changed => Some(FileState::Changed),
                        _ => None,
                    };
                    if let Some(state) = state {
                        db.set_state(file.id, group_id, state)?;
                        group.1[index].state = state;
                    }
                    progress.done.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            };
            let run = match out.run {
                Some(run) => run,
                None => *out.run.insert(history.begin_run(started_ns, &scan)?),
            };
            // 기록하지 못하면 옮기지 않는다.
            let item = history.begin_item(run, &file.path, file.size, file.mtime.unwrap_or(0))?;
            let moved = trash.trash(&checked.path);
            let place_now = look(&checked.path);
            match moved {
                Err(error) if place_now != Look::Gone => {
                    let error = format!("{error:#}");
                    // 옮겨졌는지 알 수 없으면 나중에 되돌려 볼 수 있게 "보내는 중"으로 둔다.
                    let state = match place_now {
                        Look::Unknown => ItemState::Pending,
                        _ => ItemState::Failed,
                    };
                    history.finish_item(item, state, None, Some(&error))?;
                    out.failed += 1;
                    if out.errors.len() < MAX_ERRORS {
                        out.errors
                            .push(format!("{}: {error}", paths::display(&file.path)));
                    }
                    if place_now == Look::Unknown {
                        bail!("파일이 있던 폴더를 볼 수 없습니다. 디스크 연결을 확인하세요.");
                    }
                }
                moved => {
                    let place = moved.ok().flatten();
                    if !checked.keeper_remains() {
                        let (state, error) =
                            put_back(trash, &checked.path, place.as_deref(), started.timestamp());
                        let place = place.map(|p| paths::encode(&p));
                        history.finish_item(item, state, place.as_deref(), Some(&error))?;
                        if state == ItemState::Trashed {
                            db.set_state(file.id, group_id, FileState::Trashed)?;
                        }
                        out.failed += 1;
                        out.errors
                            .insert(0, format!("{}: {error}", paths::display(&file.path)));
                        // 이 폴더 구성에서는 다른 파일도 같은 일이 생긴다. 더 보내지 않는다.
                        out.cancelled = true;
                        break;
                    }
                    // 이미 옮겼으므로, 아래의 기록이 실패해도 보낸 것으로 센다.
                    group.1[index].state = FileState::Trashed;
                    out.files += 1;
                    if counted.insert(checked.identity()) {
                        out.bytes += file.size;
                    }
                    if place.is_none() {
                        unknown.push((item, checked.path));
                    }
                    let place = place.map(|p| paths::encode(&p));
                    let written =
                        history.finish_item(item, ItemState::Trashed, place.as_deref(), None);
                    if written.is_err() {
                        unwritten = Some((item, place));
                    }
                    written?;
                    db.set_state(file.id, group_id, FileState::Trashed)?;
                }
            }
            progress.done.fetch_add(1, Ordering::Relaxed);
        }
        anyhow::Ok(())
    })();

    // 도중에 오류가 나도 이미 옮긴 파일의 휴지통 위치는 찾아 적는다.
    let result = match unwritten {
        // 위치를 모르면 되돌릴 수 없으므로 한 번 더 적어 보고, 안 되면 화면에라도 남긴다.
        Some((item, place)) => result.map_err(|error| {
            let state = ItemState::Trashed;
            match history.finish_item(item, state, place.as_deref(), None) {
                Ok(()) => error,
                Err(_) => {
                    let place = place.as_deref().map_or("알 수 없음".into(), paths::display);
                    error.context(format!("마지막 파일의 휴지통 위치: {place}"))
                }
            }
        }),
        None => result,
    };
    let located = record_locations(history, trash, &unknown, started.timestamp());
    if let Err(error) = result.and(located) {
        // 이미 옮긴 파일이 있을 수 있으므로 무엇을 했는지도 함께 알린다.
        if out.run.is_none() {
            return Err(error);
        }
        out.stopped = Some(format!("{error:#}"));
    }
    Ok(out)
}

/// 보내도 되는지 확인한다. 내용 비교는 오래 걸리므로 비교한 뒤에 다시 확인하고,
/// 그사이 남길 파일이 다른 것으로 바뀌었으면 그것과도 비교한다.
fn confirm(
    file: &FileRow,
    group: &[FileRow],
    protection: &Protection,
    mut same: impl FnMut(&Checked) -> bool,
) -> Result<Checked, Skip> {
    let mut checked = safety::check(file, group, protection)?;
    for _ in group {
        if !same(&checked) {
            return Err(Skip::Different);
        }
        let again = safety::check(file, group, protection)?;
        if again.keeper_id() == checked.keeper_id() {
            return Ok(again);
        }
        checked = again;
    }
    Err(Skip::NoKeeper)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    There,
    Gone,
    /// 디스크가 빠지는 등으로 볼 수 없음
    Unknown,
}

/// 파일이 그 자리에 있는지. 없어진 것과 볼 수 없는 것을 구분한다.
fn look(path: &Path) -> Look {
    match path.symlink_metadata() {
        Ok(_) => Look::There,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && path.parent().is_some_and(Path::is_dir) =>
        {
            Look::Gone
        }
        Err(_) => Look::Unknown,
    }
}

/// 옮겼더니 남길 파일까지 사라졌다. 곧바로 원래 자리로 되돌린다.
fn put_back(
    trash: &dyn Trash,
    original: &Path,
    place: Option<&Path>,
    since: i64,
) -> (ItemState, String) {
    let place = place.map(Path::to_owned).or_else(|| {
        let found = trash.locate(&[original.to_owned()], since).ok()?;
        found.into_iter().next().flatten()
    });
    let back = place
        .ok_or_else(|| anyhow::anyhow!("휴지통에서의 위치를 알 수 없음"))
        .and_then(|place| trash::restore(&place, original));
    let reason =
        "남길 파일도 함께 사라져 작업을 멈췄습니다. 같은 폴더가 두 번 연결되어 있을 수 있습니다.";
    match back {
        Ok(()) => (
            ItemState::Restored,
            format!("{reason} 파일은 원래 자리로 되돌렸습니다."),
        ),
        Err(error) => (
            ItemState::Trashed,
            format!("{reason} 휴지통에서 직접 되돌리세요: {error:#}"),
        ),
    }
}

fn record_locations(
    history: &History,
    trash: &dyn Trash,
    unknown: &[(i64, PathBuf)],
    since: i64,
) -> Result<()> {
    if unknown.is_empty() {
        return Ok(());
    }
    let originals: Vec<_> = unknown.iter().map(|(_, p)| p.clone()).collect();
    let places = trash.locate(&originals, since)?;
    let found: Vec<_> = unknown
        .iter()
        .zip(places)
        .filter_map(|((id, _), place)| Some((*id, paths::encode(&place?))))
        .collect();
    history.set_trash_paths(&found)
}

#[derive(Clone, Debug, Default)]
pub struct Restored {
    pub files: u64,
    pub failed: u64,
    pub errors: Vec<String>,
    /// 보내기가 중단되어 옮겨진 적이 없는 파일
    pub untouched: u64,
    /// 파일은 되돌렸지만 기록이나 결과 파일에 적지 못한 이유
    pub unrecorded: Option<String>,
}

/// 기록에 있는 파일을 원래 자리로 되돌린다. 원래 자리에 무엇이 있으면 건드리지 않는다.
pub fn restore(
    history: &History,
    trash: &dyn Trash,
    items: &[i64],
    progress: &Progress,
) -> Result<Restored> {
    progress.total.store(items.len() as u64, Ordering::Relaxed);
    let mut out = Restored::default();
    let Some(first) = items.first() else {
        return Ok(out);
    };
    // 결과 파일이 없어졌어도 되돌리기는 된다.
    let (_, scan) = history.run_of(*first)?;
    let db = paths::decode(&scan).and_then(|p| Db::open(&p)).ok();
    for id in items {
        if progress.cancel.load(Ordering::Relaxed) {
            break;
        }
        let item = history.item(*id)?;
        if matches!(item.state, ItemState::Trashed | ItemState::Pending) {
            if never_moved(&item) {
                let state = ItemState::Failed;
                let _ = history.finish_item(item.id, state, None, item.error.as_deref());
                out.untouched += 1;
                progress.done.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            match restore_one(history, trash, &item) {
                Ok(()) => {
                    out.files += 1;
                    // 이미 되돌렸다. 적지 못해도 나머지 파일은 계속 되돌린다.
                    let noted = history
                        .finish_item(item.id, ItemState::Restored, None, None)
                        .and(match &db {
                            Some(db) => db.mark_restored(&item.original, item.size, item.mtime),
                            None => Ok(true),
                        });
                    if let Err(error) = noted {
                        out.unrecorded.get_or_insert(format!("{error:#}"));
                    }
                }
                Err(error) => {
                    let state = match error.is::<NotSent>() {
                        true => ItemState::Failed,
                        false => item.state,
                    };
                    let error = format!("{error:#}");
                    let _ = history.finish_item(item.id, state, None, Some(&error));
                    out.failed += 1;
                    if out.errors.len() < MAX_ERRORS {
                        out.errors
                            .push(format!("{}: {error}", paths::display(&item.original)));
                    }
                }
            }
        }
        progress.done.fetch_add(1, Ordering::Relaxed);
    }
    Ok(out)
}

/// 보내다 중단됐고, 휴지통에서는 찾지 못했는데 원래 자리에 기록과 다른 파일이 있음
#[derive(Debug)]
struct NotSent;

impl std::fmt::Display for NotSent {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("보내지 않은 원본으로 보임. 그 뒤에 고친 파일일 수 있으니 지우지 마세요")
    }
}

impl std::error::Error for NotSent {}

/// 보내다 중단됐는데 기록과 같은 파일이 원래 자리에 있으면 옮겨진 적이 없는 것이다.
fn never_moved(item: &Item) -> bool {
    let meta = paths::decode(&item.original).map(|p| p.symlink_metadata());
    item.state == ItemState::Pending
        && matches!(meta, Ok(Ok(m)) if m.len() == item.size && crate::db::mtime_ns(&m) == item.mtime)
}

fn restore_one(history: &History, trash: &dyn Trash, item: &Item) -> Result<()> {
    let original = paths::decode(&item.original)?;
    let place = match &item.trash_path {
        Some(path) => Some(paths::decode(path)?),
        None => {
            let since = history.run_of(item.id)?.0 / 1_000_000_000;
            trash
                .locate(std::slice::from_ref(&original), since)?
                .pop()
                .flatten()
        }
    };
    let Some(place) = place else {
        if item.state == ItemState::Pending && original.symlink_metadata().is_ok() {
            if trash.can_locate() {
                return Err(NotSent.into());
            }
            bail!(
                "원래 자리에 파일이 있음. 보내지 않은 원본일 수 있으니 지우지 말고 휴지통을 확인하세요"
            );
        }
        bail!("휴지통에서의 위치를 알 수 없음. 파일 관리자에서 되돌리세요.");
    };
    // 휴지통을 비운 뒤 같은 이름의 다른 파일이 들어왔을 수 있다.
    if let Ok(meta) = place.symlink_metadata()
        && (meta.len() != item.size || crate::db::mtime_ns(&meta) != item.mtime)
    {
        bail!("휴지통에 있는 파일이 기록과 다름");
    }
    trash::restore(&place, &original)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i64, path: &Path, keep: bool) -> FileRow {
        let meta = path.metadata().unwrap();
        FileRow {
            id,
            group_id: 1,
            path: paths::encode(path),
            size: meta.len(),
            mtime: Some(crate::db::mtime_ns(&meta)),
            state: FileState::Present,
            keep,
        }
    }

    #[test]
    fn compares_again_when_the_kept_file_changes_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        for (name, text) in [("1", "같음"), ("2", "다름"), ("3", "같음")] {
            std::fs::write(path(name), text).unwrap();
        }
        let group = [
            row(1, &path("1"), true),
            row(2, &path("2"), true),
            row(3, &path("3"), false),
        ];
        let open = Protection::only(&[]);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut compared = 0;
        let result = confirm(&group[2], &group, &open, |c| {
            let same = c.same_content(&cancel);
            compared += 1;
            let _ = std::fs::remove_file(path("1"));
            same
        });
        assert_eq!(result.unwrap_err(), Skip::Different);
        assert_eq!(compared, 2);
    }

    #[test]
    fn an_unreachable_disk_is_not_a_moved_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(look(dir.path()), Look::There);
        assert_eq!(look(&dir.path().join("없음")), Look::Gone);
        assert_eq!(look(&dir.path().join("빠진 디스크/a")), Look::Unknown);
    }
}
