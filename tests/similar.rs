//! 비슷한 이미지: 찾기 → 결과 파일 → 휴지통

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::Fixture;
use eframe::egui::Context;
use falclone::cleanup;
use falclone::db::{Cancelled, Db, FileState, Filter, Kind, Progress};
use falclone::history::History;
use falclone::jobs::Job;
use falclone::photo::recommend;
use falclone::rules::Rule;
use falclone::safety::{Protection, Skip};
use falclone::scan::Warnings;
use falclone::similar::{self, Level, Options};
use falclone::trash::FolderTrash;
use image::imageops::FilterType;

fn options(f: &Fixture) -> Options {
    Options {
        roots: vec![f.root().join("사진")],
        min_size: 1,
        hidden: false,
        level: Level::Strict,
        skip: Protection::only(&[]),
    }
}

fn start(f: &Fixture, options: Options, target: &Path) -> Job<Warnings> {
    let (cache, target) = (f.root().join("similar.sqlite"), target.to_owned());
    Job::spawn(&Context::default(), "테스트", move |state| {
        similar::run(&options, &cache, &target, state)
    })
}

fn wait(job: &Job<Warnings>) -> anyhow::Result<Warnings> {
    let start = Instant::now();
    loop {
        if let Some(result) = job.poll() {
            return result;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "끝나지 않음");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn scan(f: &Fixture, options: Options, name: &str) -> (Db, Warnings) {
    let target = f.root().join(name);
    let warnings = wait(&start(f, options, &target)).unwrap();
    (Db::open(&target).unwrap(), warnings)
}

fn folder(f: &Fixture) -> PathBuf {
    let folder = f.root().join("사진");
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

/// 원본 PNG와 줄인 JPEG, 그리고 다른 사진
fn sample() -> Fixture {
    let f = Fixture::new();
    let at = folder(&f);
    let one = common::scene(1, 800, 600);
    one.save(at.join("원본.png")).unwrap();
    one.save(at.join("압축.jpg")).unwrap();
    one.resize(400, 300, FilterType::Triangle)
        .save(at.join("작은\n사본.webp"))
        .unwrap();
    common::scene(2, 800, 600)
        .save(at.join("다른.jpg"))
        .unwrap();
    for entry in std::fs::read_dir(&at).unwrap() {
        common::set_age(&entry.unwrap().path(), 3);
    }
    f
}

fn names(db: &Db, group: i64) -> Vec<String> {
    let files = db.files(group).unwrap();
    let name = |p: &str| falclone::paths::split(p).1.to_owned();
    let mut names: Vec<_> = files.iter().map(|f| name(&f.path)).collect();
    names.sort();
    names
}

#[test]
fn finds_resized_and_recompressed_copies() {
    let f = sample();
    let (db, warnings) = scan(&f, options(&f), "s.falclone");
    assert_eq!((db.kind(), warnings.count), (Kind::Similar, 0));
    assert_eq!(db.list(&Filter::default()).unwrap(), [1]);
    assert_eq!(names(&db, 1), ["압축.jpg", "원본.png", "작은\\n사본.webp"]);
    let (files, photos) = (db.files(1).unwrap(), db.photos(1).unwrap());
    assert_eq!(files.len(), photos.len());
    let best = recommend(&files, &photos).unwrap();
    assert!(files[best].path.ends_with("원본.png") && photos[best].lossless);
    assert_eq!((photos[best].width, photos[best].height), (800, 600));
    // 되찾을 수 있는 용량: 가장 큰 것 하나를 빼고 모두
    let total: u64 = files.iter().map(|f| f.size).sum();
    let largest = files.iter().map(|f| f.size).max().unwrap();
    assert_eq!(db.group(1).unwrap().waste, total - largest);
    // 아무것도 미리 고르지 않고, 규칙으로도 고를 수 없다.
    assert!(files.iter().all(|f| !f.keep));
    let error = Rule::default().apply(&db, &[1], &Progress::default());
    assert!(error.unwrap_err().to_string().contains("직접 확인"));
}

#[test]
fn trashes_only_after_a_choice_and_restores() {
    let f = sample();
    let (db, _) = scan(&f, options(&f), "s.falclone");
    let progress = Progress::default();
    let open = Protection::only(&[]);
    let trash = FolderTrash(f.root().join("휴지통"));
    assert_eq!(
        cleanup::plan(&db, &trash, &open, &progress).unwrap().files,
        0
    );

    let files = db.files(1).unwrap();
    let original = files.iter().find(|f| f.path.ends_with(".png")).unwrap();
    db.keep_only(1, &[original.id]).unwrap();
    // 내용이 달라도 남길 파일이 확인되면 보낸다.
    assert_eq!(
        cleanup::plan(&db, &trash, &open, &progress).unwrap().files,
        2
    );
    let history = History::open(&f.root()).unwrap();
    let done = cleanup::execute(&db, &history, &trash, &open, &progress).unwrap();
    assert_eq!((done.files, done.skipped, done.failed), (2, 0, 0));
    let left = std::fs::read_dir(folder(&f)).unwrap().count();
    assert_eq!(left, 2);
    let items = history.item_ids(done.run.unwrap()).unwrap();
    let back = cleanup::restore(&history, &trash, &items, &progress).unwrap();
    assert_eq!((back.files, back.failed), (2, 0));
    assert_eq!(db.list(&Filter::default()).unwrap(), [1]);

    // 남길 원본이 바뀌면 사본도 보내지 않는다.
    std::fs::write(folder(&f).join("원본.png"), "바뀜").unwrap();
    let plan = cleanup::plan(&db, &trash, &open, &progress).unwrap();
    assert_eq!((plan.files, plan.skipped), (0, vec![(Skip::NoKeeper, 2)]));
}

#[test]
fn leaves_out_identical_plain_hidden_and_skipped() {
    let f = Fixture::new();
    let at = folder(&f);
    // 완전히 같은 파일뿐인 묶음은 "같은 파일" 스캔의 몫이다.
    common::scene(5, 600, 400).save(at.join("가.png")).unwrap();
    std::fs::copy(at.join("가.png"), at.join("나.png")).unwrap();
    // 단색 그림끼리는 비슷하다고 하지 않는다.
    for (name, shade) in [("흰.png", 255), ("검은.png", 0), ("회색.jpg", 128)] {
        let plain = image::RgbImage::from_pixel(300, 200, image::Rgb([shade; 3]));
        plain.save(at.join(name)).unwrap();
    }
    for place in ["보관함.photoslibrary", ".숨김", ".Trash", "보호"] {
        std::fs::create_dir(at.join(place)).unwrap();
        let copy = common::scene(5, 600, 400);
        copy.save(at.join(place).join("사본.jpg")).unwrap();
    }
    std::os::unix::fs::symlink(&at, at.join("고리")).unwrap();
    std::fs::write(at.join("깨진.jpg"), "그림 아님").unwrap();
    let mut o = options(&f);
    o.skip = Protection::only(&[at.join("보호")]);
    let (db, warnings) = scan(&f, o.clone(), "s.falclone");
    assert!(db.list(&Filter::default()).unwrap().is_empty());
    assert_eq!(warnings.count, 1, "{:?}", warnings.lines);
    assert!(warnings.lines[0].contains("깨진.jpg"));

    // 숨김까지 보면 압축한 사본이 하나 있으므로 같은 파일 둘도 함께 보여 준다.
    o.hidden = true;
    let (db, _) = scan(&f, o, "t.falclone");
    let ids = db
        .list(&Filter {
            only_actionable: false,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(names(&db, ids[0]), ["가.png", "나.png", "사본.jpg"]);
}

#[test]
fn different_photos_do_not_chain_together() {
    let f = Fixture::new();
    let at = folder(&f);
    // 조금씩 옆으로 움직인 연속 사진
    let wide = common::scene(4, 1200, 600);
    for n in 0..8 {
        let shot = wide.crop_imm(n * 50, 0, 800, 600);
        shot.save(at.join(format!("연속 {n}.jpg"))).unwrap();
    }
    let (db, _) = scan(&f, options(&f), "s.falclone");
    assert!(db.list(&Filter::default()).unwrap().is_empty());
}

#[test]
fn remembers_fingerprints_until_the_file_changes() {
    let f = sample();
    scan(&f, options(&f), "s.falclone");
    // 크기와 수정일을 그대로 두고 내용을 망가뜨려도 저장된 지문을 쓴다.
    let path = folder(&f).join("압축.jpg");
    let meta = std::fs::metadata(&path).unwrap();
    std::fs::write(&path, vec![0; meta.len() as usize]).unwrap();
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(meta.modified().unwrap()).unwrap();
    let (db, warnings) = scan(&f, options(&f), "t.falclone");
    assert_eq!((names(&db, 1).len(), warnings.count), (3, 0));
    // 수정일이 바뀌면 다시 읽는다.
    common::set_age(&path, 1);
    let (db, warnings) = scan(&f, options(&f), "u.falclone");
    assert_eq!((names(&db, 1).len(), warnings.count), (2, 1));
}

#[test]
fn just_modified_files_are_left_out() {
    let f = sample();
    common::scene(1, 800, 600)
        .save(folder(&f).join("방금.jpg"))
        .unwrap();
    let (db, _) = scan(&f, options(&f), "s.falclone");
    let files = db.files(1).unwrap();
    let state = |end: &str| files.iter().find(|f| f.path.ends_with(end)).unwrap().state;
    assert_eq!(state("방금.jpg"), FileState::Changed);
    assert_eq!(state("원본.png"), FileState::Present);
}

#[test]
fn cancel_leaves_no_result() {
    let f = sample();
    let target = f.root().join("s.falclone");
    let job = start(&f, options(&f), &target);
    job.cancel();
    assert!(wait(&job).unwrap_err().is::<Cancelled>());
    assert!(!target.exists());
    let mut missing = options(&f);
    missing.roots.push(f.root().join("없음"));
    let error = wait(&start(&f, missing, &target)).unwrap_err();
    assert!(error.to_string().contains("폴더를 읽을 수 없음"));
}

/// image 크레이트가 못 읽는 HEIC는 macOS 기능으로 읽고 해상도도 알아낸다.
#[cfg(target_os = "macos")]
#[test]
fn reads_heic_on_macos() {
    let f = sample();
    let at = folder(&f);
    let made = std::process::Command::new("/usr/bin/sips")
        .args(["-s", "format", "heic"])
        .arg(at.join("원본.png"))
        .arg("--out")
        .arg(at.join("원본.heic"))
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let (db, warnings) = scan(&f, options(&f), "s.falclone");
    assert_eq!(warnings.count, 0, "{:?}", warnings.lines);
    let (files, photos) = (db.files(1).unwrap(), db.photos(1).unwrap());
    let n = files
        .iter()
        .position(|f| f.path.ends_with(".heic"))
        .unwrap();
    assert_eq!((photos[n].width, photos[n].height), (800, 600));
    assert!(!photos[n].lossless);
}

#[test]
fn a_protected_root_is_an_error_not_an_empty_result() {
    let f = sample();
    let mut o = options(&f);
    o.skip = Protection::only(&[folder(&f)]);
    let error = wait(&start(&f, o, &f.root().join("s.falclone"))).unwrap_err();
    assert!(error.to_string().contains("보호"), "{error}");
}
