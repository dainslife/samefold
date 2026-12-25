//! 화면에 보일 숫자와 날짜

use chrono::{DateTime, Local};

/// 동영상으로 다루는 확장자(소문자)
pub const VIDEO: &[&str] = &[
    "mp4", "mov", "m4v", "avi", "mkv", "webm", "wmv", "mts", "m2ts", "mpg", "mpeg", "3gp", "flv",
];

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
