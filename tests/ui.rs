mod common;

use std::time::Duration;

use common::Fixture;
use eframe::egui::{Key, Vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use falclone::safety::Protection;
use falclone::ui::App;

/// 창 없이 앱을 돌린다.
fn harness(f: &Fixture) -> Harness<'static, Option<App>> {
    let data = f.root().join("data");
    std::fs::create_dir_all(data.join("scans")).unwrap();
    Harness::builder()
        .with_size(Vec2::new(1200.0, 800.0))
        .build_ui_state(
            move |ui, app: &mut Option<App>| {
                let ctx = ui.ctx().clone();
                app.get_or_insert_with(|| {
                    let mut app = App::new(&ctx, data.clone());
                    // macOS의 임시 폴더는 보호하는 시스템 폴더(/private) 안에 있다.
                    app.protection = Protection::only(&[]);
                    app
                })
                .draw(ui);
            },
            None,
        )
}

fn settle(h: &mut Harness<'static, Option<App>>) {
    for _ in 0..200 {
        h.step();
        let app = h.state().as_ref().unwrap();
        if !app.busy() && !app.session.as_ref().is_some_and(|s| s.listing()) {
            h.run_steps(3);
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("작업이 끝나지 않음");
}

fn app<'a>(h: &'a mut Harness<'static, Option<App>>) -> &'a mut App {
    h.state_mut().as_mut().unwrap()
}

fn open(f: &Fixture) -> Harness<'static, Option<App>> {
    let mut h = harness(f);
    h.step();
    let (ctx, report) = (h.ctx.clone(), f.report());
    app(&mut h).open_path(&ctx, &report);
    settle(&mut h);
    h
}

fn sample() -> Fixture {
    let mut f = Fixture::new();
    f.group("aa", &[("a/작은.txt", 1), ("b/작은.txt", 9)])
        .group(
            &"b".repeat(5000),
            &[("a/바다.jpg", 1), ("b/바다.jpg", 2), ("c/바다.jpg", 3)],
        )
        .group(&"c".repeat(300), &[("a/문서.pdf", 1), ("b/문서.pdf", 2)]);
    f
}

#[test]
fn opens_report_and_navigates_with_keyboard() {
    let f = sample();
    let mut h = open(&f);
    h.get_by_label_contains("바다.jpg, 3개");
    let session = app(&mut h).session.as_ref().unwrap();
    assert_eq!(
        (session.ids.as_slice(), session.selected),
        (&[2i64, 3, 1][..], Some(0))
    );
    h.key_press(Key::ArrowDown);
    h.step();
    h.key_press(Key::J);
    h.step();
    h.key_press(Key::J); // 끝에서는 멈춘다
    h.step();
    assert_eq!(app(&mut h).session.as_ref().unwrap().selected, Some(2));
    h.get_by_label_contains("문서.pdf, 2개").click();
    h.step();
    h.step();
    assert_eq!(
        app(&mut h)
            .session
            .as_ref()
            .unwrap()
            .detail
            .as_ref()
            .unwrap()
            .group
            .id,
        3
    );
}

#[test]
fn filters_the_list() {
    let f = sample();
    let mut h = open(&f);
    app(&mut h).session.as_mut().unwrap().filter.extensions = vec!["pdf".into()];
    settle(&mut h);
    assert_eq!(*app(&mut h).session.as_ref().unwrap().ids, vec![3]);
    app(&mut h).session.as_mut().unwrap().filter.text = "없는 이름".into();
    settle(&mut h);
    h.get_by_label("조건에 맞는 묶음이 없습니다.");
    assert!(app(&mut h).session.as_ref().unwrap().detail.is_none());
}

#[test]
fn shows_errors_for_bad_files() {
    let f = sample();
    let mut h = harness(&f);
    h.step();
    let ctx = h.ctx.clone();
    app(&mut h).open_path(&ctx, &f.root().join("없음.json"));
    settle(&mut h);
    h.get_by_label_contains("없는 파일");
}

fn keeps(h: &mut Harness<'static, Option<App>>) -> Vec<bool> {
    let detail = app(h).session.as_ref().unwrap().detail.as_ref().unwrap();
    detail.files.iter().map(|f| f.keep).collect()
}

fn press(h: &mut Harness<'static, Option<App>>, key: Key) {
    h.key_press(key);
    h.step();
    h.step();
}

#[test]
fn chooses_files_with_keyboard() {
    let f = sample();
    let mut h = open(&f);
    press(&mut h, Key::ArrowRight);
    press(&mut h, Key::Space);
    assert_eq!(keeps(&mut h), [false, true, false]);
    assert_eq!(h.query_all_by_label("파일 바다.jpg").count(), 3);
}

#[test]
fn number_keys_enter_and_clear() {
    let f = sample();
    let mut h = open(&f);
    press(&mut h, Key::Num3);
    press(&mut h, Key::Num1);
    assert_eq!(keeps(&mut h), [true, false, true]);
    press(&mut h, Key::X);
    assert_eq!(keeps(&mut h), [false; 3]);
    press(&mut h, Key::ArrowRight);
    press(&mut h, Key::Enter);
    let session = app(&mut h).session.as_ref().unwrap();
    assert_eq!(session.selected, Some(1));
    assert_eq!(session.totals.decided_groups, 1);
    press(&mut h, Key::ArrowUp);
    // 다시 돌아와도 커서 위치(두 번째 파일)만 남기로 되어 있다.
    assert_eq!(keeps(&mut h), [false, true, false]);
}

#[test]
fn typing_in_search_does_not_trigger_shortcuts() {
    let f = sample();
    let mut h = open(&f);
    app(&mut h).session.as_mut().unwrap().focus_search = true;
    h.step();
    h.step();
    press(&mut h, Key::Space);
    press(&mut h, Key::Num1);
    press(&mut h, Key::Enter);
    assert_eq!(keeps(&mut h), [false; 3]);
}

#[test]
fn preview_trash_and_undo() {
    let f = sample();
    let mut h = open(&f);
    app(&mut h).trash = std::sync::Arc::new(falclone::trash::FolderTrash(f.root().join("휴지통")));
    h.get_by_label("자동 고르기…").click();
    h.run_steps(3);
    h.get_by_label("지금 목록의 묶음 3개에 적용").click();
    settle(&mut h);
    assert_eq!(keeps(&mut h), [false, false, true]);

    h.get_by_label("휴지통으로 보내기…").click();
    h.step();
    settle(&mut h);
    h.get_by_label("미리 보기");
    assert!(f.root().join("a/바다.jpg").exists());
    h.get_by_label("4개 파일을 휴지통으로 보내기").click();
    h.step();
    settle(&mut h);
    assert!(!f.root().join("a/바다.jpg").exists() && f.root().join("c/바다.jpg").exists());
    assert!(app(&mut h).session.as_ref().unwrap().ids.is_empty());

    h.get_by_label("되돌리기").click();
    h.step();
    settle(&mut h);
    assert!(f.root().join("a/바다.jpg").exists());
    assert_eq!(app(&mut h).session.as_ref().unwrap().ids.len(), 3);

    h.get_by_label("기록…").click();
    h.run_steps(3);
    h.get_by_label("휴지통 기록");
    h.get_by_label("이 작업의 0개 모두 되돌리기");
}

#[test]
fn shortcuts_are_off_while_a_dialog_is_open() {
    let f = sample();
    let mut h = open(&f);
    h.get_by_label("보호 폴더…").click();
    h.run_steps(3);
    press(&mut h, Key::Space);
    press(&mut h, Key::ArrowDown);
    assert_eq!(keeps(&mut h), [false; 3]);
    assert_eq!(app(&mut h).session.as_ref().unwrap().selected, Some(0));
}

#[test]
fn protected_files_can_be_kept_so_their_copies_can_go() {
    let f = sample();
    let mut h = open(&f);
    app(&mut h).protection = Protection::only(&[f.root().join("a")]);
    press(&mut h, Key::Num1);
    assert_eq!(keeps(&mut h), [true, false, false]);
    let session = app(&mut h).session.as_ref().unwrap();
    assert_eq!(session.totals.decided_groups, 1);
}

#[derive(Debug)]
struct Dropped(std::path::PathBuf);
impl eframe::egui::DroppedFile for Dropped {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

fn drop_file(h: &mut Harness<'static, Option<App>>, path: std::path::PathBuf) {
    h.input_mut()
        .dropped_files
        .push(std::sync::Arc::new(Dropped(path)));
    h.step();
    settle(h);
}

/// 미리 보기 창이 떠 있을 때 다른 결과를 끌어다 놓으면, 확인하지 않은 결과가 정리될 수 있었다.
#[test]
fn dropping_a_result_does_not_swap_what_the_dialog_shows() {
    let f = sample();
    let mut h = open(&f);
    let first = app(&mut h).session.as_ref().unwrap().db.path().to_owned();
    let other = f.root().join("다른.falclone");
    app(&mut h)
        .session
        .as_ref()
        .unwrap()
        .db
        .save_as(&other)
        .unwrap();
    press(&mut h, Key::Num1);
    h.get_by_label("휴지통으로 보내기…").click();
    h.step();
    settle(&mut h);
    h.get_by_label("미리 보기");
    drop_file(&mut h, other.clone());
    assert_eq!(app(&mut h).session.as_ref().unwrap().db.path(), first);
    h.get_by_label("미리 보기");
    // 다른 길로 결과가 바뀌면 창도 닫힌다.
    let ctx = h.ctx.clone();
    app(&mut h).open_path(&ctx, &other);
    h.run_steps(3);
    assert!(h.query_by_label("미리 보기").is_none());
    drop_file(&mut h, first.clone());
    assert_eq!(app(&mut h).session.as_ref().unwrap().db.path(), first);
}

#[test]
fn rules_wait_for_the_filtered_list() {
    let f = sample();
    let mut h = open(&f);
    h.get_by_label("자동 고르기…").click();
    h.run_steps(3);
    h.get_by_label("지금 목록의 묶음 3개에 적용");
    app(&mut h).session.as_mut().unwrap().filter.extensions = vec!["pdf".into()];
    assert!(!app(&mut h).session.as_ref().unwrap().settled());
    settle(&mut h);
    h.get_by_label("지금 목록의 묶음 1개에 적용").click();
    settle(&mut h);
    assert_eq!(
        app(&mut h).session.as_ref().unwrap().totals.decided_groups,
        1
    );
}

/// 다른 곳에서 결과가 바뀌어 숫자가 맞지 않아도 0 아래로 내려가지 않는다.
#[test]
fn clearing_after_a_run_does_not_break_the_count() {
    let f = sample();
    let mut h = open(&f);
    app(&mut h).trash = std::sync::Arc::new(falclone::trash::FolderTrash(f.root().join("휴지통")));
    press(&mut h, Key::Num1);
    let session = app(&mut h).session.as_mut().unwrap();
    for file in &session.db.files(2).unwrap()[1..] {
        session
            .db
            .set_state(file.id, 2, falclone::db::FileState::Trashed)
            .unwrap();
    }
    session.reload().unwrap();
    assert_eq!(session.totals.decided_groups, 0);
    session.clear_keeps().unwrap();
    assert_eq!(session.totals.decided_groups, 0);
}

#[test]
fn a_cancelled_rule_shows_what_was_already_chosen() {
    let f = sample();
    let mut h = open(&f);
    let session = app(&mut h).session.as_mut().unwrap();
    // 규칙이 일부를 고른 뒤 멈춘 것과 같은 상태
    let first = session.db.files(3).unwrap()[0].id;
    session.db.keep_only(3, &[first]).unwrap();
    assert_eq!(session.totals.decided_groups, 0);
    let ctx = h.ctx.clone();
    let broken = f.root().join("망가짐.json");
    std::fs::write(&broken, "{").unwrap();
    app(&mut h).open_path(&ctx, &broken);
    settle(&mut h);
    assert_eq!(
        app(&mut h).session.as_ref().unwrap().totals.decided_groups,
        1
    );
}

#[test]
fn similar_images_are_chosen_by_hand() {
    let f = Fixture::new();
    let folder = f.root().join("사진");
    std::fs::create_dir(&folder).unwrap();
    for (seed, name) in [(1, "가"), (2, "나")] {
        let scene = common::scene(seed, 600, 400);
        for (n, ext) in ["jpg", "png"].iter().enumerate() {
            let path = folder.join(format!("{name}.{ext}"));
            scene.save(&path).unwrap();
            common::set_age(&path, 2 + n as u64);
        }
    }
    let mut h = harness(&f);
    h.step();
    h.get_by_label("비슷한 이미지").click();
    h.run_steps(3);
    let ctx = h.ctx.clone();
    let app_ = app(&mut h);
    app_.settings.picture_min_size = "1KB".into();
    app_.skip = Protection::only(&[]);
    app_.trash = std::sync::Arc::new(falclone::trash::FolderTrash(f.root().join("휴지통")));
    app_.add_root(folder.clone());
    app_.start_scan(&ctx).unwrap();
    settle(&mut h);
    assert_eq!(app(&mut h).session.as_ref().unwrap().ids.len(), 2);
    assert!(h.query_by_label("자동 고르기…").is_none());

    // 추천한 파일을 가리키기만 하고, 엔터로는 고르지 않는다.
    let session = app(&mut h).session.as_ref().unwrap();
    let detail = session.detail.as_ref().unwrap();
    assert_eq!(Some(detail.cursor), detail.recommended);
    assert!(detail.files[detail.cursor].path.ends_with(".png"));
    press(&mut h, Key::Enter);
    let session = app(&mut h).session.as_ref().unwrap();
    assert_eq!(
        (session.selected, session.totals.decided_groups),
        (Some(1), 0)
    );
    press(&mut h, Key::Space);
    assert_eq!(keeps(&mut h).iter().filter(|k| **k).count(), 1);

    h.get_by_label("휴지통으로 보내기…").click();
    h.step();
    settle(&mut h);
    h.get_by_label("1개 파일을 휴지통으로 보내기").click();
    h.step();
    settle(&mut h);
    let left = |name: &str| folder.join(name).exists();
    let gone = [left("가.jpg"), left("나.jpg")];
    assert!(left("가.png") && left("나.png") && gone.contains(&true) && gone.contains(&false));
}

struct LosesHistory(falclone::trash::FolderTrash, std::path::PathBuf);
impl falclone::trash::Trash for LosesHistory {
    fn trash(&self, path: &std::path::Path) -> anyhow::Result<Option<std::path::PathBuf>> {
        let place = self.0.trash(path)?;
        rusqlite::Connection::open(&self.1)?.execute_batch("DROP TABLE item")?;
        Ok(place)
    }
}

/// 도중에 멈춘 이유는 저절로 사라지지 않고, 옮긴 파일 수도 맞게 나온다.
#[test]
fn a_run_that_breaks_midway_stays_on_screen() {
    let f = sample();
    let mut h = open(&f);
    let trash = falclone::trash::FolderTrash(f.root().join("휴지통"));
    let history = f.root().join("data/history.sqlite");
    app(&mut h).trash = std::sync::Arc::new(LosesHistory(trash, history));
    press(&mut h, Key::Num1);
    h.get_by_label("휴지통으로 보내기…").click();
    h.step();
    settle(&mut h);
    h.get_by_label("2개 파일을 휴지통으로 보내기").click();
    h.step();
    settle(&mut h);
    h.get_by_label_contains("1개(5.0 KB)를 휴지통으로 보냈습니다. 오류로 멈췄습니다");
    std::thread::sleep(Duration::from_secs(7));
    h.run_steps(2);
    h.get_by_label_contains("오류로 멈췄습니다");
}

/// 느린 프레임에 키가 몰려도 누른 순서대로, 보고 있던 묶음에 적용한다.
#[test]
fn keys_pressed_in_one_frame_apply_in_order() {
    let f = sample();
    let mut h = open(&f);
    for key in [Key::Num2, Key::Enter, Key::Space, Key::ArrowDown] {
        // `key_press`는 키마다 프레임을 나누므로 직접 넣는다.
        h.input_mut().events.push(eframe::egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        });
    }
    h.step();
    h.step();
    let session = app(&mut h).session.as_ref().unwrap();
    assert_eq!(session.selected, Some(2));
    let kept = |id| -> Vec<bool> {
        let files = session.db.files(id).unwrap();
        files.iter().map(|f| f.keep).collect()
    };
    assert_eq!(kept(2), [false, true, false]);
    assert_eq!(
        kept(3),
        [false, false],
        "아직 보지 못한 묶음에서는 고르지 않는다"
    );
    assert_eq!(kept(1), [false, false]);
}

#[test]
fn enter_works_when_the_first_file_is_gone() {
    let f = sample();
    let report = f.report();
    std::fs::remove_file(f.root().join("a/바다.jpg")).unwrap();
    let mut h = harness(&f);
    h.step();
    let ctx = h.ctx.clone();
    app(&mut h).open_path(&ctx, &report);
    settle(&mut h);
    let session = app(&mut h).session.as_mut().unwrap();
    let n = session.ids.iter().position(|id| *id == 2).unwrap();
    session.select(n).unwrap();
    press(&mut h, Key::Enter);
    let session = app(&mut h).session.as_ref().unwrap();
    let files = session.db.files(2).unwrap();
    assert_eq!(files.iter().position(|f| f.keep), Some(1));
    // 없어진 파일을 가리키고 엔터를 누르면 이유를 알려 준다.
    session.db.keep_only(2, &[]).unwrap();
    let session = app(&mut h).session.as_mut().unwrap();
    session.select(n).unwrap();
    session.focus(0);
    press(&mut h, Key::Enter);
    h.get_by_label_contains("남길 수 없습니다");
}

#[test]
fn missing_recent_results_leave_the_list_when_opened() {
    let f = sample();
    let mut h = harness(&f);
    h.step();
    let gone = f.root().join("옛 결과.falclone");
    app(&mut h).settings.add_recent(&gone);
    h.run_steps(2);
    h.get_by_label("옛 결과").click();
    h.run_steps(3);
    h.get_by_label_contains("없는 파일");
    assert!(app(&mut h).settings.recent.is_empty());
    // 디스크가 빠져 있는 것뿐이면 남겨 둔다.
    let unplugged = f.root().join("빠진 디스크/결과.falclone");
    app(&mut h).settings.add_recent(&unplugged);
    let ctx = h.ctx.clone();
    app(&mut h).open_path(&ctx, &unplugged);
    assert_eq!(app(&mut h).settings.recent, [unplugged]);
}
