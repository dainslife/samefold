//! 휴지통으로 보내면 안 되는 것을 가려낸다.

use std::fs::File;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::db::{FileRow, FileState, mtime_ns};
use crate::paths;

#[cfg(target_os = "macos")]
const SYSTEM: &[&str] = &[
    "/System",
    "/Library",
    "/Applications",
    "/usr",
    "/bin",
    "/sbin",
    "/etc",
    "/var",
    "/private",
    "/opt",
    "/dev",
    "/cores",
];
#[cfg(not(target_os = "macos"))]
const SYSTEM: &[&str] = &[
    "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/opt", "/proc", "/run", "/sbin",
    "/snap", "/sys", "/usr", "/var",
];

/// 겉으로는 파일 하나처럼 보이는 폴더. 안에서 하나만 빼면 전체가 망가진다.
const PACKAGES: &[&str] = &[
    ".app",
    ".aplibrary",
    ".band",
    ".bundle",
    ".docset",
    ".dvdmedia",
    ".fcpbundle",
    ".framework",
    ".imovielibrary",
    ".key",
    ".kext",
    ".logicx",
    ".lrdata",
    ".lrlibrary",
    ".musiclibrary",
    ".numbers",
    ".pages",
    ".photolibrary",
    ".photoslibrary",
    ".plugin",
    ".pvm",
    ".rtfd",
    ".sparsebundle",
    ".theater",
    ".tvlibrary",
    ".utm",
    ".vmwarevm",
    ".xcodeproj",
    // 버전 관리 저장소
    ".git",
    ".hg",
    ".svn",
];

#[derive(Clone, Debug, Default)]
pub struct Protection {
    given: Vec<PathBuf>,
    folders: Vec<String>,
}

impl Protection {
    /// 시스템 폴더와 사용자가 정한 폴더
    pub fn new(user: &[PathBuf]) -> Self {
        let mut folders: Vec<PathBuf> = SYSTEM.iter().map(PathBuf::from).collect();
        if let Some(home) = dirs::home_dir() {
            folders.push(home.join("Library"));
        }
        folders.extend(user.iter().cloned());
        Self::only(&folders)
    }

    /// 이 폴더만 (테스트용으로도 쓴다)
    pub fn only(folders: &[PathBuf]) -> Self {
        let mut all: Vec<String> = folders.iter().map(|p| key(p)).collect();
        // 심볼릭 링크로 지정했어도 실제 위치를 보호한다.
        all.extend(
            folders
                .iter()
                .filter_map(|p| p.canonicalize().ok())
                .map(|p| key(&p)),
        );
        all.sort();
        all.dedup();
        Self {
            given: folders.to_vec(),
            folders: all,
        }
    }

    /// 심볼릭 링크를 다시 푼다. 앱을 켠 뒤에 연결된 디스크를 가리킬 수 있다.
    pub fn refreshed(&self) -> Self {
        Self::only(&self.given)
    }

    pub fn covers(&self, path: &Path) -> bool {
        let path = key(path);
        self.folders.iter().any(|f| paths::is_under(&path, f)) || in_package(&path)
    }

    pub fn covers_encoded(&self, encoded: &str) -> bool {
        paths::decode(encoded).map_or(true, |p| self.covers(&p))
    }
}

/// 대소문자와 한글 조합 방식을 구분하지 않는 비교용 문자열. 더 많이 막는 쪽으로 틀린다.
fn key(path: &Path) -> String {
    path.to_string_lossy()
        .nfc()
        .collect::<String>()
        .to_lowercase()
}

fn in_package(key: &str) -> bool {
    let folder = paths::split(key).0;
    folder
        .split('/')
        .any(|part| PACKAGES.iter().any(|ext| part.ends_with(ext)))
}

/// 보내지 않는 이유. 값은 결과 파일에 저장된다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum Skip {
    Protected = 1,
    Missing = 2,
    Changed = 3,
    /// 남길 파일이 하나도 확인되지 않음
    NoKeeper = 4,
    /// 남길 파일과 실제로 같은 파일(하드 링크나 다른 경로)
    SameFile = 5,
    /// 다른 곳에서 만든 보고서인데 남길 파일과 내용이 다름
    Different = 6,
}

impl Skip {
    pub fn from_i64(v: i64) -> Option<Self> {
        [
            Self::Protected,
            Self::Missing,
            Self::Changed,
            Self::NoKeeper,
            Self::SameFile,
            Self::Different,
        ]
        .into_iter()
        .find(|s| *s as i64 == v)
    }

    pub fn text(self) -> &'static str {
        match self {
            Self::Protected => "보호된 폴더",
            Self::Missing => "없거나 읽을 수 없음",
            Self::Changed => "스캔 뒤에 바뀜",
            Self::NoKeeper => "남길 파일을 확인할 수 없음",
            Self::SameFile => "남길 파일과 같은 파일(링크)",
            Self::Different => "남길 파일과 내용이 다름",
        }
    }
}

/// 스캔 때와 크기·수정일이 같은 것을 방금 확인한 파일
#[derive(Clone, Debug)]
pub struct Verified {
    /// 상위 폴더의 심볼릭 링크를 푼 실제 경로
    pub path: PathBuf,
    identity: (u64, u64),
}

/// 디스크에서 다시 확인한다.
pub fn verify(file: &FileRow) -> Result<Verified, Skip> {
    if file.state != FileState::Present {
        return Err(if file.state == FileState::Changed {
            Skip::Changed
        } else {
            Skip::Missing
        });
    }
    let path = paths::decode(&file.path).map_err(|_| Skip::Missing)?;
    let meta = std::fs::symlink_metadata(&path).map_err(|_| Skip::Missing)?;
    if !meta.is_file() || meta.len() != file.size || Some(mtime_ns(&meta)) != file.mtime {
        return Err(Skip::Changed);
    }
    let folder = path
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .ok_or(Skip::Missing)?;
    let name = path.file_name().ok_or(Skip::Missing)?;
    Ok(Verified {
        path: folder.join(name),
        identity: (meta.dev(), meta.ino()),
    })
}

/// 보내도 되는 것을 확인한 파일과, 그 자리에 남을 파일
#[derive(Clone, Debug)]
pub struct Checked {
    pub path: PathBuf,
    keeper: FileRow,
    keeper_path: PathBuf,
}

impl Checked {
    /// 옮긴 뒤에도 남길 파일이 그대로 있는지. 같은 네트워크 폴더를 두 번 연결하면
    /// 한 파일이 서로 다른 장치의 두 파일로 보여서, 옮기기 전에는 알 수 없다.
    pub fn keeper_remains(&self) -> bool {
        verify(&self.keeper).is_ok()
    }

    /// 남길 파일과 내용이 완전히 같은지 끝까지 읽어 본다. 읽을 수 없으면 다른 것으로 본다.
    pub fn same_content(&self) -> bool {
        same_content(&self.path, &self.keeper_path).unwrap_or(false)
    }
}

/// `file`을 휴지통으로 보내도 되는지. 남길 파일도 이 자리에서 다시 확인한다.
pub fn check(file: &FileRow, group: &[FileRow], protection: &Protection) -> Result<Checked, Skip> {
    if protection.covers_encoded(&file.path) {
        return Err(Skip::Protected);
    }
    let target = verify(file)?;
    if protection.covers(&target.path) {
        return Err(Skip::Protected);
    }
    // 남길 파일 가운데 실제로 다른 파일이 하나라도 있어야 한다.
    let mut skip = Skip::NoKeeper;
    for keeper in group.iter().filter(|f| f.keep && f.id != file.id) {
        match verify(keeper) {
            Ok(k) if k.identity != target.identity => {
                return Ok(Checked {
                    path: target.path,
                    keeper: keeper.clone(),
                    keeper_path: k.path,
                });
            }
            Ok(_) => skip = Skip::SameFile,
            Err(_) => {}
        }
    }
    Err(skip)
}

/// 두 파일을 끝까지 비교한다.
pub fn same_content(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (vec![0; 1 << 18], vec![0; 1 << 18]);
    loop {
        let n = a.read(&mut left)?;
        if n == 0 {
            return Ok(b.read(&mut right)? == 0);
        }
        match b.read_exact(&mut right[..n]) {
            Ok(()) if left[..n] == right[..n] => {}
            Ok(()) => return Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_system_user_and_packages() {
        let p = Protection::new(&["/자료/원본".into()]);
        assert!(p.covers(Path::new("/usr/bin/ls")));
        assert!(p.covers(Path::new("/USR/bin/ls")));
        assert!(p.covers(Path::new("/자료/원본/a.jpg")));
        assert!(!p.covers(Path::new("/자료/원본2/a.jpg")));
        assert!(p.covers(Path::new("/사진/보관함.photoslibrary/originals/1.heic")));
        assert!(p.covers(Path::new("/code/.git/objects/ab")));
        assert!(!p.covers(Path::new("/사진/보관함.app")));
        // 풀린 한글로 저장된 경로도 막는다.
        let nfd: String = "/자료/원본/a.jpg".nfd().collect();
        assert!(p.covers(Path::new(&nfd)));
        assert!(p.covers_encoded("/bad\\xZZ"));
    }

    #[test]
    fn protects_real_location_behind_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let p = Protection::only(&[root.join("link")]);
        assert!(p.covers(&root.join("real/a")));
    }
}
