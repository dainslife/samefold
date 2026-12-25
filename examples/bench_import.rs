//! 가져오기 측정: `cargo run --release --example bench_import -- <report.json>`

use std::path::Path;
use std::time::Instant;

use samefold::db::{self, Baseline, Db, Filter, Progress};

fn main() -> anyhow::Result<()> {
    let report = std::env::args().nth(1).expect("report.json 경로");
    let report = Path::new(&report);
    let target = report.with_file_name(format!("bench-{}.samefold", std::process::id()));
    let time = |name: &str, start: Instant| println!("{name:<28}{:>9.1?}", start.elapsed());

    let start = Instant::now();
    let db = db::import(report, &target, Baseline::ReportTime, &Progress::default())?;
    time("보고서 가져오기", start);
    drop(db);

    let start = Instant::now();
    let db = Db::open(&target)?;
    let ids = db.list(&Filter::default())?;
    let totals = db.totals()?;
    time("결과 파일 다시 열기", start);

    let start = Instant::now();
    db.extensions(200)?;
    time("확장자 집계", start);

    let start = Instant::now();
    db.list(&Filter {
        extensions: vec!["jpg".into()],
        ..Default::default()
    })?;
    time("확장자 필터", start);

    let start = Instant::now();
    db.list(&Filter {
        text: "휴가 사진 00001".into(),
        ..Default::default()
    })?;
    time("글자 필터", start);

    println!(
        "묶음 {} · 파일 {} · 목록 {}",
        totals.groups,
        totals.files,
        ids.len()
    );
    println!("최대 메모리(VmHWM) {} MB", peak_rss_mb());
    Ok(())
}

fn peak_rss_mb() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|l| l.trim().trim_end_matches(" kB").parse::<u64>().ok())
        .unwrap_or(0)
        / 1024
}
