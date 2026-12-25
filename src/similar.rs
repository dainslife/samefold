//! 비슷한 이미지 찾기. 크기·압축·형식만 다른 같은 사진을 묶는다. fclones와는 따로 돈다.
//!
//! 폴더 훑기 → 이미지마다 지문 → 거리가 가까운 것끼리 묶기 → 결과 파일.
//! 지문은 `similar.sqlite`에 저장해 두고, 바뀌지 않은 파일은 다시 계산하지 않는다.

use std::collections::HashSet;
use std::fs::DirEntry;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use image::DynamicImage;
use image::imageops::FilterType;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::db::{self, FileState, Kind, NewPhoto, Progress, mtime_ns};
use crate::jobs::{JobState, Unit};
use crate::safety::{self, Protection};
use crate::scan::{MAX_WARNINGS, Warnings};
use crate::{format, paths, photo, previews};

/// 계산 방법을 바꾸면 올린다. 저장된 지문을 모두 버린다.
const ALGORITHM: i64 = 2;
/// 한 번에 메모리에 올리는 파일 수
const BATCH: usize = 256;

/// 얼마나 비슷해야 묶을지. 값은 `docs/decisions.md` 18번의 측정으로 정했다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Level {
    /// 크기·압축·형식만 다른 사진
    #[default]
    Strict,
    /// 조금 고치거나 잘라 낸 사진까지. 연속 촬영 사진이 섞일 수 있다.
    Normal,
}

impl Level {
    /// 지문에서 달라도 되는 비트 수
    fn bits(self) -> u32 {
        match self {
            Self::Strict => 10,
            Self::Normal => 20,
        }
    }

    /// 8×8 칸 가운데 가장 다른 칸의 색 차이(0–255)
    fn color(self) -> u8 {
        match self {
            Self::Strict => 12,
            Self::Normal => 24,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub roots: Vec<PathBuf>,
    pub min_size: u64,
    pub hidden: bool,
    pub level: Level,
    /// 들어가지 않을 곳: 어차피 휴지통으로 보낼 수 없는 시스템 폴더와 패키지 안쪽
    pub skip: Protection,
}

/// 찾아서 결과 파일을 만든다. `cache`는 지문을 저장해 둘 파일.
pub fn run(options: &Options, cache: &Path, target: &Path, state: &JobState) -> Result<Warnings> {
    if options.roots.is_empty() {
        bail!("스캔할 폴더를 추가하세요.");
    }
    let started = chrono::Utc::now()
        .timestamp_nanos_opt()
        .context("시스템 시각이 올바르지 않음")?;
    let mut warnings = Warnings::default();
    let mut store = Store::open(cache)?;

    state.set_stage("이미지 찾기", Unit::Items);
    store.walk(options, &state.progress, &mut warnings)?;
    state.set_stage("이미지 읽기", Unit::Items);
    store.fingerprint_all(&state.progress, &mut warnings)?;
    state.set_stage("비슷한 것끼리 묶기", Unit::Items);
    let groups = store.group(options.level, &state.progress)?;
    state.set_stage("결과 정리와 파일 확인", Unit::Items);
    db::build(target, Kind::Similar, |db| {
        let cutoff = started - db::COARSE_MTIME_NS;
        db.in_transaction(|| {
            store.save(db, &groups, cutoff, &state.progress)?;
            db.set_meta("timestamp", &chrono::Local::now().to_rfc3339())?;
            db.set_meta("warnings", &warnings.lines.join("\n"))?;
            db.set_meta("warning_count", &warnings.count.to_string())?;
            db.complete()
        })?;
        db.optimize()
    })?;
    Ok(warnings)
}

fn warn(warnings: &mut Warnings, text: String) {
    warnings.count += 1;
    if warnings.lines.len() < MAX_WARNINGS {
        warnings.lines.push(text.replace('\n', " "));
    }
}

// ---- 지문 ----

/// 저주파 DCT 계수의 부호 255개
type Bits = [u64; 4];

#[derive(Clone, Debug, PartialEq)]
struct Fingerprint {
    bits: Bits,
    /// 8×8로 줄인 RGB
    color: Vec<u8>,
    /// 가로 ÷ 세로
    aspect: f64,
}

const COLOR: u32 = 8;
const SIDE: usize = 32;
const LOW: usize = 16;

/// 무늬가 거의 없는 그림(단색 등)은 서로 구분할 수 없으므로 `None`.
fn fingerprint(image: &DynamicImage) -> Option<Fingerprint> {
    let rgb = on_white(image);
    let gray = DynamicImage::ImageRgb8(rgb.clone()).into_luma8();
    let side = SIDE as u32;
    let small = image::imageops::resize(&gray, side, side, FilterType::Triangle);
    let pixels: Vec<f64> = small.pixels().map(|p| f64::from(p[0])).collect();
    let mean = pixels.iter().sum::<f64>() / pixels.len() as f64;
    let variance = pixels.iter().map(|p| (p - mean).powi(2)).sum::<f64>() / pixels.len() as f64;
    if variance < 9.0 {
        return None;
    }
    let low = low_frequencies(&pixels);
    let mut sorted = low[1..].to_vec();
    sorted.sort_by(f64::total_cmp);
    let median = sorted[sorted.len() / 2];
    let mut bits = [0; 4];
    for (n, value) in low.iter().enumerate().skip(1) {
        if *value > median {
            bits[n / 64] |= 1 << (n % 64);
        }
    }
    Some(Fingerprint {
        bits,
        color: image::imageops::resize(&rgb, COLOR, COLOR, FilterType::Triangle).into_raw(),
        aspect: f64::from(image.width()) / f64::from(image.height()),
    })
}

/// 투명한 곳은 흰 종이 위에 놓은 것으로 본다. JPEG로 바꿀 때 흔히 그렇게 된다.
fn on_white(image: &DynamicImage) -> image::RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }
    let rgba = image.to_rgba8();
    image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let mix = |c: u8| ((u32::from(c) * u32::from(a) + 255 * (255 - u32::from(a))) / 255) as u8;
        image::Rgb([mix(r), mix(g), mix(b)])
    })
}

/// 32×32 그림의 2차원 DCT에서 왼쪽 위 16×16
fn low_frequencies(pixels: &[f64]) -> Vec<f64> {
    static TABLE: OnceLock<Vec<f64>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let angle = std::f64::consts::PI / SIDE as f64;
        (0..LOW * SIDE)
            .map(|n| (angle * ((n % SIDE) as f64 + 0.5) * (n / SIDE) as f64).cos())
            .collect()
    });
    let mut rows = vec![0.0; SIDE * LOW];
    for y in 0..SIDE {
        for u in 0..LOW {
            rows[y * LOW + u] = (0..SIDE)
                .map(|x| pixels[y * SIDE + x] * table[u * SIDE + x])
                .sum();
        }
    }
    let mut out = vec![0.0; LOW * LOW];
    for v in 0..LOW {
        for u in 0..LOW {
            out[v * LOW + u] = (0..SIDE)
                .map(|y| rows[y * LOW + u] * table[v * SIDE + y])
                .sum();
        }
    }
    out
}

fn distance(a: &Bits, b: &Bits) -> u32 {
    a.iter().zip(b).map(|(a, b)| (a ^ b).count_ones()).sum()
}

fn looks_same(a: &(Vec<u8>, f64), b: &(Vec<u8>, f64), level: Level) -> bool {
    let far = |(a, b): (&u8, &u8)| a.abs_diff(*b) > level.color();
    (a.1 / b.1 - 1.0).abs() < 0.04 && a.0.len() == b.0.len() && !a.0.iter().zip(&b.0).any(far)
}

// ---- 지문 저장소 ----

struct Store {
    conn: Connection,
    /// 이번 스캔의 번호
    scan: i64,
}

/// 지문을 계산할 파일
struct Todo {
    id: i64,
    path: String,
    size: u64,
    mtime: i64,
}

impl Store {
    fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("이미지 지문을 저장할 수 없음: {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version != ALGORITHM {
            conn.execute_batch(&format!(
                "BEGIN;
                 DROP TABLE IF EXISTS image;
                 CREATE TABLE image(
                     id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, size INTEGER NOT NULL,
                     mtime INTEGER NOT NULL, scan INTEGER NOT NULL,
                     width INTEGER, height INTEGER, aspect REAL, bits BLOB, color BLOB);
                 CREATE INDEX image_scan ON image(scan);
                 PRAGMA user_version = {ALGORITHM};
                 COMMIT;"
            ))?;
        }
        let last: Option<i64> = conn.query_row("SELECT max(scan) FROM image", [], |r| r.get(0))?;
        Ok(Self {
            conn,
            scan: last.unwrap_or(0) + 1,
        })
    }

    /// 이미지 파일의 경로·크기·수정일을 모두 적는다. 바뀐 파일의 지문은 버린다.
    fn walk(&self, options: &Options, progress: &Progress, warnings: &mut Warnings) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let mut folders = vec![];
        for root in &options.roots {
            // 같은 폴더를 두 이름으로 줘도 한 번만 본다.
            let real = root
                .canonicalize()
                .with_context(|| format!("폴더를 읽을 수 없음: {}", root.display()))?;
            std::fs::read_dir(&real)
                .with_context(|| format!("폴더를 읽을 수 없음: {}", root.display()))?;
            if options.skip.covers(&real.join("x")) || paths::in_trash(&paths::encode(&real)) {
                bail!(
                    "보호되는 위치라 비슷한 이미지를 찾지 않습니다: {}",
                    root.display()
                );
            }
            folders.push(real);
        }
        while let Some(folder) = folders.pop() {
            progress.check()?;
            if options.skip.covers(&folder.join("x")) || paths::in_trash(&paths::encode(&folder)) {
                continue;
            }
            let entries = match std::fs::read_dir(&folder) {
                Ok(entries) => entries,
                Err(error) => {
                    warn(warnings, format!("{}: {error}", folder.display()));
                    continue;
                }
            };
            for entry in entries {
                let added = entry.and_then(|entry| self.visit(&entry, options, &mut folders));
                match added {
                    Ok(true) => {
                        progress.done.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(false) => {}
                    Err(error) => warn(warnings, format!("{}: {error}", folder.display())),
                }
            }
        }
        Ok(tx.commit()?)
    }

    /// 폴더면 나중에 볼 목록에, 이미지면 표에 더한다. 심볼릭 링크는 따라가지 않는다.
    fn visit(
        &self,
        entry: &DirEntry,
        options: &Options,
        folders: &mut Vec<PathBuf>,
    ) -> std::io::Result<bool> {
        let name = entry.file_name();
        if !options.hidden && name.as_encoded_bytes().starts_with(b".") {
            return Ok(false);
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            folders.push(entry.path());
            return Ok(false);
        }
        let path = entry.path();
        let wanted = path.extension().and_then(|e| e.to_str());
        if !kind.is_file() || !wanted.is_some_and(format::is_picture) {
            return Ok(false);
        }
        let meta = entry.metadata()?;
        if meta.len() < options.min_size.max(1) {
            return Ok(false);
        }
        self.conn
            .prepare_cached(
                "INSERT INTO image(path, size, mtime, scan) VALUES(?1, ?2, ?3, ?4)
                 ON CONFLICT(path) DO UPDATE SET scan = ?4, size = ?2, mtime = ?3,
                     bits = iif(size = ?2 AND mtime = ?3, bits, NULL)",
            )
            .and_then(|mut insert| {
                insert.execute(params![
                    paths::encode(&path),
                    meta.len() as i64,
                    mtime_ns(&meta),
                    self.scan
                ])
            })
            .map_err(std::io::Error::other)?;
        Ok(true)
    }

    /// 지문이 없는 이미지를 여러 스레드로 읽는다. 중간에 멈춰도 읽은 것은 남는다.
    fn fingerprint_all(&mut self, progress: &Progress, warnings: &mut Warnings) -> Result<()> {
        let total: i64 = self.conn.query_row(
            "SELECT count(*) FROM image WHERE scan = ? AND bits IS NULL",
            [self.scan],
            |r| r.get(0),
        )?;
        progress.total.store(total as u64, Ordering::Relaxed);
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
        let mut last = 0;
        loop {
            let batch = self.todo(last)?;
            let Some(end) = batch.last() else {
                return Ok(());
            };
            last = end.id;
            let results = parallel(&batch, threads.clamp(2, 8), progress, |todo| {
                let result = read_image(todo);
                progress.done.fetch_add(1, Ordering::Relaxed);
                result
            });
            let tx = self.conn.unchecked_transaction()?;
            for (todo, result) in batch.iter().zip(results) {
                match result {
                    Some(Ok(image)) => self.remember(todo.id, &image)?,
                    Some(Err(reason)) => {
                        warn(
                            warnings,
                            format!("{}: {reason}", paths::display(&todo.path)),
                        );
                    }
                    None => {} // 취소됨
                }
            }
            tx.commit()?;
            progress.check()?;
        }
    }

    fn todo(&self, after: i64) -> Result<Vec<Todo>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, path, size, mtime FROM image
             WHERE scan = ? AND bits IS NULL AND id > ? ORDER BY id LIMIT ?",
        )?;
        let rows = stmt.query_map(params![self.scan, after, BATCH as i64], |r| {
            Ok(Todo {
                id: r.get(0)?,
                path: r.get(1)?,
                size: r.get::<_, i64>(2)? as u64,
                mtime: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn remember(&self, id: i64, image: &Read) -> Result<()> {
        let size = image.size.unwrap_or_default();
        // 무늬가 없는 그림은 빈 값으로 적어 다시 읽지 않는다.
        let (bits, color, aspect) = match &image.print {
            Some(p) => (
                p.bits.iter().flat_map(|b| b.to_le_bytes()).collect(),
                p.color.clone(),
                p.aspect,
            ),
            None => (vec![], vec![], 0.0),
        };
        self.conn
            .prepare_cached(
                "UPDATE image SET width = ?, height = ?, aspect = ?, bits = ?, color = ?
                 WHERE id = ?",
            )?
            .execute(params![size[0], size[1], aspect, bits, color, id])?;
        Ok(())
    }

    /// 비슷한 것끼리 묶는다. 묶음마다 해상도가 가장 높은 것이 기준이고, 나머지는 모두 **기준과**
    /// 가깝다. 그래서 조금씩 다른 사진이 꼬리를 물고 한 묶음이 되지 않는다.
    fn group(&self, level: Level, progress: &Progress) -> Result<Vec<Vec<(i64, u32)>>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, bits FROM image WHERE scan = ? AND length(bits) = 32
             ORDER BY width * height DESC, size DESC, path",
        )?;
        let mut ids: Vec<i64> = vec![];
        let mut prints: Vec<Bits> = vec![];
        let mut rows = stmt.query([self.scan])?;
        while let Some(row) = rows.next()? {
            ids.push(row.get(0)?);
            let bytes = row.get_ref(1)?.as_blob()?;
            prints.push(std::array::from_fn(|n| {
                u64::from_le_bytes(bytes[n * 8..n * 8 + 8].try_into().expect("8바이트"))
            }));
        }
        let index = Index::new(&prints, level.bits());
        progress.total.store(ids.len() as u64, Ordering::Relaxed);
        let mut taken = vec![false; ids.len()];
        let mut groups = vec![];
        for first in 0..ids.len() {
            if first % 1024 == 0 {
                progress.check()?;
            }
            progress.done.fetch_add(1, Ordering::Relaxed);
            if taken[first] {
                continue;
            }
            let near = index.near(&prints, first, &taken);
            if near.is_empty() {
                continue;
            }
            let look = self.look(ids[first])?;
            let mut members = vec![(ids[first], 0)];
            for (n, bits) in near {
                if looks_same(&look, &self.look(ids[n])?, level) {
                    taken[n] = true;
                    members.push((ids[n], bits));
                }
            }
            if members.len() > 1 {
                groups.push(members);
            }
        }
        Ok(groups)
    }

    fn look(&self, id: i64) -> Result<(Vec<u8>, f64)> {
        Ok(self
            .conn
            .prepare_cached("SELECT color, aspect FROM image WHERE id = ?")?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    fn save(
        &self,
        db: &db::Db,
        groups: &[Vec<(i64, u32)>],
        cutoff: i64,
        progress: &Progress,
    ) -> Result<()> {
        progress.total.store(groups.len() as u64, Ordering::Relaxed);
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
        let mut next = 1;
        for chunk in groups.chunks(BATCH) {
            let mut found = vec![];
            for group in chunk {
                let mut files = vec![];
                for (id, bits) in group {
                    if let Some(row) = self.row(*id)? {
                        files.push((row, *bits));
                    }
                }
                found.push(files);
            }
            let ready = parallel(&found, threads.clamp(2, 8), progress, |files| {
                let photos = describe(files, cutoff, &progress.cancel);
                progress.done.fetch_add(1, Ordering::Relaxed);
                photos
            });
            progress.check()?;
            for photos in ready.into_iter().flatten().flatten() {
                db.add_similar(next, &photos)?;
                next += 1;
            }
        }
        Ok(())
    }

    fn row(&self, id: i64) -> Result<Option<(Todo, [u32; 2])>> {
        Ok(self
            .conn
            .prepare_cached("SELECT id, path, size, mtime, width, height FROM image WHERE id = ?")?
            .query_row([id], |r| {
                let todo = Todo {
                    id: r.get(0)?,
                    path: r.get(1)?,
                    size: r.get::<_, i64>(2)? as u64,
                    mtime: r.get(3)?,
                };
                Ok((todo, [r.get(4)?, r.get(5)?]))
            })
            .optional()?)
    }
}

struct Read {
    print: Option<Fingerprint>,
    size: Option<[u32; 2]>,
}

/// 망가진 파일 하나 때문에 디코더가 중단되어도 스캔은 계속한다.
fn guarded<T>(work: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).ok()
}

fn read_image(todo: &Todo) -> std::result::Result<Read, &'static str> {
    read_with(todo, |path| {
        previews::thumbnail(path).map(|(image, size)| (fingerprint(&image), size))
    })
}

fn read_with(
    todo: &Todo,
    read: impl FnOnce(&Path) -> Option<(Option<Fingerprint>, Option<[u32; 2]>)>,
) -> std::result::Result<Read, &'static str> {
    let path = paths::decode(&todo.path).map_err(|_| "경로를 읽을 수 없음")?;
    let found = guarded(|| read(&path)).ok_or("이미지가 망가져 읽을 수 없음")?;
    let (print, size) = found.ok_or("이미지를 읽을 수 없음")?;
    // 읽는 사이에 바뀌었으면 지문을 믿을 수 없다.
    let now = db::stat_one(&todo.path);
    if now.size != todo.size || now.mtime != Some(todo.mtime) {
        return Err("읽는 동안 바뀜");
    }
    Ok(Read { print, size })
}

/// 묶음의 파일을 다시 확인하고 사진 정보를 읽는다. 보여 줄 필요가 없는 묶음이면 `None`.
fn describe(
    files: &[((Todo, [u32; 2]), u32)],
    cutoff: i64,
    cancel: &AtomicBool,
) -> Option<Vec<NewPhoto>> {
    if all_identical(files, cancel) {
        return None;
    }
    let photos = files.iter().map(|((todo, size), bits)| {
        let now = db::stat_one(&todo.path);
        let state = match now.state {
            FileState::Present
                if now.size != todo.size
                    || now.mtime != Some(todo.mtime)
                    || todo.mtime >= cutoff =>
            {
                FileState::Changed
            }
            state => state,
        };
        let known = (*size != [0, 0]).then_some(*size);
        let mut photo = paths::decode(&todo.path)
            .ok()
            .and_then(|path| guarded(|| photo::inspect(&path, known)))
            .unwrap_or_default();
        photo.distance = *bits;
        NewPhoto {
            path: todo.path.clone(),
            size: todo.size,
            mtime: Some(todo.mtime),
            state,
            photo,
        }
    });
    Some(photos.collect())
}

/// 완전히 같은 파일뿐인 묶음은 "같은 파일" 스캔이 다룬다.
fn all_identical(files: &[((Todo, [u32; 2]), u32)], cancel: &AtomicBool) -> bool {
    let Some(((first, _), _)) = files.first() else {
        return true;
    };
    let same = |other: &Todo| {
        other.size == first.size
            && match (paths::decode(&first.path), paths::decode(&other.path)) {
                (Ok(a), Ok(b)) => safety::same_content(&a, &b, cancel).unwrap_or(false),
                _ => false,
            }
    };
    files[1..].iter().all(|((other, _), _)| same(other))
}

/// 순서를 지키며 여러 스레드로 일한다. 취소하면 남은 자리는 `None`.
fn parallel<T: Sync, R: Send>(
    items: &[T],
    threads: usize,
    progress: &Progress,
    work: impl Fn(&T) -> R + Sync,
) -> Vec<Option<R>> {
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<R>>> = Mutex::new(items.iter().map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..threads.min(items.len()) {
            scope.spawn(|| {
                while !progress.cancel.load(Ordering::Relaxed) {
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(n) else { break };
                    let result = work(item);
                    results.lock().unwrap()[n] = Some(result);
                }
            });
        }
    });
    results.into_inner().unwrap()
}

// ---- 가까운 지문 찾기 ----

/// 지문을 `한도 + 1`조각으로 나누면, 한도 안에서 다른 두 지문은 적어도 한 조각이 똑같다.
/// 조각마다 정렬해 두고 똑같은 것만 비교하므로 빠르면서도 놓치지 않는다.
struct Index {
    limit: u32,
    /// 조각마다 (조각 값, 지문 번호)를 정렬한 것
    parts: Vec<Vec<(u32, u32)>>,
}

impl Index {
    fn new(prints: &[Bits], limit: u32) -> Self {
        let count = limit as usize + 1;
        let parts = (0..count)
            .map(|part| {
                let mut keys: Vec<_> = prints
                    .iter()
                    .enumerate()
                    .map(|(n, bits)| (piece(bits, part, count), n as u32))
                    .collect();
                keys.sort_unstable();
                keys
            })
            .collect();
        Self { limit, parts }
    }

    /// `n`과 가깝고 `n`보다 뒤에 있으며 아직 묶이지 않은 것들과 거리. 가까운 순서.
    fn near(&self, prints: &[Bits], n: usize, taken: &[bool]) -> Vec<(usize, u32)> {
        let mut seen = HashSet::new();
        let mut found = vec![];
        for (part, keys) in self.parts.iter().enumerate() {
            let key = piece(&prints[n], part, self.parts.len());
            // 정렬 순서가 (값, 번호)이므로 `n` 다음부터 보면 된다.
            let start = keys.partition_point(|k| *k <= (key, n as u32));
            for (_, other) in keys[start..].iter().take_while(|(k, _)| *k == key) {
                let other = *other as usize;
                if taken[other] {
                    continue;
                }
                let bits = distance(&prints[n], &prints[other]);
                if bits <= self.limit && seen.insert(other) {
                    found.push((other, bits));
                }
            }
        }
        found.sort_unstable_by_key(|(other, bits)| (*bits, *other));
        found
    }
}

/// 256비트를 `count`조각으로 나눈 `part`번째. 이웃한 비트끼리 닮으므로 띄엄띄엄 모은다.
fn piece(bits: &Bits, part: usize, count: usize) -> u32 {
    let mut out = 0;
    for n in (part..256).step_by(count) {
        out = out << 1 | (bits[n / 64] >> (n % 64) & 1) as u32;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 무작위처럼 보이지만 언제나 같은 수
    fn random(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    #[test]
    fn index_finds_everything_that_brute_force_finds() {
        let mut seed = 42;
        for limit in [10, 20] {
            let mut prints: Vec<Bits> = vec![];
            for _ in 0..200 {
                let base: Bits = std::array::from_fn(|_| random(&mut seed));
                for _ in 0..4 {
                    let mut near = base;
                    for _ in 0..random(&mut seed) % 26 {
                        let n = random(&mut seed) as usize % 256;
                        near[n / 64] ^= 1 << (n % 64);
                    }
                    prints.push(near);
                }
            }
            let index = Index::new(&prints, limit);
            let taken = vec![false; prints.len()];
            for n in 0..prints.len() {
                let mut expected: Vec<_> = (n + 1..prints.len())
                    .map(|m| (m, distance(&prints[n], &prints[m])))
                    .filter(|(_, d)| *d <= limit)
                    .collect();
                expected.sort_by_key(|(m, d)| (*d, *m));
                assert_eq!(index.near(&prints, n, &taken), expected);
            }
        }
    }

    /// 실제 사진처럼 낮은 주파수 비트가 한쪽으로 쏠린 지문으로 잰다.
    #[test]
    #[ignore = "측정용: cargo test --release --lib similar -- --ignored --nocapture"]
    fn measures_a_large_index() {
        let mut seed = 7;
        let bases: Vec<Bits> = (0..40)
            .map(|_| std::array::from_fn(|_| random(&mut seed)))
            .collect();
        for count in [100_000, 500_000] {
            let prints: Vec<Bits> = (0..count)
                .map(|n| {
                    let mut print = bases[n % bases.len()];
                    for _ in 0..60 {
                        let n = random(&mut seed) as usize % 256;
                        print[n / 64] ^= 1 << (n % 64);
                    }
                    print
                })
                .collect();
            for limit in [10, 20] {
                let start = std::time::Instant::now();
                let index = Index::new(&prints, limit);
                let taken = vec![false; count];
                let found: usize = (0..count)
                    .map(|n| index.near(&prints, n, &taken).len())
                    .sum();
                println!(
                    "{count}장, 한도 {limit}: {:.1?}, {found}쌍",
                    start.elapsed()
                );
            }
        }
    }

    #[test]
    fn a_decoder_that_panics_only_loses_that_file() {
        let todo = Todo {
            id: 1,
            path: "/없음.tiff".into(),
            size: 1,
            mtime: 0,
        };
        assert!(read_with(&todo, |_| panic!("디코더 오류")).is_err());
        assert_eq!(guarded(|| -> u8 { panic!("EXIF 오류") }), None);
    }

    #[test]
    fn plain_images_have_no_fingerprint() {
        let plain = image::RgbImage::from_pixel(100, 100, image::Rgb([250, 250, 250]));
        assert!(fingerprint(&plain.into()).is_none());
    }
}
