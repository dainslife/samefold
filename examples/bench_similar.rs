//! 비슷한 이미지 측정: `cargo run --release --example bench_similar -- <폴더> [normal]`
//! 찾은 묶음을 경로로 출력하고 단계별 시간을 stderr에 쓴다. 파일은 건드리지 않는다.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::Context;
use falclone::db::{Db, Filter};
use falclone::jobs::Job;
use falclone::paths;
use falclone::safety::Protection;
use falclone::similar::{self, Level, Options};

fn main() -> anyhow::Result<()> {
    let folder = PathBuf::from(std::env::args().nth(1).expect("폴더"));
    let normal = std::env::args().nth(2).is_some_and(|a| a == "normal");
    let work = std::env::temp_dir().join(format!("falclone-similar-{}", std::process::id()));
    std::fs::create_dir(&work)?;
    let options = Options {
        roots: vec![folder],
        min_size: 1,
        hidden: false,
        level: if normal { Level::Normal } else { Level::Strict },
        skip: Protection::only(&[]),
    };
    let (cache, target) = (work.join("similar.sqlite"), work.join("s.falclone"));
    let output = target.clone();
    let job = Job::spawn(&Context::default(), "측정", move |state| {
        similar::run(&options, &cache, &output, state)
    });
    let (mut stage, mut start) = (String::new(), Instant::now());
    let result = loop {
        let now = job.state.stage().0;
        if now != stage {
            if !stage.is_empty() {
                eprintln!("{stage}: {:.1?}", start.elapsed());
            }
            (stage, start) = (now, Instant::now());
        }
        if let Some(result) = job.poll() {
            break result;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    eprintln!("{stage}: {:.1?}", start.elapsed());
    eprintln!("읽지 못함 {}개", result?.count);
    let db = Db::open(&target)?;
    for id in db.list(&Filter::default())? {
        println!("묶음 {id}");
        for (file, photo) in db.files(id)?.iter().zip(db.photos(id)?) {
            println!("  {:>3} {}", photo.distance, paths::display(&file.path));
        }
    }
    drop(db);
    std::fs::remove_dir_all(work)?;
    Ok(())
}
