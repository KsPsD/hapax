//! manifest: 색인 하나가 무엇으로 만들어졌는지의 기록. 질의마다 지금 폴더와 견줘 신선도를 판정한다.
//!
//! `manifest-<arm>.json` 에 다음을 적는다.
//!
//! - 걸어 본 모든 `.md` 후보(제외된 것 포함)의 (상대 경로, 크기, mtime ns). 순서는 걷기 순서(`PathBuf` 정렬)다.
//! - 색인된 후보에는 문서 번호(`doc`, 색인 안 docid 순번)와 원본 파일 바이트의 sha256.
//! - 설정 파일의 sha256, 분석 fingerprint, 읽기 규칙 판 둘(core 읽기, CLI 비밀 판정), 색인 헤더 체크섬, 만든 시각.
//!
//! 짝 확인: `index_checksum` 이 색인 헤더의 체크섬과 다르면 둘은 짝이 아니다(어느 한쪽만 바뀌었다).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use hapax_core::analysis::hex;
use hapax_core::corpus::{Skipped, relative_path, walk_stat};
use serde::{Deserialize, Serialize};

use crate::guard::plain_relative;
use sha2::{Digest, Sha256};

/// manifest 형식 판. 다르면 없는 것으로 본다(다시 만든다).
pub const MANIFEST_FORMAT: u32 = 1;

/// 걸어 본 `.md` 후보 하나.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// 루트 기준 상대 경로.
    pub path: String,
    pub size: u64,
    pub mtime_ns: i64,
    /// 색인 안 문서 번호. 제외·건너뛴 후보는 없다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<u32>,
    /// 색인된 원본 파일 바이트의 sha256.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// 읽으며 뺀 개수(`hapax_core::corpus::Notes` 와 같은 뜻).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub excluded_by_dir: usize,
    pub excluded_by_content: usize,
    /// core 판정(`looks_secret`)으로 뺀 줄 수.
    pub redacted_lines: usize,
    /// CLI 판정([`crate::secret`])이 core 판정에 더해 뺀 줄 수(문맥·맨 값·고엔트로피).
    #[serde(default)]
    pub redacted_lines_extra: usize,
    /// 내용이 UTF-8 이 아닌 `.md`.
    pub skipped_non_utf8: usize,
    /// 읽다가 실패한(권한 등) `.md`.
    #[serde(default)]
    pub skipped_unreadable: usize,
    /// 걷기에서 따라가지 않은 심볼릭 링크.
    pub skipped_links: usize,
    /// 걷기에서 읽지 못한 하위 폴더. 신선도 대조에 쓴다.
    #[serde(default)]
    pub skipped_unreadable_dirs: usize,
    /// 걷기에서 이름이 UTF-8 이 아니어서 뺀 폴더·`.md`. 신선도 대조에 쓴다.
    #[serde(default)]
    pub skipped_non_utf8_names: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub corpus: String,
    pub arm: String,
    /// 색인한 루트(절대 경로). hit 의 `path` 는 이 루트 아래다.
    pub root: PathBuf,
    pub config_sha256: String,
    pub analysis_fingerprint: String,
    /// 색인할 때의 `hapax_core::corpus::READ_RULES_REVISION`. 이 필드가 없는 옛 manifest 는 0 으로 읽혀 다르다.
    #[serde(default)]
    pub read_rules: u32,
    /// 색인할 때의 [`crate::secret::SECRET_RULES_REVISION`].
    #[serde(default)]
    pub secret_rules: u32,
    pub index_checksum: String,
    /// 만든 시각(UTC, RFC 3339).
    pub created_at: String,
    pub docs: u32,
    pub counts: Counts,
    pub files: Vec<FileEntry>,
}

/// 읽은 manifest 와 그 바이트의 sha256.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub manifest: Manifest,
    pub sha256: String,
}

impl Loaded {
    /// 응답의 `snapshot`: manifest sha256 앞 16자.
    pub fn snapshot(&self) -> &str {
        &self.sha256[..16]
    }
}

impl Manifest {
    /// 읽기 규칙 판 둘이 지금 코드와 같은가. 다르면 같은 파일에서 색인되는 글이 다를 수 있다.
    pub fn rules_match(&self) -> bool {
        self.read_rules == hapax_core::corpus::READ_RULES_REVISION
            && self.secret_rules == crate::secret::SECRET_RULES_REVISION
    }

    /// 파일을 읽는다. 없으면 `Ok(None)`. 형식 판이 다르거나 해석하지 못하면 오류다.
    pub fn load(path: &Path) -> Result<Option<Loaded>> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(
                    anyhow::Error::new(e).context(format!("{} 를 읽지 못했다", path.display()))
                );
            }
        };
        let manifest: Manifest = serde_json::from_slice(&bytes)
            .with_context(|| format!("{} 를 해석하지 못했다", path.display()))?;
        ensure!(
            manifest.format == MANIFEST_FORMAT,
            "{} 의 형식 판 {} 은 읽을 수 없다(이 코드는 {MANIFEST_FORMAT})",
            path.display(),
            manifest.format
        );
        // hit 경로는 루트 + 상대 경로다. `..`·절대 경로가 있으면 루트 밖을 가리킬 수 있다.
        if let Some(bad) = manifest.files.iter().find(|f| !plain_relative(&f.path)) {
            anyhow::bail!(
                "{} 에 평범한 상대 경로가 아닌 항목 {:?} 이 있다",
                path.display(),
                bad.path
            );
        }
        Ok(Some(Loaded {
            manifest,
            sha256: hex(&Sha256::digest(&bytes)),
        }))
    }

    /// 한 줄 JSON 으로 쓴다: 같은 폴더의 임시 파일 → fsync → rename → 폴더 fsync. 쓴 바이트의 sha256 을 돌려준다.
    pub fn write(&self, path: &Path) -> Result<String> {
        let bytes = serde_json::to_vec(self)?;
        write_atomic(path, &bytes)?;
        Ok(hex(&Sha256::digest(&bytes)))
    }

    /// 문서 번호 → `files` 안 위치. 문서 번호가 0..docs 를 빈틈없이 한 번씩 덮지 않으면 오류다.
    pub fn doc_files(&self) -> Result<Vec<usize>> {
        let mut out = vec![usize::MAX; self.docs as usize];
        for (i, entry) in self.files.iter().enumerate() {
            if let Some(doc) = entry.doc {
                let slot = out
                    .get_mut(doc as usize)
                    .with_context(|| format!("manifest 의 문서 번호 {doc} 가 docs 를 넘는다"))?;
                ensure!(*slot == usize::MAX, "manifest 의 문서 번호 {doc} 가 겹친다");
                ensure!(
                    entry.sha256.is_some(),
                    "manifest 의 문서 {doc} 에 sha256 이 없다"
                );
                *slot = i;
            }
        }
        ensure!(
            out.iter().all(|&i| i != usize::MAX),
            "manifest 의 문서 번호에 빈칸이 있다"
        );
        Ok(out)
    }
}

/// 같은 폴더의 임시 파일(유닉스에서 0600)에 쓰고 fsync 한 뒤 rename 하고 폴더를 fsync 한다. 실패하면 임시 파일을
/// 지운다. 임시 파일 이름은 `.<이름>.tmp-<pid>` 다.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("경로에 폴더가 없다")?;
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .context("경로에 파일 이름이 없다")?
        .to_string_lossy()
        .into_owned();
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let written = (|| -> Result<()> {
        let mut file = private_file(&tmp, true)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = written.and_then(|()| Ok(fs::rename(&tmp, path)?)) {
        let _ = fs::remove_file(&tmp);
        return Err(e.context(format!("{} 를 쓰지 못했다", path.display())));
    }
    #[cfg(unix)]
    File::open(dir)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("{} 의 fsync 가 실패했다", dir.display()))?;
    Ok(())
}

/// 이미 있던 파일·폴더의 권한을 좁힌 결과를 다룬다. 권한 오류(EPERM·EACCES: 소유자가 다른 경우)는 오류로 끝내지
/// 않고 stderr 에 경고 한 줄을 남긴다. 공유 캐시는 지원하지 않지만, 좁히지 못했다는 이유만으로 검색을 막지는
/// 않는다. 그 밖의 오류는 그대로 돌려준다.
#[cfg(unix)]
fn narrowed(path: &Path, mode: u32, result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            eprintln!(
                "hapax: 경고: {} 의 권한을 {mode:o} 로 좁히지 못했다({e}). 소유자가 다른 캐시는 지원하지 않는다",
                path.display()
            );
            Ok(())
        }
        other => other,
    }
}

/// 만든 사람만 읽고 쓰는 파일(유닉스 0600)을 연다. 이미 있으면 권한을 좁힌다(못 좁히면 경고만, [`narrowed`]).
/// `truncate` 면 비운다.
pub fn private_file(path: &Path, truncate: bool) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(true)
        .truncate(truncate);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata()?.permissions().mode() & 0o777 != 0o600 {
            narrowed(
                path,
                0o600,
                file.set_permissions(fs::Permissions::from_mode(0o600)),
            )?;
        }
    }
    Ok(file)
}

/// 만든 사람만 들어가는 폴더(유닉스 0700)를 만든다. 없는 부모도 0700 으로 만들고, 이미 있으면 그 폴더의 권한을
/// 좁힌다(못 좁히면 경고만, [`narrowed`]). 말뭉치 캐시에는 노트의 모든 낱말(색인)과 경로·sha256(manifest)이 있다.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        if fs::metadata(dir)?.permissions().mode() & 0o777 != 0o700 {
            narrowed(
                dir,
                0o700,
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700)),
            )?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    fs::create_dir_all(dir)
}

/// 지금 폴더의 `.md` 후보 하나(stat 만, 내용은 읽지 않는다).
#[derive(Debug, Clone)]
pub struct Current {
    pub path: PathBuf,
    pub relative: String,
    pub size: u64,
    pub mtime_ns: i64,
}

/// 지금 폴더를 걸은 결과. 후보는 `PathBuf` 순서다([`hapax_core::corpus::read`] 와 같은 순서).
#[derive(Debug, Clone)]
pub struct Scan {
    pub files: Vec<Current>,
    /// 걷다가 건너뛴 것(링크·읽을 수 없는 폴더·UTF-8 아닌 이름).
    pub skipped: Skipped,
}

impl Scan {
    /// 건너뛴 폴더·이름 수가 manifest 를 만들 때와 다른가. 읽을 수 없던 폴더를 읽을 수 있게 되면(또는 반대)
    /// 후보 목록이 바뀔 수 있으므로 낡은 것으로 본다. 링크 수는 후보와 무관해 보지 않는다.
    pub fn skipped_changed(&self, manifest: &Manifest) -> bool {
        manifest.counts.skipped_unreadable_dirs != self.skipped.unreadable_dirs
            || manifest.counts.skipped_non_utf8_names != self.skipped.non_utf8_names
    }
}

/// 메타데이터의 mtime(유닉스 시각, ns).
pub fn mtime_ns(meta: &fs::Metadata) -> i64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mtime()
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.mtime_nsec())
    }
    #[cfg(not(unix))]
    {
        match meta.modified() {
            Ok(t) => match t.duration_since(UNIX_EPOCH) {
                Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
                Err(e) => -i64::try_from(e.duration().as_nanos()).unwrap_or(i64::MAX),
            },
            Err(_) => 0,
        }
    }
}

/// 루트를 걸어 `.md` 후보마다 (경로, 크기, mtime)를 잰다.
pub fn scan(root: &Path) -> Result<Scan> {
    let mut found = Vec::new();
    let mut skipped = Skipped::default();
    walk_stat(root, &mut found, &mut skipped)
        .with_context(|| format!("말뭉치 루트 {} 를 걷지 못했다", root.display()))?;
    found.sort_by(|a, b| a.0.cmp(&b.0));
    let files = found
        .into_iter()
        .map(|(path, meta)| Current {
            relative: relative_path(root, &path),
            size: meta.len(),
            mtime_ns: mtime_ns(&meta),
            path,
        })
        .collect();
    Ok(Scan { files, skipped })
}

/// 지금 폴더와 manifest 의 후보 차이.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct FileDiff {
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
}

impl FileDiff {
    pub fn is_empty(&self) -> bool {
        self.added == 0 && self.changed == 0 && self.removed == 0
    }
}

/// (상대 경로, 크기, mtime)로 견준다. 크기나 mtime 이 다르면 바뀐 것이다(내용은 읽지 않는다).
pub fn diff(scan: &Scan, manifest: &Manifest) -> FileDiff {
    let known: HashMap<&str, (u64, i64)> = manifest
        .files
        .iter()
        .map(|f| (f.path.as_str(), (f.size, f.mtime_ns)))
        .collect();
    let mut out = FileDiff::default();
    let mut seen = 0usize;
    for file in &scan.files {
        match known.get(file.relative.as_str()) {
            None => out.added += 1,
            Some(&(size, mtime)) => {
                seen += 1;
                if size != file.size || mtime != file.mtime_ns {
                    out.changed += 1;
                }
            }
        }
    }
    // 같은 상대 경로가 두 번 걸리면(있어서는 안 된다) seen 이 known 보다 클 수 있다.
    out.removed = known.len().saturating_sub(seen);
    out
}

/// 크기나 mtime 이 바뀐 후보: (manifest `files` 안 위치, 지금 후보).
pub fn changed<'s>(scan: &'s Scan, manifest: &Manifest) -> Vec<(usize, &'s Current)> {
    let known: HashMap<&str, usize> = manifest
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| (f.path.as_str(), i))
        .collect();
    scan.files
        .iter()
        .filter_map(|file| {
            let &i = known.get(file.relative.as_str())?;
            let entry = &manifest.files[i];
            (entry.size != file.size || entry.mtime_ns != file.mtime_ns).then_some((i, file))
        })
        .collect()
}

/// 지금 시각(UTC)을 RFC 3339(초 단위)로.
pub fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    rfc3339(secs)
}

/// 유닉스 초 → `YYYY-MM-DDTHH:MM:SSZ`(그레고리력, Howard Hinnant 의 civil_from_days).
pub fn rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 권한 좁히기의 EPERM·EACCES 는 경고로 넘기고, 다른 오류는 그대로 낸다. 소유자가 다른 폴더는 테스트에서
    /// 만들 수 없어 결과 처리만 본다.
    #[cfg(unix)]
    #[test]
    fn narrowing_permission_errors_are_warnings() {
        let p = Path::new("/캐시");
        let eperm = io::Error::from_raw_os_error(1);
        assert_eq!(eperm.kind(), io::ErrorKind::PermissionDenied);
        assert!(narrowed(p, 0o700, Err(eperm)).is_ok());
        assert!(narrowed(p, 0o600, Err(io::ErrorKind::PermissionDenied.into())).is_ok());
        assert!(narrowed(p, 0o700, Err(io::ErrorKind::NotFound.into())).is_err());
        assert!(narrowed(p, 0o700, Ok(())).is_ok());
    }

    #[test]
    fn rfc3339_known_values() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(1_796_800_000), "2026-12-09T07:06:40Z");
        assert_eq!(rfc3339(4_107_542_399), "2100-02-28T23:59:59Z");
    }

    fn entry(path: &str, size: u64, mtime_ns: i64) -> FileEntry {
        FileEntry {
            path: path.to_owned(),
            size,
            mtime_ns,
            doc: None,
            sha256: None,
        }
    }

    #[test]
    fn diff_counts_added_changed_removed() {
        let manifest = Manifest {
            format: MANIFEST_FORMAT,
            corpus: "t".into(),
            arm: "ws".into(),
            root: "/r".into(),
            config_sha256: String::new(),
            analysis_fingerprint: String::new(),
            read_rules: 0,
            secret_rules: 0,
            index_checksum: String::new(),
            created_at: String::new(),
            docs: 0,
            counts: Counts::default(),
            files: vec![
                entry("a.md", 1, 10),
                entry("b.md", 2, 20),
                entry("c.md", 3, 30),
            ],
        };
        let current = |path: &str, size, mtime_ns| Current {
            path: PathBuf::from("/r").join(path),
            relative: path.to_owned(),
            size,
            mtime_ns,
        };
        let scan = Scan {
            files: vec![
                current("a.md", 1, 10),
                current("b.md", 2, 21),
                current("d.md", 4, 40),
            ],
            skipped: Skipped::default(),
        };
        assert_eq!(
            diff(&scan, &manifest),
            FileDiff {
                added: 1,
                changed: 1,
                removed: 1
            }
        );
    }
}
