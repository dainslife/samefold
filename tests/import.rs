mod common;

use std::sync::atomic::Ordering;

use common::Fixture;
use falclone::db::{self, Baseline, Db, Decision, FileState, Filter, Progress, Sort};

fn sample() -> Fixture {
    let mut f = Fixture::new();
    f.group("작은", &[("a/1.txt", 1), ("b/1.txt", 2), ("c/1.txt", 3)])
        .group(
            &"큰".repeat(1000),
            &[("사진/바다.JPG", 5), ("백업/바다 사본.jpg", 9)],
        )
        .group("100%_!", &[("x/100%_!.md", 1), ("y/back\\slash\n.md", 1)]);
    f
}

fn filter(change: impl FnOnce(&mut Filter)) -> Filter {
    let mut f = Filter::default();
    change(&mut f);
    f
}

#[test]
fn imports_and_sorts_by_waste() {
    let db = sample().import();
    let totals = db.totals().unwrap();
    assert_eq!((totals.groups, totals.files), (3, 7));
    assert_eq!(totals.waste, 6 * 2 + 3000 + 6);
    assert_eq!(db.list(&Filter::default()).unwrap(), [2, 1, 3]);
    let by_count = filter(|f| f.sort = Sort::Count);
    assert_eq!(db.list(&by_count).unwrap(), [1, 2, 3]);
    let row = db.group(2).unwrap();
    assert_eq!((row.waste, row.active, row.keeps), (3000, 2, 0));
}

#[test]
fn filters() {
    let f = sample();
    let db = f.import();
    let list = |change: &dyn Fn(&mut Filter)| db.list(&filter(change)).unwrap();
    assert_eq!(list(&|f| f.extensions = vec!["jpg".into()]), [2]);
    assert_eq!(
        list(&|f| f.extensions = vec!["jpg".into(), "txt".into()]),
        [2, 1]
    );
    let folder = falclone::paths::encode(&f.root().join("사진"));
    assert_eq!(list(&|f| f.folder = folder.clone()), [2]);
    assert_eq!(
        list(&|f| f.folder = folder[..folder.len() - 3].into()),
        [0i64; 0]
    );
    // LIKE의 특수 문자는 글자 그대로 찾는다.
    assert_eq!(list(&|f| f.text = "0%_!".into()), [3]);
    assert_eq!(list(&|f| f.text = "back\\sl".into()), [3]);
    // 합쳐진 한글과 풀린 한글을 모두 찾는다.
    assert_eq!(list(&|f| f.text = "바다".into()), [2]);
    assert_eq!(list(&|f| f.text = "\u{1107}\u{1161}다".into()), [2]);
}

#[test]
fn records_missing_and_changed_files() {
    let f = sample();
    let report = f.report();
    std::fs::remove_file(f.root().join("a/1.txt")).unwrap();
    std::fs::write(f.root().join("b/1.txt"), "다른 크기").unwrap();
    common::set_age(&f.root().join("b/1.txt"), 2);
    let target = f.root().join("s.falclone");
    let db = db::import(&report, &target, Baseline::ReportTime, &Progress::default()).unwrap();
    let states: Vec<_> = db.files(1).unwrap().iter().map(|f| f.state).collect();
    assert_eq!(
        states,
        [FileState::Missing, FileState::Changed, FileState::Present]
    );
    assert_eq!(db.list(&Filter::default()).unwrap(), [2, 3]);
    assert_eq!(db.totals().unwrap().skipped_files, 2);
}

#[test]
fn files_modified_after_scan_start_are_changed() {
    let f = sample();
    let target = f.root().join("s.falclone");
    let four_days_ago = (chrono::Utc::now() - chrono::Duration::days(4))
        .timestamp_nanos_opt()
        .unwrap();
    let baseline = Baseline::Before(four_days_ago);
    let db = db::import(&f.report(), &target, baseline, &Progress::default()).unwrap();
    assert_eq!(db.list(&Filter::default()).unwrap(), [2]);
}

#[test]
fn trash_contents_are_never_imported() {
    let mut f = Fixture::new();
    f.group("x", &[("a", 1), (".Trash/a", 1)]);
    assert_eq!(f.import().totals().unwrap().groups, 0);
}

#[test]
fn keeps_save_and_reopen() {
    let f = sample();
    let db = f.import();
    let files = db.files(1).unwrap();
    db.keep_only(1, &[files[1].id]).unwrap();
    db.set_keep(&files[2], true).unwrap();
    assert_eq!(db.group(1).unwrap().keeps, 2);
    let copy = f.root().join("내 결과.falclone");
    db.save_as(&copy).unwrap();
    db.save_as(&copy).unwrap(); // 덮어쓰기
    drop(db);
    let db = Db::open(&copy).unwrap();
    let kept: Vec<_> = db.files(1).unwrap().iter().map(|f| f.keep).collect();
    assert_eq!(kept, [false, true, true]);
    assert_eq!(
        db.list(&filter(|f| f.decision = Decision::Decided))
            .unwrap(),
        [1]
    );
    db.keep_only(1, &[]).unwrap();
    assert_eq!(db.totals().unwrap().decided_groups, 0);
}

#[test]
fn failed_or_cancelled_import_leaves_nothing() {
    let f = sample();
    let report = f.report();
    let target = f.root().join("s.falclone");
    let progress = Progress::default();
    progress.cancel.store(true, Ordering::Relaxed);
    let error = db::import(&report, &target, Baseline::ReportTime, &progress)
        .err()
        .unwrap();
    assert!(error.is::<db::Cancelled>());
    assert!(!target.exists());

    let text = std::fs::read(&report).unwrap();
    std::fs::write(&report, &text[..text.len() / 2]).unwrap();
    assert!(db::import(&report, &target, Baseline::ReportTime, &Progress::default()).is_err());
    assert!(!target.exists());
}

#[test]
fn refuses_other_files() {
    let f = sample();
    assert!(Db::open(&f.root().join("없음")).is_err());
    assert!(Db::open(&f.report()).is_err());
}

/// 수정일을 2초 단위로만 적는 디스크에서도 스캔 중에 바뀐 파일을 놓치지 않는다.
#[test]
fn allows_for_coarse_modification_times() {
    let f = sample();
    let modified = |name: &str| {
        let meta = std::fs::metadata(f.root().join(name)).unwrap();
        db::mtime_ns(&meta)
    };
    let started = modified("a/1.txt") + 1_500_000_000;
    let target = f.root().join("s.falclone");
    let baseline = Baseline::Before(started);
    let db = db::import(&f.report(), &target, baseline, &Progress::default()).unwrap();
    assert!(!db.needs_comparison().unwrap());
    let name = falclone::paths::encode(&f.root().join("a/1.txt"));
    let ids = db
        .list(&Filter {
            only_actionable: false,
            ..Default::default()
        })
        .unwrap();
    let file = ids
        .iter()
        .flat_map(|id| db.files(*id).unwrap())
        .find(|f| f.path == name)
        .unwrap();
    assert_eq!(file.state, FileState::Changed);
}
