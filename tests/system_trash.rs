//! 운영체제의 진짜 휴지통을 쓰는 테스트. 파일은 모두 임시 폴더에 만든다.
//!
//! Linux에서는 `XDG_DATA_HOME`을 임시 폴더로 바꿔 사용자의 휴지통을 건드리지 않는다.
//! macOS는 휴지통 위치를 바꿀 수 없으므로 평소에는 건너뛰고 CI에서만 실행한다.

mod common;

use common::Fixture;
use falclone::cleanup;
use falclone::db::Progress;
use falclone::history::{History, ItemState};
use falclone::safety::Protection;
use falclone::trash::SystemTrash;

#[test]
#[cfg_attr(target_os = "macos", ignore = "사용자의 휴지통을 쓰므로 CI에서만")]
fn trashes_and_restores_with_the_system_trash() {
    let mut f = Fixture::new();
    f.group(
        "시스템",
        &[
            ("원본/사진 % 1.txt", 1),
            ("가/사진 % 1.txt", 2),
            ("나/사진 % 1.txt", 3),
        ],
    );
    if cfg!(target_os = "linux") {
        // SAFETY: 이 파일의 테스트는 하나뿐이라 다른 스레드가 환경 변수를 읽지 않는다.
        unsafe { std::env::set_var("XDG_DATA_HOME", f.root().join("xdg")) };
        std::fs::create_dir_all(f.root().join("xdg")).unwrap();
    }
    let db = f.import();
    let history = History::open(&f.root()).unwrap();
    let files = db.files(1).unwrap();
    db.keep_only(1, &[files[0].id]).unwrap();
    let protection = Protection::only(&[]);
    let progress = Progress::default();
    assert_eq!(
        cleanup::plan(&db, &SystemTrash, &protection, &progress)
            .unwrap()
            .files,
        2
    );
    let done = cleanup::execute(&db, &history, &SystemTrash, &protection, &progress).unwrap();
    assert_eq!((done.files, done.failed), (2, 0), "{:?}", done.errors);

    let items = history.item_ids(done.run.unwrap()).unwrap();
    for id in &items {
        let item = history.item(*id).unwrap();
        assert_eq!(item.state, ItemState::Trashed);
        let place = falclone::paths::decode(&item.trash_path.expect("휴지통 경로")).unwrap();
        assert!(place.exists(), "{}", place.display());
        // 휴지통 위치를 바꿨어도(XDG_DATA_HOME) 다음 스캔에서 빠진다.
        assert!(falclone::paths::in_trash(&falclone::paths::encode(&place)));
        assert!(!falclone::paths::decode(&item.original).unwrap().exists());
    }
    let back = cleanup::restore(&history, &SystemTrash, &items, &progress).unwrap();
    assert_eq!((back.files, back.failed), (2, 0), "{:?}", back.errors);
    assert_eq!(
        std::fs::read_to_string(f.root().join("가/사진 % 1.txt")).unwrap(),
        "시스템"
    );
    if cfg!(target_os = "linux") {
        let info = f.root().join("xdg/Trash/info");
        assert_eq!(std::fs::read_dir(info).unwrap().count(), 0);
    }
}
