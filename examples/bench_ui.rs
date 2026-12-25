//! 화면 측정: `cargo run --release --example bench_ui -- <결과.falclone 또는 report.json>`
//! 창 없이 앱을 그리며 프레임마다 걸린 CPU 시간을 잰다(GPU로 보내는 시간은 빠짐).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Event, Key, Modifiers, MouseWheelUnit, Pos2, RawInput, Rect, Vec2};
use falclone::trash::FolderTrash;
use falclone::ui::App;

struct Bench {
    ctx: egui::Context,
    app: App,
    time: f64,
}

impl Bench {
    fn frame(&mut self, events: Vec<Event>) -> Duration {
        self.time += 1.0 / 60.0;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1440.0, 900.0))),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        let start = Instant::now();
        let mut output = self.ctx.run_ui(input, |ui| self.app.draw(ui));
        let shapes = std::mem::take(&mut output.shapes);
        let meshes = self.ctx.tessellate(shapes, output.pixels_per_point);
        let elapsed = start.elapsed();
        output.textures_delta.clear();
        std::hint::black_box(meshes);
        elapsed
    }

    fn measure(&mut self, name: &str, frames: usize, mut event: impl FnMut(usize) -> Vec<Event>) {
        let mut times: Vec<_> = (0..frames).map(|n| self.frame(event(n))).collect();
        times.sort();
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        println!(
            "{name:<22} 중앙값 {:>6.2} ms · 99% {:>6.2} ms · 최대 {:>6.2} ms",
            ms(times[frames / 2]),
            ms(times[frames * 99 / 100]),
            ms(times[frames - 1])
        );
    }
}

fn wheel(delta: f32) -> Vec<Event> {
    vec![Event::MouseWheel {
        source: egui::MouseWheelSource::Wheel,
        unit: MouseWheelUnit::Point,
        delta: Vec2::new(0.0, delta),
        phase: egui::TouchPhase::Move,
        modifiers: Modifiers::NONE,
    }]
}

fn key(key: Key) -> Vec<Event> {
    [true, false]
        .map(|pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        })
        .into()
}

fn main() -> anyhow::Result<()> {
    let path = PathBuf::from(std::env::args().nth(1).expect("결과 파일 경로"));
    let data = std::env::temp_dir().join(format!("falclone-bench-{}", std::process::id()));
    std::fs::create_dir_all(data.join("scans"))?;
    let ctx = egui::Context::default();
    let app = App::new(
        &ctx,
        data.clone(),
        Arc::new(FolderTrash(data.join("휴지통"))),
    );
    let mut bench = Bench {
        ctx,
        app,
        time: 0.0,
    };
    bench.frame(vec![]);

    let start = Instant::now();
    let ctx = bench.ctx.clone();
    bench.app.open_path(&ctx, &path);
    while bench.app.busy() || bench.app.session.is_none() {
        bench.frame(vec![]);
        std::thread::sleep(Duration::from_millis(5));
    }
    println!("열어서 첫 화면까지       {:.2?}", start.elapsed());

    bench.frame(vec![Event::PointerMoved(Pos2::new(150.0, 500.0))]);
    bench.measure("천천히 스크롤", 1000, |_| wheel(-40.0));
    bench.measure("빠르게 스크롤", 1000, |_| wheel(-5000.0));
    bench.measure("맨 끝↔맨 앞 이동", 400, |n| {
        key(if n % 2 == 0 { Key::End } else { Key::Home })
    });
    bench.measure("다음 묶음 반복", 1000, |_| key(Key::ArrowDown));
    bench.measure("고르고 다음 반복", 1000, |_| key(Key::Enter));

    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines().filter(|l| l.starts_with("VmHWM")) {
        println!("최대 메모리 {line}");
    }
    drop(bench);
    std::fs::remove_dir_all(data)?;
    Ok(())
}
