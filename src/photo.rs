//! 사진 한 장의 정보와, 비슷한 사진 가운데 무엇을 추천할지

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use exif::{In, Tag, Value};

use crate::db::{FileRow, FileState, Photo};
use crate::format;
use crate::similar::guarded;

/// 촬영 시각이 남아 있음
pub const TIME: u8 = 1;
/// 카메라 이름이 남아 있음
pub const CAMERA: u8 = 2;
/// 촬영 위치가 남아 있음
pub const PLACE: u8 = 4;

/// TIFF 방식의 파일은 전체를 읽어야 해서 크기를 제한한다.
const MAX_EXIF_BYTES: u64 = 128 << 20;

/// 형식·해상도·촬영 정보를 읽는다. `size`는 이미 아는 해상도.
pub fn inspect(path: &Path, size: Option<[u32; 2]>) -> Photo {
    inspect_with(path, size, read_exif)
}

fn inspect_with(
    path: &Path,
    size: Option<[u32; 2]>,
    read_exif: impl FnOnce(&Path) -> Option<exif::Exif>,
) -> Photo {
    // 촬영 정보가 망가졌어도 해상도와 형식은 잃지 않는다.
    let exif = guarded(|| read_exif(path)).flatten();
    let has = |tag| {
        exif.as_ref()
            .and_then(|e| e.get_field(tag, In::PRIMARY))
            .is_some_and(|f| !blank(&f.value))
    };
    let mut details = 0;
    for (bit, tag) in [
        (TIME, Tag::DateTimeOriginal),
        (CAMERA, Tag::Model),
        (PLACE, Tag::GPSLatitude),
    ] {
        if has(tag) {
            details |= bit;
        }
    }
    let [width, height] = size
        .or_else(|| system_size(path))
        .or_else(|| {
            let exif = exif.as_ref()?;
            let number = |tag| exif.get_field(tag, In::PRIMARY)?.value.get_uint(0);
            Some([number(Tag::PixelXDimension)?, number(Tag::PixelYDimension)?])
        })
        .unwrap_or_default();
    Photo {
        width,
        height,
        lossless: is_lossless(path),
        details,
        distance: 0,
    }
}

fn blank(value: &Value) -> bool {
    match value {
        Value::Ascii(lines) => lines
            .iter()
            .flatten()
            .all(|b| matches!(b, 0 | b' ' | b':' | b'0')),
        _ => false,
    }
}

fn read_exif(path: &Path) -> Option<exif::Exif> {
    let file = File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_EXIF_BYTES {
        return None;
    }
    let mut reader = exif::Reader::new();
    reader.continue_on_error(true);
    reader
        .read_from_container(&mut BufReader::new(file))
        .or_else(|e| e.distill_partial_result(|_| {}))
        .ok()
}

/// 확장자가 아니라 내용으로 본다. RAW만 확장자로 안다.
fn is_lossless(path: &Path) -> bool {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(format::is_raw)
    {
        return true;
    }
    let mut head = [0; 16];
    let read = File::open(path).and_then(|mut f| f.read_exact(&mut head));
    read.is_ok()
        && (head.starts_with(b"\x89PNG")
            || head.starts_with(b"II*\0")
            || head.starts_with(b"MM\0*")
            || head.starts_with(b"BM")
            || (head.starts_with(b"RIFF") && &head[8..16] == b"WEBPVP8L"))
}

/// image 크레이트가 못 읽는 형식(HEIC, RAW)의 해상도
#[cfg(target_os = "macos")]
pub fn system_size(path: &Path) -> Option<[u32; 2]> {
    let output = std::process::Command::new("/usr/bin/sips")
        .args(["-g", "pixelWidth", "-g", "pixelHeight"])
        .arg(path)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let number = |name: &str| {
        text.rsplit_once(name)?
            .1
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    Some([number("pixelWidth:")?, number("pixelHeight:")?])
}

#[cfg(not(target_os = "macos"))]
pub fn system_size(_: &Path) -> Option<[u32; 2]> {
    None
}

/// 남길 만한 파일의 번호: 비손실 → 해상도 → 남아 있는 촬영 정보 순서로 본다.
/// 표시만 하고, 고르는 것은 언제나 사람이 한다.
pub fn recommend(files: &[FileRow], photos: &[Photo]) -> Option<usize> {
    files
        .iter()
        .zip(photos)
        .enumerate()
        .filter(|(_, (f, _))| f.state == FileState::Present)
        .max_by(|(_, (a, x)), (_, (b, y))| {
            let key = |p: &Photo| (p.lossless, p.pixels(), p.details.count_ones());
            // 모두 같으면 큰 파일, 오래된 파일, 앞에 있는 파일. 항상 같은 결과가 나온다.
            key(x)
                .cmp(&key(y))
                .then(a.size.cmp(&b.size))
                .then(b.mtime.cmp(&a.mtime))
                .then(b.path.cmp(&a.path))
        })
        .map(|(n, _)| n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(id: i64, size: u64) -> FileRow {
        FileRow {
            id,
            group_id: 1,
            path: format!("/{id}"),
            size,
            mtime: Some(id),
            state: FileState::Present,
            keep: false,
        }
    }

    fn photo(lossless: bool, width: u32, details: u8) -> Photo {
        Photo {
            width,
            height: 100,
            lossless,
            details,
            distance: 0,
        }
    }

    #[test]
    fn recommends_lossless_then_resolution_then_details() {
        let mut files = [file(1, 10), file(2, 10), file(3, 10)];
        let all = TIME | CAMERA | PLACE;
        let pick = |files: &[FileRow], photos: [Photo; 3]| recommend(files, &photos);
        let (lossy, big) = (photo(false, 100, 0), photo(false, 900, all));
        assert_eq!(pick(&files, [lossy, big, photo(true, 50, 0)]), Some(2));
        assert_eq!(pick(&files, [photo(false, 100, all), big, lossy]), Some(1));
        assert_eq!(
            pick(
                &files,
                [lossy, photo(false, 100, TIME), photo(false, 100, all)]
            ),
            Some(2)
        );
        assert_eq!(
            pick(&files, [lossy; 3]),
            Some(0),
            "모두 같으면 가장 오래된 것"
        );
        files[2].size = 11;
        assert_eq!(pick(&files, [lossy; 3]), Some(2));
        files[2].state = FileState::Missing;
        assert_eq!(pick(&files, [lossy, lossy, photo(true, 999, all)]), Some(0));
        assert_eq!(recommend(&[], &[]), None);
    }

    #[test]
    fn reads_format_size_and_exif() {
        let dir = tempfile::tempdir().unwrap();
        let save = |name: &str, format| {
            let path = dir.path().join(name);
            image::RgbImage::from_pixel(8, 4, image::Rgb([9, 9, 9]))
                .save_with_format(&path, format)
                .unwrap();
            path
        };
        let jpeg = save("a.jpg", image::ImageFormat::Jpeg);
        assert_eq!(inspect(&jpeg, Some([8, 4])), photo_of(false, 0));
        // 이름은 믿지 않는다.
        assert_eq!(
            inspect(&save("b.jpg", image::ImageFormat::Png), Some([8, 4])),
            photo_of(true, 0)
        );
        // 카메라와 촬영 시각이 든 EXIF를 JPEG 앞에 끼워 넣는다.
        let mut tiff = b"II*\0\x08\0\0\0\x02\0".to_vec();
        tiff.extend(b"\x10\x01\x02\0\x04\0\0\0Cam\0"); // Model
        tiff.extend(b"\x69\x87\x04\0\x01\0\0\0\x26\0\0\0"); // Exif IFD → 38
        tiff.extend([0; 4]);
        tiff.extend(b"\x01\0\x03\x90\x02\0\x14\0\0\0\x38\0\0\0\0\0\0\0"); // DateTimeOriginal → 56
        tiff.extend(b"2026:12:25 10:00:00\0");
        let old = std::fs::read(&jpeg).unwrap();
        let mut new = old[..2].to_vec();
        new.extend([0xff, 0xe1]);
        new.extend((tiff.len() as u16 + 8).to_be_bytes());
        new.extend(b"Exif\0\0");
        new.extend(&tiff);
        new.extend(&old[2..]);
        std::fs::write(&jpeg, new).unwrap();
        assert_eq!(inspect(&jpeg, Some([8, 4])), photo_of(false, TIME | CAMERA));
    }

    fn photo_of(lossless: bool, details: u8) -> Photo {
        Photo {
            width: 8,
            height: 4,
            lossless,
            details,
            distance: 0,
        }
    }

    #[test]
    fn broken_details_do_not_lose_the_resolution() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        image::RgbImage::new(6, 4).save(&path).unwrap();
        let photo = inspect_with(&path, Some([6, 4]), |_| panic!("EXIF 오류"));
        assert_eq!(
            (photo.pixels(), photo.lossless, photo.details),
            (24, true, 0)
        );
    }
}
