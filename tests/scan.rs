//! fclones 0.35.0이 있어야 하는 테스트는, 없으면 알리고 건너뛴다.
//! CI에서는 `FALCLONE_REQUIRE_FCLONES=1`로 반드시 실행한다.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::Fixture;
use eframe::egui::Context;
use falclone::db::{Cancelled, Db, Filter};
use falclone::jobs::Job;
use falclone::scan::{self, Options, Warnings};

fn fclones() -> Option<PathBuf> {
    match scan::find_fclones() {
        Ok(path) => Some(path),
        Err(error) if std::env::var_os("FALCLONE_REQUIRE_FCLONES").is_some() => panic!("{error}"),
        Err(error) => {
            eprintln!("건너뜀: {error}");
            None
        }
    }
}

fn options(f: &Fixture, roots: &[&str]) -> Options {
    Options {
        roots: roots.iter().map(|r| f.root().join(r)).collect(),
        min_size: 0,
        hidden: false,
    }
}

fn job(program: PathBuf, options: Options, target: PathBuf) -> Job<Warnings> {
    Job::spawn(&Context::default(), "테스트", move |state| {
        scan::run(&program, &options, &target, state)
    })
}

fn wait(job: &Job<Warnings>) -> anyhow::Result<Warnings> {
    let start = Instant::now();
    loop {
        if let Some(result) = job.poll() {
            return result;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "끝나지 않음");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn sample() -> Fixture {
    let mut f = Fixture::new();
    f.group(
        "같은 내용",
        &[("a/1.txt", 1), ("b/줄\n바꿈\\.txt", 2), ("b/.숨김.txt", 3)],
    )
    .group("다른 하나", &[("a/혼자.txt", 1)])
    .group("휴지통", &[("a/x", 1), ("b/.Trash/x", 1)]);
    std::fs::write(f.root().join("a/.gitignore"), "*.txt").unwrap();
    f
}

#[test]
fn scans_real_folders() {
    let Some(program) = fclones() else { return };
    let f = sample();
    let target = f.root().join("s.falclone");
    // 겹치는 폴더를 줘도 같은 파일을 두 번 세지 않는다.
    let mut o = options(&f, &["a", "b", "b/../b"]);
    wait(&job(program.clone(), o.clone(), target.clone())).unwrap();
    let db = Db::open(&target).unwrap();
    assert_eq!(db.list(&Filter::default()).unwrap().len(), 1);
    let files = db.files(1).unwrap();
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|f| f.mtime.is_some()));
    assert!(!target.with_extension("json.tmp").exists());

    o.hidden = true;
    let target = f.root().join("hidden.falclone");
    wait(&job(program, o, target.clone())).unwrap();
    let db = Db::open(&target).unwrap();
    // 숨김 파일은 늘지만 휴지통 안의 파일은 여전히 빠진다.
    assert_eq!(db.list(&Filter::default()).unwrap().len(), 1);
    assert_eq!(db.files(1).unwrap().len(), 3);
}

fn script(f: &Fixture, body: &str) -> PathBuf {
    let path = f.root().join("fake-fclones");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn cancel_kills_fclones_and_leaves_nothing() {
    let f = sample();
    let pid = f.root().join("pid");
    let line = "1/6: Scanning files             [<===>   ]            42";
    let program = script(
        &f,
        &format!(
            "echo $$ > '{}'\necho '{line}' >&2\nexec sleep 60",
            pid.display()
        ),
    );
    let target = f.root().join("s.falclone");
    let job = job(program, options(&f, &["a"]), target.clone());
    let start = Instant::now();
    while job.state.progress.done.load(Ordering::Relaxed) != 42 {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "진행이 보이지 않음"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(job.state.stage().0, "1/6 파일 찾기");
    job.cancel();
    assert!(wait(&job).unwrap_err().is::<Cancelled>());
    assert!(start.elapsed() < Duration::from_secs(10));
    let pid = std::fs::read_to_string(pid).unwrap();
    let alive = std::process::Command::new("kill")
        .args(["-0", pid.trim()])
        .output()
        .unwrap();
    assert!(!alive.status.success(), "fclones가 남아 있음");
    assert!(!target.exists() && !target.with_extension("json.tmp").exists());
}

#[test]
fn reports_failures_and_warnings() {
    let f = sample();
    let target = f.root().join("s.falclone");
    let program = script(
        &f,
        "echo '[2026-12-25 12:00:00.000] fclones: error: 망했음' >&2; exit 1",
    );
    let error = wait(&job(program, options(&f, &["a"]), target.clone())).unwrap_err();
    assert_eq!(error.to_string(), "스캔 실패: 망했음");
    assert!(!target.exists());

    let empty = include_str!("../fixtures/fclones-0.35.0.empty.json");
    std::fs::write(f.root().join("empty.json"), empty).unwrap();
    let program = script(
        &f,
        &format!(
            "echo '[2026-12-25 12:00:00.000] fclones: warn: Failed to read dir /x' >&2\n\
             while [ \"$1\" != --output ]; do shift; done\ncp '{}' \"$2\"",
            f.root().join("empty.json").display()
        ),
    );
    let warnings = wait(&job(program, options(&f, &["a"]), target.clone())).unwrap();
    assert_eq!((warnings.count, warnings.lines.len()), (1, 1));
    let saved = Db::open(&target).unwrap().meta("warnings").unwrap();
    assert_eq!(saved.unwrap(), "Failed to read dir /x");

    let missing = options(&f, &["없는 폴더"]);
    let error = wait(&job(
        "/bin/true".into(),
        missing,
        f.root().join("t.falclone"),
    ))
    .unwrap_err();
    assert!(error.to_string().contains("폴더를 읽을 수 없음"));
}
