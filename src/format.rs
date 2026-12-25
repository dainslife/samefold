//! 화면에 보일 숫자와 날짜

use chrono::{DateTime, Local};

/// 동영상으로 다루는 확장자(소문자)
pub const VIDEO: &[&str] = &[
    "mp4", "mov", "m4v", "avi", "mkv", "webm", "wmv", "mts", "m2ts", "mpg", "mpeg", "3gp", "flv",
];

/// 카메라 원본(RAW). image 크레이트는 이 안의 작은 미리보기만 읽는다.
pub const RAW: &[&str] = &[
    "dng", "cr2", "cr3", "nef", "arw", "raf", "orf", "rw2", "pef", "srw",
];

/// 비슷한 이미지를 찾을 때 보는 확장자(RAW 말고)
pub const PICTURE: &[&str] = &[
    "jpg", "jpeg", "png", "heic", "heif", "gif", "webp", "tif", "tiff", "bmp",
];

/// macOS의 `sips`에 맡기는 그 밖의 그림
const OTHER_PICTURE: &[&str] = &["avif", "jp2", "psd", "icns", "tga", "exr", "jxl"];

/// 훑어보기로 첫 쪽을 볼 수 있는 문서
const DOCUMENT: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "pages", "numbers", "key", "rtf", "rtfd",
    "ai", "eps", "ps", "svg", "ttf", "otf", "ttc", "usdz", "stl", "epub", "mp3", "m4a",
];

/// 미리보기를 만드는 데 쓸 macOS 기능
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MacTool {
    Sips,
    QuickLook,
}

/// 만들 수 있는 형식에만 부른다. `qlmanage`는 만들 수 없는 파일에서 끝나지 않고 멈춘다.
pub fn mac_tool(extension: &str) -> Option<MacTool> {
    let one_of = |list: &[&str]| list.iter().any(|v| v.eq_ignore_ascii_case(extension));
    if is_picture(extension) || one_of(OTHER_PICTURE) {
        Some(MacTool::Sips)
    } else if is_video(extension) || one_of(DOCUMENT) {
        Some(MacTool::QuickLook)
    } else {
        None
    }
}

pub fn is_raw(extension: &str) -> bool {
    RAW.iter().any(|v| v.eq_ignore_ascii_case(extension))
}

pub fn is_picture(extension: &str) -> bool {
    is_raw(extension) || PICTURE.iter().any(|v| v.eq_ignore_ascii_case(extension))
}

pub fn is_video(extension: &str) -> bool {
    VIDEO.iter().any(|v| v.eq_ignore_ascii_case(extension))
}

/// Finder처럼 1000 단위로 나타낸다.
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if n < 1000 {
        return format!("{n} B");
    }
    let mut value = n as f64 / 1000.0;
    let mut unit = 0;
    while value >= 999.95 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn time(ns: Option<i64>) -> String {
    match ns {
        Some(ns) => DateTime::from_timestamp_nanos(ns)
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
        None => "수정일 모름".into(),
    }
}

/// "10MB", "1.5 GB", "4096" → 바이트
pub fn parse_bytes(text: &str) -> Option<u64> {
    let text = text.trim().to_uppercase().replace(' ', "");
    let split = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let number: f64 = text[..split].parse().ok()?;
    let scale = match &text[split..] {
        "" | "B" => 1.0,
        "K" | "KB" => 1e3,
        "M" | "MB" => 1e6,
        "G" | "GB" => 1e9,
        "T" | "TB" => 1e12,
        _ => return None,
    };
    Some((number * scale) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(bytes(999), "999 B");
        assert_eq!(bytes(1000), "1.0 KB");
        assert_eq!(bytes(999_999), "1.0 MB");
        assert_eq!(bytes(2_500_000_000_000), "2.5 TB");
        assert_eq!(count(1234567), "1,234,567");
        assert_eq!(count(123), "123");
    }

    #[test]
    fn parses_sizes() {
        assert_eq!(parse_bytes("1.5 mb"), Some(1_500_000));
        assert_eq!(parse_bytes("4096"), Some(4096));
        assert_eq!(parse_bytes("10 상자"), None);
        assert_eq!(parse_bytes(""), None);
    }
}
