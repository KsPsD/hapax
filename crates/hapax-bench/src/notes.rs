//! 마크다운 노트 폴더를 기준선 색인용 말뭉치로 읽는다(비공개 평가용).
//!
//! 무엇을 뺄지는 저장소 밖 설정 파일(JSON)이 정한다 — 목록 자체가 사적 정보라서다.
//! docid 는 노트 상대 경로의 FNV-1a 64 해시(`n` + 16진수)다.
//!
//! 노트 폴더는 계속 바뀐다. 그래서 평가는 한 번 뜬 사본([`write_snapshot`], `snapshot.jsonl`)만 읽는다.
//! 색인·검색·판정 풀이 같은 본문을 봐야 판정이 run 과 맞는다. 색인 조건의 말뭉치 지문은 이 사본의 sha256 이다.

use std::fs;
use std::path::{Path, PathBuf};

use std::io::{BufRead, BufReader, BufWriter, Write};

use anyhow::{Context, Result, ensure};
use hapax_eval::stats::{FNV_OFFSET, fnv1a64};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::miracl::Passage;

/// 말뭉치 설정. 예: `{"name": "notes", "root": "/path/to/notes", "exclude_dirs": ["Archive/"], "exclude_if_contains": ["회사명"]}`
#[derive(Debug, Deserialize)]
pub struct CorpusConfig {
    /// 캐시 안 폴더 이름(`$CACHE/notes/<name>/`).
    pub name: String,
    pub root: PathBuf,
    /// 루트 기준 상대 경로가 이 문자열로 시작하면 뺀다. 문자열 접두라서 폴더는 끝에 `/` 를 붙인다
    /// (`Archive` 는 `Archived/` 도 뺀다).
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
    /// UTF-8 이 아니어서 읽지 못한 `.md` 파일 수.
    pub skipped_non_utf8: usize,
    /// 따라가지 않은 심볼릭 링크(파일·폴더) 수.
    pub skipped_links: usize,
}

pub fn docid(relative: &str) -> String {
    format!("n{:016x}", fnv1a64(FNV_OFFSET, relative.as_bytes()))
}

/// 숨김(`.` 으로 시작) 항목은 건너뛰고, 심볼릭 링크는 따라가지 않고 센다.
fn walk(dir: &Path, out: &mut Vec<PathBuf>, links: &mut usize) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("{} 를 읽지 못했다", dir.display()))?
    {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            *links += 1;
        } else if kind.is_dir() {
            walk(&path, out, links)?;
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "md") {
            out.push(path);
        }
    }
    Ok(())
}

pub fn read(config: &CorpusConfig) -> Result<Notes> {
    let mut files = Vec::new();
    let mut skipped_links = 0usize;
    walk(&config.root, &mut files, &mut skipped_links)?;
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
        skipped_non_utf8: 0,
        skipped_links,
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
            notes.skipped_non_utf8 += 1;
            continue;
        };
        // BOM 은 본문이 아니다. 남기면 첫 낱말에 붙는다.
        let body = body.strip_prefix('\u{feff}').unwrap_or(&body);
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

/// 사본 파일 이름(`$CACHE/notes/<이름>/` 안).
pub const SNAPSHOT_FILE: &str = "snapshot.jsonl";

#[derive(Serialize, Deserialize)]
struct Entry {
    docid: String,
    path: String,
    text: String,
}

/// 얼린 말뭉치.
pub struct Snapshot {
    pub passages: Vec<Passage>,
    /// (docid, 상대 경로), passages 와 같은 순서.
    pub paths: Vec<(String, String)>,
    /// 사본 파일의 sha256.
    pub fingerprint: String,
}

/// 읽은 노트를 `dir/snapshot.jsonl` 로 얼리고 그 sha256 을 돌려준다. 임시 파일에 쓴 뒤 이름을 바꾼다.
pub fn write_snapshot(dir: &Path, notes: &Notes) -> Result<String> {
    fs::create_dir_all(dir)?;
    let path = dir.join(SNAPSHOT_FILE);
    let partial = dir.join(format!("{SNAPSHOT_FILE}.partial"));
    let mut out = BufWriter::new(fs::File::create(&partial)?);
    for ((docid, relative), passage) in notes.paths.iter().zip(&notes.passages) {
        let entry = Entry {
            docid: docid.clone(),
            path: relative.clone(),
            text: passage.text.clone(),
        };
        serde_json::to_writer(&mut out, &entry)?;
        out.write_all(b"\n")?;
    }
    out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    fs::rename(&partial, &path)?;
    fingerprint(&path)
}

/// 사본 파일의 sha256(16진수).
pub fn fingerprint(path: &Path) -> Result<String> {
    let bytes = fs::read(path)
        .with_context(|| format!("{} 가 없다 — notes-snapshot 을 먼저 돌려라", path.display()))?;
    Ok(format!("{:x}", Sha256::digest(&bytes)))
}

pub fn read_snapshot(dir: &Path) -> Result<Snapshot> {
    let path = dir.join(SNAPSHOT_FILE);
    let fingerprint = fingerprint(&path)?;
    let mut snapshot = Snapshot {
        passages: Vec::new(),
        paths: Vec::new(),
        fingerprint,
    };
    for line in BufReader::new(fs::File::open(&path)?).lines() {
        let entry: Entry = serde_json::from_str(&line?)
            .with_context(|| format!("{} 의 줄을 읽지 못했다", path.display()))?;
        ensure!(
            entry.docid == docid(&entry.path),
            "{} 의 docid {} 가 경로와 맞지 않는다",
            path.display(),
            entry.docid
        );
        snapshot.paths.push((entry.docid.clone(), entry.path));
        snapshot.passages.push(Passage {
            docid: entry.docid,
            text: entry.text,
        });
    }
    Ok(snapshot)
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
    fn snapshot_round_trips_and_fingerprints_content() {
        let dir = std::env::temp_dir().join(format!("hapax-snapshot-{}", std::process::id()));
        let notes = |text: &str| Notes {
            passages: vec![Passage {
                docid: docid("a/b.md"),
                text: text.to_owned(),
            }],
            paths: vec![(docid("a/b.md"), "a/b.md".to_owned())],
            excluded_by_dir: 0,
            excluded_by_content: 0,
            redacted_lines: 0,
            skipped_non_utf8: 0,
            skipped_links: 0,
        };
        let first = write_snapshot(&dir, &notes("b\n첫 줄\t탭과 \"따옴표\"")).unwrap();
        let read = read_snapshot(&dir).unwrap();
        assert_eq!(read.fingerprint, first);
        assert_eq!(read.paths, vec![(docid("a/b.md"), "a/b.md".to_owned())]);
        assert_eq!(read.passages[0].text, "b\n첫 줄\t탭과 \"따옴표\"");
        let second = write_snapshot(&dir, &notes("b\n바뀐 줄")).unwrap();
        assert_ne!(second, first);
        assert_eq!(read_snapshot(&dir).unwrap().fingerprint, second);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn read_counts_what_it_skips_and_drops_the_bom() {
        let root = std::env::temp_dir().join(format!("hapax-notes-read-{}", std::process::id()));
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(root.join("a/bom.md"), "\u{feff}첫 줄\n둘째 줄").unwrap();
        fs::write(root.join("a/latin1.md"), [0xC0u8, 0xFF, b'\n']).unwrap();
        std::os::unix::fs::symlink(root.join("a/bom.md"), root.join("link.md")).unwrap();
        let config = CorpusConfig {
            name: "t".into(),
            root: root.clone(),
            exclude_dirs: Vec::new(),
            exclude_if_contains: Vec::new(),
        };
        let notes = read(&config).unwrap();
        assert_eq!(notes.passages.len(), 1);
        assert_eq!(notes.passages[0].text, "bom\n첫 줄\n둘째 줄");
        assert_eq!((notes.skipped_non_utf8, notes.skipped_links), (1, 1));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn docid_is_stable() {
        assert_eq!(docid("a/b.md"), docid("a/b.md"));
        assert_ne!(docid("a/b.md"), docid("a/c.md"));
        assert!(docid("a/b.md").starts_with('n') && docid("a/b.md").len() == 17);
    }
}
