//! 스캔 결과 하나 = SQLite 파일 하나(`.falclone`).

use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata};
use std::io::{BufReader, Seek};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params, params_from_iter};
use unicode_normalization::UnicodeNormalization;

use crate::paths;
use crate::report::{self, CountingReader, Event};

pub const EXTENSION: &str = "falclone";
const APPLICATION_ID: i64 = 0x464c_434e; // "FLCN"
/// 완전히 같은 파일의 결과
const SCHEMA_SAME: i64 = 1;
/// 비슷한 이미지의 결과. `photo` 표가 더 있다.
const SCHEMA_SIMILAR: i64 = 2;
/// 이만큼 모일 때마다 파일 정보를 읽고 저장한다. 메모리 사용량의 상한이 된다.
const BATCH_FILES: usize = 4096;
/// 수정일을 1~2초 단위로만 적는 디스크(HFS+, exFAT)가 있어 이만큼 넉넉하게 본다.
pub(crate) const COARSE_MTIME_NS: i64 = 2_000_000_000;
/// 이 앱이 직접 스캔해 내용이 같은 것을 확인했다는 표시
const VERIFIED: &str = "verified";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// 묶음 안의 파일은 내용이 같다.
    Same,
    /// 비슷해 보이는 이미지. 내용은 서로 다르다.
    Similar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum FileState {
    /// 그대로 있음
    Present = 0,
    /// 없거나 읽을 수 없음
    Missing = 1,
    /// 스캔 뒤(또는 도중) 크기나 수정일이 달라짐
    Changed = 2,
    /// Falclone이 휴지통으로 보냄
    Trashed = 3,
}

impl FileState {
    fn from_i64(v: i64) -> Self {
        match v {
            0 => Self::Present,
            2 => Self::Changed,
            3 => Self::Trashed,
            _ => Self::Missing,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GroupRow {
    pub id: i64,
    pub file_len: u64,
    pub hash: String,
    /// 되찾을 수 있는 용량
    pub waste: u64,
    /// 그대로 있는 파일 수
    pub active: u32,
    /// 그중 남기기로 고른 수
    pub keeps: u32,
    /// 대표 경로(첫 파일)
    pub path: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileRow {
    pub id: i64,
    pub group_id: i64,
    /// stfu8로 이스케이프된 경로
    pub path: String,
    pub size: u64,
    /// 스캔 때의 수정 시각(유닉스 나노초)
    pub mtime: Option<i64>,
    pub state: FileState,
    pub keep: bool,
}

/// 비슷한 이미지에서 어느 쪽이 나은지 가리는 정보
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Photo {
    /// 알 수 없으면 0
    pub width: u32,
    pub height: u32,
    /// 비손실 형식(PNG, TIFF, RAW 등)
    pub lossless: bool,
    /// 촬영 시각·카메라·위치 가운데 남아 있는 것. [`crate::photo`]의 비트값
    pub details: u8,
    /// 묶음의 기준 사진과 다른 비트 수
    pub distance: u32,
}

impl Photo {
    pub fn pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

pub(crate) struct NewPhoto {
    pub path: String,
    pub size: u64,
    pub mtime: Option<i64>,
    pub state: FileState,
    pub identity: (u64, u64),
    pub photo: Photo,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Decision {
    #[default]
    All,
    Undecided,
    Decided,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Waste,
    FileSize,
    Count,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    /// 비어 있으면 모두
    pub extensions: Vec<String>,
    /// 이 폴더 안의 파일이 있는 묶음만 (이스케이프된 경로)
    pub folder: String,
    /// 경로에 들어 있는 글자
    pub text: String,
    pub decision: Decision,
    /// 비교할 파일이 둘 이상 남은 묶음만
    pub only_actionable: bool,
    pub sort: Sort,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            extensions: vec![],
            folder: String::new(),
            text: String::new(),
            decision: Decision::All,
            only_actionable: true,
            sort: Sort::Waste,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Totals {
    pub groups: u64,
    pub files: u64,
    pub waste: u64,
    pub decided_groups: u64,
    pub skipped_files: u64,
}

/// 오래 걸리는 작업의 진행과 취소. 여러 스레드가 함께 본다.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
}

impl Progress {
    pub fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            bail!(Cancelled);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("취소됨")
    }
}
impl std::error::Error for Cancelled {}

pub fn mtime_ns(meta: &Metadata) -> i64 {
    meta.mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(meta.mtime_nsec())
}

pub struct Db {
    conn: Connection,
    path: PathBuf,
    kind: Kind,
}

impl Db {
    pub fn create(path: &Path, kind: Kind) -> Result<Self> {
        if path.exists() {
            bail!("이미 있는 파일: {}", path.display());
        }
        let conn = Connection::open(path)
            .with_context(|| format!("결과 파일을 만들 수 없음: {}", path.display()))?;
        let version = match kind {
            Kind::Same => SCHEMA_SAME,
            Kind::Similar => SCHEMA_SIMILAR,
        };
        conn.execute_batch(&format!(
            "PRAGMA application_id = {APPLICATION_ID};
             PRAGMA user_version = {version};
             CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
             CREATE TABLE grp(
                 id INTEGER PRIMARY KEY, file_len INTEGER NOT NULL, hash TEXT NOT NULL,
                 waste INTEGER NOT NULL, active INTEGER NOT NULL, keeps INTEGER NOT NULL);
             CREATE TABLE file(
                 id INTEGER PRIMARY KEY, group_id INTEGER NOT NULL, path TEXT NOT NULL,
                 ext TEXT NOT NULL, size INTEGER NOT NULL, mtime INTEGER,
                 state INTEGER NOT NULL, keep INTEGER NOT NULL DEFAULT 0,
                 -- 묶음 안에서 같은 값이면 하드 링크로 이어진 한 파일
                 twin INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE plan(
                 seq INTEGER PRIMARY KEY, file_id INTEGER NOT NULL, group_id INTEGER NOT NULL,
                 reason INTEGER NOT NULL);"
        ))?;
        if kind == Kind::Similar {
            conn.execute_batch(
                "CREATE TABLE photo(
                     file_id INTEGER PRIMARY KEY, width INTEGER NOT NULL, height INTEGER NOT NULL,
                     lossless INTEGER NOT NULL, details INTEGER NOT NULL,
                     distance INTEGER NOT NULL);",
            )?;
        }
        Self::configure(conn, path, kind)
    }

    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("결과 파일을 열 수 없음: {}", path.display()))?;
        let pragma = |name| conn.pragma_query_value(None, name, |r| r.get::<_, i64>(0));
        let id = pragma("application_id")
            .with_context(|| format!("결과 파일이 아님: {}", path.display()))?;
        if id != APPLICATION_ID {
            bail!("Falclone 결과 파일이 아님: {}", path.display());
        }
        let version = pragma("user_version")?;
        let kind = match version {
            SCHEMA_SAME => Kind::Same,
            SCHEMA_SIMILAR => Kind::Similar,
            _ => bail!("지원하지 않는 결과 파일 버전: {version}"),
        };
        let db = Self::configure(conn, path, kind)?;
        if db.meta("complete")?.is_none() {
            bail!("끝까지 만들어지지 않은 결과 파일: {}", path.display());
        }
        if !db.conn.column_exists(None, "file", "twin")? {
            // 하드 링크를 구분하지 않던 결과 파일
            db.conn.execute_batch(
                "BEGIN; ALTER TABLE file ADD COLUMN twin INTEGER NOT NULL DEFAULT 0;
                 UPDATE file SET twin = id; COMMIT;",
            )?;
        }
        Ok(db)
    }

    fn configure(conn: Connection, path: &Path, kind: Kind) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "cache_size", -32_000)?; // 32MB
        conn.set_prepared_statement_cache_capacity(64);
        Ok(Self {
            conn,
            path: path.to_owned(),
            kind,
        })
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES(?, ?)",
            [key, value],
        )?;
        Ok(())
    }

    /// 보내기 직전에 내용을 직접 비교해야 하는지. 다른 곳에서 만든 보고서는 `--transform`처럼
    /// 내용이 다른 파일을 묶는 옵션이나 약한 해시를 썼을 수 있다.
    pub fn needs_comparison(&self) -> Result<bool> {
        Ok(self.kind == Kind::Same && self.meta(VERIFIED)?.is_none())
    }

    /// 다른 파일로 저장한다. 먼저 옆에 임시 파일로 만든 뒤 바꿔 끼운다.
    pub fn save_as(&self, target: &Path) -> Result<()> {
        let same = target.canonicalize().ok() == self.path.canonicalize().ok() && target.exists();
        if same {
            return Ok(());
        }
        // 제대로 닫히지 않은 결과에는 기록 파일이 남는다. 새 파일에 그 기록이 섞이면 망가진다.
        for suffix in ["-wal", "-journal"] {
            let mut log = target.as_os_str().to_owned();
            log.push(suffix);
            if Path::new(&log).exists() {
                bail!("열려 있거나 제대로 닫히지 않은 결과 파일입니다. 다른 이름으로 저장하세요.");
            }
        }
        let dir = target.parent().filter(|p| !p.as_os_str().is_empty());
        let name = target.file_name().context("파일 이름이 없음")?;
        let mut temp_name = std::ffi::OsString::from(".");
        temp_name.push(name);
        temp_name.push(format!(".{}.tmp", std::process::id()));
        let temp = dir.unwrap_or(Path::new(".")).join(temp_name);
        let encoded = temp
            .to_str()
            .context("저장할 경로를 UTF-8로 나타낼 수 없음")?;
        let result = self
            .conn
            .execute("VACUUM INTO ?", [encoded])
            .context("저장 실패")
            .and_then(|_| std::fs::rename(&temp, target).context("저장 실패"));
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    }

    // ---- 조회 ----

    /// 조건에 맞는 묶음 id를 정렬 순서대로. 100만 개라도 8MB다.
    pub fn list(&self, filter: &Filter) -> Result<Vec<i64>> {
        let mut sql = String::from("SELECT g.id FROM grp g WHERE 1");
        let mut args: Vec<Value> = vec![];
        if filter.only_actionable {
            sql += " AND g.active >= 2";
        }
        match filter.decision {
            Decision::All => {}
            Decision::Undecided => sql += " AND g.keeps = 0",
            Decision::Decided => sql += " AND g.keeps > 0",
        }
        let mut file = String::new();
        if !filter.extensions.is_empty() {
            let marks = vec!["?"; filter.extensions.len()].join(",");
            file += &format!(" AND f.ext IN ({marks})");
            args.extend(filter.extensions.iter().cloned().map(Value::from));
        }
        let folder = filter.folder.trim_end_matches('/');
        if !folder.is_empty() {
            // '/' 다음 글자가 '0'이므로 [folder/, folder0) 구간이 폴더 안 전체다.
            let forms = match paths::decode(folder) {
                Ok(path) => paths::spellings(&path),
                Err(_) => vec![folder.to_owned()],
            };
            let ranges = vec!["(f.path >= ? AND f.path < ?)"; forms.len()].join(" OR ");
            file += &format!(" AND ({ranges})");
            for form in forms {
                args.push(format!("{form}/").into());
                args.push(format!("{form}0").into());
            }
        }
        let text = filter.text.trim();
        if !text.is_empty() {
            file += " AND (f.path LIKE ? ESCAPE '!' OR f.path LIKE ? ESCAPE '!')";
            // macOS 파일 이름은 한글이 풀려(NFD) 있을 수 있으므로 두 형태를 모두 찾는다.
            args.push(like(&text.nfc().collect::<String>()).into());
            args.push(like(&text.nfd().collect::<String>()).into());
        }
        if !file.is_empty() {
            sql += &format!(
                " AND EXISTS(SELECT 1 FROM file f WHERE f.group_id = g.id AND f.state != 3{file})"
            );
        }
        sql += match filter.sort {
            Sort::Waste => " ORDER BY g.waste DESC, g.id",
            Sort::FileSize => " ORDER BY g.file_len DESC, g.id",
            Sort::Count => " ORDER BY g.active DESC, g.waste DESC, g.id",
        };
        let mut stmt = self.conn.prepare(&sql)?;
        let ids = stmt.query_map(params_from_iter(args), |r| r.get(0))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    pub fn group(&self, id: i64) -> Result<GroupRow> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, file_len, hash, waste, active, keeps,
                 (SELECT path FROM file WHERE group_id = grp.id ORDER BY state = 3, id LIMIT 1)
             FROM grp WHERE id = ?",
        )?;
        Ok(stmt.query_row([id], |r| {
            Ok(GroupRow {
                id: r.get(0)?,
                file_len: r.get::<_, i64>(1)? as u64,
                hash: r.get(2)?,
                waste: r.get::<_, i64>(3)? as u64,
                active: r.get(4)?,
                keeps: r.get(5)?,
                path: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
            })
        })?)
    }

    pub fn file_count(&self, group_id: i64) -> Result<usize> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT count(*) FROM file WHERE group_id = ?")?;
        Ok(stmt.query_row([group_id], |r| r.get::<_, i64>(0))? as usize)
    }

    pub fn files(&self, group_id: i64) -> Result<Vec<FileRow>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, group_id, path, size, mtime, state, keep
             FROM file WHERE group_id = ? ORDER BY id",
        )?;
        let rows = stmt.query_map([group_id], file_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn file(&self, id: i64) -> Result<FileRow> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, group_id, path, size, mtime, state, keep FROM file WHERE id = ?",
        )?;
        Ok(stmt.query_row([id], file_row)?)
    }

    pub fn totals(&self) -> Result<Totals> {
        let (groups, files, waste, decided) = self.conn.query_row(
            "SELECT count(*), total(active), total(waste), total(keeps > 0)
             FROM grp WHERE active >= 2",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, f64>(3)?,
                ))
            },
        )?;
        let skipped: i64 =
            self.conn
                .query_row("SELECT count(*) FROM file WHERE state IN (1, 2)", [], |r| {
                    r.get(0)
                })?;
        Ok(Totals {
            groups: groups as u64,
            files: files as u64,
            waste: waste as u64,
            decided_groups: decided as u64,
            skipped_files: skipped as u64,
        })
    }

    /// 많이 나온 순서대로 (확장자, 파일 수)
    pub fn extensions(&self, limit: usize) -> Result<Vec<(String, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT ext, count(*) FROM file GROUP BY ext ORDER BY count(*) DESC, ext LIMIT ?",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)? as u64))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- 선택 ----

    pub fn set_keep(&self, file: &FileRow, keep: bool) -> Result<()> {
        self.in_transaction(|| {
            self.conn
                .prepare_cached("UPDATE file SET keep = ? WHERE id = ? AND state = 0")?
                .execute(params![keep, file.id])?;
            self.refresh_group(file.group_id)
        })
    }

    /// 묶음에서 이 파일들만 남긴다. 빈 목록이면 선택을 지운다.
    pub fn keep_only(&self, group_id: i64, file_ids: &[i64]) -> Result<()> {
        self.in_transaction(|| self.keep_only_inner(group_id, file_ids))
    }

    pub(crate) fn keep_only_inner(&self, group_id: i64, file_ids: &[i64]) -> Result<()> {
        self.conn
            .prepare_cached("UPDATE file SET keep = 0 WHERE group_id = ? AND keep = 1")?
            .execute([group_id])?;
        let mut stmt = self.conn.prepare_cached(
            "UPDATE file SET keep = 1 WHERE id = ? AND group_id = ? AND state = 0",
        )?;
        for id in file_ids {
            stmt.execute([*id, group_id])?;
        }
        self.refresh_group(group_id)
    }

    pub fn set_state(&self, file_id: i64, group_id: i64, state: FileState) -> Result<()> {
        self.in_transaction(|| {
            self.conn
                .prepare_cached("UPDATE file SET state = ? WHERE id = ?")?
                .execute([state as i64, file_id])?;
            self.refresh_group(group_id)
        })
    }

    /// 휴지통에서 되돌린 파일을 다시 비교 대상으로 만든다.
    pub fn mark_restored(&self, path: &str, size: u64, mtime: i64) -> Result<bool> {
        let found = self
            .conn
            .prepare_cached(
                "SELECT id, group_id FROM file
                 WHERE path = ? AND state = 3 AND size = ? AND mtime = ?",
            )?
            .query_row(params![path, size as i64, mtime], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            .optional()?;
        if let Some((id, group)) = found {
            self.set_state(id, group, FileState::Present)?;
        }
        Ok(found.is_some())
    }

    // ---- 비슷한 이미지 ----

    /// 비슷한 이미지 묶음 하나를 더한다. `(경로, 크기, 수정일, 상태, 사진 정보)`
    pub(crate) fn add_similar(&self, group: i64, files: &[NewPhoto]) -> Result<()> {
        let largest = files.iter().map(|f| f.size).max().unwrap_or(0);
        self.conn
            .prepare_cached(
                "INSERT INTO grp(id, file_len, hash, waste, active, keeps)
                 VALUES(?, ?, '', 0, 0, 0)",
            )?
            .execute(params![group, largest as i64])?;
        let mut twins = HashMap::new();
        for (n, file) in files.iter().enumerate() {
            let twin = *twins.entry(file.identity).or_insert(n as i64);
            self.conn
                .prepare_cached(
                    "INSERT INTO file(group_id, path, ext, size, mtime, state, twin)
                     VALUES(?, ?, ?, ?, ?, ?, ?)",
                )?
                .execute(params![
                    group,
                    file.path,
                    paths::extension(&file.path),
                    file.size as i64,
                    file.mtime,
                    file.state as i64,
                    twin
                ])?;
            let id = self.conn.last_insert_rowid();
            let p = &file.photo;
            self.conn
                .prepare_cached(
                    "INSERT INTO photo(file_id, width, height, lossless, details, distance)
                     VALUES(?, ?, ?, ?, ?, ?)",
                )?
                .execute(params![
                    id, p.width, p.height, p.lossless, p.details, p.distance
                ])?;
        }
        self.refresh_group(group)
    }

    /// 묶음의 사진 정보. [`Db::files`]와 같은 순서다. 비슷한 이미지 결과가 아니면 비어 있다.
    pub fn photos(&self, group_id: i64) -> Result<Vec<Photo>> {
        if self.kind == Kind::Same {
            return Ok(vec![]);
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT width, height, lossless, details, distance
             FROM file JOIN photo ON photo.file_id = file.id WHERE group_id = ? ORDER BY file.id",
        )?;
        let rows = stmt.query_map([group_id], |r| {
            Ok(Photo {
                width: r.get(0)?,
                height: r.get(1)?,
                lossless: r.get(2)?,
                details: r.get(3)?,
                distance: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 다 채운 결과에 색인을 만들고 완성 표시를 한다.
    pub(crate) fn complete(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE INDEX file_group ON file(group_id);
             CREATE INDEX file_ext ON file(ext);
             CREATE INDEX file_path ON file(path);
             CREATE INDEX grp_waste ON grp(waste DESC, id);",
        )?;
        self.set_meta("complete", "1")
    }

    pub(crate) fn optimize(&self) -> Result<()> {
        self.conn
            .execute_batch("ANALYZE; PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }

    /// 묶음의 집계값을 파일 표에서 다시 계산한다.
    fn refresh_group(&self, group_id: i64) -> Result<()> {
        self.conn
            .prepare_cached(
                "UPDATE grp SET active = s.active, keeps = s.keeps, waste = s.waste
                 FROM (SELECT total(files) AS active, total(kept) AS keeps,
                           coalesce(sum(size) - max(size), 0) AS waste
                       FROM (SELECT count(*) AS files, sum(keep) AS kept, max(size) AS size
                             FROM file WHERE group_id = ?1 AND state = 0 GROUP BY twin)) AS s
                 WHERE id = ?1",
            )?
            .execute([group_id])?;
        Ok(())
    }

    pub(crate) fn in_transaction<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        let tx = self.conn.unchecked_transaction()?;
        let value = work()?;
        tx.commit()?;
        Ok(value)
    }

    // ---- 휴지통 계획 ----

    /// 휴지통으로 보낼 것이 있을 수 있는 묶음
    pub(crate) fn decided_groups(&self) -> Result<Vec<i64>> {
        let sql = "SELECT id FROM grp WHERE keeps > 0 AND active > keeps ORDER BY id";
        let mut stmt = self.conn.prepare(sql)?;
        let ids = stmt.query_map([], |r| r.get(0))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn clear_plan(&self) -> Result<()> {
        self.conn.execute("DELETE FROM plan", [])?;
        Ok(())
    }

    /// `reason`이 0이면 보낼 파일, 아니면 [`crate::safety::Skip`]의 값
    pub(crate) fn add_plan(&self, seq: i64, file: &FileRow, reason: i64) -> Result<()> {
        self.conn
            .prepare_cached("INSERT INTO plan(seq, file_id, group_id, reason) VALUES(?, ?, ?, ?)")?
            .execute([seq, file.id, file.group_id, reason])?;
        Ok(())
    }

    /// 계획의 `seq`번째(1부터) 줄
    pub fn plan_row(&self, seq: i64) -> Result<(FileRow, i64)> {
        let (file, reason) = self
            .conn
            .prepare_cached("SELECT file_id, reason FROM plan WHERE seq = ?")?
            .query_row([seq], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok((self.file(file)?, reason))
    }

    /// 보낼 (파일, 묶음) id
    pub(crate) fn planned(&self) -> Result<Vec<(i64, i64)>> {
        let sql = "SELECT file_id, group_id FROM plan WHERE reason = 0 ORDER BY seq";
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn file_row(r: &Row) -> rusqlite::Result<FileRow> {
    Ok(FileRow {
        id: r.get(0)?,
        group_id: r.get(1)?,
        path: r.get(2)?,
        size: r.get::<_, i64>(3)? as u64,
        mtime: r.get(4)?,
        state: FileState::from_i64(r.get(5)?),
        keep: r.get(6)?,
    })
}

/// 사용자가 친 글자를 이스케이프된 경로에서 찾을 LIKE 패턴으로
fn like(text: &str) -> String {
    let encoded = stfu8::encode_u8(text.as_bytes());
    let mut out = String::from("%");
    for c in encoded.chars() {
        if matches!(c, '%' | '_' | '!') {
            out.push('!');
        }
        out.push(c);
    }
    out.push('%');
    out
}

// ---- 가져오기 ----

/// 파일 내용이 해시와 같다고 볼 수 있는 마지막 수정 시각.
#[derive(Clone, Copy, Debug)]
pub enum Baseline {
    /// 직접 스캔함. 이 시각(유닉스 나노초) 이후에 수정된 파일은 "달라짐"으로 본다.
    /// 스캔 시작 시각을 넣는다.
    Before(i64),
    /// 보고서의 timestamp를 쓴다(직접 스캔하지 않은 보고서).
    ReportTime,
}

struct Pending {
    group: report::Group,
    first: usize,
}

pub(crate) struct Stat {
    pub size: u64,
    pub mtime: Option<i64>,
    pub state: FileState,
    /// 장치와 inode
    pub identity: (u64, u64),
}

/// 보고서를 읽어 새 결과 파일을 만든다. 실패하거나 취소하면 만들던 파일을 지운다.
pub fn import(report: &Path, target: &Path, baseline: Baseline, progress: &Progress) -> Result<Db> {
    build(target, Kind::Same, |db| {
        import_into(db, report, baseline, progress)
    })
}

/// 새 결과 파일을 만들어 채운다. 실패하면 만들던 파일을 지운다.
pub(crate) fn build(target: &Path, kind: Kind, fill: impl FnOnce(&Db) -> Result<()>) -> Result<Db> {
    let db = Db::create(target, kind)?;
    match fill(&db) {
        Ok(()) => Ok(db),
        Err(error) => {
            drop(db);
            discard(target);
            Err(error)
        }
    }
}

/// 우리가 만든 결과 파일(과 WAL)을 지운다.
fn discard(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(name));
    }
}

fn import_into(db: &Db, report: &Path, baseline: Baseline, progress: &Progress) -> Result<()> {
    let mut file =
        File::open(report).with_context(|| format!("보고서를 열 수 없음: {}", report.display()))?;
    progress
        .total
        .store(file.seek(std::io::SeekFrom::End(0))?, Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);
    file.rewind()?;
    let reader = BufReader::with_capacity(
        1 << 20,
        CountingReader {
            inner: file,
            count: &progress.done,
        },
    );

    let tx = db.conn.unchecked_transaction()?;
    let mut cutoff = match baseline {
        Baseline::Before(time) => {
            db.set_meta(VERIFIED, "1")?;
            time.saturating_sub(COARSE_MTIME_NS)
        }
        Baseline::ReportTime => i64::MAX,
    };
    let mut importer = Importer {
        db,
        next_group: 1,
        pending: vec![],
        paths: vec![],
        threads: std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .clamp(4, 16),
    };
    report::read(reader, |event| {
        progress.check()?;
        match event {
            Event::Header(header) => {
                if matches!(baseline, Baseline::ReportTime) {
                    cutoff = header.timestamp.timestamp_nanos_opt().unwrap_or(i64::MAX);
                }
                db.set_meta("fclones_version", &header.version)?;
                db.set_meta("timestamp", &header.timestamp.to_rfc3339())?;
                db.set_meta("base_dir", &header.base_dir)?;
                db.set_meta("command", &serde_json::to_string(&header.command)?)?;
            }
            Event::Group(group) => importer.add(group, cutoff)?,
        }
        Ok(())
    })?;
    importer.flush(cutoff)?;
    progress.check()?;
    db.complete()?;
    tx.commit()?;
    db.optimize()
}

struct Importer<'a> {
    db: &'a Db,
    next_group: i64,
    pending: Vec<Pending>,
    paths: Vec<String>,
    threads: usize,
}

impl Importer<'_> {
    fn add(&mut self, mut group: report::Group, cutoff: i64) -> Result<()> {
        let mut files = std::mem::take(&mut group.files);
        files.retain(|p| !paths::in_trash(p));
        if files.len() < 2 {
            return Ok(());
        }
        self.pending.push(Pending {
            group,
            first: self.paths.len(),
        });
        self.paths.append(&mut files);
        if self.paths.len() >= BATCH_FILES {
            self.flush(cutoff)?;
        }
        Ok(())
    }

    fn flush(&mut self, cutoff: i64) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let stats = stat_all(&self.paths, self.threads);
        let conn = &self.db.conn;
        let mut add_group = conn.prepare_cached(
            "INSERT INTO grp(id, file_len, hash, waste, active, keeps) VALUES(?, ?, ?, ?, ?, 0)",
        )?;
        let mut add_file = conn.prepare_cached(
            "INSERT INTO file(group_id, path, ext, size, mtime, state, twin)
             VALUES(?, ?, ?, ?, ?, ?, ?)",
        )?;
        for (i, pending) in self.pending.iter().enumerate() {
            let end = self
                .pending
                .get(i + 1)
                .map_or(self.paths.len(), |p| p.first);
            let len = i64::try_from(pending.group.file_len).context("파일 크기가 너무 큼")?;
            let mut active = 0;
            // 큰 묶음에서도 느려지지 않게 표로 찾는다.
            let mut twins = HashMap::new();
            let mut distinct = HashSet::new();
            for n in pending.first..end {
                let (path, stat) = (&self.paths[n], &stats[n]);
                let state = match stat.state {
                    FileState::Present
                        if stat.size != pending.group.file_len
                            || stat.mtime.is_none_or(|t| t >= cutoff) =>
                    {
                        FileState::Changed
                    }
                    state => state,
                };
                let twin = *twins.entry(stat.identity).or_insert(n - pending.first);
                if state == FileState::Present {
                    active += 1;
                    distinct.insert(twin);
                }
                add_file.execute(params![
                    self.next_group,
                    path,
                    paths::extension(path),
                    len,
                    stat.mtime,
                    state as i64,
                    twin as i64
                ])?;
            }
            let waste = len.saturating_mul((distinct.len() as i64 - 1).max(0));
            add_group.execute(params![
                self.next_group,
                len,
                pending.group.file_hash,
                waste,
                active
            ])?;
            self.next_group += 1;
        }
        self.pending.clear();
        self.paths.clear();
        Ok(())
    }
}

fn stat_all(files: &[String], threads: usize) -> Vec<Stat> {
    let chunk = files.len().div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        let workers: Vec<_> = files
            .chunks(chunk)
            .map(|part| scope.spawn(move || part.iter().map(|p| stat_one(p)).collect::<Vec<_>>()))
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().expect("파일 정보 스레드"))
            .collect()
    })
}

pub(crate) fn stat_one(path: &str) -> Stat {
    match paths::decode(path).map(std::fs::symlink_metadata) {
        Ok(Ok(meta)) if meta.is_file() => Stat {
            size: meta.len(),
            mtime: Some(mtime_ns(&meta)),
            state: FileState::Present,
            identity: (meta.dev(), meta.ino()),
        },
        _ => Stat {
            size: 0,
            mtime: None,
            state: FileState::Missing,
            identity: (0, 0),
        },
    }
}

/// id → 값 캐시. 화면에 보이는 줄만 담기므로 작게 유지한다.
pub struct RowCache<T> {
    rows: HashMap<i64, T>,
    limit: usize,
}

impl<T> RowCache<T> {
    pub fn new(limit: usize) -> Self {
        Self {
            rows: HashMap::new(),
            limit,
        }
    }

    pub fn clear(&mut self) {
        self.rows.clear();
    }

    pub fn remove(&mut self, id: i64) {
        self.rows.remove(&id);
    }

    pub fn get(&mut self, id: i64, load: impl FnOnce() -> Result<T>) -> Result<&T> {
        if self.rows.len() >= self.limit && !self.rows.contains_key(&id) {
            self.rows.clear();
        }
        match self.rows.entry(id) {
            std::collections::hash_map::Entry::Occupied(e) => Ok(e.into_mut()),
            std::collections::hash_map::Entry::Vacant(e) => Ok(e.insert(load()?)),
        }
    }
}
