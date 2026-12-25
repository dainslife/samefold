//! fclones를 실행하고 진행 상황을 읽는다.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::db::{self, Baseline, Cancelled};
use crate::jobs::{JobState, Unit};
use crate::paths;

pub const FCLONES_VERSION: &str = "0.35.0";
pub(crate) const MAX_WARNINGS: usize = 1000;

/// 스캔에서 빼는 곳. 휴지통 안의 사본이 "남길 파일"이 되면 안 된다.
const EXCLUDE: &[&str] = &[
    "**/.Trash/**",
    "**/.Trashes/**",
    "**/.Trash-*/**",
    "**/.local/share/Trash/**",
    "**/$RECYCLE.BIN/**",
    "**/#recycle/**",
    "**/@Recycle/**",
];

#[derive(Clone, Debug)]
pub struct Options {
    pub roots: Vec<PathBuf>,
    pub min_size: u64,
    pub hidden: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Warnings {
    pub count: usize,
    /// 처음 [`MAX_WARNINGS`]개
    pub lines: Vec<String>,
}

/// 앱에 들어 있는 것 → `PATH` → 흔한 설치 위치 순서로 0.35.0을 찾는다.
pub fn find_fclones() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("FALCLONE_FCLONES") {
        let path = PathBuf::from(path);
        check_version(&path)?;
        return Ok(path);
    }
    let mut candidates = vec![];
    if let Some(dir) = std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(Path::parent)
    {
        candidates.push(dir.join("fclones"));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    candidates.extend(
        std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .map(|d| d.join("fclones")),
    );
    // Finder에서 연 앱은 셸의 PATH를 물려받지 않는다.
    candidates.extend(["/opt/homebrew/bin/fclones", "/usr/local/bin/fclones"].map(PathBuf::from));
    candidates.extend(dirs::home_dir().map(|h| h.join(".cargo/bin/fclones")));

    let mut problem = None;
    for candidate in candidates.iter().filter(|c| c.is_file()) {
        match check_version(candidate) {
            Ok(()) => return Ok(candidate.clone()),
            Err(error) => problem = problem.or(Some(error)),
        }
    }
    Err(problem.unwrap_or_else(|| {
        anyhow::anyhow!(
            "fclones {FCLONES_VERSION}을 찾을 수 없음. \
             `cargo install fclones --version {FCLONES_VERSION} --locked`로 설치하세요."
        )
    }))
}

fn check_version(path: &Path) -> Result<()> {
    let output = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("fclones를 실행할 수 없음: {}", path.display()))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.split_whitespace().last().unwrap_or("알 수 없음");
    if version != FCLONES_VERSION {
        bail!(
            "fclones {FCLONES_VERSION}이 필요하지만 {} 은(는) {version}",
            path.display()
        );
    }
    Ok(())
}

pub fn arguments(options: &Options, report: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "--progress=true",
        "group",
        "--format",
        "json",
        "--hash-fn",
        "blake3",
        "--no-ignore",
        "--min",
    ]
    .map(OsString::from)
    .into();
    args.push(options.min_size.max(1).to_string().into());
    if options.hidden {
        args.push("--hidden".into());
    }
    for pattern in EXCLUDE {
        args.extend(["--exclude".into(), pattern.into()]);
    }
    args.extend(["--output".into(), report.into(), "--".into()]);
    args.extend(options.roots.iter().map(|r| r.clone().into_os_string()));
    args
}

/// 스캔하고 결과 파일을 만든다. 취소하면 fclones를 끝내고 만들던 파일을 지운다.
pub fn run(fclones: &Path, options: &Options, target: &Path, state: &JobState) -> Result<Warnings> {
    if options.roots.is_empty() {
        bail!("스캔할 폴더를 추가하세요.");
    }
    for root in &options.roots {
        std::fs::read_dir(root)
            .with_context(|| format!("폴더를 읽을 수 없음: {}", root.display()))?;
        // fclones는 직접 고른 폴더라도 이름이 점으로 시작하면 말없이 건너뛴다.
        let real = root.canonicalize()?;
        if paths::in_trash(&paths::encode(&real)) {
            bail!("휴지통 안은 스캔하지 않습니다: {}", root.display());
        }
        let name = real.file_name().unwrap_or_default();
        if !options.hidden && name.as_encoded_bytes().starts_with(b".") {
            bail!(
                "숨김 폴더입니다. '숨김 파일 포함'을 켜고 다시 스캔하세요: {}",
                root.display()
            );
        }
    }
    let report = TempReport(target.with_extension("json.tmp"));
    let started = chrono::Utc::now()
        .timestamp_nanos_opt()
        .context("시스템 시각이 올바르지 않음")?;

    state.set_stage("준비 중", Unit::Items);
    let child = Command::new(fclones)
        .args(arguments(options, &report.0))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("fclones를 실행할 수 없음")?;
    let mut child = KillOnDrop(child);
    let stderr = child
        .0
        .stderr
        .take()
        .context("fclones의 출력을 읽을 수 없음")?;

    let log = Arc::new(Mutex::new(Log::default()));
    let status = std::thread::scope(|scope| {
        let reader = scope.spawn(|| read_log(stderr, state, &log));
        let status = loop {
            if state.progress.cancel.load(Ordering::Relaxed) {
                let _ = child.0.kill();
                let _ = child.0.wait();
                break Err(anyhow::Error::new(Cancelled));
            }
            match child.0.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(error) => break Err(error.into()),
            }
        };
        let _ = reader.join();
        status
    })?;
    let log = std::mem::take(&mut *log.lock().unwrap());
    if !status.success() {
        let detail = log.error.unwrap_or_else(|| status.to_string());
        bail!("스캔 실패: {detail}");
    }

    state.set_stage("결과 정리와 파일 확인", Unit::Bytes);
    let db = db::import(
        &report.0,
        target,
        Baseline::Before(started),
        &state.progress,
    )?;
    db.set_meta("warnings", &log.warnings.lines.join("\n"))?;
    db.set_meta("warning_count", &log.warnings.count.to_string())?;
    Ok(log.warnings)
}

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct TempReport(PathBuf);

impl Drop for TempReport {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[derive(Default)]
struct Log {
    warnings: Warnings,
    error: Option<String>,
}

fn read_log(stderr: impl Read, state: &JobState, log: &Mutex<Log>) {
    let mut reader = BufReader::new(stderr);
    let mut line = vec![];
    let mut stage = String::new();
    while matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0) {
        let text = String::from_utf8_lossy(&line);
        match parse_line(text.trim_end()) {
            Line::Progress {
                name,
                unit,
                done,
                total,
            } => {
                if name != stage {
                    state.set_stage(stage_name(&name), unit);
                    stage = name;
                }
                state
                    .progress
                    .total
                    .store(total.unwrap_or(0), Ordering::Relaxed);
                state.progress.done.store(done, Ordering::Relaxed);
            }
            Line::Warning(text) => {
                let mut log = log.lock().unwrap();
                log.warnings.count += 1;
                if log.warnings.lines.len() < MAX_WARNINGS {
                    log.warnings.lines.push(text);
                }
            }
            Line::Error(text) => {
                // 첫 오류가 원인이고 뒤는 요약이다.
                log.lock().unwrap().error.get_or_insert(text);
            }
            Line::Other => {}
        }
        line.clear();
    }
}

#[derive(Debug, PartialEq)]
enum Line {
    Progress {
        name: String,
        unit: Unit,
        done: u64,
        total: Option<u64>,
    },
    Warning(String),
    Error(String),
    Other,
}

/// `fixtures/fclones-0.35.0.progress.txt`의 형식
fn parse_line(line: &str) -> Line {
    if line.starts_with("[2") {
        for (mark, make) in [
            ("warn: ", Line::Warning as fn(String) -> Line),
            ("error: ", Line::Error as fn(String) -> Line),
        ] {
            if let Some((_, text)) = line.split_once(mark) {
                return make(text.to_owned());
            }
        }
        return Line::Other;
    }
    progress(line).unwrap_or(Line::Other)
}

fn progress(line: &str) -> Option<Line> {
    let (name, rest) = line.split_once('[')?;
    let numbers = rest.rsplit_once(']')?.1;
    let (done, total) = match numbers.split_once(" / ") {
        Some((done, total)) => (done, Some(total)),
        None => (numbers, None),
    };
    let unit = if done.trim_end().ends_with('B') {
        Unit::Bytes
    } else {
        Unit::Items
    };
    Some(Line::Progress {
        name: name.trim().to_owned(),
        unit,
        done: crate::format::parse_bytes(done)?,
        total: total.and_then(crate::format::parse_bytes),
    })
}

fn stage_name(name: &str) -> &str {
    match name {
        "Initializing" => "준비 중",
        "1/6: Scanning files" => "1/6 파일 찾기",
        "2/6: Grouping by size" => "2/6 크기로 묶기",
        "3/6: Grouping by paths" => "3/6 같은 파일 빼기",
        "Fetching extents" => "디스크 위치 확인",
        "4/6: Grouping by prefix" => "4/6 앞부분 비교",
        "5/6: Grouping by suffix" => "5/6 뒷부분 비교",
        "6/6: Grouping by contents" => "6/6 전체 내용 비교",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_progress_output() {
        let text = include_str!("../fixtures/fclones-0.35.0.progress.txt");
        let lines: Vec<_> = text.lines().map(parse_line).collect();
        assert!(lines.contains(&Line::Progress {
            name: "1/6: Scanning files".into(),
            unit: Unit::Items,
            done: 13,
            total: None,
        }));
        assert_eq!(
            lines.last().unwrap(),
            &Line::Progress {
                name: "6/6: Grouping by contents".into(),
                unit: Unit::Bytes,
                done: 150_000,
                total: Some(150_000),
            }
        );
        // 진행 줄은 하나도 놓치지 않고, 이름은 모두 번역된다.
        for (text, line) in text.lines().zip(&lines) {
            match line {
                Line::Progress { name, .. } => assert_ne!(stage_name(name), name),
                other => assert!(text.starts_with("[2"), "{text}: {other:?}"),
            }
        }
    }

    #[test]
    fn parses_errors() {
        let text = include_str!("../fixtures/fclones-0.35.0.missing-path.txt");
        let first = parse_line(text.lines().next().unwrap());
        assert!(matches!(first, Line::Error(t) if t.starts_with("Can't access /data/nonexist")));
    }

    #[test]
    fn folder_names_cannot_become_options() {
        let options = Options {
            roots: vec!["--rf-over".into()],
            min_size: 0,
            hidden: false,
        };
        let args = arguments(&options, Path::new("r.json"));
        let split = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[split + 1..], ["--rf-over"]);
        let min = args.iter().position(|a| a == "--min").unwrap();
        assert_eq!(args[min + 1], "1");
    }
}
