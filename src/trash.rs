//! 휴지통. 파일을 옮기기만 하고, 지우는 코드는 없다.

use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rustix::fs::{CWD, RenameFlags, renameat_with};

pub trait Trash: Send + Sync {
    /// 휴지통으로 옮긴다. 옮긴 위치를 바로 알 수 있으면 돌려준다.
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>>;

    /// 이 파일이 있는 디스크에서 휴지통을 쓸 수 있는지. 미리 보기에서 확인한다.
    /// 빈 휴지통 폴더를 만들 수 있다. 만들어 봐야 내 것이 되는지 알 수 있는 디스크가 있다.
    fn ready(&self, path: &Path) -> Result<()> {
        let _ = path;
        Ok(())
    }

    /// [`Trash::locate`]가 휴지통을 정말 찾아보는지. 아니면 못 찾았어도 없다고 할 수 없다.
    fn can_locate(&self) -> bool {
        false
    }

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
        freedesktop::trash(path, &freedesktop::home()?).map(Some)
    }

    fn ready(&self, path: &Path) -> Result<()> {
        freedesktop::ready(path, &freedesktop::home()?)
    }

    fn can_locate(&self) -> bool {
        true
    }

    fn locate(&self, originals: &[PathBuf], since: i64) -> Result<Vec<Option<PathBuf>>> {
        use std::collections::HashMap;
        let mut found: HashMap<PathBuf, (i64, PathBuf)> = HashMap::new();
        for item in trash::os_limited::list()? {
            if item.time_deleted < since {
                continue;
            }
            let info = PathBuf::from(&item.id);
            let files = info
                .parent()
                .and_then(Path::parent)
                .map(|f| f.join("files"));
            // 다른 사용자가 만든 휴지통에 적힌 말은 믿지 않는다.
            let Some(files) = files.filter(|f| freedesktop::is_own(f)) else {
                continue;
            };
            let Some(name) = info.file_stem() else {
                continue;
            };
            let place = files.join(name);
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
    use std::ffi::{OsStr, OsString};
    use std::fs::DirBuilder;
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    use rustix::fs::{Access, AtFlags, StatxAttributes, StatxFlags, access, statx};

    use super::*;

    pub fn home() -> Result<PathBuf> {
        let data = dirs::data_dir().context("휴지통 위치를 알 수 없음")?;
        Ok(data.join("Trash"))
    }

    pub fn trash(path: &Path, home: &Path) -> Result<PathBuf> {
        let (folder, top) = folder_for(path, home)?;
        // 디스크의 휴지통에는 그 디스크 안에서의 경로를 적는다.
        let shown = match &top {
            Some(top) => path.strip_prefix(top)?,
            None => path,
        };
        move_into(&folder, path, shown).context("휴지통으로 옮길 수 없음")
    }

    /// 이 파일을 보낼 휴지통. 홈과 다른 디스크면 그 디스크가 연결된 폴더도 돌려준다.
    pub fn folder_for(path: &Path, home: &Path) -> Result<(PathBuf, Option<PathBuf>)> {
        let top = mount_root(path).context("디스크를 확인할 수 없음")?;
        let near = home.ancestors().find(|p| p.exists());
        if let Some(near) = near
            && mount_root(&near.join("x")).is_ok_and(|t| t == top)
        {
            // sudo로 실행하면 다른 사람의 홈일 수 있다.
            if near.metadata()?.uid() != uid() {
                bail!("홈의 휴지통이 다른 사용자의 것임: {}", near.display());
            }
            return Ok((home.to_owned(), None));
        }
        let folder = volume_trash(&top).context("이 디스크에는 휴지통을 쓸 수 없음")?;
        Ok((folder, Some(top)))
    }

    fn uid() -> u32 {
        rustix::process::getuid().as_raw()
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
        let uid = uid();
        let shared = top.join(".Trash");
        let sticky = |m: std::fs::Metadata| m.is_dir() && m.permissions().mode() & 0o1000 != 0;
        if shared.symlink_metadata().is_ok_and(sticky) {
            let own = shared.join(uid.to_string());
            if make_private(&own).is_ok() && is_own(&own) {
                return Ok(own);
            }
        }
        let own = top.join(format!(".Trash-{uid}"));
        make_private(&own)?;
        match is_own(&own) {
            true => Ok(own),
            false => Err(io::Error::other(
                "디스크의 휴지통 폴더가 다른 사용자의 것으로 보임",
            )),
        }
    }

    /// 내 것으로 보이는 진짜 폴더인지. 폴더 주인은 안의 파일을 지울 수 있다.
    /// 주인을 구분하지 않게 연결한 디스크에서는 남의 것과 구별할 수 없으므로 쓰지 않는다.
    pub fn is_own(folder: &Path) -> bool {
        let meta = folder.symlink_metadata();
        meta.is_ok_and(|m| m.is_dir() && m.uid() == uid())
    }

    /// 나만 쓸 수 있는 폴더를 만든다. 이미 있는 내 폴더에 다른 사람이 쓸 수 있으면 막는다.
    /// 권한이 없는 파일 시스템(FAT)에서는 막을 수 없지만, 거기서는 어느 파일이나 마찬가지다.
    fn make_private(folder: &Path) -> io::Result<()> {
        match DirBuilder::new().mode(0o700).create(folder) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            result => return result,
        }
        let mode = folder.symlink_metadata()?.permissions().mode();
        if is_own(folder) && mode & 0o022 != 0 {
            let _ = std::fs::set_permissions(folder, PermissionsExt::from_mode(0o700));
        }
        Ok(())
    }

    /// 휴지통 안에서 쓸 이름. 뒤에 `.번호.trashinfo`가 붙어도 255바이트를 넘지 않게 자른다.
    /// 원래 이름은 정보 파일에 있다.
    fn short_name(name: &OsStr) -> OsString {
        let mut end = name.len().min(225);
        let bytes = name.as_bytes();
        while end < bytes.len() && end > 200 && bytes[end] & 0xc0 == 0x80 {
            end -= 1; // 글자 중간
        }
        OsStr::from_bytes(&bytes[..end]).to_owned()
    }

    /// `files`와 `info`를 준비한다. 휴지통이 처음이면 만든다.
    fn prepare(folder: &Path) -> io::Result<(PathBuf, PathBuf)> {
        let (files, infos) = (folder.join("files"), folder.join("info"));
        if let Some(parent) = folder.parent() {
            std::fs::create_dir_all(parent)?;
        }
        for dir in [folder, &files, &infos] {
            make_private(dir)?;
        }
        if !is_own(&files) || !is_own(&infos) {
            return Err(io::Error::other("휴지통 안의 폴더가 내 것이 아님"));
        }
        Ok((files, infos))
    }

    /// 옮기지 않고 확인할 수 있는 것은 모두 확인한다.
    pub fn ready(path: &Path, home: &Path) -> Result<()> {
        let (folder, _) = folder_for(path, home)?;
        let (files, infos) = prepare(&folder)?;
        let source = path.parent().context("상위 폴더가 없음")?;
        for dir in [files.as_path(), &infos, source] {
            access(dir, Access::WRITE_OK | Access::EXEC_OK)?;
        }
        // 한 디스크 안에서도 나뉘어 있으면(btrfs 하위 볼륨) 이름만 바꿔 옮길 수 없다.
        // overlayfs는 파일과 폴더의 장치 번호가 다르므로 폴더끼리 비교한다.
        if files.metadata()?.dev() != source.metadata()?.dev() {
            bail!("휴지통과 다른 디스크임");
        }
        Ok(())
    }

    /// 정보 파일을 먼저 만들어 이름을 차지한 다음 옮긴다. `shown`은 정보 파일에 적을 원래 경로.
    pub fn move_into(folder: &Path, path: &Path, shown: &Path) -> io::Result<PathBuf> {
        let (files, infos) = prepare(folder)?;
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
            let mut candidate = short_name(name);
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

    use super::freedesktop::{
        folder_for, is_mount_root, mount_root, move_into, ready, volume_trash,
    };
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

    #[test]
    fn long_names_fit() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["가".repeat(84), "a".repeat(255)] {
            let file = dir.path().join(&name);
            std::fs::write(&file, &name).unwrap();
            let place = move_into(&dir.path().join("t"), &file, &file).unwrap();
            assert!(place.file_name().unwrap().to_str().is_some());
            restore(&place, &file).unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), name);
        }
    }

    #[test]
    fn keeps_others_out_of_an_existing_trash() {
        let dir = tempfile::tempdir().unwrap();
        let trash = dir.path().join("Trash");
        let open = |p: &Path| std::fs::set_permissions(p, PermissionsExt::from_mode(0o777));
        std::fs::create_dir_all(trash.join("files")).unwrap();
        open(&trash).unwrap();
        open(&trash.join("files")).unwrap();
        let file = dir.path().join("a");
        std::fs::write(&file, "a").unwrap();
        let place = move_into(&trash, &file, &file).unwrap();
        for folder in [&trash, &trash.join("files")] {
            let mode = folder.metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        restore(&place, &file).unwrap();
        // `files`가 다른 곳을 가리키는 링크면 보내지 않는다.
        std::fs::remove_dir(trash.join("files")).unwrap();
        std::os::unix::fs::symlink(dir.path(), trash.join("files")).unwrap();
        assert!(ready(&file, &trash).is_err(), "미리 보기에서도 안다");
        assert!(move_into(&trash, &file, &file).is_err() && file.exists());
    }

    #[test]
    fn does_not_use_the_home_trash_of_someone_else() {
        let dir = tempfile::tempdir().unwrap();
        let (file, home) = (dir.path().join("a"), dir.path().join("home"));
        std::fs::write(&file, "a").unwrap();
        std::fs::create_dir(&home).unwrap();
        let trash = home.join("share/Trash");
        assert!(folder_for(&file, &trash).is_ok());
        // 주인을 바꾸려면 관리자 권한이 필요하다.
        if std::os::unix::fs::chown(&home, Some(12345), None).is_ok() {
            assert!(folder_for(&file, &trash).is_err());
        }
    }
}
