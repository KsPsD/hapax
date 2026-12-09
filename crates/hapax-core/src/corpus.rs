//! 마크다운 노트 폴더를 말뭉치로 읽는다. 벤치(`hapax-bench`)의 노트 평가와 CLI(`hapax`)가 같은 규칙을 쓴다.
//!
//! - 무엇을 뺄지는 저장소 밖 설정 파일(JSON, [`CorpusConfig`])이 정한다 — 목록 자체가 사적 정보라서다.
//! - 걷기([`walk`]): 숨김(`.` 으로 시작) 항목은 건너뛰고, 심볼릭 링크는 따라가지 않고 센다. `.md` 정규 파일만 후보다.
//!   읽을 수 없는 하위 폴더와 이름이 UTF-8 이 아닌 폴더·`.md` 파일도 건너뛰고 센다([`Skipped`]). 루트를 읽을 수 없으면 오류다.
//! - 읽기([`read`]): 후보를 경로순(`PathBuf` 순서)으로 읽는다. 폴더 접두로 빼고, UTF-8 이 아니면 건너뛰고,
//!   본문(파일 이름 포함)에 제외 문자열이 있으면 뺀다. 색인되는 글은 파일 이름(확장자 뺀 것) 한 줄 + 본문이고
//!   BOM 은 떼고, 비밀처럼 보이는 줄([`looks_secret`])은 뺀다.
//! - docid([`docid`])는 노트 상대 경로의 FNV-1a 64 해시(`n` + 16진수 16자리)다.
//!
//! 이 규칙이 바뀌면 노트 사본·색인의 지문이 바뀐다. 테스트가 합성 폴더의 (docid, 글) 열 sha256 을 고정한다.
//! 규칙의 판은 [`READ_RULES_REVISION`] 이다.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

/// 읽기 규칙의 판. 색인되는 글이나 후보 목록을 바꾸는 규칙 변경(걷기·제외·BOM·제목 줄·비밀 줄 판정)이 있으면
/// 올린다. `hapax` CLI 는 이 값을 manifest 에 적고, 지금 값과 다르면 색인이 낡았다고 본다(`auto` 는 재색인,
/// `never` 는 오류).
///
/// - 결과가 같은 최적화(판정 순서·자료 구조만 바꾼 것)는 올리지 않는다.
/// - 고정 해시 테스트(`read_is_pinned_on_a_synthetic_folder`)가 깨지면 이 판도 올린다.
///
/// 판: 1 — 첫 판. 읽을 수 없는 하위 폴더와 이름이 UTF-8 이 아닌 폴더·`.md` 는 건너뛰고 센다.
pub const READ_RULES_REVISION: u32 = 1;

/// 말뭉치 설정. 예: `{"name": "notes", "root": "/path/to/notes", "exclude_dirs": ["Archive/"], "exclude_if_contains": ["회사명"]}`
#[derive(Debug, Deserialize)]
pub struct CorpusConfig {
    /// 말뭉치 이름(캐시 안 폴더 이름).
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
        Self::from_json(&text).with_context(|| format!("{} JSON", path.display()))
    }

    /// JSON 글에서 읽는다. 이름은 영숫자·`-`·`_` 만 쓴다.
    pub fn from_json(text: &str) -> Result<Self> {
        let config: Self = serde_json::from_str(text)?;
        ensure!(
            valid_name(&config.name),
            "말뭉치 이름 {:?} 은 영숫자·-·_ 만 쓴다",
            config.name
        );
        Ok(config)
    }
}

/// 말뭉치 이름 규칙: 비어 있지 않고 ASCII 영숫자·`-`·`_` 만 쓴다(캐시·설정 경로의 한 칸이 된다).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// 비밀처럼 보이는 줄. 열쇠 접두(ghp_·sk-ant- 등)나 열쇠 낱말(password·token 등)이 있고
/// 숫자와 글자가 섞인 20자 이상의 연속 토큰이 함께 있으면 참이다. 개인 키 머리줄은 그것만으로 참이다.
/// 넉넉하게 잡는 쪽이다 — 평범한 줄이 몇 개 빠지는 비용이 비밀이 판정 묶음·검색 출력에 섞이는 비용보다 작다.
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
    // 판정은 `개인 키 머리줄 || (열쇠 낱말 && 연속 토큰)` 이다. 대부분의 줄은 둘 다 아니므로 싼 필요조건
    // (`-----` 가 있다 · 연속 토큰이 있다)을 먼저 보고, 소문자 사본은 그 뒤에만 만든다. `-` 로 소문자화되는
    // 다른 글자가 없으므로 `lower` 에 `-----begin` 이 있으면 원래 줄에 `-----` 가 있다. 결과는 순서와 무관하다.
    let header = line.contains("-----");
    let run = credential_run(line);
    if !header && !run {
        return false;
    }
    let lower = line.to_lowercase();
    if header && lower.contains("-----begin") && lower.contains("private key") {
        return true;
    }
    run && PREFIXES
        .iter()
        .chain(KEYS.iter())
        .any(|k| lower.contains(k))
}

/// ASCII 영숫자·`_-+/=.` 가 20자 이상 이어지고 그 안에 숫자와 글자가 다 있는가. 셀 글자가 모두 ASCII 라서
/// 바이트로 본다 — ASCII 가 아닌 글자의 바이트는 모두 0x80 이상이라 글자 단위로 볼 때처럼 연속을 끊는다.
fn credential_run(line: &str) -> bool {
    let (mut len, mut digit, mut alpha) = (0usize, false, false);
    for &b in line.as_bytes() {
        if b.is_ascii_alphanumeric() || b"_-+/=.".contains(&b) {
            len += 1;
            digit |= b.is_ascii_digit();
            alpha |= b.is_ascii_alphabetic();
            if len >= 20 && digit && alpha {
                return true;
            }
        } else {
            (len, digit, alpha) = (0, false, false);
        }
    }
    false
}

/// 패시지 하나: docid 와 색인되는 글.
pub struct Passage {
    pub docid: String,
    pub text: String,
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
    /// 내용이 UTF-8 이 아니어서 건너뛴 `.md` 파일 수.
    pub skipped_non_utf8: usize,
    /// 읽다가 실패해(권한 등) 건너뛴 `.md` 파일 수.
    pub skipped_unreadable: usize,
    /// 걷다가 건너뛴 것(링크·읽을 수 없는 폴더·UTF-8 아닌 이름).
    pub skipped: Skipped,
}

/// 걷다가 건너뛰고 센 것.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Skipped {
    /// 따라가지 않은 심볼릭 링크(파일·폴더).
    pub links: usize,
    /// 읽을 수 없는(권한 등) 하위 폴더. 그 아래는 걷지 않는다.
    pub unreadable_dirs: usize,
    /// 이름이 UTF-8 이 아닌 폴더·`.md` 파일. 상대 경로를 손실 없이 적을 수 없어 뺀다.
    pub non_utf8_names: usize,
}

/// FNV-1a 64비트(`hapax-eval` 의 `stats::fnv1a64` 와 같은 함수).
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut state: u64 = 0xCBF2_9CE4_8422_2325;
    for &byte in bytes {
        state ^= u64::from(byte);
        state = state.wrapping_mul(0x0100_0000_01B3);
    }
    state
}

/// 노트 상대 경로의 docid: `n` + FNV-1a 64 해시 16진수 16자리.
pub fn docid(relative: &str) -> String {
    format!("n{:016x}", fnv1a64(relative.as_bytes()))
}

/// 숨김 항목·심볼릭 링크·`.md` 가 아닌 파일을 거르고, 남은 `.md` 정규 파일마다 `visit` 를 부른다.
/// `top` 이 아닌 폴더를 읽지 못하면 건너뛰고 센다(루트를 읽지 못하면 오류다).
fn visit(
    dir: &Path,
    top: bool,
    skipped: &mut Skipped,
    visit_file: &mut dyn FnMut(&fs::DirEntry, PathBuf) -> Result<()>,
) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) if !top => {
            skipped.unreadable_dirs += 1;
            return Ok(());
        }
        Err(e) => {
            return Err(anyhow::Error::new(e).context(format!("{} 를 읽지 못했다", dir.display())));
        }
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type()?;
        let utf8 = name.to_str().is_some();
        if kind.is_symlink() {
            skipped.links += 1;
        } else if kind.is_dir() {
            if utf8 {
                visit(&path, false, skipped, visit_file)?;
            } else {
                skipped.non_utf8_names += 1;
            }
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "md") {
            if utf8 {
                visit_file(&entry, path)?;
            } else {
                skipped.non_utf8_names += 1;
            }
        }
    }
    Ok(())
}

/// `.md` 후보 파일을 모은다. 숨김(`.` 으로 시작) 항목은 건너뛰고, 심볼릭 링크·읽을 수 없는 하위 폴더·UTF-8 이
/// 아닌 이름은 건너뛰고 센다. 순서는 정하지 않는다(부르는 쪽이 정렬한다).
pub fn walk(dir: &Path, out: &mut Vec<PathBuf>, skipped: &mut Skipped) -> Result<()> {
    visit(dir, true, skipped, &mut |_, path| {
        out.push(path);
        Ok(())
    })
}

/// [`walk`] 와 같은 후보를 같은 규칙으로 모으고, 파일마다 메타데이터(링크를 따라가지 않는 stat)를 붙인다.
/// 걷는 사이에 지워진 파일(stat 이 `NotFound`)은 후보에서 뺀다. 순서는 정하지 않는다.
pub fn walk_stat(
    dir: &Path,
    out: &mut Vec<(PathBuf, fs::Metadata)>,
    skipped: &mut Skipped,
) -> Result<()> {
    visit(dir, true, skipped, &mut |entry, path| {
        match entry.metadata() {
            Ok(meta) => out.push((path, meta)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(anyhow::Error::new(e)
                    .context(format!("{} 의 stat 이 실패했다", path.display())));
            }
        }
        Ok(())
    })
}

/// 루트 기준 상대 경로. 걷기가 UTF-8 이 아닌 이름을 빼므로 손실 변환은 일어나지 않는다.
pub fn relative_path(root: &Path, file: &Path) -> String {
    file.strip_prefix(root)
        .expect("walk 는 root 아래만 돈다")
        .to_string_lossy()
        .into_owned()
}

/// 설정의 제외 규칙과 비밀 줄 제거. [`read`] 와 CLI 가 파일 하나를 같은 규칙으로 다루게 한다.
pub struct Filter {
    exclude_dirs: Vec<String>,
    needles: Vec<String>,
}

impl Filter {
    pub fn new(config: &CorpusConfig) -> Self {
        Self {
            exclude_dirs: config.exclude_dirs.clone(),
            needles: config
                .exclude_if_contains
                .iter()
                .map(|s| s.to_ascii_lowercase())
                .collect(),
        }
    }

    /// 상대 경로가 제외 폴더 접두로 시작하는가(파일을 읽기 전에 본다).
    pub fn excluded_by_dir(&self, relative: &str) -> bool {
        self.exclude_dirs
            .iter()
            .any(|d| relative.starts_with(d.as_str()))
    }

    /// 파일 이름(확장자 뺀 것)이나 내용에 제외 문자열이 있는가(ASCII 대소문자 무시). [`Filter::note_text`] 가
    /// `None` 을 내는 조건과 같다. 바이트로 보므로 UTF-8 이 아닌 내용에도 쓸 수 있다(CLI 가 hit 를 낼 때 지금
    /// 파일에 다시 건다).
    pub fn excluded_by_content(&self, file: &Path, bytes: &[u8]) -> bool {
        if self.needles.is_empty() {
            return false;
        }
        let body = bytes.strip_prefix("\u{feff}".as_bytes()).unwrap_or(bytes);
        let title = file
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut text = Vec::with_capacity(title.len() + 1 + body.len());
        text.extend_from_slice(title.as_bytes());
        text.push(b'\n');
        text.extend_from_slice(body);
        text.make_ascii_lowercase();
        self.needles.iter().any(|needle| {
            let needle = needle.as_bytes();
            needle.is_empty() || text.windows(needle.len()).any(|w| w == needle)
        })
    }

    /// 파일 내용(UTF-8)으로 색인되는 글을 만든다. 내용 제외 규칙에 걸리면 `None`, 아니면 (글, 버린 비밀 줄 수).
    pub fn note_text(&self, file: &Path, body: &str) -> Option<(String, usize)> {
        // BOM 은 본문이 아니다. 남기면 첫 낱말에 붙는다.
        let body = body.strip_prefix('\u{feff}').unwrap_or(body);
        let title = file
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let text = format!("{title}\n{body}");
        if !self.needles.is_empty() {
            let lowered = text.to_ascii_lowercase();
            if self
                .needles
                .iter()
                .any(|needle| lowered.contains(needle.as_str()))
            {
                return None;
            }
        }
        let mut kept = Vec::new();
        let mut redacted = 0usize;
        for line in text.lines() {
            if looks_secret(line) {
                redacted += 1;
            } else {
                kept.push(line);
            }
        }
        Some((kept.join("\n"), redacted))
    }
}

/// (docid, 상대 경로) 가운데 겹치는 것이 없는지 본다. 같은 상대 경로가 둘이면 그렇다고, 경로가 다른데 docid 가
/// 같으면 FNV-1a 64 해시 충돌이라고 알린다.
pub fn ensure_unique_docids<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<()> {
    let mut entries: Vec<(&str, &str)> = entries.into_iter().collect();
    entries.sort_unstable();
    for pair in entries.windows(2) {
        let ((id, path), (other_id, other_path)) = (pair[0], pair[1]);
        if id == other_id {
            ensure!(
                path != other_path,
                "같은 상대 경로 {path:?} 가 두 번 나왔다"
            );
            bail!("docid 해시 충돌이 있다: {path:?} 와 {other_path:?} 가 같은 {id}");
        }
    }
    Ok(())
}

pub fn read(config: &CorpusConfig) -> Result<Notes> {
    let mut files = Vec::new();
    let mut skipped = Skipped::default();
    walk(&config.root, &mut files, &mut skipped)?;
    files.sort();
    let filter = Filter::new(config);
    let mut notes = Notes {
        passages: Vec::new(),
        paths: Vec::new(),
        excluded_by_dir: 0,
        excluded_by_content: 0,
        redacted_lines: 0,
        skipped_non_utf8: 0,
        skipped_unreadable: 0,
        skipped,
    };
    for file in files {
        let relative = relative_path(&config.root, &file);
        if filter.excluded_by_dir(&relative) {
            notes.excluded_by_dir += 1;
            continue;
        }
        let Ok(bytes) = fs::read(&file) else {
            notes.skipped_unreadable += 1;
            continue;
        };
        let Ok(body) = String::from_utf8(bytes) else {
            notes.skipped_non_utf8 += 1;
            continue;
        };
        let Some((text, redacted)) = filter.note_text(&file, &body) else {
            notes.excluded_by_content += 1;
            continue;
        };
        notes.redacted_lines += redacted;
        let id = docid(&relative);
        notes.paths.push((id.clone(), relative));
        notes.passages.push(Passage { docid: id, text });
    }
    ensure_unique_docids(notes.paths.iter().map(|(id, p)| (id.as_str(), p.as_str())))?;
    Ok(notes)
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

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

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

    /// 옮기기 전 그대로의 판정(소문자 사본을 먼저 만들고 모두 본다).
    fn looks_secret_reference(line: &str) -> bool {
        const KEYS: [&str; 19] = [
            "ghp_",
            "gho_",
            "github_pat_",
            "xoxb-",
            "xoxp-",
            "sk-ant-",
            "sk-proj-",
            "akia",
            "aiza",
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
        KEYS.iter().any(|k| lower.contains(k)) && credential_run_reference(line)
    }

    fn credential_run_reference(line: &str) -> bool {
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

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(4096))]
        /// 싼 검사를 먼저 하는 판정이 옮기기 전 판정과 같다.
        #[test]
        fn looks_secret_matches_the_reference(
            pieces in proptest::collection::vec(
                proptest::sample::select(vec![
                    "-----", "BEGIN", "begin", "PRIVATE KEY", "private \u{212a}ey", "-", "İ", "Σ",
                    "password", "PassWord", "TOKEN", "토큰", "비밀번호", "ghp_", "AKIA", "sk-ant-",
                    "a1b2c3d4e5", "Xy7pQ2rT9vW4zK8mN3bL", "_", "/", " ", ":", "=", "가", "x", "0",
                ]),
                0..24,
            ),
        ) {
            let line: String = pieces.concat();
            proptest::prop_assert_eq!(looks_secret(&line), looks_secret_reference(&line), "{:?}", line);
        }
    }

    #[test]
    fn docid_is_stable() {
        assert_eq!(docid("a/b.md"), docid("a/b.md"));
        assert_ne!(docid("a/b.md"), docid("a/c.md"));
        assert!(docid("a/b.md").starts_with('n') && docid("a/b.md").len() == 17);
        // FNV-1a 64 의 알려진 값.
        assert_eq!(docid(""), "ncbf29ce484222325");
        assert_eq!(docid("a"), "naf63dc4c8601ec8c");
    }

    #[test]
    fn config_names_are_checked() {
        let ok =
            CorpusConfig::from_json(r#"{"name": "vault-1_a", "root": "/path/to/notes"}"#).unwrap();
        assert_eq!(ok.name, "vault-1_a");
        assert!(ok.exclude_dirs.is_empty() && ok.exclude_if_contains.is_empty());
        for bad in ["", "a/b", "../x", "노트", "a b"] {
            let json = format!(r#"{{"name": {bad:?}, "root": "/path/to/notes"}}"#);
            assert!(CorpusConfig::from_json(&json).is_err(), "{bad}");
        }
    }

    /// 합성 폴더를 만든다. 경우: BOM·CRLF, 비밀 줄, UTF-8 아님, 제외 폴더(접두 함정 포함), 내용·파일 이름 제외,
    /// 숨김 폴더·파일, `.md` 아닌 파일, 심볼릭 링크(파일·폴더), 빈 파일, 중첩 한글 경로, `PathBuf` 순서와 문자열
    /// 순서가 다른 이름(`a-b.md` 와 `a/…`).
    #[cfg(unix)]
    pub(crate) fn synthetic(root: &Path) -> CorpusConfig {
        let _ = fs::remove_dir_all(root);
        for dir in ["a", "Archive", "Archived", "b", ".hidden", "c", "m/중첩"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let files: [(&str, &[u8]); 14] = [
            ("a/bom.md", "\u{feff}첫 줄\r\n둘째 줄\r\n".as_bytes()),
            (
                "a/secret.md",
                "앞 줄\npassword: Xy7pQ2rT9vW4zK8mN3bL\n뒷 줄".as_bytes(),
            ),
            ("a/latin1.md", &[0xC0, 0xFF, b'\n']),
            ("Archive/old.md", "보관한 노트".as_bytes()),
            ("Archived/kept.md", "접두가 다르면 남는다".as_bytes()),
            ("b/mention.md", "이 노트는 ACME 를 언급한다".as_bytes()),
            ("b/acme-memo.md", "파일 이름으로 빠진다".as_bytes()),
            (".hidden/h.md", "숨김 폴더".as_bytes()),
            ("c/.h.md", "숨김 파일".as_bytes()),
            ("c/notes.txt", "md 가 아니다".as_bytes()),
            ("z.md", b""),
            ("m/중첩/깊은.md", "# 제목\n\n본문 Rust BM25\n".as_bytes()),
            ("a-b.md", "문자열 순서로는 a/ 보다 앞".as_bytes()),
            ("a/z.md", "끝 줄에 개행 없음".as_bytes()),
        ];
        for (path, bytes) in files {
            fs::write(root.join(path), bytes).unwrap();
        }
        std::os::unix::fs::symlink(root.join("a/bom.md"), root.join("link.md")).unwrap();
        std::os::unix::fs::symlink(root.join("a"), root.join("linkdir")).unwrap();
        CorpusConfig {
            name: "t".into(),
            root: root.to_path_buf(),
            exclude_dirs: vec!["Archive/".into()],
            exclude_if_contains: vec!["Acme".into()],
        }
    }

    /// (docid, 글) 열의 sha256: 항목마다 u64 길이 ‖ docid ‖ u64 길이 ‖ 글.
    fn sequence_sha256(notes: &Notes) -> String {
        let mut hasher = Sha256::new();
        for passage in &notes.passages {
            for part in [&passage.docid, &passage.text] {
                hasher.update((part.len() as u64).to_le_bytes());
                hasher.update(part.as_bytes());
            }
        }
        crate::analysis::hex(&hasher.finalize())
    }

    /// 벤치에서 옮겨 오기 전 코드(`hapax-bench::notes::read`)가 같은 합성 폴더에서 낸 값으로 고정한다.
    #[cfg(unix)]
    #[test]
    fn read_is_pinned_on_a_synthetic_folder() {
        let root = std::env::temp_dir().join(format!("hapax-corpus-pin-{}", std::process::id()));
        let config = synthetic(&root);
        let notes = read(&config).unwrap();
        let order: Vec<&str> = notes.paths.iter().map(|(_, p)| p.as_str()).collect();
        assert_eq!(
            order,
            [
                "Archived/kept.md",
                "a/bom.md",
                "a/secret.md",
                "a/z.md",
                "a-b.md",
                "m/중첩/깊은.md",
                "z.md"
            ]
        );
        assert_eq!(notes.passages[1].text, "bom\n첫 줄\n둘째 줄");
        assert_eq!(notes.passages[2].text, "secret\n앞 줄\n뒷 줄");
        assert_eq!(notes.passages[6].text, "z");
        assert_eq!(
            (
                notes.excluded_by_dir,
                notes.excluded_by_content,
                notes.redacted_lines,
                notes.skipped_non_utf8,
                notes.skipped.links
            ),
            (1, 2, 1, 1, 2)
        );
        // 이 값이 바뀌면 READ_RULES_REVISION 도 올린다.
        assert_eq!(sequence_sha256(&notes), PINNED_SEQUENCE_SHA256);
        fs::remove_dir_all(&root).unwrap();
    }

    const PINNED_SEQUENCE_SHA256: &str =
        "b78cc4185de5205406642241bfb885c57dcedec116ed6274ca875128a270c68e";

    #[cfg(unix)]
    #[test]
    fn walk_stat_finds_what_walk_finds() {
        let root = std::env::temp_dir().join(format!("hapax-corpus-stat-{}", std::process::id()));
        let config = synthetic(&root);
        let (mut plain, mut plain_links) = (Vec::new(), Skipped::default());
        walk(&config.root, &mut plain, &mut plain_links).unwrap();
        let (mut stat, mut stat_links) = (Vec::new(), Skipped::default());
        walk_stat(&config.root, &mut stat, &mut stat_links).unwrap();
        plain.sort();
        stat.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(plain_links, stat_links);
        assert_eq!(
            plain,
            stat.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>()
        );
        for (path, meta) in &stat {
            assert_eq!(meta.len(), fs::metadata(path).unwrap().len());
        }
        fs::remove_dir_all(&root).unwrap();
    }

    /// 읽을 수 없는 하위 폴더와 UTF-8 이 아닌 이름은 건너뛰고 센다. 루트를 읽을 수 없으면 오류다.
    #[cfg(unix)]
    #[test]
    fn walk_skips_unreadable_dirs_and_non_utf8_names() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("hapax-corpus-skip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("ok")).unwrap();
        fs::create_dir_all(root.join("locked")).unwrap();
        fs::write(root.join("ok/a.md"), "a").unwrap();
        fs::write(root.join("locked/b.md"), "b").unwrap();
        fs::write(root.join(OsStr::from_bytes(b"\xff.md")), "c").unwrap();
        fs::write(root.join(OsStr::from_bytes(b"\xfe.md")), "d").unwrap();
        fs::create_dir_all(root.join(OsStr::from_bytes(b"\xfd")).join("x")).unwrap();
        fs::write(root.join(OsStr::from_bytes(b"\xfc.txt")), "e").unwrap();
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let locked_readable = fs::read_dir(root.join("locked")).is_ok(); // root 로 돌면 권한이 막지 않는다
        let (mut files, mut skipped) = (Vec::new(), Skipped::default());
        walk(&root, &mut files, &mut skipped).unwrap();
        files.sort();
        let config = CorpusConfig {
            name: "t".into(),
            root: root.clone(),
            exclude_dirs: Vec::new(),
            exclude_if_contains: Vec::new(),
        };
        let notes = read(&config).unwrap();
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(skipped.non_utf8_names, 3, "\\xff.md, \\xfe.md, \\xfd/");
        assert_eq!(skipped.links, 0);
        if locked_readable {
            assert_eq!(skipped.unreadable_dirs, 0);
        } else {
            assert_eq!(skipped.unreadable_dirs, 1);
            assert_eq!(files, [root.join("ok/a.md")]);
            assert_eq!(notes.paths.len(), 1);
        }
        assert_eq!(notes.skipped, skipped);
        let mut none = Vec::new();
        assert!(walk(&root.join("없는 폴더"), &mut none, &mut Skipped::default()).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    /// 바이트로 보는 내용 제외가 `note_text` 의 제외와 같다.
    #[test]
    fn excluded_by_content_matches_note_text() {
        let config = CorpusConfig {
            name: "t".into(),
            root: "/r".into(),
            exclude_dirs: Vec::new(),
            exclude_if_contains: vec!["Acme".into(), "줄\n다음".into()],
        };
        let filter = Filter::new(&config);
        for (file, body) in [
            ("/r/a.md", "평범한 글"),
            ("/r/a.md", "ACME 언급"),
            ("/r/acme-memo.md", "이름으로 빠진다"),
            ("/r/a.md", "\u{feff}acme 가 BOM 뒤에"),
            ("/r/a.md", "첫 줄\n다음 줄"),
            ("/r/줄.md", "다음 줄"),
            ("/r/a.md", "aCmE"),
            ("/r/a.md", ""),
        ] {
            let path = Path::new(file);
            assert_eq!(
                filter.excluded_by_content(path, body.as_bytes()),
                filter.note_text(path, body).is_none(),
                "{file} {body:?}"
            );
        }
        assert!(filter.excluded_by_content(Path::new("/r/a.md"), &[0xFF, b'a', b'c', b'm', b'e']));
        let none = Filter::new(&CorpusConfig {
            exclude_if_contains: Vec::new(),
            ..config
        });
        assert!(!none.excluded_by_content(Path::new("/r/acme.md"), b"acme"));
    }

    #[test]
    fn duplicate_paths_and_hash_collisions_are_told_apart() {
        assert!(ensure_unique_docids([("n1", "a.md"), ("n2", "b.md")]).is_ok());
        let same = ensure_unique_docids([("n1", "a.md"), ("n1", "a.md")]).unwrap_err();
        assert!(same.to_string().contains("같은 상대 경로"), "{same}");
        let collision = ensure_unique_docids([("n1", "a.md"), ("n1", "b.md")]).unwrap_err();
        assert!(collision.to_string().contains("해시 충돌"), "{collision}");
    }
}
