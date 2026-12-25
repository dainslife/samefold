mod common;

use std::path::{Path, PathBuf};

use anyhow::bail;
use common::Fixture;
use falclone::cleanup::{self, Executed};
use falclone::db::{Db, FileState, Filter, Progress};
use falclone::history::{History, ItemState};
use falclone::rules::{Age, Rule};
use falclone::safety::{Protection, Skip};
use falclone::trash::{FolderTrash, Trash};

struct Setup {
    f: Fixture,
    db: Db,
    history: History,
    trash: FolderTrash,
}

fn setup(f: Fixture) -> Setup {
    let db = f.import();
    let history = History::open(&f.root()).unwrap();
    let trash = FolderTrash(f.root().join("휴지통"));
    Setup {
        f,
        db,
        history,
        trash,
    }
}

impl Setup {
    fn keep(&self, group: i64, numbers: &[usize]) {
        let files = self.db.files(group).unwrap();
        let ids: Vec<_> = numbers.iter().map(|n| files[*n].id).collect();
        self.db.keep_only(group, &ids).unwrap();
    }

    fn plan(&self, protection: &Protection) -> cleanup::Plan {
        cleanup::plan(&self.db, protection, &Progress::default()).unwrap()
    }

    fn execute(&self, protection: &Protection) -> Executed {
        let progress = Progress::default();
        cleanup::execute(&self.db, &self.history, &self.trash, protection, &progress).unwrap()
    }

    fn exists(&self, name: &str) -> bool {
        self.f.root().join(name).exists()
    }
}

fn open() -> Protection {
    Protection::only(&[])
}

fn sample() -> Fixture {
    let mut f = Fixture::new();
    f.group("하나", &[("a/1", 1), ("b/1", 2), ("c/1", 3)])
        .group("둘", &[("a/이름\n둘\\", 1), ("b/2", 2)])
        .group("셋", &[("a/3", 1), ("b/3", 2)]);
    f
}

#[test]
fn trashes_everything_but_the_kept_and_restores() {
    let s = setup(sample());
    s.keep(1, &[1]);
    s.keep(2, &[1]);
    let plan = s.plan(&open());
    assert_eq!((plan.files, plan.bytes, plan.rows()), (3, 6 + 6 + 3, 3));
    assert!(s.exists("a/1"), "미리 보기는 아무것도 옮기지 않는다");

    let done = s.execute(&open());
    assert_eq!((done.files, done.skipped, done.failed), (3, 0, 0));
    assert!(!s.exists("a/1") && s.exists("b/1") && !s.exists("c/1"));
    assert!(!s.exists("a/이름\n둘\\") && s.exists("b/2"));
    assert!(
        s.exists("a/3") && s.exists("b/3"),
        "고르지 않은 묶음은 그대로"
    );
    assert_eq!(s.db.list(&Filter::default()).unwrap(), [3]);

    let run = &s.history.runs().unwrap()[0];
    assert_eq!((run.trashed, run.trashed_bytes), (3, 15));
    let items = s.history.item_ids(run.id).unwrap();
    let item = s.history.item(items[0]).unwrap();
    assert_eq!(
        item.original,
        falclone::paths::encode(&s.f.root().join("a/1"))
    );
    assert!(PathBuf::from(item.trash_path.unwrap()).exists());

    // 원래 폴더가 없어졌어도 되돌린다.
    std::fs::remove_dir(s.f.root().join("c")).unwrap();
    let back = cleanup::restore(&s.history, &s.trash, &items, &Progress::default()).unwrap();
    assert_eq!((back.files, back.failed), (3, 0));
    assert!(s.exists("a/1") && s.exists("c/1") && s.exists("a/이름\n둘\\"));
    assert_eq!(s.db.list(&Filter::default()).unwrap().len(), 3);
    let run = &s.history.runs().unwrap()[0];
    assert_eq!((run.trashed, run.restored), (0, 3));
    // 두 번 되돌려도 아무 일도 없다.
    let again = cleanup::restore(&s.history, &s.trash, &items, &Progress::default()).unwrap();
    assert_eq!((again.files, again.failed), (0, 0));
}

#[test]
fn never_removes_the_last_copy() {
    let s = setup(sample());
    s.keep(1, &[0]);
    s.keep(2, &[0]);
    assert_eq!(s.plan(&open()).files, 3);
    // 계획을 세운 뒤 남길 파일이 없어지거나 바뀌면 나머지를 보내지 않는다.
    std::fs::remove_file(s.f.root().join("a/1")).unwrap();
    std::fs::write(s.f.root().join("a/이름\n둘\\"), "바뀐 내용").unwrap();
    let done = s.execute(&open());
    assert_eq!((done.files, done.skipped), (0, 3));
    assert!(s.exists("b/1") && s.exists("c/1") && s.exists("b/2"));
    assert!(s.history.runs().unwrap().is_empty());
    let plan = s.plan(&open());
    assert_eq!(plan.skipped, [(Skip::NoKeeper, 3)]);
}

#[test]
fn skips_files_that_changed_after_the_preview() {
    let s = setup(sample());
    s.keep(1, &[0]);
    s.plan(&open());
    // 크기는 같고 수정일만 다름
    std::fs::write(s.f.root().join("b/1"), "HANA66").unwrap();
    std::fs::remove_file(s.f.root().join("c/1")).unwrap();
    let done = s.execute(&open());
    assert_eq!((done.files, done.skipped), (0, 2));
    assert!(s.exists("b/1"));
    let states: Vec<_> = s.db.files(1).unwrap().iter().map(|f| f.state).collect();
    assert_eq!(
        states,
        [FileState::Present, FileState::Changed, FileState::Missing]
    );
}

#[test]
fn hard_links_and_symlinked_folders_are_the_same_file() {
    let mut f = sample();
    let root = f.root();
    f.group("링크", &[("원본/x", 1), ("하드/x", 1), ("심볼릭/x", 1)]);
    let report = f.report();
    std::fs::remove_file(root.join("하드/x")).unwrap();
    std::fs::hard_link(root.join("원본/x"), root.join("하드/x")).unwrap();
    std::fs::remove_dir_all(root.join("심볼릭")).unwrap();
    std::os::unix::fs::symlink(root.join("원본"), root.join("심볼릭")).unwrap();
    let target = root.join("s.falclone");
    let baseline = falclone::db::Baseline::ReportTime;
    let db = falclone::db::import(&report, &target, baseline, &Progress::default()).unwrap();
    let files = db.files(4).unwrap();
    db.keep_only(4, &[files[0].id]).unwrap();
    let plan = cleanup::plan(&db, &open(), &Progress::default()).unwrap();
    assert_eq!((plan.files, plan.skipped), (0, vec![(Skip::SameFile, 2)]));
}

#[test]
fn protected_folders_are_left_alone() {
    let s = setup(sample());
    s.keep(1, &[0]);
    let protection = Protection::only(&[s.f.root().join("b")]);
    let plan = s.plan(&protection);
    assert_eq!((plan.files, plan.skipped), (1, vec![(Skip::Protected, 1)]));
    // 계획을 세운 뒤에 보호해도 막는다.
    let protection = Protection::only(&[s.f.root().join("b"), s.f.root().join("c")]);
    assert_eq!(s.execute(&protection).files, 0);
    assert!(s.exists("b/1") && s.exists("c/1"));
}

#[test]
fn choice_changed_after_the_preview_wins() {
    let s = setup(sample());
    s.keep(1, &[0]);
    s.plan(&open());
    s.keep(1, &[0, 1, 2]);
    assert_eq!(s.execute(&open()).files, 0);
    s.keep(1, &[]);
    assert_eq!(s.execute(&open()).files, 0);
}

struct Broken;
impl Trash for Broken {
    fn trash(&self, _: &Path) -> anyhow::Result<Option<PathBuf>> {
        bail!("휴지통 없음")
    }
}

#[test]
fn records_failures_without_touching_files() {
    let s = setup(sample());
    s.keep(3, &[0]);
    s.plan(&open());
    let progress = Progress::default();
    let done = cleanup::execute(&s.db, &s.history, &Broken, &open(), &progress).unwrap();
    assert_eq!((done.files, done.failed, done.errors.len()), (0, 1, 1));
    assert!(s.exists("b/3"));
    assert_eq!(s.db.files(3).unwrap()[1].state, FileState::Present);
    let run = done.run.unwrap();
    let item = s.history.item(s.history.item_ids(run).unwrap()[0]).unwrap();
    assert_eq!(
        (item.state, item.error.as_deref()),
        (ItemState::Failed, Some("휴지통 없음"))
    );
}

#[test]
fn restore_never_overwrites() {
    let s = setup(sample());
    s.keep(3, &[0]);
    s.plan(&open());
    let run = s.execute(&open()).run.unwrap();
    std::fs::write(s.f.root().join("b/3"), "새 파일").unwrap();
    let items = s.history.item_ids(run).unwrap();
    let back = cleanup::restore(&s.history, &s.trash, &items, &Progress::default()).unwrap();
    assert_eq!((back.files, back.failed), (0, 1));
    assert_eq!(
        std::fs::read_to_string(s.f.root().join("b/3")).unwrap(),
        "새 파일"
    );
    assert!(s.exists("휴지통/3"));
    // 휴지통의 파일이 다른 것으로 바뀌었으면 되돌리지 않는다.
    std::fs::remove_file(s.f.root().join("b/3")).unwrap();
    std::fs::write(s.f.root().join("휴지통/3"), "엉뚱한 파일").unwrap();
    let back = cleanup::restore(&s.history, &s.trash, &items, &Progress::default()).unwrap();
    assert_eq!((back.files, back.failed), (0, 1));
    assert!(back.errors[0].contains("기록과 다름"));
}

#[test]
fn same_names_do_not_collide_in_trash() {
    let mut f = Fixture::new();
    f.group("가", &[("a/n", 1), ("b/n", 1), ("c/n", 1), ("d/n", 1)]);
    let s = setup(f);
    s.keep(1, &[3]);
    s.plan(&open());
    assert_eq!(s.execute(&open()).files, 3);
    assert_eq!(
        std::fs::read_dir(s.f.root().join("휴지통"))
            .unwrap()
            .count(),
        3
    );
}

#[test]
fn rules() {
    let s = setup(sample());
    let root = s.f.root();
    let apply = |rule: Rule| {
        let ids = s.db.list(&Filter::default()).unwrap();
        let applied = rule.apply(&s.db, &ids, &Progress::default()).unwrap();
        let kept: Vec<_> = (1..=3)
            .map(|g| s.db.files(g).unwrap().iter().position(|f| f.keep))
            .collect();
        (applied.chosen, kept)
    };
    // 이미 고른 묶음은 그대로 둔다.
    s.keep(3, &[0]);
    assert_eq!(apply(Rule::default()), (2, vec![Some(2), Some(1), Some(0)]));
    let newest = Rule {
        age: Age::Newest,
        overwrite: true,
        ..Default::default()
    };
    assert_eq!(apply(newest), (3, vec![Some(0), Some(0), Some(0)]));
    let preferred = Rule {
        preferred: vec![root.join("없음"), root.join("b"), root.join("c")],
        overwrite: true,
        ..Default::default()
    };
    assert_eq!(apply(preferred), (3, vec![Some(1), Some(1), Some(1)]));
    for group in 1..=3 {
        s.keep(group, &[]);
    }
    let only = Rule {
        preferred: vec![root.join("c")],
        only_preferred: true,
        ..Default::default()
    };
    assert_eq!(apply(only), (1, vec![Some(2), None, None]));
}

/// 보고서는 같다고 하지만 내용이 다른 파일(`fclones --transform`이나 약한 해시)
#[test]
fn foreign_reports_are_compared_byte_by_byte() {
    let mut f = Fixture::new();
    f.group("같은 내용", &[("a/1", 1), ("b/1", 2), ("c/1", 3)]);
    std::fs::write(f.root().join("b/1"), "다른 내용").unwrap();
    common::set_age(&f.root().join("b/1"), 2);
    let s = setup(f);
    s.keep(1, &[0]);
    assert_eq!(s.plan(&open()).files, 2);
    let done = s.execute(&open());
    assert_eq!((done.files, done.skipped), (1, 1));
    assert!(s.exists("b/1") && !s.exists("c/1"));
}

/// 같은 폴더가 두 곳에 연결된 것처럼, 옮기면 남길 파일도 함께 사라지는 휴지통
struct Mirror {
    inner: FolderTrash,
    keeper: PathBuf,
}
impl Trash for Mirror {
    fn trash(&self, path: &Path) -> anyhow::Result<Option<PathBuf>> {
        let place = self.inner.trash(path)?;
        std::fs::rename(&self.keeper, self.keeper.with_extension("사라짐"))?;
        Ok(place)
    }
}

#[test]
fn puts_the_file_back_when_the_kept_one_vanishes_too() {
    let s = setup(sample());
    s.keep(1, &[0]);
    s.keep(3, &[0]);
    s.plan(&open());
    let trash = Mirror {
        inner: FolderTrash(s.f.root().join("휴지통")),
        keeper: s.f.root().join("a/1"),
    };
    let progress = Progress::default();
    let done = cleanup::execute(&s.db, &s.history, &trash, &open(), &progress).unwrap();
    assert_eq!((done.files, done.failed, done.cancelled), (0, 1, true));
    assert!(done.errors[0].contains("원래 자리로 되돌렸습니다"));
    // 되돌렸고, 나머지는 시작하지 않았다.
    assert!(s.exists("b/1") && s.exists("c/1") && s.exists("b/3"));
    let items = s.history.item_ids(done.run.unwrap()).unwrap();
    assert_eq!(items.len(), 1);
    let item = s.history.item(items[0]).unwrap();
    assert_eq!(item.state, ItemState::Restored);
}

#[test]
fn protection_follows_links_connected_later() {
    let s = setup(sample());
    let root = s.f.root();
    let link = root.join("연결");
    let protection = Protection::only(std::slice::from_ref(&link));
    s.keep(1, &[0]);
    assert_eq!(s.plan(&protection).files, 2);
    std::os::unix::fs::symlink(root.join("b"), &link).unwrap();
    // 계획을 세운 뒤에 연결되어도 막는다.
    assert_eq!(s.execute(&protection).files, 1);
    assert!(s.exists("b/1") && !s.exists("c/1"));
}

/// 파일을 지우거나 덮어쓰는 코드는 앱이 직접 만든 파일을 다루는 아래 자리에만 있다.
/// 여기에 걸리면, 사용자 파일에 닿을 수 없는지 확인한 뒤에만 숫자를 고친다.
#[test]
fn code_that_can_destroy_files_is_only_where_we_know_it() {
    const RISKY: &[&str] = &[
        "remove_file",
        "remove_dir",
        "unlink",
        "fs::rename",
        "fs::write",
        "File::create",
        "File::options",
        "OpenOptions",
        "set_len",
        "trash::delete",
        "\"rm\"",
    ];
    const KNOWN: &[(&str, usize)] = &[
        ("src/db.rs", 3),       // 만들다 만 결과 파일, 저장용 임시 파일
        ("src/previews.rs", 1), // 미리보기를 만드는 임시 폴더
        ("src/scan.rs", 1),     // 스캔 중의 임시 보고서
        ("src/settings.rs", 3), // 설정 파일
        ("src/trash.rs", 3),    // 휴지통으로 옮기기, 되돌리기, 휴지통의 정보 파일
    ];
    fn visit(folder: &Path, found: &mut Vec<(String, usize)>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, found);
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let code = text.split("#[cfg(test)]\nmod tests").next().unwrap();
            let count = RISKY.iter().map(|r| code.matches(r).count()).sum();
            if count > 0 {
                let name = path.strip_prefix(env!("CARGO_MANIFEST_DIR")).unwrap();
                found.push((name.display().to_string(), count));
            }
        }
    }
    let mut found = vec![];
    visit(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    found.sort();
    let known: Vec<_> = KNOWN.iter().map(|(n, c)| ((*n).to_owned(), *c)).collect();
    assert_eq!(found, known);
}
