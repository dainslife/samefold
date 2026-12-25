//! 운영체제의 파일 관리자로 넘기기

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// Finder(또는 파일 관리자)에서 위치를 보여 준다.
pub fn reveal(path: &Path) -> Result<()> {
    exists(path)?;
    if cfg!(target_os = "macos") {
        launch(Command::new("/usr/bin/open").arg("-R").arg(path))
    } else {
        launch(Command::new(xdg_open()?).arg(path.parent().unwrap_or(path)))
    }
}

/// 기본 앱으로 연다.
pub fn open(path: &Path) -> Result<()> {
    exists(path)?;
    let program = if cfg!(target_os = "macos") {
        PathBuf::from("/usr/bin/open")
    } else {
        xdg_open()?
    };
    launch(Command::new(program).arg(path))
}

fn xdg_open() -> Result<PathBuf> {
    let found = crate::paths::programs("xdg-open", &[]);
    found.into_iter().next().context("xdg-open을 찾을 수 없음")
}

fn exists(path: &Path) -> Result<()> {
    if path.symlink_metadata().is_err() {
        bail!("파일을 찾을 수 없음: {}", path.display());
    }
    Ok(())
}

fn launch(command: &mut Command) -> Result<()> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("파일 관리자를 열 수 없음")?;
    // 끝난 프로세스를 거둔다.
    std::thread::spawn(move || child.wait());
    Ok(())
}
