//! 마크다운 노트 폴더를 기준선 색인용 말뭉치로 얼리고 내보낸다(비공개 평가용).
//!
//! 노트 폴더 읽기(설정·걷기·거르기·비밀 줄·docid)는 [`hapax_core::corpus`] 에 있다. CLI 와 같은 규칙을 쓴다.
//! 무엇을 뺄지는 저장소 밖 설정 파일(JSON)이 정한다 — 목록 자체가 사적 정보라서다.
//! docid 는 노트 상대 경로의 FNV-1a 64 해시(`n` + 16진수)다.
//!
//! 노트 폴더는 계속 바뀐다. 그래서 평가는 한 번 뜬 사본([`write_snapshot`], `snapshot.jsonl`)만 읽는다.
//! 색인·검색·판정 풀이 같은 본문을 봐야 판정이 run 과 맞는다. 색인 조건의 말뭉치 지문은 이 사본의 sha256 이다.

use std::fs;
use std::path::{Path, PathBuf};

use std::io::{BufRead, BufReader, BufWriter, Write};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::miracl::Passage;

// 말뭉치 읽기(설정·걷기·거르기·비밀 줄·docid)는 CLI 와 같이 쓰려고 `hapax-core::corpus` 로 옮겼다.
pub use hapax_core::corpus::{CorpusConfig, Notes, docid, file_text, looks_secret, read};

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
            skipped_unreadable: 0,
            skipped: Default::default(),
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
        assert_eq!((notes.skipped_non_utf8, notes.skipped.links), (1, 1));
        fs::remove_dir_all(&root).unwrap();
    }

    /// `hapax-core` 로 옮긴 docid 가 옮기기 전 함수(`hapax-eval` 의 FNV-1a 64)와 같은 값을 낸다.
    #[test]
    fn moved_docid_matches_the_eval_hash() {
        use hapax_eval::stats::{FNV_OFFSET, fnv1a64};
        for relative in [
            "",
            "a",
            "a/b.md",
            "m/중첩/깊은.md",
            "A b/C.md",
            "x\u{feff}.md",
        ] {
            assert_eq!(
                docid(relative),
                format!("n{:016x}", fnv1a64(FNV_OFFSET, relative.as_bytes())),
                "{relative}"
            );
        }
    }

    #[test]
    fn docid_is_stable() {
        assert_eq!(docid("a/b.md"), docid("a/b.md"));
        assert_ne!(docid("a/b.md"), docid("a/c.md"));
        assert!(docid("a/b.md").starts_with('n') && docid("a/b.md").len() == 17);
    }
}
