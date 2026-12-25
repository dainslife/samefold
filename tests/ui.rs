mod common;

use std::time::Duration;

use common::Fixture;
use eframe::egui::{Key, Vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use samefold::ui::App;

/// 창 없이 앱을 돌린다.
fn harness(f: &Fixture) -> Harness<'static, Option<App>> {
    let data = f.root().join("data");
    std::fs::create_dir_all(data.join("scans")).unwrap();
    Harness::builder()
        .with_size(Vec2::new(1200.0, 800.0))
        .build_ui_state(
            move |ui, app: &mut Option<App>| {
                let ctx = ui.ctx().clone();
                app.get_or_insert_with(|| App::new(&ctx, data.clone()))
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
    h.get_by_label_contains("보고서를 열 수 없음");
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
