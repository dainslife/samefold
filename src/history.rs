//! 휴지통으로 보낸 기록. 결과 파일과 따로 `history.sqlite`에 둔다.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, Row, params};

const SCHEMA_VERSION: i64 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum ItemState {
    /// 보내기 직전에 적었지만 결과를 적지 못함(앱이 중간에 꺼짐)
    Pending = 0,
    Trashed = 1,
    Failed = 2,
    Restored = 3,
}

#[derive(Clone, Debug)]
pub struct Run {
    pub id: i64,
    /// 유닉스 나노초
    pub started: i64,
    pub trashed: u64,
    pub trashed_bytes: u64,
    pub restored: u64,
    pub failed: u64,
    pub pending: u64,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub id: i64,
    /// 이스케이프된 원래 경로
    pub original: String,
    /// 이스케이프된 휴지통 경로
    pub trash_path: Option<String>,
    pub size: u64,
    pub mtime: i64,
    pub state: ItemState,
    pub error: Option<String>,
}

pub struct History {
    conn: Connection,
    path: PathBuf,
}

impl History {
    pub fn open(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join("history.sqlite");
        let conn = Connection::open(&path)
            .with_context(|| format!("기록을 열 수 없음: {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match version {
            0 => conn.execute_batch(&format!(
                "BEGIN;
                 CREATE TABLE IF NOT EXISTS run(
                     id INTEGER PRIMARY KEY, started INTEGER NOT NULL, scan TEXT NOT NULL);
                 CREATE TABLE IF NOT EXISTS item(
                     id INTEGER PRIMARY KEY, run_id INTEGER NOT NULL, original TEXT NOT NULL,
                     trash_path TEXT, size INTEGER NOT NULL, mtime INTEGER NOT NULL,
                     state INTEGER NOT NULL, error TEXT);
                 CREATE INDEX IF NOT EXISTS item_run ON item(run_id, state);
                 PRAGMA user_version = {SCHEMA_VERSION};
                 COMMIT;"
            ))?,
            SCHEMA_VERSION => {}
            other => bail!("지원하지 않는 기록 버전: {other}"),
        }
        Ok(Self { conn, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `scan`: 이 작업에 쓴 결과 파일(이스케이프된 경로)
    pub fn begin_run(&self, started: i64, scan: &str) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO run(started, scan) VALUES(?, ?)",
            params![started, scan],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// 파일을 옮기기 **전에** 적는다.
    pub fn begin_item(&self, run: i64, original: &str, size: u64, mtime: i64) -> Result<i64> {
        self.conn
            .prepare_cached(
                "INSERT INTO item(run_id, original, size, mtime, state) VALUES(?, ?, ?, ?, 0)",
            )?
            .execute(params![run, original, size as i64, mtime])?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn finish_item(
        &self,
        id: i64,
        state: ItemState,
        trash_path: Option<&str>,
        error: Option<&str>,
    ) -> Result<()> {
        self.conn
            .prepare_cached(
                "UPDATE item SET state = ?, trash_path = coalesce(?, trash_path), error = ?
                 WHERE id = ?",
            )?
            .execute(params![state as i64, trash_path, error, id])?;
        Ok(())
    }

    pub fn run_of(&self, item: i64) -> Result<(i64, String)> {
        Ok(self.conn.query_row(
            "SELECT started, scan FROM run WHERE id = (SELECT run_id FROM item WHERE id = ?)",
            [item],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    pub fn set_trash_paths(&self, found: &[(i64, String)]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for (id, path) in found {
            self.conn
                .prepare_cached("UPDATE item SET trash_path = ? WHERE id = ?")?
                .execute(params![path, id])?;
        }
        Ok(tx.commit()?)
    }

    /// 최근 것부터
    pub fn runs(&self) -> Result<Vec<Run>> {
        let mut stmt = self.conn.prepare(
            "SELECT run.id, run.started, total(state = 1), total((state = 1) * size),
                 total(state = 3), total(state = 2), total(state = 0)
             FROM run JOIN item ON item.run_id = run.id
             GROUP BY run.id ORDER BY run.id DESC",
        )?;
        let number = |r: &Row, i| Ok::<_, rusqlite::Error>(r.get::<_, f64>(i)? as u64);
        let rows = stmt.query_map([], |r| {
            Ok(Run {
                id: r.get(0)?,
                started: r.get(1)?,
                trashed: number(r, 2)?,
                trashed_bytes: number(r, 3)?,
                restored: number(r, 4)?,
                failed: number(r, 5)?,
                pending: number(r, 6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn item_ids(&self, run: i64) -> Result<Vec<i64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM item WHERE run_id = ? ORDER BY id")?;
        let ids = stmt.query_map([run], |r| r.get(0))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    pub fn item(&self, id: i64) -> Result<Item> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, original, trash_path, size, mtime, state, error FROM item WHERE id = ?",
        )?;
        Ok(stmt.query_row([id], |r| {
            Ok(Item {
                id: r.get(0)?,
                original: r.get(1)?,
                trash_path: r.get(2)?,
                size: r.get::<_, i64>(3)? as u64,
                mtime: r.get(4)?,
                state: match r.get::<_, i64>(5)? {
                    1 => ItemState::Trashed,
                    2 => ItemState::Failed,
                    3 => ItemState::Restored,
                    _ => ItemState::Pending,
                },
                error: r.get(6)?,
            })
        })?)
    }
}
