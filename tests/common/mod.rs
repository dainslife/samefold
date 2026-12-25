#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use falclone::db::{self, Baseline, Db, Progress};
use falclone::paths;
use tempfile::TempDir;

/// 임시 폴더 안에 중복 파일과 fclones 형식 보고서를 만든다.
pub struct Fixture {
    pub dir: TempDir,
    groups: Vec<(u64, Vec<PathBuf>)>,
}

impl Fixture {
    pub fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            groups: vec![],
        }
    }

    pub fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    /// `files`: (상대 경로, 며칠 전에 수정됐는지)
    pub fn group(&mut self, content: &str, files: &[(&str, u64)]) -> &mut Self {
        let mut paths = vec![];
        for (name, days) in files {
            let path = self.root().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
            set_age(&path, *days);
            paths.push(path);
        }
        self.groups.push((content.len() as u64, paths));
        self
    }

    pub fn report(&self) -> PathBuf {
        let groups: Vec<_> = self
            .groups
            .iter()
            .enumerate()
            .map(|(i, (len, files))| {
                let files: Vec<_> = files.iter().map(|p| paths::encode(p)).collect();
                serde_json::json!({"file_len": len, "file_hash": format!("{i:032x}"), "files": files})
            })
            .collect();
        let report = serde_json::json!({
            "header": {"version": "0.35.0", "timestamp": chrono::Local::now().to_rfc3339(),
                "command": ["fclones"], "base_dir": "/", "stats": null},
            "groups": groups,
        });
        let path = self.root().join("report.json");
        std::fs::write(&path, report.to_string()).unwrap();
        path
    }

    pub fn import(&self) -> Db {
        db::import(
            &self.report(),
            &self.root().join("scan.falclone"),
            Baseline::ReportTime,
            &Progress::default(),
        )
        .unwrap()
    }
}

pub fn set_age(path: &Path, days: u64) {
    let time = SystemTime::now() - Duration::from_secs(days * 86400 + 60);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

/// 사진처럼 큰 덩어리와 작은 무늬가 섞인 그림. `seed`가 다르면 전혀 다른 그림이다.
pub fn scene(seed: u32, width: u32, height: u32) -> image::DynamicImage {
    let s = seed as f32;
    let picture = image::RgbImage::from_fn(width, height, |x, y| {
        let (x, y) = (x as f32 / 600.0, y as f32 / 600.0);
        let mut light = 90.0 + 50.0 * (x * (2.0 + s) + s).sin() * (y * 3.0 + s * 2.0).cos();
        for n in 0..12 {
            let n = n as f32;
            let at = |k: f32| ((n * k + s * 7.3).sin() * 43_758.547).fract().abs();
            let far = (x - at(1.7) * 2.0).hypot(y - at(2.9));
            if far < 0.05 + at(4.1) * 0.15 {
                light += 90.0 * (at(5.3) - 0.4);
            }
        }
        let shade = |k: f32| (light + 25.0 * (x * k + y * 2.0 + s).sin()).clamp(0.0, 255.0) as u8;
        image::Rgb([shade(2.0), shade(3.0), shade(5.0)])
    });
    picture.into()
}
