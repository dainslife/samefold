//! 사용자 설정과 앱 데이터 폴더

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::similar::Level;

const MAX_RECENT: usize = 10;

/// 무엇을 찾을지
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    /// 내용이 완전히 같은 파일
    #[default]
    Same,
    /// 크기나 형식이 다른 같은 이미지
    Similar,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 스캔할 폴더
    #[serde(with = "escaped")]
    pub roots: Vec<PathBuf>,
    /// 최소 파일 크기. 사용자가 적은 그대로 ("1MB")
    pub min_size: String,
    pub hidden: bool,
    pub mode: Mode,
    /// 비슷한 이미지를 찾을 때의 최소 크기. 줄인 사본은 작으므로 따로 둔다.
    pub picture_min_size: String,
    pub level: Level,
    /// 휴지통으로 보내지 않을 폴더
    #[serde(with = "escaped")]
    pub protected: Vec<PathBuf>,
    /// 자동 고르기에서 우선할 폴더. 앞에 있을수록 먼저.
    #[serde(with = "escaped")]
    pub preferred: Vec<PathBuf>,
    #[serde(with = "escaped")]
    pub recent: Vec<PathBuf>,
}

/// UTF-8이 아닌 폴더 이름도 저장할 수 있게, 결과 파일과 같은 방식으로 이스케이프한다.
mod escaped {
    use std::path::PathBuf;

    use serde::{Deserialize, Deserializer, Serializer};

    use crate::paths;

    pub fn serialize<S: Serializer>(list: &[PathBuf], out: S) -> Result<S::Ok, S::Error> {
        out.collect_seq(list.iter().map(|p| paths::encode(p)))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<PathBuf>, D::Error> {
        let list = Vec::<String>::deserialize(from)?;
        list.iter()
            .map(|p| paths::decode(p).map_err(serde::de::Error::custom))
            .collect()
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            roots: vec![],
            min_size: "1MB".into(),
            hidden: false,
            mode: Mode::Same,
            picture_min_size: "20KB".into(),
            level: Level::Strict,
            protected: vec![],
            preferred: vec![],
            recent: vec![],
        }
    }
}

impl Settings {
    /// 지금 고른 모드의 최소 크기 칸
    pub fn min_size_text(&mut self) -> &mut String {
        match self.mode {
            Mode::Same => &mut self.min_size,
            Mode::Similar => &mut self.picture_min_size,
        }
    }

    /// 읽을 수 없으면 기본값으로 시작하되, 망가진 파일은 `.bad`로 남겨 둔다.
    /// 보호 폴더도 사라지므로 두 번째 값으로 알린다.
    pub fn load(data_dir: &Path) -> (Self, Option<String>) {
        let path = data_dir.join("settings.json");
        let problem = match std::fs::read(&path) {
            Ok(text) => match serde_json::from_slice(&text) {
                Ok(settings) => return (settings, None),
                Err(error) => error.to_string(),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return (Self::default(), None);
            }
            Err(error) => error.to_string(),
        };
        let _ = std::fs::rename(&path, path.with_extension("json.bad"));
        let text = format!(
            "설정을 읽을 수 없어 처음 상태로 시작합니다. 보호 폴더를 다시 추가하세요. ({problem})"
        );
        (Self::default(), Some(text))
    }

    pub fn save(&self, data_dir: &Path) -> Result<()> {
        let path = data_dir.join("settings.json");
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(self)?)
            .and_then(|()| std::fs::rename(&temp, &path))
            .context("설정을 저장할 수 없음")
    }

    pub fn add_recent(&mut self, path: &Path) {
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_owned());
        self.recent.truncate(MAX_RECENT);
    }
}

/// `FALCLONE_DATA_DIR`로 바꿀 수 있다.
pub fn data_dir() -> Result<PathBuf> {
    let dir = match std::env::var_os("FALCLONE_DATA_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => dirs::data_local_dir()
            .context("앱 데이터 폴더를 찾을 수 없음")?
            .join("Falclone"),
    };
    std::fs::create_dir_all(dir.join("scans"))
        .with_context(|| format!("앱 데이터 폴더를 만들 수 없음: {}", dir.display()))?;
    Ok(dir)
}

/// 겹치지 않는 새 결과 파일 경로
pub fn new_scan_path(data_dir: &Path) -> PathBuf {
    let name = chrono::Local::now().format("%Y-%m-%d %H.%M.%S").to_string();
    (0..)
        .map(|n| match n {
            0 => format!("{name}.{}", crate::db::EXTENSION),
            n => format!("{name} ({n}).{}", crate::db::EXTENSION),
        })
        .map(|name| data_dir.join("scans").join(name))
        .find(|p| !p.exists())
        .expect("빈 이름은 언젠가 나온다")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_loads_and_survives_damage() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings {
            hidden: true,
            ..Default::default()
        };
        settings.add_recent(Path::new("/a"));
        settings.add_recent(Path::new("/b"));
        settings.add_recent(Path::new("/a"));
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"/\xbb\xe7\xc1\xf8\\");
        settings.roots.push(name.into());
        settings.protected.push(name.into());
        assert_eq!(settings.recent, [Path::new("/a"), Path::new("/b")]);
        settings.save(dir.path()).unwrap();
        assert_eq!(Settings::load(dir.path()), (settings, None));
        std::fs::write(dir.path().join("settings.json"), "{").unwrap();
        let (settings, problem) = Settings::load(dir.path());
        assert_eq!(settings, Settings::default());
        assert!(problem.unwrap().contains("보호 폴더"));
        assert!(dir.path().join("settings.json.bad").exists());
    }
}
