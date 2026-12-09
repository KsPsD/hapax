//! 설정·캐시 위치와 말뭉치 설정 적재.
//!
//! - 설정 폴더: `$HAPAX_CONFIG_DIR` → `$XDG_CONFIG_HOME/hapax` → `~/.config/hapax`. 말뭉치 설정은 그 아래
//!   `corpora/<이름>.json` 이고 형식은 [`hapax_core::corpus::CorpusConfig`] 다.
//! - 캐시 루트: `$HAPAX_CACHE` → `$XDG_CACHE_HOME/hapax` → `~/.cache/hapax`(`hapax-bench` 와 같은 순서). 말뭉치
//!   캐시는 그 아래 `corpora/<이름>/` 이다.
//! - XDG 변수는 비었거나 상대 경로면 없는 것으로 본다(XDG Base Directory 규약).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use hapax_core::analysis::{Arm, hex};
use hapax_core::corpus::{CorpusConfig, valid_name};
use sha2::{Digest, Sha256};

fn env_dir(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn home() -> Result<PathBuf> {
    env_dir("HOME").context("HOME 이 없거나 절대 경로가 아니다")
}

/// 설정 폴더.
pub fn config_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("HAPAX_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(dir) = env_dir("XDG_CONFIG_HOME") {
        return Ok(dir.join("hapax"));
    }
    Ok(home()?.join(".config").join("hapax"))
}

/// 캐시 루트.
pub fn cache_root() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("HAPAX_CACHE").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(dir) = env_dir("XDG_CACHE_HOME") {
        return Ok(dir.join("hapax"));
    }
    Ok(home()?.join(".cache").join("hapax"))
}

/// 이름으로 고른 말뭉치: 설정과 그 sha256, 캐시 폴더.
#[derive(Debug)]
pub struct Corpus {
    pub name: String,
    pub config_path: PathBuf,
    pub config: CorpusConfig,
    /// 설정 파일 바이트의 sha256(16진수). 바뀌면 색인이 낡은 것이다.
    pub config_sha256: String,
    /// `<캐시 루트>/corpora/<이름>/`
    pub dir: PathBuf,
}

impl Corpus {
    /// `<설정 폴더>/corpora/<이름>.json` 을 읽는다. 설정의 `name` 은 파일 이름과 같아야 하고 `root` 는 절대 경로여야 한다
    /// (hit 의 `path` 를 절대 경로로 내기 때문이다).
    pub fn load(name: &str) -> Result<Self> {
        ensure!(
            valid_name(name),
            "말뭉치 이름 {name:?} 은 영숫자·-·_ 만 쓴다"
        );
        let config_path = config_dir()?.join("corpora").join(format!("{name}.json"));
        let bytes = fs::read(&config_path).with_context(|| {
            format!(
                "말뭉치 {name:?} 의 설정 {} 를 읽지 못했다",
                config_path.display()
            )
        })?;
        let text = std::str::from_utf8(&bytes)
            .with_context(|| format!("{} 가 UTF-8 이 아니다", config_path.display()))?;
        let config = CorpusConfig::from_json(text)
            .with_context(|| format!("{} 를 해석하지 못했다", config_path.display()))?;
        ensure!(
            config.name == name,
            "{} 의 name {:?} 이 파일 이름 {name:?} 과 다르다",
            config_path.display(),
            config.name
        );
        ensure!(
            config.root.is_absolute(),
            "{} 의 root 는 절대 경로여야 한다",
            config_path.display()
        );
        Ok(Self {
            name: name.to_owned(),
            config_path,
            config,
            config_sha256: hex(&Sha256::digest(&bytes)),
            dir: cache_root()?.join("corpora").join(name),
        })
    }

    pub fn index_path(&self, arm: Arm) -> PathBuf {
        self.dir.join(format!("index-{}.idx", arm.name()))
    }

    pub fn manifest_path(&self, arm: Arm) -> PathBuf {
        self.dir.join(format!("manifest-{}.json", arm.name()))
    }

    pub fn lock_path(&self) -> PathBuf {
        self.dir.join(".lock")
    }

    pub fn root(&self) -> &Path {
        &self.config.root
    }
}
