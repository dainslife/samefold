//! 미리보기: 화면에 보이는 것만 요청하고, 용량이 정해진 캐시에 담는다.
//!
//! 한 묶음의 파일은 내용이 같으므로 묶음마다 한 번만 만든다.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};

use crate::format;

/// 썸네일 긴 변의 픽셀 수
const SIDE: u32 = 512;
const CACHE_BYTES: usize = 96 << 20;
const WORKERS: usize = 2;
const MAX_QUEUE: usize = 16;
/// 이보다 큰 그림은 직접 풀지 않는다(한 번에 약 200MB).
const MAX_PIXELS: u64 = 64_000_000;
/// 압축된 그림 파일의 최대 크기. 디코더가 파일 전체를 읽는 형식이 있다.
const MAX_IMAGE_BYTES: u64 = 128 << 20;
/// 여러 스레드가 동시에 풀고 있는 그림의 화소 수를 더한 값의 상한
const PIXELS_AT_ONCE: u64 = 64_000_000;

/// 다른 프로그램을 기다리는 시간. 느린 CI 기기에서도 성공할 때는 0.7초 안에 끝났다.
const TIME_LIMIT: Duration = Duration::from_secs(5);

/// 임시 폴더 이름에 쓰는 번호
static NEXT: AtomicU64 = AtomicU64::new(0);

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
    let raw = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(format::is_raw);
    if !raw && let Some((image, original)) = decode(path) {
        return to_loaded(image, Some(original));
    }
    if let Some(text) = text_head(path) {
        return Loaded::Text(text);
    }
    // RAW를 풀 수 없으면 안에 든 작은 미리보기라도 보여 준다. 원본 크기는 알 수 없다.
    let image = external(path).or_else(|| Some(decode(path).filter(|_| raw)?.0));
    image.map_or(Loaded::None, |image| to_loaded(image, None))
}

/// 비슷한 이미지를 찾을 때 쓰는 작은 그림과 원본 크기(알 수 있을 때)
pub fn thumbnail(path: &Path) -> Option<(DynamicImage, Option<[u32; 2]>)> {
    let raw = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(format::is_raw);
    if !raw && let Some((image, original)) = decode(path) {
        return Some((image, Some(original)));
    }
    #[cfg(target_os = "macos")]
    return in_temp_dir(|dir| macos::with_sips(path, dir)).map(|image| {
        // 묶을 때 해상도가 높은 것을 기준으로 삼으므로 여기서 알아 둔다.
        let size = crate::photo::system_size(path).map(|[w, h]| {
            let turned = (w > h) != (image.width() > image.height()) && w != h;
            if turned { [h, w] } else { [w, h] }
        });
        (image, size)
    });
    #[cfg(not(target_os = "macos"))]
    None
}

/// image 크레이트가 못 읽는 형식은 다른 프로그램으로 그림을 만든다.
/// macOS 기능을 먼저 쓰고, 동영상은 ffmpeg가 설치되어 있을 때만 ffmpeg로도 해 본다.
fn external(path: &Path) -> Option<DynamicImage> {
    let extension = path.extension().and_then(|e| e.to_str())?;
    #[cfg(target_os = "macos")]
    if let Some(tool) = format::mac_tool(extension)
        && let Some(image) = in_temp_dir(|dir| macos::thumbnail(tool, path, dir))
    {
        return Some(image);
    }
    let ffmpeg = find_ffmpeg().filter(|_| format::is_video(extension))?;
    in_temp_dir(|dir| video_frame(ffmpeg, path, dir))
}

/// 새 임시 폴더를 만들어 쓰고 지운다.
fn in_temp_dir<T>(work: impl FnOnce(&Path) -> Option<T>) -> Option<T> {
    let dir = std::env::temp_dir().join(format!(
        "falclone-preview-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&dir).ok()?;
    let result = work(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// 설치된 ffmpeg. 앱에 넣어 배포하지 않는다.
fn find_ffmpeg() -> Option<&'static Path> {
    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            let path = std::env::var_os("PATH").unwrap_or_default();
            std::env::split_paths(&path)
                // Finder에서 연 앱은 셸의 PATH를 물려받지 않는다.
                .chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from))
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("ffmpeg"))
                .find(|file| file.is_file())
        })
        .as_deref()
}

/// 동영상의 한 장면. 첫 장면은 검은 화면인 경우가 많아 1초 지점을 먼저 본다.
fn video_frame(ffmpeg: &Path, path: &Path, dir: &Path) -> Option<DynamicImage> {
    let out = dir.join("frame.png");
    let mut input = OsString::from("file:");
    input.push(path);
    let scale =
        format!("scale=w='min({SIDE},iw)':h='min({SIDE},ih)':force_original_aspect_ratio=decrease");
    ["1", "0"].into_iter().find_map(|second| {
        run(Command::new(ffmpeg)
            // 재생 목록 형식이라도 네트워크에는 접속하지 않게 한다.
            .args([
                "-v",
                "error",
                "-nostdin",
                "-y",
                "-protocol_whitelist",
                "file",
            ])
            .args(["-threads", "1", "-ss", second, "-i"])
            .arg(&input)
            .args(["-map", "0:V:0", "-frames:v", "1", "-vf", &scale])
            .arg(&out))?;
        // 1초보다 짧으면 ffmpeg는 성공으로 끝나지만 파일이 없다.
        image::open(&out).ok()
    })
}

/// 정해진 시간 안에 성공으로 끝나야 한다. 넘으면 그 프로그램이 띄운 것까지 끝낸다.
fn run(command: &mut Command) -> Option<()> {
    let mut child = command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success().then_some(()),
            Ok(None) if start.elapsed() < TIME_LIMIT => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                if let Some(group) = rustix::process::Pid::from_raw(child.id() as i32) {
                    let _ =
                        rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
                }
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn to_loaded(image: DynamicImage, original: Option<[u32; 2]>) -> Loaded {
    let rgba = image.into_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Loaded::Image {
        image: ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
        original,
    }
}

/// 큰 그림을 동시에 여러 장 풀어 메모리를 다 쓰지 않게 한다.
struct Budget(u64);

static IN_USE: Mutex<u64> = Mutex::new(0);
static FREED: Condvar = Condvar::new();

impl Budget {
    fn take(pixels: u64) -> Self {
        let mut used = IN_USE.lock().unwrap();
        while *used + pixels > PIXELS_AT_ONCE {
            used = FREED.wait(used).unwrap();
        }
        *used += pixels;
        Self(pixels)
    }
}

impl Drop for Budget {
    fn drop(&mut self) {
        *IN_USE.lock().unwrap() -= self.0;
        FREED.notify_all();
    }
}

fn decode(path: &Path) -> Option<(DynamicImage, [u32; 2])> {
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
    let _budget = Budget::take(pixels);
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

/// macOS에 들어 있는 기능(HEIC, RAW, 동영상, PDF 등)
#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use crate::format::MacTool;

    pub fn thumbnail(tool: MacTool, path: &Path, dir: &Path) -> Option<DynamicImage> {
        match tool {
            MacTool::Sips => with_sips(path, dir),
            MacTool::QuickLook => with_quick_look(path, dir),
        }
    }

    pub fn with_sips(path: &Path, dir: &Path) -> Option<DynamicImage> {
        let out = dir.join("sips.png");
        run(Command::new("/usr/bin/sips")
            .args(["-s", "format", "png", "-Z", &SIDE.to_string()])
            .arg(path)
            .arg("--out")
            .arg(&out))?;
        // sips는 화소를 돌리지 않고 방향만 적어 둔다.
        Some(decode(&out)?.0)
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
        let start = Instant::now();
        assert!(matches!(load(&zeros), Loaded::None));
        // 확장자만 그림인 파일은 풀지 않는다.
        let fake = dir.path().join("a.jpg");
        std::fs::write(&fake, [0u8; 100]).unwrap();
        assert!(matches!(load(&fake), Loaded::None));
        assert!(
            start.elapsed() < TIME_LIMIT,
            "모르는 형식에서 기다리지 않는다"
        );
        assert!(matches!(load(&dir.path().join("없음")), Loaded::None));
        assert!(matches!(load(dir.path()), Loaded::None));
    }

    fn clip() -> PathBuf {
        // 640×360, 첫 1초는 검은색이고 그 뒤 2초는 빨간색
        Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/clip.mp4")
    }

    /// CI의 Linux에는 ffmpeg를 설치하고 `FALCLONE_REQUIRE_FFMPEG=1`로 반드시 실행한다.
    #[test]
    fn ffmpeg_reads_video_frames() {
        let Some(ffmpeg) = find_ffmpeg() else {
            assert_ne!(std::env::var("FALCLONE_REQUIRE_FFMPEG").as_deref(), Ok("1"));
            eprintln!("ffmpeg가 없어 건너뜀");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let frame = video_frame(ffmpeg, &clip(), dir.path()).unwrap().to_rgb8();
        assert_eq!(frame.dimensions(), (512, 288));
        let center = frame.get_pixel(256, 144);
        assert!(center[0] > 200 && center[1] < 50, "{center:?}");

        // 1초보다 짧은 영상은 첫 장면을 쓴다. 이름의 특수 문자도 그대로 넘긴다.
        let short = dir.path().join("-짧은: 100% 영상.MKV");
        let made = Command::new(ffmpeg)
            .args(["-v", "error", "-nostdin", "-t", "0.5", "-i"])
            .arg(clip())
            .args(["-vf", "scale=64:36"])
            .arg(&short)
            .status()
            .unwrap();
        assert!(made.success());
        assert!(
            matches!(load(&short), Loaded::Image { image, original: None } if image.resolution() == [64, 36])
        );
        let broken = dir.path().join("깨진.mp4");
        std::fs::write(&broken, [0u8; 5000]).unwrap();
        assert!(video_frame(ffmpeg, &broken, dir.path()).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_reads_video_without_ffmpeg() {
        let dir = tempfile::tempdir().unwrap();
        let image = macos::thumbnail(format::MacTool::QuickLook, &clip(), dir.path()).unwrap();
        assert!(image.width() > image.height() && image.width() <= SIDE);
    }

    #[test]
    fn stops_programs_that_hang_and_their_children() {
        let dir = tempfile::tempdir().unwrap();
        let pid = dir.path().join("pid");
        let script = "sleep 60 & echo $! > \"$0\"; wait";
        let start = Instant::now();
        assert!(run(Command::new("/bin/sh").args(["-c", script]).arg(&pid)).is_none());
        assert!(start.elapsed() < TIME_LIMIT * 2);
        let pid = std::fs::read_to_string(pid).unwrap();
        // 끝난 프로세스를 운영체제가 거두는 데 잠깐 걸릴 수 있다.
        std::thread::sleep(Duration::from_millis(300));
        let state = Command::new("ps")
            .args(["-o", "stat=", "-p", pid.trim()])
            .output();
        let state = String::from_utf8(state.unwrap().stdout).unwrap();
        assert!(state.trim().is_empty() || state.starts_with('Z'), "{state}");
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

    /// 세로로 찍은 사진은 화소가 누워 있고 방향이 따로 적혀 있다.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_turns_portrait_photos_upright() {
        use image::ImageEncoder;
        use image::codecs::jpeg::JpegEncoder;
        let dir = tempfile::tempdir().unwrap();
        let (jpg, heic) = (dir.path().join("a.jpg"), dir.path().join("a.heic"));
        let picture = image::RgbImage::from_fn(800, 600, |x, _| match x < 400 {
            true => image::Rgb([220, 20, 20]),
            false => image::Rgb([20, 20, 220]),
        });
        // 방향 6(시계 방향으로 90도)만 적힌 EXIF
        let exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        let mut encoder = JpegEncoder::new(File::create(&jpg).unwrap());
        encoder.set_exif_metadata(exif.to_vec()).unwrap();
        encoder.encode_image(&picture).unwrap();
        let made = Command::new("/usr/bin/sips")
            .args(["-s", "format", "heic"])
            .arg(&jpg)
            .arg("--out")
            .arg(&heic)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        for path in [&jpg, &heic] {
            let (small, size) = thumbnail(path).unwrap();
            assert_eq!(size, Some([600, 800]), "{}", path.display());
            assert_eq!((small.width(), small.height()), (384, 512));
            // 돌리면 왼쪽(빨강)이 위로 간다.
            let small = small.to_rgb8();
            let (top, bottom) = (small.get_pixel(192, 50), small.get_pixel(192, 460));
            assert!(top[0] > 150 && bottom[2] > 150, "{top:?} {bottom:?}");
        }
    }
}
