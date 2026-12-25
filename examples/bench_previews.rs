//! 미리보기 측정: `cargo run --release --example bench_previews -- <파일>...`
//! macOS 기능이나 ffmpeg를 부르는 형식에서 파일마다 걸린 시간을 본다.

use std::path::Path;
use std::time::Instant;

use falclone::previews::{Loaded, load};

fn main() {
    for name in std::env::args().skip(1) {
        let start = Instant::now();
        let result = match load(Path::new(&name)) {
            Loaded::Image { image, original } => {
                format!("그림 {:?}, 원본 {original:?}", image.resolution())
            }
            Loaded::Text(text) => format!("글자 {}자", text.chars().count()),
            Loaded::None => "없음".to_owned(),
        };
        println!("{:>8.0?}  {name}: {result}", start.elapsed());
    }
}
