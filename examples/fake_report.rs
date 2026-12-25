//! 대용량 측정용 가짜 데이터: `cargo run --release --example fake_report -- <새 폴더> <묶음 수>`
//! 크기만 있는 빈(sparse) 파일을 만들고, fclones 0.35.0과 같은 형식의 보고서를 쓴다.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(dir), Some(groups)) = (args.next(), args.next()) else {
        anyhow::bail!("사용법: fake_report <새 폴더> <묶음 수>");
    };
    let groups: u64 = groups.parse()?;
    fs::create_dir(&dir)?;
    let dir = PathBuf::from(dir).canonicalize()?;
    let exts = ["jpg", "mp4", "pdf", "txt", "heic", "zip", "mp3"];

    let threads = std::thread::available_parallelism()?.get() as u64;
    std::thread::scope(|scope| {
        for t in 0..threads {
            let dir = &dir;
            scope.spawn(move || {
                for g in (t..groups).step_by(threads as usize) {
                    for path in paths(dir, g, &exts) {
                        fs::create_dir_all(path.parent().unwrap()).unwrap();
                        File::create(&path)
                            .unwrap()
                            .set_len(size(groups, g))
                            .unwrap();
                    }
                }
            });
        }
    });

    let mut out = BufWriter::new(File::create(dir.join("report.json"))?);
    let timestamp = (chrono::Local::now() + chrono::Duration::seconds(1)).to_rfc3339();
    write!(
        out,
        "{{\n  \"header\": {{\n    \"version\": \"0.35.0\",\n    \"timestamp\": \"{timestamp}\",\n    \
         \"command\": [\"fake\"],\n    \"base_dir\": \"/\",\n    \"stats\": null\n  }},\n  \"groups\": ["
    )?;
    for g in 0..groups {
        let files: Vec<_> = paths(&dir, g, &exts)
            .iter()
            .map(|p| falclone::paths::encode(p))
            .collect();
        let group = serde_json::json!({
            "file_len": size(groups, g), "file_hash": format!("{g:032x}"), "files": files });
        let comma = if g == 0 { "" } else { "," };
        write!(out, "{comma}\n{}", serde_json::to_string_pretty(&group)?)?;
    }
    write!(out, "\n  ]\n}}")?;
    out.flush()?;
    println!("{}", dir.join("report.json").display());
    Ok(())
}

fn size(groups: u64, g: u64) -> u64 {
    (groups - g) * 1009 + 1
}

/// 묶음마다 2~4개
fn paths(dir: &std::path::Path, g: u64, exts: &[&str]) -> Vec<PathBuf> {
    let ext = exts[(g % exts.len() as u64) as usize];
    (0..2 + g % 3)
        .map(|n| {
            dir.join(format!(
                "보관함 {n}/{:03}/여름 휴가 사진 {g:07}.{ext}",
                g / 1000
            ))
        })
        .collect()
}
