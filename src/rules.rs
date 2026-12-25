//! 남길 파일을 자동으로 고르는 규칙

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use anyhow::{Result, bail};

use crate::db::{Db, FileRow, FileState, Kind, Progress};
use crate::paths;

const GROUPS_PER_TRANSACTION: usize = 2000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Age {
    #[default]
    Oldest,
    Newest,
}

#[derive(Clone, Debug, Default)]
pub struct Rule {
    /// 앞에 있을수록 먼저. 비어 있으면 쓰지 않는다.
    pub preferred: Vec<PathBuf>,
    /// 우선 폴더에 없는 묶음은 고르지 않고 둔다.
    pub only_preferred: bool,
    /// 같은 조건이면 수정일로 고른다.
    pub age: Age,
    /// 이미 고른 묶음도 다시 고른다.
    pub overwrite: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub chosen: u64,
    pub skipped: u64,
}

impl Rule {
    /// 남길 파일. `preferred`는 우선 폴더마다 [`paths::spellings`]. 비교할 파일이 둘 미만이거나 규칙에 맞는 것이 없으면 `None`.
    pub fn choose<'a>(
        &self,
        files: &'a [FileRow],
        preferred: &[Vec<String>],
    ) -> Option<&'a FileRow> {
        let present = || files.iter().filter(|f| f.state == FileState::Present);
        if present().count() < 2 {
            return None;
        }
        let rank = |f: &FileRow| {
            preferred
                .iter()
                .position(|folder| folder.iter().any(|p| paths::is_under(&f.path, p)))
                .unwrap_or(preferred.len())
        };
        let best = present().min_by(|a, b| {
            let age = match self.age {
                Age::Oldest => a.mtime.cmp(&b.mtime),
                Age::Newest => b.mtime.cmp(&a.mtime),
            };
            // 수정일까지 같으면 짧은 경로, 그다음 이름 순서. 항상 같은 결과가 나온다.
            rank(a)
                .cmp(&rank(b))
                .then(age)
                .then(a.path.len().cmp(&b.path.len()))
                .then(a.path.cmp(&b.path))
        })?;
        let matched = rank(best) < preferred.len();
        (matched || !self.only_preferred).then_some(best)
    }

    /// 묶음마다 하나씩 고른다. 취소하면 이미 고른 묶음은 그대로 남는다.
    pub fn apply(&self, db: &Db, groups: &[i64], progress: &Progress) -> Result<Applied> {
        if db.kind() == Kind::Similar {
            bail!("비슷한 이미지는 자동으로 고르지 않습니다. 묶음마다 직접 확인하세요.");
        }
        let preferred: Vec<_> = self.preferred.iter().map(|p| paths::spellings(p)).collect();
        progress.total.store(groups.len() as u64, Ordering::Relaxed);
        let mut applied = Applied::default();
        for chunk in groups.chunks(GROUPS_PER_TRANSACTION) {
            progress.check()?;
            db.in_transaction(|| {
                for id in chunk {
                    let files = db.files(*id)?;
                    let decided = files
                        .iter()
                        .any(|f| f.keep && f.state == FileState::Present);
                    match self.choose(&files, &preferred) {
                        Some(file) if self.overwrite || !decided => {
                            db.keep_only_inner(*id, &[file.id])?;
                            applied.chosen += 1;
                        }
                        _ => applied.skipped += 1,
                    }
                }
                Ok(())
            })?;
            progress
                .done
                .fetch_add(chunk.len() as u64, Ordering::Relaxed);
        }
        Ok(applied)
    }
}
