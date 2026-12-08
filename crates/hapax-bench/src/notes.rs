//! 마크다운 노트 폴더를 기준선 색인용 말뭉치로 읽는다(비공개 평가용).
//!
//! 무엇을 뺄지는 저장소 밖 설정 파일(JSON)이 정한다 — 목록 자체가 사적 정보라서다.
//! docid 는 노트 상대 경로의 FNV-1a 64 해시(`n` + 16진수)이고, 경로 대응표는 색인 폴더의 `docs.tsv` 에 둔다.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use hapax_eval::stats::{FNV_OFFSET, fnv1a64};
use serde::Deserialize;

use crate::miracl::Passage;

/// 말뭉치 설정. 예: `{"name": "notes", "root": "/path/to/notes", "exclude_dirs": ["Archive/"], "exclude_if_contains": ["회사명"]}`
#[derive(Debug, Deserialize)]
pub struct CorpusConfig {
    /// 캐시 안 폴더 이름(`$CACHE/notes/<name>/`).
    pub name: String,
    pub root: PathBuf,
    /// 루트 기준 상대 경로가 이 문자열로 시작하면 뺀다.
    #[serde(default)]
    pub exclude_dirs: Vec<String>,
    /// 본문(파일 이름 포함)에 이 문자열이 하나라도 있으면 노트를 통째로 뺀다(ASCII 대소문자 무시).
    #[serde(default)]
    pub exclude_if_contains: Vec<String>,
}

impl CorpusConfig {
    pub fn from_path(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
        let config: Self =
            serde_json::from_str(&text).with_context(|| format!("{} JSON", path.display()))?;
        ensure!(
            !config.name.is_empty()
                && config
                    .name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "말뭉치 이름 {:?} 은 영숫자·-·_ 만 쓴다",
            config.name
        );
        Ok(config)
    }
}

/// 비밀처럼 보이는 줄. 열쇠 접두(ghp_·sk-ant- 등)나 열쇠 낱말(password·token 등)이 있고
/// 숫자와 글자가 섞인 20자 이상의 연속 토큰이 함께 있으면 참이다. 개인 키 머리줄은 그것만으로 참이다.
/// 넉넉하게 잡는 쪽이다 — 평범한 줄이 몇 개 빠지는 비용이 비밀이 판정 묶음에 섞이는 비용보다 작다.
pub fn looks_secret(line: &str) -> bool {
    const PREFIXES: [&str; 9] = [
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "sk-ant-",
        "sk-proj-",
        "akia",
        "aiza",
    ];
    const KEYS: [&str; 10] = [
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "access_key",
        "credential",
        "비밀번호",
        "토큰",
    ];
    let lower = line.to_lowercase();
    if lower.contains("-----begin") && lower.contains("private key") {
        return true;
    }
    let keyed = PREFIXES
        .iter()
        .chain(KEYS.iter())
        .any(|k| lower.contains(k));
    keyed && credential_run(line)
}

fn credential_run(line: &str) -> bool {
    let (mut len, mut digit, mut alpha) = (0usize, false, false);
    for c in line.chars() {
        if c.is_ascii_alphanumeric() || "_-+/=.".contains(c) {
            len += 1;
            digit |= c.is_ascii_digit();
            alpha |= c.is_ascii_alphabetic();
            if len >= 20 && digit && alpha {
                return true;
            }
        } else {
            (len, digit, alpha) = (0, false, false);
        }
    }
    false
}

/// 읽은 노트와 대응표, 뺀 개수.
pub struct Notes {
    pub passages: Vec<Passage>,
    /// (docid, 상대 경로), passages 와 같은 순서.
    pub paths: Vec<(String, String)>,
    pub excluded_by_dir: usize,
    pub excluded_by_content: usize,
    /// 비밀처럼 보여 버린 줄 수.
    pub redacted_lines: usize,
}

pub fn docid(relative: &str) -> String {
    format!("n{:016x}", fnv1a64(FNV_OFFSET, relative.as_bytes()))
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("{} 를 읽지 못했다", dir.display()))?
    {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(&path, out)?;
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "md") {
            out.push(path);
        }
    }
    Ok(())
}

pub fn read(config: &CorpusConfig) -> Result<Notes> {
    let mut files = Vec::new();
    walk(&config.root, &mut files)?;
    files.sort();
    let needles: Vec<String> = config
        .exclude_if_contains
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let mut notes = Notes {
        passages: Vec::new(),
        paths: Vec::new(),
        excluded_by_dir: 0,
        excluded_by_content: 0,
        redacted_lines: 0,
    };
    for file in files {
        let relative = file
            .strip_prefix(&config.root)
            .expect("walk 는 root 아래만 돈다")
            .to_string_lossy()
            .into_owned();
        if config
            .exclude_dirs
            .iter()
            .any(|d| relative.starts_with(d.as_str()))
        {
            notes.excluded_by_dir += 1;
            continue;
        }
        let Ok(body) = fs::read_to_string(&file) else {
            continue; // UTF-8 아님
        };
        let title = file
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let text = format!("{title}\n{body}");
        let lowered = text.to_ascii_lowercase();
        if needles
            .iter()
            .any(|needle| lowered.contains(needle.as_str()))
        {
            notes.excluded_by_content += 1;
            continue;
        }
        let mut kept = Vec::new();
        for line in text.lines() {
            if looks_secret(line) {
                notes.redacted_lines += 1;
            } else {
                kept.push(line);
            }
        }
        let text = kept.join("\n");
        let id = docid(&relative);
        notes.paths.push((id.clone(), relative));
        notes.passages.push(Passage { docid: id, text });
    }
    let mut ids: Vec<&str> = notes.paths.iter().map(|(id, _)| id.as_str()).collect();
    ids.sort_unstable();
    let before = ids.len();
    ids.dedup();
    ensure!(ids.len() == before, "docid 해시 충돌이 있다");
    Ok(notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_lines() {
        assert!(looks_secret(
            "export GITHUB_TOKEN=ghp_a1b2c3d4e5f6g7h8i9j0k1l2"
        ));
        assert!(looks_secret("password: Xy7pQ2rT9vW4zK8mN3bL"));
        assert!(looks_secret("-----BEGIN OPENSSH PRIVATE KEY-----"));
        assert!(!looks_secret("토큰 수를 세는 방법은 BM25 문서에 있다"));
        assert!(!looks_secret("token 은 분석기의 출력 단위다"));
        assert!(!looks_secret(
            "커밋 1a695b5c3d2e1f0a9b8c7d6e5f4a3b2c1d0e9f8a 를 보라"
        ));
    }

    #[test]
    fn docid_is_stable() {
        assert_eq!(docid("a/b.md"), docid("a/b.md"));
        assert_ne!(docid("a/b.md"), docid("a/c.md"));
        assert!(docid("a/b.md").starts_with('n') && docid("a/b.md").len() == 17);
    }
}
