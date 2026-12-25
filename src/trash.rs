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
        trash::delete(path)?;
        Ok(None)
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
