//! MIRACL v1.0 한국어: 매니페스트와 대조해 받기, 말뭉치·질의 읽기.
//!
//! 원문은 저장소에 넣지 않는다. 저장소에는 `datasets/miracl-ko.tsv`(리비전을 고정한 URL·크기·sha256)만 있다.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use flate2::read::MultiGzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};

const MANIFEST: &str = include_str!("../../../datasets/miracl-ko.tsv");

/// 매니페스트 한 줄: 캐시 안 경로, 바이트 수, sha256, URL.
#[derive(Debug, Clone, Copy)]
pub struct Entry {
    pub path: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
    pub url: &'static str,
}

pub fn manifest() -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for (index, line) in MANIFEST.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&'static str> = line.split('\t').collect();
        let [path, bytes, sha256, url] = fields[..] else {
            bail!("매니페스트 {}행: 필드 4개가 아니다", index + 1);
        };
        let bytes = bytes
            .parse()
            .with_context(|| format!("매니페스트 {}행: 바이트 수", index + 1))?;
        entries.push(Entry {
            path,
            bytes,
            sha256,
            url,
        });
    }
    Ok(entries)
}

/// 질의 분할. train 은 조정용, dev 는 비교용이다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Split {
    Dev,
    Train,
}

impl Split {
    pub fn name(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Train => "train",
        }
    }
}

/// 캐시 루트: `$HAPAX_CACHE`, 없으면 `$XDG_CACHE_HOME/hapax`, 없으면 `$HOME/.cache/hapax`.
pub fn cache_root() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("HAPAX_CACHE") {
        return Ok(dir.into());
    }
    if let Some(dir) = std::env::var_os("XDG_CACHE_HOME") {
        return Ok(PathBuf::from(dir).join("hapax"));
    }
    let home = std::env::var_os("HOME").context("HOME 이 없다 — --cache 로 캐시 경로를 줘라")?;
    Ok(PathBuf::from(home).join(".cache").join("hapax"))
}

/// 매니페스트의 파일을 받는다. 이미 있고 크기·sha256 이 맞으면 건너뛴다.
/// 받기는 curl 에 맡기고, 검증과 확정(이름 바꾸기)은 여기서 한다.
pub fn fetch(dir: &Path) -> Result<()> {
    for entry in manifest()? {
        let target = dir.join(entry.path);
        if target.is_file() && matches_manifest(&target, &entry)? {
            eprintln!("확인됨 {}", entry.path);
            continue;
        }
        let parent = target.parent().context("매니페스트 경로에 부모가 없다")?;
        fs::create_dir_all(parent)?;
        let mut part = target.clone().into_os_string();
        part.push(".part");
        let part = PathBuf::from(part);
        eprintln!("받는 중 {} ({} bytes)", entry.path, entry.bytes);
        let status = Command::new("curl")
            .args(["--fail", "--location", "--silent", "--show-error"])
            // 연결 30초, 그 뒤 60초 동안 초당 10 KB 를 못 넘으면 끊고 다시 시도한다.
            .args([
                "--connect-timeout",
                "30",
                "--speed-limit",
                "10240",
                "--speed-time",
                "60",
            ])
            .args(["--retry", "3", "--output"])
            .arg(&part)
            .arg(entry.url)
            .status()
            .context("curl 을 실행하지 못했다")?;
        ensure!(status.success(), "curl 실패({status}): {}", entry.url);
        if !matches_manifest(&part, &entry)? {
            fs::remove_file(&part).ok();
            bail!("{} 의 크기·sha256 이 매니페스트와 다르다", entry.path);
        }
        fs::rename(&part, &target)?;
    }
    Ok(())
}

/// 받은 파일 전부를 매니페스트와 대조한다. 하나라도 다르면 오류다.
pub fn verify(dir: &Path) -> Result<()> {
    for entry in manifest()? {
        let path = dir.join(entry.path);
        ensure!(
            path.is_file(),
            "{} 가 없다 — 먼저 `hapax-bench fetch`",
            path.display()
        );
        ensure!(
            matches_manifest(&path, &entry)?,
            "{} 가 매니페스트와 다르다 — 지우고 다시 받아라",
            path.display()
        );
    }
    Ok(())
}

fn matches_manifest(path: &Path, entry: &Entry) -> Result<bool> {
    if fs::metadata(path)?.len() != entry.bytes {
        return Ok(false);
    }
    let mut hasher = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()) == entry.sha256)
}

/// 말뭉치 지문: 말뭉치 파일 sha256(매니페스트 순서)과 문서 구성 규칙([`compose`] 의 탐침 출력). 색인 조건에 넣는다.
pub fn corpus_fingerprint() -> Result<String> {
    let mut hasher = Sha256::new();
    for entry in manifest()?.iter().filter(|e| e.path.starts_with("corpus/")) {
        hasher.update(entry.path.as_bytes());
        hasher.update([0]);
        hasher.update(entry.sha256.as_bytes());
        hasher.update([0]);
    }
    hasher.update(b"compose\0");
    hasher.update(compose("T", "X").as_bytes());
    Ok(format!("{:x}", hasher.finalize()))
}

/// 패시지의 제목과 본문을 색인할 한 필드로 합친다.
pub fn compose(title: &str, text: &str) -> String {
    format!("{title}\n{text}")
}

/// 색인 글 규칙 `rule` 의 문서 글: `full` 은 [`compose`], `no-title`(A1)은 본문(`text`)만이다.
pub fn compose_with(rule: Text, title: &str, text: &str) -> String {
    match rule {
        Text::Full => compose(title, text),
        Text::NoTitle => text.to_owned(),
    }
}

/// 색인 글 규칙 `rule` 의 말뭉치 지문. `full` 은 [`corpus_fingerprint`] 그대로다. `no-title` 은 말뭉치 파일 sha256
/// 다음에 `compose-no-title\0` 과 [`compose_with`] 의 탐침 출력을 넣는다(`full` 과 겹치지 않는다).
pub fn corpus_fingerprint_with(rule: Text) -> Result<String> {
    if rule == Text::Full {
        return corpus_fingerprint();
    }
    let mut hasher = Sha256::new();
    for entry in manifest()?.iter().filter(|e| e.path.starts_with("corpus/")) {
        hasher.update(entry.path.as_bytes());
        hasher.update([0]);
        hasher.update(entry.sha256.as_bytes());
        hasher.update([0]);
    }
    hasher.update(format!("compose-{}\0", rule.name()).as_bytes());
    hasher.update(compose_with(rule, "T", "X").as_bytes());
    Ok(format!("{:x}", hasher.finalize()))
}

pub use crate::engine::Text;

/// 패시지 하나. 본문은 "제목\n본문" 으로 한 필드에 넣는다(노트 말뭉치와 같은 타입).
pub use hapax_core::corpus::Passage;

#[derive(Deserialize)]
struct RawPassage {
    docid: String,
    title: String,
    text: String,
}

/// 말뭉치 전체를 매니페스트 순서대로 읽는다. docid 에 공백이 있으면 오류다(TREC run 형식이 깨진다).
pub fn read_corpus(dir: &Path) -> Result<Vec<Passage>> {
    read_corpus_with(dir, Text::Full)
}

/// [`read_corpus`] 와 같되 문서 글을 [`compose_with`] 로 만든다(`no-title` 은 A1 색인).
pub fn read_corpus_with(dir: &Path, rule: Text) -> Result<Vec<Passage>> {
    let mut passages = Vec::with_capacity(1_500_000);
    for entry in manifest()?.iter().filter(|e| e.path.starts_with("corpus/")) {
        let path = dir.join(entry.path);
        let file =
            File::open(&path).with_context(|| format!("{} 를 열지 못했다", path.display()))?;
        let reader = BufReader::with_capacity(1 << 20, MultiGzDecoder::new(file));
        for (index, line) in reader.lines().enumerate() {
            let line = line.with_context(|| format!("{} {}행", entry.path, index + 1))?;
            let raw: RawPassage = serde_json::from_str(&line)
                .with_context(|| format!("{} {}행 JSON", entry.path, index + 1))?;
            ensure!(
                !raw.docid.is_empty() && !raw.docid.chars().any(char::is_whitespace),
                "{} {}행: docid {:?} 가 비었거나 공백을 담고 있다",
                entry.path,
                index + 1,
                raw.docid
            );
            passages.push(Passage {
                docid: raw.docid,
                text: compose_with(rule, &raw.title, &raw.text),
            });
        }
    }
    Ok(passages)
}

/// 질의: (qid, 질의 문장), 파일 순서.
pub fn read_topics(dir: &Path, split: Split) -> Result<Vec<(String, String)>> {
    let path = topics_path(dir, split);
    let text =
        fs::read_to_string(&path).with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| {
            let (qid, query) = line
                .split_once('\t')
                .with_context(|| format!("{} {}행: 탭이 없다", path.display(), index + 1))?;
            Ok((qid.to_owned(), query.to_owned()))
        })
        .collect()
}

/// 질의 파일 경로(`topics/<split>.tsv`).
pub fn topics_path(dir: &Path, split: Split) -> PathBuf {
    dir.join("topics").join(format!("{}.tsv", split.name()))
}

pub fn qrels_path(dir: &Path, split: Split) -> PathBuf {
    dir.join("qrels").join(format!("{}.tsv", split.name()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 말뭉치 지문은 매니페스트와 문서 구성 규칙에서 나온다. 둘 중 하나가 바뀌면 이 값이 깨진다 — 색인을
    /// 다시 만들어야 한다는 신호다.
    #[test]
    fn corpus_fingerprint_is_pinned() {
        assert_eq!(compose("제목", "본문"), "제목\n본문");
        assert_eq!(
            corpus_fingerprint().unwrap(),
            "b4a6455fac7784d70c48161a36f26fd8b2c4215b8ed5b255ba5e66e86070aacb"
        );
    }

    /// A1(`--text no-title`): 본문만. 지문이 `full` 과 갈리고, 합성 말뭉치 파일에서 title 이 빠진다.
    #[test]
    fn no_title_drops_the_title() {
        use std::io::Write as _;
        assert_eq!(compose_with(Text::Full, "제목", "본문"), "제목\n본문");
        assert_eq!(compose_with(Text::NoTitle, "제목", "본문"), "본문");
        assert_eq!(
            corpus_fingerprint_with(Text::Full).unwrap(),
            corpus_fingerprint().unwrap()
        );
        assert_eq!(
            corpus_fingerprint_with(Text::NoTitle).unwrap(),
            "2dffbba924ae6deff9bbe7856a5f7dd12d6e79caa8db6ca3f19d828362b8e64b"
        );
        // 매니페스트 경로에 손으로 만든 합성 문단을 둔다(크기·sha256 은 보지 않는 read_corpus 로 읽는다).
        let tmp = std::env::temp_dir().join(format!("hapax-miracl-notitle-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        for (n, entry) in manifest()
            .unwrap()
            .iter()
            .filter(|e| e.path.starts_with("corpus/"))
            .enumerate()
        {
            let path = tmp.join(entry.path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut gz = flate2::write::GzEncoder::new(
                File::create(&path).unwrap(),
                flate2::Compression::fast(),
            );
            writeln!(
                gz,
                "{}",
                serde_json::json!({ "docid": format!("{n}#0"), "title": "무궁화", "text": "꽃이 피었습니다" })
            )
            .unwrap();
            gz.finish().unwrap();
        }
        let full = read_corpus(&tmp).unwrap();
        let a1 = read_corpus_with(&tmp, Text::NoTitle).unwrap();
        assert_eq!(full.len(), 3);
        assert_eq!(full[0].text, "무궁화\n꽃이 피었습니다");
        assert_eq!(
            a1.iter()
                .map(|p| (p.docid.as_str(), p.text.as_str()))
                .collect::<Vec<_>>(),
            [
                ("0#0", "꽃이 피었습니다"),
                ("1#0", "꽃이 피었습니다"),
                ("2#0", "꽃이 피었습니다")
            ]
        );
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn manifest_is_well_formed() {
        let entries = manifest().unwrap();
        assert_eq!(entries.len(), 7);
        let mut paths: Vec<_> = entries.iter().map(|e| e.path).collect();
        paths.sort_unstable();
        paths.dedup();
        assert_eq!(paths.len(), 7, "경로 중복");
        for e in &entries {
            assert_eq!(e.sha256.len(), 64);
            assert!(e.sha256.chars().all(|c| c.is_ascii_hexdigit()));
            // 리비전을 고정한 URL 만 받는다(브랜치 이름 `main` 금지).
            assert!(e.url.starts_with("https://huggingface.co/datasets/miracl/"));
            assert!(!e.url.contains("/resolve/main/"));
        }
        let corpus: u64 = entries
            .iter()
            .filter(|e| e.path.starts_with("corpus/"))
            .map(|e| e.bytes)
            .sum();
        assert_eq!(corpus, 225_970_548);
    }
}
