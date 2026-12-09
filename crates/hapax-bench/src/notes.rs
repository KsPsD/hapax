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

use anyhow::{Context, Result, bail, ensure};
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

/// 사본 본문에서 내보낼 파일 내용. 사본은 본문 앞에 파일 이름(확장자 뺀 것)을 한 줄 붙여 두었으므로,
/// 첫 줄이 그 이름이면 뗀다. 비밀처럼 보여 버린 줄은 사본에 없으므로 내보낸 파일에도 없다.
pub fn file_text<'a>(relative: &str, text: &'a str) -> &'a str {
    let Some(stem) = Path::new(relative).file_stem().map(|s| s.to_string_lossy()) else {
        return text;
    };
    match text.split_once('\n') {
        Some((first, rest)) if first == stem.as_ref() => rest,
        None if text == stem.as_ref() => "",
        _ => text,
    }
}

/// `export` 가 트리 옆에 남기는 표식(`export.json`). 에이전트의 작업 폴더(`tree/`) 밖에 둔다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportMeta {
    /// 말뭉치 이름.
    pub corpus: String,
    /// 내보낸 사본 파일의 sha256.
    pub snapshot: String,
    /// 트리 지문([`tree_fingerprint`]).
    pub tree: String,
    pub files: usize,
    pub bytes: u64,
}

/// 내보낸 폴더 안의 트리 폴더 이름과 표식 파일 이름.
pub const EXPORT_TREE: &str = "tree";
pub const EXPORT_META: &str = "export.json";

/// 절대 경로·`.`·`..`·빈 이름 없이 평범한 이름들로만 된 상대 경로인가. `a//b`·`a/./b` 처럼 `Path` 가 정규화해
/// 받아 주는 꼴도 거부한다(디스크 경로와 docid·검색 출력의 경로가 갈리지 않게).
fn plain_relative(relative: &str) -> bool {
    use std::path::Component;
    !relative.is_empty()
        && relative
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
        && Path::new(relative)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// 사본을 `dir/tree/<상대 경로>` 파일들로 풀고 `dir/export.json` 을 남긴다. 파일 내용은 [`file_text`] 에
/// 줄바꿈 하나를 붙인 것이다. `dir/tree` 가 이미 있으면 오류다. 임시 폴더(`tree.partial`)에 다 쓴 뒤 이름을 바꾸고,
/// 표식은 마지막에 쓴다(표식이 있으면 트리가 다 쓰인 것이다).
pub fn export(dir: &Path, corpus: &str, snapshot: &Snapshot) -> Result<ExportMeta> {
    let tree = dir.join(EXPORT_TREE);
    ensure!(
        !tree.exists(),
        "{} 가 이미 있다 — 다른 출력 폴더를 쓰거나 지워라",
        tree.display()
    );
    let partial = dir.join(format!("{EXPORT_TREE}.partial"));
    if partial.exists() {
        // 끊긴 이전 내보내기의 잔해다. 표식이 없으므로 아무도 쓰지 않는다.
        fs::remove_dir_all(&partial)?;
    }
    fs::create_dir_all(&partial)?;
    for ((_, relative), passage) in snapshot.paths.iter().zip(&snapshot.passages) {
        ensure!(
            plain_relative(relative),
            "사본의 경로 {relative:?} 가 트리 밖을 가리킬 수 있다"
        );
        let path = partial.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut body = file_text(relative, &passage.text).to_owned();
        if !body.is_empty() {
            body.push('\n');
        }
        // create_new: 같은 경로가 두 번 나오면 덮어쓰지 않고 멈춘다.
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("{} 를 만들지 못했다", path.display()))?;
        file.write_all(body.as_bytes())?;
    }
    fs::rename(&partial, &tree)?;
    let (fingerprint, files, bytes) = tree_fingerprint(&tree)?;
    ensure!(
        files == snapshot.paths.len(),
        "트리 파일 {files}개가 사본 문서 {}개와 다르다",
        snapshot.paths.len()
    );
    let meta = ExportMeta {
        corpus: corpus.to_owned(),
        snapshot: snapshot.fingerprint.clone(),
        tree: fingerprint,
        files,
        bytes,
    };
    let temporary = dir.join(format!("{EXPORT_META}.partial"));
    fs::write(&temporary, serde_json::to_string_pretty(&meta)?)?;
    fs::rename(&temporary, dir.join(EXPORT_META))?;
    Ok(meta)
}

pub fn read_export_meta(dir: &Path) -> Result<ExportMeta> {
    let path = dir.join(EXPORT_META);
    let text = fs::read_to_string(&path).with_context(|| {
        format!(
            "{} 가 없다 — notes-export 로 만든 폴더가 아니거나 끊긴 내보내기다",
            path.display()
        )
    })?;
    serde_json::from_str(&text).with_context(|| format!("{}", path.display()))
}

/// 트리 지문: 트리 안 모든 파일(숨김 포함)을 상대 경로 순으로 (경로, 0x00, 길이 8바이트, 내용) 이어 sha256 한다.
/// 파일·폴더가 아닌 항목(심볼릭 링크 등)이 있으면 오류다. (지문, 파일 수, 바이트 수)를 돌려준다.
pub fn tree_fingerprint(tree: &Path) -> Result<(String, usize, u64)> {
    let mut files = Vec::new();
    collect_files(tree, tree, &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    let mut bytes = 0u64;
    for (relative, path) in &files {
        let content =
            fs::read(path).with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
        hasher.update(relative.as_bytes());
        hasher.update([0u8]);
        hasher.update((content.len() as u64).to_le_bytes());
        hasher.update(&content);
        bytes += content.len() as u64;
    }
    Ok((format!("{:x}", hasher.finalize()), files.len(), bytes))
}

/// 트리 안 모든 파일의 상대 경로(이름순).
pub fn list_tree(tree: &Path) -> Result<Vec<String>> {
    let mut files = Vec::new();
    collect_files(tree, tree, &mut files)?;
    let mut names: Vec<String> = files.into_iter().map(|(relative, _)| relative).collect();
    names.sort();
    Ok(names)
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("{} 를 읽지 못했다", dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect_files(root, &path, out)?;
        } else if kind.is_file() {
            let relative = path
                .strip_prefix(root)?
                .to_str()
                .with_context(|| format!("{} 는 UTF-8 경로가 아니다", path.display()))?
                .to_owned();
            out.push((relative, path));
        } else {
            bail!("{} 는 파일·폴더가 아니다(심볼릭 링크 등)", path.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_text_drops_only_the_title_line() {
        assert_eq!(
            file_text("a/메모.md", "메모\n첫 줄\n둘째 줄"),
            "첫 줄\n둘째 줄"
        );
        assert_eq!(file_text("a/메모.md", "메모"), "");
        // 제목 줄이 비밀처럼 보여 빠졌으면 본문을 그대로 둔다.
        assert_eq!(file_text("a/메모.md", "첫 줄\n둘째 줄"), "첫 줄\n둘째 줄");
        assert_eq!(file_text("x.md", "x\n"), "");
    }

    #[cfg(unix)]
    #[test]
    fn export_writes_the_tree_and_fingerprints_it() {
        let dir = std::env::temp_dir().join(format!("hapax-export-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let snapshot = |paths: &[(&str, &str)]| Snapshot {
            passages: paths
                .iter()
                .map(|(path, text)| Passage {
                    docid: docid(path),
                    text: (*text).to_owned(),
                })
                .collect(),
            paths: paths
                .iter()
                .map(|(path, _)| (docid(path), (*path).to_owned()))
                .collect(),
            fingerprint: "f".repeat(64),
        };
        let good = snapshot(&[("a/b.md", "b\n본문 줄"), ("c.md", "c")]);
        let meta = export(&dir, "t", &good).unwrap();
        assert_eq!((meta.files, meta.corpus.as_str()), (2, "t"));
        assert_eq!(
            fs::read_to_string(dir.join("tree/a/b.md")).unwrap(),
            "본문 줄\n"
        );
        assert_eq!(fs::read_to_string(dir.join("tree/c.md")).unwrap(), "");
        assert_eq!(read_export_meta(&dir).unwrap(), meta);
        assert_eq!(tree_fingerprint(&dir.join("tree")).unwrap().0, meta.tree);
        // 다시 내보내면 덮어쓰지 않는다.
        assert!(export(&dir, "t", &good).is_err());
        // 트리가 바뀌면(파일이 하나 늘면) 지문이 바뀐다.
        fs::write(dir.join("tree/.hidden"), "x").unwrap();
        assert_ne!(tree_fingerprint(&dir.join("tree")).unwrap().0, meta.tree);
        std::os::unix::fs::symlink(dir.join("tree/c.md"), dir.join("tree/link.md")).unwrap();
        assert!(tree_fingerprint(&dir.join("tree")).is_err());
        fs::remove_dir_all(&dir).unwrap();
        // 트리 밖을 가리키거나 정규화해야 맞는 경로는 받지 않는다.
        for (i, bad) in [
            "../x.md", "/x.md", "./x.md", "", "a//x.md", "a/./x.md", "a/",
        ]
        .into_iter()
        .enumerate()
        {
            let other = dir.with_extension(format!("bad{i}"));
            let _ = fs::remove_dir_all(&other);
            assert!(
                export(&other, "t", &snapshot(&[(bad, "x")])).is_err(),
                "{bad}"
            );
            let _ = fs::remove_dir_all(&other);
        }
    }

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
