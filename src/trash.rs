//! 휴지통. 파일을 옮기기만 하고, 지우는 코드는 없다.

use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rustix::fs::{CWD, RenameFlags, renameat_with};

pub trait Trash: Send + Sync {
    /// 휴지통으로 옮긴다. 옮긴 위치를 바로 알 수 있으면 돌려준다.
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>>;

    /// 위치를 바로 알 수 없었던 파일들의 휴지통 경로를 한꺼번에 찾는다.
    /// `since`(유닉스 초) 이후에 버린 것만 본다.
    fn locate(&self, originals: &[PathBuf], since: i64) -> Result<Vec<Option<PathBuf>>> {
        let _ = since;
        Ok(vec![None; originals.len()])
    }
}

/// 운영체제의 휴지통
pub struct SystemTrash;

#[cfg(target_os = "macos")]
impl Trash for SystemTrash {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>> {
        use objc2::{ClassType, msg_send, rc::Retained};
        use objc2_foundation::{NSFileManager, NSURL};
        use std::ffi::{CStr, CString, OsStr};
        use std::os::unix::ffi::OsStrExt;
        use std::ptr::NonNull;

        let bytes = CString::new(path.as_os_str().as_bytes()).context("경로에 NUL이 있음")?;
        objc2::rc::autoreleasepool(|_| {
            // 파일 시스템에 저장된 바이트를 그대로 쓴다. 문자열로 바꾸면 이름이 달라질 수 있다.
            // SAFETY: `bytes`는 호출이 끝날 때까지 살아 있는 NUL로 끝나는 문자열이다.
            let url: Option<Retained<NSURL>> = unsafe {
                msg_send![
                    NSURL::class(),
                    fileURLWithFileSystemRepresentation: bytes.as_ptr(),
                    isDirectory: false,
                    relativeToURL: None::<&NSURL>
                ]
            };
            let url = url.context("경로를 URL로 나타낼 수 없음")?;
            let mut moved: Option<Retained<NSURL>> = None;
            NSFileManager::defaultManager()
                .trashItemAtURL_resultingItemURL_error(&url, Some(&mut moved))
                .map_err(|e| anyhow::anyhow!("{}", e.localizedDescription()))?;
            Ok(moved.and_then(|url| {
                let mut buffer = vec![0u8; 4096];
                let start = NonNull::new(buffer.as_mut_ptr().cast())?;
                // SAFETY: `start`는 쓸 수 있는 `buffer.len()` 바이트를 가리킨다.
                let ok = unsafe { url.getFileSystemRepresentation_maxLength(start, buffer.len()) };
                let path = CStr::from_bytes_until_nul(&buffer).ok()?;
                ok.then(|| PathBuf::from(OsStr::from_bytes(path.to_bytes())))
            }))
        })
    }
}

#[cfg(not(target_os = "macos"))]
impl Trash for SystemTrash {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>> {
        let home = dirs::data_dir().context("휴지통 위치를 알 수 없음")?;
        freedesktop::trash(path, &home.join("Trash")).map(Some)
    }

    fn locate(&self, originals: &[PathBuf], since: i64) -> Result<Vec<Option<PathBuf>>> {
        use std::collections::HashMap;
        let mut found: HashMap<PathBuf, (i64, PathBuf)> = HashMap::new();
        for item in trash::os_limited::list()? {
            if item.time_deleted < since {
                continue;
            }
            let info = PathBuf::from(&item.id);
            let Some(place) = info
                .file_stem()
                .and_then(|name| Some(info.parent()?.parent()?.join("files").join(name)))
            else {
                continue;
            };
            let entry = found.entry(item.original_path()).or_default();
            if item.time_deleted >= entry.0 {
                *entry = (item.time_deleted, place);
            }
        }
        Ok(originals
            .iter()
            .map(|p| found.remove(p).map(|(_, place)| place))
            .collect())
    }
}

/// freedesktop 휴지통. `trash` 크레이트는 다른 디스크의 파일을 홈 휴지통으로 **복사하고 원본을
/// 지우는** 경우가 있어 쓰지 않는다. 여기서는 이름만 바꾸고, 안 되면 실패한다.
#[cfg(not(target_os = "macos"))]
mod freedesktop {
    use std::fs::DirBuilder;
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    use rustix::fs::{AtFlags, StatxAttributes, StatxFlags, statx};

    use super::*;

    pub fn trash(path: &Path, home: &Path) -> Result<PathBuf> {
        let top = mount_root(path).context("디스크를 확인할 수 없음")?;
        let near = home.ancestors().find(|p| p.exists());
        let at_home = near.is_some_and(|p| mount_root(&p.join("x")).is_ok_and(|t| t == top));
        if at_home {
            return move_into(home, path, path).context("휴지통으로 옮길 수 없음");
        }
        let shown = path.strip_prefix(&top)?;
        volume_trash(&top)
            .and_then(|folder| move_into(&folder, path, shown))
            .context("이 디스크에는 휴지통을 쓸 수 없어 보내지 않음")
    }

    /// 파일이 있는 디스크가 연결된 폴더. 상위 폴더의 심볼릭 링크를 풀고 찾는다.
    pub fn mount_root(path: &Path) -> io::Result<PathBuf> {
        let folder = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        for folder in folder.canonicalize()?.ancestors() {
            if is_mount_root(folder, marked_as_root(folder))? {
                return Ok(folder.to_owned());
            }
        }
        Err(io::ErrorKind::NotFound.into())
    }

    /// `marked`: 커널이 알려 준 값. 5.8보다 오래된 커널은 모르므로 장치 번호로 판단한다.
    pub fn is_mount_root(folder: &Path, marked: Option<bool>) -> io::Result<bool> {
        let Some(parent) = folder.parent() else {
            return Ok(true);
        };
        match marked {
            Some(marked) => Ok(marked),
            None => Ok(folder.metadata()?.dev() != parent.metadata()?.dev()),
        }
    }

    fn marked_as_root(folder: &Path) -> Option<bool> {
        let stat = statx(CWD, folder, AtFlags::empty(), StatxFlags::BASIC_STATS).ok()?;
        let root = StatxAttributes::MOUNT_ROOT;
        (stat.stx_attributes_mask.contains(root)).then(|| stat.stx_attributes.contains(root))
    }

    /// 관리자가 만든 `.Trash/사용자`가 있으면 그것을, 아니면 `.Trash-사용자`를 쓴다.
    pub fn volume_trash(top: &Path) -> io::Result<PathBuf> {
        let uid = rustix::process::getuid().as_raw();
        let shared = top.join(".Trash");
        let sticky = |m: std::fs::Metadata| m.is_dir() && m.permissions().mode() & 0o1000 != 0;
        if shared.symlink_metadata().is_ok_and(sticky) {
            let own = shared.join(uid.to_string());
            if make_private(&own).is_ok() && is_own(&own, uid) {
                return Ok(own);
            }
        }
        let own = top.join(format!(".Trash-{uid}"));
        make_private(&own)?;
        match is_own(&own, uid) {
            true => Ok(own),
            false => Err(io::ErrorKind::PermissionDenied.into()),
        }
    }

    /// 다른 사람의 폴더나 심볼릭 링크로 보내지 않는다. 폴더 주인이 파일을 지울 수 있다.
    fn is_own(folder: &Path, uid: u32) -> bool {
        folder
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir() && (m.uid() == uid || has_no_owners(folder, uid)))
    }

    /// 주인을 구분하지 않는 디스크(FAT, 옵션 없는 NTFS나 SMB)에서는 모두 한 사람의 것으로 보인다.
    /// 종류로 짐작하지 않고, 방금 만든 폴더도 내 것으로 보이지 않는지 확인한다.
    fn has_no_owners(folder: &Path, uid: u32) -> bool {
        let probe = folder.join(format!(".falclone-{}", std::process::id()));
        if DirBuilder::new().mode(0o700).create(&probe).is_err() {
            return false;
        }
        let owner = probe.symlink_metadata().map(|m| m.uid());
        let _ = std::fs::remove_dir(&probe);
        owner.is_ok_and(|owner| owner != uid)
    }

    fn make_private(folder: &Path) -> io::Result<()> {
        match DirBuilder::new().mode(0o700).create(folder) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            result => result,
        }
    }

    /// 정보 파일을 먼저 만들어 이름을 차지한 다음 옮긴다. `shown`은 정보 파일에 적을 원래 경로.
    pub fn move_into(folder: &Path, path: &Path, shown: &Path) -> io::Result<PathBuf> {
        let (files, infos) = (folder.join("files"), folder.join("info"));
        for dir in [&files, &infos] {
            DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let mut text = b"[Trash Info]\nPath=".to_vec();
        for byte in shown.as_os_str().as_bytes() {
            match byte {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                    text.push(*byte);
                }
                _ => write!(text, "%{byte:02X}")?,
            }
        }
        let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S");
        writeln!(text, "\nDeletionDate={now}")?;
        for n in 1_u64.. {
            let mut candidate = name.to_os_string();
            if n > 1 {
                candidate.push(format!(".{n}"));
            }
            let target = files.join(&candidate);
            candidate.push(".trashinfo");
            let mut info = match std::fs::File::create_new(infos.join(candidate)) {
                Ok(info) => info,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            };
            match info
                .write_all(&text)
                .and_then(|()| rename_new(path, &target))
            {
                Ok(()) => return Ok(target),
                Err(e) => {
                    forget_info(&target);
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        return Err(e);
                    }
                }
            }
        }
        unreachable!()
    }
}

/// 정해진 폴더로 옮기는 휴지통. 테스트에서 쓴다.
pub struct FolderTrash(pub PathBuf);

impl Trash for FolderTrash {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>> {
        std::fs::create_dir_all(&self.0)?;
        let name = path.file_name().context("파일 이름이 없음")?.to_os_string();
        for n in 0.. {
            let mut candidate = name.clone();
            if n > 0 {
                candidate.push(format!(" {n}"));
            }
            let target = self.0.join(candidate);
            match rename_new(path, &target) {
                Ok(()) => return Ok(Some(target)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        unreachable!()
    }
}

/// 휴지통에서 원래 자리로 옮긴다. 그 자리에 무엇이든 있으면 덮어쓰지 않고 실패한다.
pub fn restore(trashed: &Path, original: &Path) -> Result<()> {
    if let Err(error) = trashed.symlink_metadata() {
        if error.kind() == io::ErrorKind::PermissionDenied {
            bail!(permission_help());
        }
        bail!("휴지통에 파일이 없음");
    }
    if original.symlink_metadata().is_ok() {
        bail!("원래 자리에 다른 파일이 있음");
    }
    let folder = original.parent().context("원래 폴더를 알 수 없음")?;
    std::fs::create_dir_all(folder).context("원래 폴더를 만들 수 없음")?;
    rename_new(trashed, original).map_err(|error| match error.kind() {
        io::ErrorKind::AlreadyExists => anyhow::anyhow!("원래 자리에 다른 파일이 있음"),
        io::ErrorKind::PermissionDenied => anyhow::anyhow!(permission_help()),
        io::ErrorKind::CrossesDevices => {
            anyhow::anyhow!("휴지통과 다른 디스크라서 옮길 수 없음. 파일 관리자에서 되돌리세요.")
        }
        _ => error.into(),
    })?;
    forget_info(trashed);
    Ok(())
}

fn permission_help() -> &'static str {
    if cfg!(target_os = "macos") {
        "휴지통에 접근할 권한이 없음. 전체 디스크 접근 권한을 켜거나 Finder에서 되돌리세요."
    } else {
        "휴지통에 접근할 권한이 없음"
    }
}

/// freedesktop 휴지통은 파일마다 `info/이름.trashinfo`를 둔다. 파일을 꺼냈으므로 함께 정리한다.
fn forget_info(trashed: &Path) {
    let info = trashed.file_name().and_then(|name| {
        let files = trashed.parent().filter(|p| p.ends_with("files"))?;
        let mut name = name.to_os_string();
        name.push(".trashinfo");
        Some(files.parent()?.join("info").join(name))
    });
    if let Some(info) = info {
        let _ = std::fs::remove_file(info);
    }
}

/// 대상이 있으면 덮어쓰지 않는 이름 바꾸기
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        // 일부 파일 시스템(네트워크, exFAT 등)은 이 기능이 없다. 확인한 뒤 옮긴다.
        Err(rustix::io::Errno::INVAL | rustix::io::Errno::NOTSUP | rustix::io::Errno::NOSYS) => {
            if to.symlink_metadata().is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use super::freedesktop::{is_mount_root, mount_root, move_into, volume_trash};
    use super::*;

    /// 다른 디스크로는 복사하지도, 원본을 지우지도 않는다.
    #[test]
    fn never_copies_to_another_disk() {
        let here = tempfile::tempdir().unwrap();
        let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
            return;
        };
        let device = |p: &Path| p.metadata().unwrap().dev();
        if device(here.path()) == device(other.path()) {
            return;
        }
        let file = here.path().join("사진 1.jpg");
        std::fs::write(&file, "내용").unwrap();
        let error = move_into(other.path(), &file, &file).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::CrossesDevices);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "내용");
        for folder in ["files", "info"] {
            let left = std::fs::read_dir(other.path().join(folder)).unwrap();
            assert_eq!(left.count(), 0);
        }
    }

    #[test]
    fn finds_the_disk_and_refuses_other_peoples_folders() {
        assert_eq!(
            mount_root(Path::new("/dev/shm/x")).unwrap(),
            Path::new("/dev/shm")
        );
        // 오래된 커널
        assert!(is_mount_root(Path::new("/dev/shm"), None).unwrap());
        assert!(!is_mount_root(Path::new("/usr/bin"), None).unwrap());
        let dir = tempfile::tempdir().unwrap();
        let uid = rustix::process::getuid().as_raw();
        let own = volume_trash(dir.path()).unwrap();
        assert_eq!(own, dir.path().join(format!(".Trash-{uid}")));
        std::fs::remove_dir(&own).unwrap();
        std::os::unix::fs::symlink("/tmp", &own).unwrap();
        assert!(volume_trash(dir.path()).is_err());
        // 다른 사용자가 미리 만들어 둔 폴더 (주인을 바꾸려면 관리자 권한이 필요하다)
        std::fs::remove_file(&own).unwrap();
        std::fs::create_dir(&own).unwrap();
        std::fs::set_permissions(&own, PermissionsExt::from_mode(0o777)).unwrap();
        if std::os::unix::fs::chown(&own, Some(uid + 1), None).is_ok() {
            assert!(volume_trash(dir.path()).is_err());
        }
    }
}
