//! fclones 보고서의 경로는 stfu8로 이스케이프되어 있다. DB에도 그 형태로 저장하고,
//! 파일에 접근할 때 [`decode`], 화면에 보일 때 [`display`]를 쓴다.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Result, anyhow};
use unicode_normalization::UnicodeNormalization;

pub fn encode(path: &Path) -> String {
    stfu8::encode_u8(path.as_os_str().as_bytes())
}

pub fn decode(encoded: &str) -> Result<PathBuf> {
    let bytes =
        stfu8::decode_u8(encoded).map_err(|e| anyhow!("경로를 해석할 수 없음: {encoded}: {e}"))?;
    Ok(PathBuf::from(OsString::from_vec(bytes)))
}

/// 화면 표시용. macOS가 풀어서 저장한 한글(NFD)을 합치고 제어 문자를 가린다.
pub fn display(encoded: &str) -> String {
    let bytes = stfu8::decode_u8(encoded).unwrap_or_else(|_| encoded.as_bytes().to_vec());
    String::from_utf8_lossy(&bytes)
        .nfc()
        .map(|c| if c.is_control() { '␤' } else { c })
        .collect()
}

/// (폴더, 파일 이름). 둘 다 이스케이프된 상태.
pub fn split(encoded: &str) -> (&str, &str) {
    match encoded.rfind('/') {
        Some(0) => ("/", &encoded[1..]),
        Some(i) => (&encoded[..i], &encoded[i + 1..]),
        None => ("", encoded),
    }
}

/// 소문자 확장자. 없으면 빈 문자열.
pub fn extension(encoded: &str) -> String {
    let name = split(encoded).1;
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() && name.len() - i <= 16 => {
            name[i + 1..].to_lowercase()
        }
        _ => String::new(),
    }
}

/// Windows와 NAS의 휴지통. 앞에 점이 없어서 숨김 파일로 걸러지지 않는다.
const OTHER_TRASH: &[&str] = &["$recycle.bin", "#recycle", "@recycle"];

/// 휴지통 안의 파일인지. 이런 파일은 비교 대상에서 뺀다.
pub fn in_trash(encoded: &str) -> bool {
    let mut previous = "";
    encoded.split('/').any(|part| {
        let hit = OTHER_TRASH.iter().any(|t| t.eq_ignore_ascii_case(part))
            || part == ".Trash"
            || part == ".Trashes"
            || part.starts_with(".Trash-")
            || (previous == "share" && part == "Trash");
        previous = part;
        hit
    }) || own_trash().iter().any(|folder| is_under(encoded, folder))
}

/// 휴지통이 아직 없어도 나중에 생길 실제 위치까지 안다.
fn trash_of(data: &Path) -> Vec<String> {
    let mut all = spellings(&data.join("Trash"));
    if let Ok(real) = data.canonicalize() {
        all.extend(spellings(&real.join("Trash")));
    }
    all
}

/// `PATH`와 `more`에서 프로그램을 찾는다. 상대 경로는 지금 폴더의 아무 파일이나 실행할 수 있어 뺀다.
pub fn programs(name: &str, more: &[&str]) -> Vec<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(more.iter().map(PathBuf::from))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .filter(|file| file.is_file())
        .collect()
}

/// 이 컴퓨터의 홈 휴지통. `XDG_DATA_HOME`을 바꾸면 이름만으로는 알 수 없다.
fn own_trash() -> &'static [String] {
    static FOLDER: OnceLock<Vec<String>> = OnceLock::new();
    FOLDER.get_or_init(|| match dirs::data_dir() {
        Some(data) if cfg!(target_os = "linux") => trash_of(&data),
        _ => vec![],
    })
}

/// `path`가 `folder` 자신이거나 그 안에 있는지. 구성 요소 단위로 비교한다.
pub fn is_under(path: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches('/');
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// 사용자가 고른 폴더가 결과 파일에 적힐 수 있는 모든 형태. 스캔 결과에는 심볼릭 링크를 푼
/// 경로가 들어 있고, 한글은 합쳐져(NFC) 있을 수도 풀려(NFD) 있을 수도 있다.
pub fn spellings(folder: &Path) -> Vec<String> {
    let mut all = vec![];
    for folder in [Some(folder.to_owned()), folder.canonicalize().ok()]
        .into_iter()
        .flatten()
    {
        let encoded = encode(&folder);
        for form in [encoded.nfc().collect(), encoded.nfd().collect(), encoded] {
            if !all.contains(&form) {
                all.push(form);
            }
        }
    }
    all
}

pub fn from_os(s: &OsStr) -> String {
    stfu8::encode_u8(s.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_awkward_names() {
        for raw in [
            &b"/a/\xff\xfe.txt"[..],
            b"/a/line\nbreak",
            b"/a/back\\slash",
            "/한글/😀".as_bytes(),
        ] {
            let path = PathBuf::from(OsString::from_vec(raw.to_vec()));
            assert_eq!(decode(&encode(&path)).unwrap(), path);
        }
        assert_eq!(encode(Path::new("/사진/바다.jpg")), "/사진/바다.jpg");
    }

    #[test]
    fn knows_the_trash_behind_a_link_before_it_exists() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("실제")).unwrap();
        std::os::unix::fs::symlink(root.join("실제"), root.join("링크")).unwrap();
        let all = trash_of(&root.join("링크"));
        assert!(all.contains(&encode(&root.join("실제/Trash"))));
    }

    #[test]
    fn programs_come_only_from_absolute_folders() {
        assert!(programs("sh", &[]).iter().all(|p| p.is_absolute()));
        assert!(!programs("sh", &["/bin"]).is_empty());
        assert!(programs("Cargo.toml", &[".", ""]).is_empty());
    }

    #[test]
    fn display_composes_hangul() {
        assert_eq!(display("/\u{1112}\u{1161}\u{11ab}"), "/한");
        assert_eq!(display("a\\nb"), "a␤b");
    }

    #[test]
    fn extensions() {
        assert_eq!(extension("/a.b/c"), "");
        assert_eq!(extension("/a/.hidden"), "");
        assert_eq!(extension("/a/x.JPG"), "jpg");
    }

    #[test]
    fn folders() {
        assert!(is_under("/a/b/c", "/a/b"));
        assert!(is_under("/a/b", "/a/b/"));
        assert!(!is_under("/a/bc", "/a/b"));
        assert!(is_under("/a", "/"));
        assert!(in_trash("/Users/x/.Trash/a.jpg"));
        assert!(in_trash("/home/x/.local/share/Trash/files/a"));
        assert!(!in_trash("/home/x/Trash/a"));
        assert!(in_trash("/Volumes/USB/$RECYCLE.BIN/S-1/$RAB12.jpg"));
        assert!(in_trash("/volume1/사진/#recycle/a.jpg"));
        assert!(!in_trash("/home/x/Recycled/a.jpg"));
    }
}
