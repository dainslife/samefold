//! 미리보기: 화면에 보이는 것만 요청하고, 용량이 정해진 캐시에 담는다.
//!
//! 한 묶음의 파일은 내용이 같으므로 묶음마다 한 번만 만든다.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};

/// 썸네일 긴 변의 픽셀 수
const SIDE: u32 = 512;
const CACHE_BYTES: usize = 96 << 20;
const WORKERS: usize = 2;
const MAX_QUEUE: usize = 16;
/// 이보다 큰 그림은 직접 풀지 않는다(한 번에 약 200MB).
const MAX_PIXELS: u64 = 64_000_000;
/// 압축된 그림 파일의 최대 크기. 디코더가 파일 전체를 읽는 형식이 있다.
const MAX_IMAGE_BYTES: u64 = 128 << 20;
/// 이보다 크면 한 번에 하나씩만 푼다.
const BIG_PIXELS: u64 = 16_000_000;

pub enum Loaded {
    Image {
        image: ColorImage,
        original: Option<[u32; 2]>,
    },
    Text(String),
    None,
}

#[derive(Clone)]
pub enum Preview {
    Image {
        texture: TextureHandle,
        original: Option<[u32; 2]>,
    },
    Text(Arc<str>),
    None,
}

struct Queue {
    jobs: VecDeque<(i64, Vec<PathBuf>)>,
    closed: bool,
}

type Shared = Arc<(Mutex<Queue>, Condvar)>;

pub struct Previews {
    shared: Shared,
    results: Receiver<(i64, Loaded)>,
    pending: HashSet<i64>,
    cache: HashMap<i64, Entry>,
    bytes: usize,
    clock: u64,
}

struct Entry {
    preview: Preview,
    bytes: usize,
    used: u64,
}

impl Previews {
    pub fn new(ctx: &Context) -> Self {
        let shared: Shared = Arc::new((
            Mutex::new(Queue {
                jobs: VecDeque::new(),
                closed: false,
            }),
            Condvar::new(),
        ));
        let (tx, results) = channel();
        for _ in 0..WORKERS {
            let (shared, tx, ctx) = (shared.clone(), tx.clone(), ctx.clone());
            std::thread::spawn(move || worker(shared, tx, ctx));
        }
        Self {
            shared,
            results,
            pending: HashSet::new(),
            cache: HashMap::new(),
            bytes: 0,
            clock: 0,
        }
    }

    /// 완성된 미리보기를 캐시로 옮긴다. 프레임마다 한 번 부른다.
    pub fn poll(&mut self, ctx: &Context) {
        self.clock += 1;
        while let Ok((key, loaded)) = self.results.try_recv() {
            // clear() 뒤에 도착한 이전 결과는 버린다.
            if !self.pending.remove(&key) {
                continue;
            }
            let (preview, bytes) = match loaded {
                Loaded::Image { image, original } => {
                    let bytes = image.pixels().len() * 4;
                    let texture =
                        ctx.load_texture(format!("preview{key}"), image, TextureOptions::LINEAR);
                    (Preview::Image { texture, original }, bytes)
                }
                Loaded::Text(text) => {
                    let bytes = text.len();
                    (Preview::Text(text.into()), bytes)
                }
                Loaded::None => (Preview::None, 0),
            };
            self.bytes += bytes;
            let used = self.clock;
            self.cache.insert(
                key,
                Entry {
                    preview,
                    bytes,
                    used,
                },
            );
        }
        while self.bytes > CACHE_BYTES || self.cache.len() > 4096 {
            let oldest = self
                .cache
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| *k);
            let Some(entry) = oldest.and_then(|k| self.cache.remove(&k)) else {
                break;
            };
            self.bytes -= entry.bytes;
        }
    }

    /// 있으면 돌려주고, 없으면 만들어 달라고 요청한다. `paths`는 처음 요청할 때만 부른다.
    pub fn get(&mut self, key: i64, paths: impl FnOnce() -> Vec<PathBuf>) -> Option<Preview> {
        if let Some(entry) = self.cache.get_mut(&key) {
            entry.used = self.clock;
            return Some(entry.preview.clone());
        }
        if self.pending.insert(key) {
            let mut queue = self.shared.0.lock().unwrap();
            queue.jobs.push_back((key, paths()));
            // 빠르게 넘기면 지나간 요청부터 버린다.
            while queue.jobs.len() > MAX_QUEUE {
                if let Some((old, _)) = queue.jobs.pop_front() {
                    self.pending.remove(&old);
                }
            }
            self.shared.1.notify_one();
        }
        None
    }
}

impl Drop for Previews {
    fn drop(&mut self) {
        let mut queue = self.shared.0.lock().unwrap();
        queue.closed = true;
        queue.jobs.clear();
        self.shared.1.notify_all();
    }
}

fn worker(shared: Shared, tx: Sender<(i64, Loaded)>, ctx: Context) {
    loop {
        let (key, paths) = {
            let mut queue = shared.0.lock().unwrap();
            loop {
                if queue.closed {
                    return;
                }
                // 가장 최근에 보인 것부터
                if let Some(job) = queue.jobs.pop_back() {
                    break job;
                }
                queue = shared.1.wait(queue).unwrap();
            }
        };
        let loaded = paths
            .iter()
            .map(|p| std::panic::catch_unwind(|| load(p)).unwrap_or(Loaded::None))
            .find(|l| !matches!(l, Loaded::None))
            .unwrap_or(Loaded::None);
        if tx.send((key, loaded)).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

pub fn load(path: &Path) -> Loaded {
    let is_file = std::fs::metadata(path).is_ok_and(|m| m.is_file());
    if !is_file {
        return Loaded::None;
    }
    if let Some((image, original)) = decode(path) {
        return to_loaded(image, Some(original));
    }
    if let Some(text) = text_head(path) {
        return Loaded::Text(text);
    }
    #[cfg(target_os = "macos")]
    if let Some(image) = macos::thumbnail(path) {
        return to_loaded(image, None);
    }
    Loaded::None
}

fn to_loaded(image: DynamicImage, original: Option<[u32; 2]>) -> Loaded {
    let rgba = image.into_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Loaded::Image {
        image: ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
        original,
    }
}

fn decode(path: &Path) -> Option<(DynamicImage, [u32; 2])> {
    static BIG: Mutex<()> = Mutex::new(());
    let file = File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_IMAGE_BYTES {
        return None;
    }
    // 확장자는 믿지 않는다. 이름만 .jpg인 큰 파일을 디코더가 통째로 읽을 수 있다.
    let mut reader = ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .ok()?;
    reader.format()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_PIXELS * 4);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_PIXELS || decoder.total_bytes() > MAX_PIXELS * 4 {
        return None;
    }
    let _one_at_a_time =
        (pixels > BIG_PIXELS).then(|| BIG.lock().unwrap_or_else(|e| e.into_inner()));
    let orientation = decoder.orientation().ok();
    let image = DynamicImage::from_decoder(decoder).ok()?;
    let mut small = if width.max(height) > SIDE {
        image.thumbnail(SIDE, SIDE)
    } else {
        image
    };
    if let Some(orientation) = orientation {
        small.apply_orientation(orientation);
    }
    let turned = (small.width() > small.height()) != (width > height) && width != height;
    let original = if turned {
        [height, width]
    } else {
        [width, height]
    };
    Some((small, original))
}

/// 글자로 보이는 파일이면 앞부분을 돌려준다.
fn text_head(path: &Path) -> Option<String> {
    let mut head = Vec::new();
    File::open(path)
        .ok()?
        .take(2048)
        .read_to_end(&mut head)
        .ok()?;
    if head.is_empty() || head.contains(&0) {
        return None;
    }
    let text = match std::str::from_utf8(&head) {
        Ok(text) => text,
        // 글자 중간에서 잘린 경우만 허용한다.
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&head[..e.valid_up_to()]).ok()?,
        Err(_) => return None,
    };
    let odd = text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'));
    (!odd).then(|| text.replace('\t', "    ").replace('\r', ""))
}

/// image 크레이트가 못 읽는 형식(HEIC, RAW, 동영상, PDF 등)은 macOS에 맡긴다.
#[cfg(target_os = "macos")]
pub mod macos {
    use super::*;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    pub fn thumbnail(path: &Path) -> Option<DynamicImage> {
        let dir = std::env::temp_dir().join(format!(
            "falclone-preview-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).ok()?;
        let image = with_sips(path, &dir).or_else(|| with_quick_look(path, &dir));
        let _ = std::fs::remove_dir_all(&dir);
        image
    }

    fn with_sips(path: &Path, dir: &Path) -> Option<DynamicImage> {
        let out = dir.join("sips.png");
        run(Command::new("/usr/bin/sips")
            .args(["-s", "format", "png", "-Z", &SIDE.to_string()])
            .arg(path)
            .arg("--out")
            .arg(&out))?;
        image::open(out).ok()
    }

    fn with_quick_look(path: &Path, dir: &Path) -> Option<DynamicImage> {
        run(Command::new("/usr/bin/qlmanage")
            .args(["-t", "-s", &SIDE.to_string(), "-o"])
            .arg(dir)
            .arg(path))?;
        let png = std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "png"))?;
        image::open(png).ok()
    }

    fn run(command: &mut Command) -> Option<()> {
        let mut child: Child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success().then_some(()),
                Ok(None) if start.elapsed() < Duration::from_secs(10) => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_images_text_and_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("이름만 다른.dat");
        image::RgbImage::from_pixel(2000, 1000, image::Rgb([200, 10, 10]))
            .save_with_format(&png, image::ImageFormat::Png)
            .unwrap();
        match load(&png) {
            Loaded::Image { image, original } => {
                assert_eq!(image.resolution(), [512, 256]);
                assert_eq!(original, Some([2000, 1000]));
            }
            _ => panic!("그림이어야 함"),
        }
        let text = dir.path().join("a.md");
        std::fs::write(&text, "가".repeat(2000)).unwrap();
        assert!(matches!(load(&text), Loaded::Text(t) if t.chars().count() == 682));
        let zeros = dir.path().join("a.bin");
        std::fs::write(&zeros, [0u8; 100]).unwrap();
        assert!(matches!(load(&zeros), Loaded::None) || cfg!(target_os = "macos"));
        // 확장자만 그림인 파일은 풀지 않는다.
        let fake = dir.path().join("a.jpg");
        std::fs::write(&fake, [0u8; 100]).unwrap();
        assert!(decode(&fake).is_none());
        assert!(matches!(load(&dir.path().join("없음")), Loaded::None));
        assert!(matches!(load(dir.path()), Loaded::None));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_reads_heic() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("a.png");
        let heic = dir.path().join("a.heic");
        image::RgbImage::from_pixel(800, 400, image::Rgb([200, 10, 10]))
            .save(&png)
            .unwrap();
        let made = std::process::Command::new("/usr/bin/sips")
            .args(["-s", "format", "heic"])
            .arg(&png)
            .arg("--out")
            .arg(&heic)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(
            matches!(load(&heic), Loaded::Image { image, .. } if image.resolution() == [512, 256])
        );
    }
}
