//! 말뭉치 캐시: 색인과 manifest 의 짝, 신선도 판정, 잠금 아래 재색인.
//!
//! # 불변조건: 조용히 낡은 결과는 없다
//!
//! 질의마다 루트를 다시 걸어 (경로, 크기, mtime)을 manifest 와 맞춘다(stat 만 한다). 설정 sha256·분석
//! fingerprint·읽기 규칙 판이 다르거나, 파일이 더해지거나·바뀌거나·지워졌거나, 색인과 manifest 의 짝이 깨졌으면 낡은 것이다.
//!
//! - `auto`: 낡았으면 배타 잠금을 잡고 다시 확인한 뒤(그사이 다른 프로세스가 고쳤을 수 있다) 재색인한다.
//!   다만 추가·삭제 없이 크기·mtime 만 바뀌었고 그 파일들의 내용(sha256)이 manifest 와 같으면(touch), 재색인하지
//!   않고 manifest 의 (크기, mtime)만 원자적으로 고친다.
//!
//! # 재색인: 병합과 전체
//!
//! 이전 색인을 쓸 수 있으면(짝·분석 fingerprint·설정·읽기 규칙 판·manifest 형식이 같다) **병합**한다([`merge`]).
//! 내용이 바뀐 문서만 분석해 이전 색인과 합친다(`hapax_core::index::Builder::with_base`). 그 밖에는 **전체
//! 재색인**한다. 어떤 후보를 읽는지는 부른 쪽이 정한다([`Reuse`]).
//!
//! - `auto` 재색인: 크기·mtime 이 바뀐 후보와 새 후보만 읽는다.
//! - `hapax index`: 모든 후보를 읽어 원본 sha256 으로 견준다.
//!
//! 병합한 색인의 바이트는 같은 폴더를 전체 재색인한 바이트와 같다(불변조건 I1). `auto` 병합은 크기·mtime 이 같은
//! 파일의 내용·읽기 가능 여부도 같다고 본다(신선도 판정과 같은 가정). `hapax index` 병합은 이 가정 없이 같다. 병합이
//! 실패하면(이전 색인이 깨졌다 등) 같은 잠금 아래서 전체 재색인으로 넘어간다.
//! - `never`: 옛 색인으로 검색하되 낡은 정도(추가·변경·삭제, 건너뛴 폴더·이름 수 변화)를 응답에 싣는다. 옛 색인을
//!   쓸 수 없으면 오류다: 없다, 짝이 깨졌다, 분석이나 읽기 규칙 판이 바뀌었다, 설정이 바뀌었다. 앞의 넷은 그 색인의
//!   hit 를 지금 파일과 대응할 수 없어서고, 설정은 지금 제외 규칙이 옛 색인에 효력이 없어서다.
//!
//! hit 를 낼 때는 지금 설정의 제외 규칙(폴더, 지금 바이트의 내용)을 다시 건다([`crate::query`]). 색인 뒤 파일에
//! 제외 문자열을 넣었으면 그 hit 는 나오지 않는다.
//!
//! # 잠금
//!
//! `<캐시>/corpora/<이름>/.lock` 에 `File::lock`(배타)·`File::lock_shared`(공유)를 건다. 재색인은 배타 잠금 아래서만
//! 한다. 읽는 쪽은 공유 잠금을 먼저 잡고 폴더를 걸은 뒤 manifest·색인 헤더·색인을 읽는다 — 그래서 쓰는 쪽의 두
//! rename(색인 → manifest) 사이를 읽지 않고, 걷기와 manifest 사이에 재색인이 끼지 않는다. 잠금은 같은 캐시를 쓰는 프로세스 사이의 약속이다(파일 시스템이 강제하지 않는다).

use std::collections::HashMap;
use std::fs::{self, File};
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use hapax_core::analysis::{Analyzer, Arm, hex};
use hapax_core::corpus::{Filter, docid, ensure_unique_docids};
use hapax_core::index::{self, BuildStats, Builder, Doc, Index};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::arm::CliArm;
use crate::guard::Root;
use crate::manifest::{
    Counts, Current, FileDiff, FileEntry, Loaded, MANIFEST_FORMAT, Manifest, Scan, changed,
    corpus_fingerprint, diff, now_rfc3339, private_dir, private_file, scan,
};
use crate::paths::Corpus;
use crate::secret;
use crate::timing::Timings;

/// arm 을 어떻게 받았나. 기본값 색인이 없을 때 `never` 오류가 다른 arm 색인을 가리키는 문구를 고른다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArmOrigin {
    /// `--arm` 을 주지 않아 기본값([`CliArm::DEFAULT`])을 썼다.
    pub defaulted: bool,
    /// MCP 서버다. 도구에는 arm 인자가 없어 다른 arm 은 서버를 그 arm 으로 다시 띄워야 쓴다.
    pub server: bool,
}

/// 낡은 색인을 어떻게 다룰지.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Refresh {
    /// 낡았으면 다시 만든 뒤 검색한다. 없으면 만든다.
    Auto,
    /// 옛 색인으로 검색하고 낡은 정도를 알린다. 없으면 오류다.
    Never,
}

/// 신선도 판정 결과.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Check {
    /// 색인이나 manifest 를 쓸 수 없는 이유(없다, 읽지 못했다, 깨졌다).
    pub missing: Option<String>,
    /// manifest 의 `index_checksum` 이 색인 헤더와 다르다.
    pub pair_broken: bool,
    /// 분석 fingerprint 가 지금 분석기와 다르다.
    pub analysis_changed: bool,
    /// 읽기 규칙 판(core 읽기·CLI 비밀 판정)이 지금 코드와 다르다. 분석이 바뀐 것처럼 다룬다.
    pub rules_changed: bool,
    /// 설정 파일 sha256 이 다르다.
    pub config_changed: bool,
    /// 걷기에서 건너뛴 폴더·이름 수가 다르다(읽을 수 없던 폴더를 읽을 수 있게 됐다 등).
    pub skipped_changed: bool,
    pub files: FileDiff,
}

impl Check {
    pub fn fresh(&self) -> bool {
        self.usable() && !self.skipped_changed && self.files.is_empty()
    }

    /// `never` 가 옛 색인으로 검색할 수 있는가: 있고, 짝이 맞고, 분석·읽기 규칙 판·설정이 같다.
    pub fn usable(&self) -> bool {
        self.missing.is_none()
            && !self.pair_broken
            && !self.analysis_changed
            && !self.rules_changed
            && !self.config_changed
    }

    /// 사람이 읽는 요약.
    pub fn describe(&self) -> String {
        if let Some(reason) = &self.missing {
            return reason.clone();
        }
        let mut parts = Vec::new();
        if self.pair_broken {
            parts.push("색인과 manifest 의 짝이 깨졌다".to_owned());
        }
        if self.analysis_changed {
            parts.push("분석기가 바뀌었다".to_owned());
        }
        if self.rules_changed {
            parts.push("읽기 규칙 판이 바뀌었다".to_owned());
        }
        if self.config_changed {
            parts.push("설정이 바뀌었다".to_owned());
        }
        if self.skipped_changed {
            parts.push("건너뛴 폴더·이름 수가 바뀌었다".to_owned());
        }
        if !self.files.is_empty() {
            parts.push(format!(
                "추가 {} · 변경 {} · 삭제 {}",
                self.files.added, self.files.changed, self.files.removed
            ));
        }
        if parts.is_empty() {
            "최신".to_owned()
        } else {
            parts.join(" · ")
        }
    }
}

/// `never` 로 낡은 색인을 쓸 때 응답에 싣는 것.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StaleReport {
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    /// 걷기에서 건너뛴 폴더·이름(읽을 수 없는 폴더, UTF-8 아닌 이름) 수가 바뀌었다.
    pub skipped: bool,
}

/// 색인을 어떻게 최신으로 만들었나(응답의 `refresh_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RefreshKind {
    /// 모든 문서를 다시 분석했다.
    Full,
    /// 바뀐 문서만 분석해 이전 색인과 합쳤다.
    Merge,
    /// 내용이 그대로인 stat 변경뿐이라 manifest 의 (크기, mtime)만 고쳤다.
    Touch,
}

/// 재색인 결과.
#[derive(Debug, Clone, Serialize)]
pub struct BuildReport {
    pub corpus: String,
    pub arm: &'static str,
    /// `full` 또는 `merge`(검색 응답의 `refresh_kind` 와 같은 값).
    pub refresh_kind: RefreshKind,
    /// 병합하려다 실패해 전체 재색인으로 넘어갔으면 그 이유.
    pub fallback: Option<String>,
    pub docs: u32,
    /// 이번에 분석한 문서 수(전체 재색인이면 `docs`, 병합이면 바뀌거나 새로 생긴 문서).
    pub analyzed: usize,
    /// 걸어 본 `.md` 후보 수(제외된 것 포함).
    pub files: usize,
    /// 이번에 읽은 후보 수. 전체 재색인과 `hapax index` 병합은 제외 폴더 밖의 모든 후보, `auto` 병합은 크기·mtime 이
    /// 바뀌었거나 새로 생겼거나 이전에 색인되지 않았던 후보다.
    pub read_files: usize,
    pub counts: Counts,
    pub index_bytes: u64,
    pub manifest_bytes: u64,
    pub threads: usize,
    pub walk_ms: f64,
    /// 파일 읽기·sha256·비밀 줄 판정(`read_files` 개. 병합이면 원본 sha256 이 같은 후보는 비밀 줄 판정을 하지 않는다)
    pub read_ms: f64,
    /// 이전 색인 열기(체크섬 확인 포함, 병합만)
    pub open_ms: f64,
    /// 분석·누적(`threads` 스레드 분석과 한 스레드 누적이 겹친다)
    pub analyze_ms: f64,
    /// 이전 포스팅과 새 포스팅을 단어마다 합쳐 다시 부호화하고 사전을 만든 시간(병합만)
    pub merge_ms: f64,
    /// 색인 정렬·사전·쓰기·fsync 와 manifest 쓰기(병합 시간은 뺀다)
    pub write_ms: f64,
    pub total_ms: f64,
    pub snapshot: String,
}

/// 검색할 준비가 된 색인.
pub struct Prepared {
    pub index: Index,
    pub manifest: Loaded,
    /// 이번 호출에서 색인을 최신으로 만든 방법. 이미 최신이었거나 `never` 면 `None`.
    pub refresh_kind: Option<RefreshKind>,
    /// 이번 호출에서 재색인했으면 그 전 판정과 결과.
    pub refreshed: Option<(Check, BuildReport)>,
    /// `never` 로 낡은 색인을 쓰면 낡은 정도.
    pub stale: Option<StaleReport>,
    /// 내용이 그대로인 stat 변경(touch)뿐이라 재색인하지 않았으면 그 파일 수. auto 는 manifest 의 (크기, mtime)을
    /// 고쳤고, never 는 고치지 않고 최신으로 봤다.
    pub touched: Option<usize>,
}

/// 말뭉치 캐시 폴더(0700)와 잠금 파일(0600)을 연다. 이미 있으면 권한을 좁힌다.
fn open_lock(corpus: &Corpus) -> Result<File> {
    private_dir(&corpus.dir)
        .with_context(|| format!("캐시 폴더 {} 를 만들지 못했다", corpus.dir.display()))?;
    let path = corpus.lock_path();
    private_file(&path, false)
        .with_context(|| format!("잠금 파일 {} 를 열지 못했다", path.display()))
}

/// 말뭉치 캐시 폴더에 남은 임시 파일(`.<이름>.tmp-<pid>`)을 지운다. 쓰다가 죽은 프로세스가 남긴 것이다. 임시 파일은
/// 배타 잠금 아래서만 만들므로, 배타 잠금을 쥔 쪽이 부르면 쓰는 중인 파일을 지우지 않는다. 지운 수를 돌려준다.
fn remove_leftover_tmp(corpus: &Corpus) -> usize {
    let Ok(entries) = fs::read_dir(&corpus.dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.')
            && name.contains(".tmp-")
            && entry.file_type().is_ok_and(|t| t.is_file())
            && fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// manifest·색인 헤더를 읽어 지금 폴더와 견준다. 색인 본문은 열지 않는다.
fn inspect(corpus: &Corpus, arm: Arm, analysis: &str, scan: &Scan) -> (Check, Option<Loaded>) {
    let mut check = Check::default();
    let loaded = match Manifest::load(&corpus.manifest_path(arm)) {
        Ok(Some(loaded)) => loaded,
        Ok(None) => {
            check.missing = Some(if corpus.index_path(arm).exists() {
                "manifest 가 없다(색인 파일만 있다)".to_owned()
            } else {
                "색인이 없다".to_owned()
            });
            return (check, None);
        }
        Err(e) => {
            check.missing = Some(format!("manifest 를 쓸 수 없다: {e:#}"));
            return (check, None);
        }
    };
    let manifest = &loaded.manifest;
    if manifest.corpus != corpus.name || manifest.arm != arm.name() {
        check.missing = Some(format!(
            "manifest 가 다른 말뭉치·arm({} {})의 것이다",
            manifest.corpus, manifest.arm
        ));
        return (check, Some(loaded));
    }
    if manifest.root != corpus.root() {
        check.missing = Some("manifest 의 루트가 설정과 다르다".to_owned());
        return (check, Some(loaded));
    }
    match index::read_header(&corpus.index_path(arm)) {
        Ok(header) => {
            check.pair_broken = hex(&header.checksum) != manifest.index_checksum
                || header.arm != arm
                || header.docs != manifest.docs;
            check.analysis_changed =
                hex(&header.analysis) != analysis || manifest.analysis_fingerprint != analysis;
        }
        Err(e) => {
            check.missing = Some(format!("색인을 읽지 못했다: {e:#}"));
            return (check, Some(loaded));
        }
    }
    check.rules_changed = !manifest.rules_match();
    check.config_changed = manifest.config_sha256 != corpus.config_sha256;
    check.skipped_changed = scan.skipped_changed(manifest);
    check.files = diff(scan, manifest);
    (check, Some(loaded))
}

/// 짝이 맞는 색인을 연다(체크섬 전체 확인). 실패하면 판정을 "쓸 수 없음"으로 바꾼다.
fn try_open(corpus: &Corpus, arm: Arm, check: &mut Check) -> Option<Index> {
    match Index::open(&corpus.index_path(arm)) {
        Ok(index) => Some(index),
        Err(e) => {
            check.missing = Some(format!("색인 파일이 깨졌다: {e:#}"));
            None
        }
    }
}

/// 내용이 그대로인 stat 변경(touch)인가. 다음을 모두 만족하면 바뀐 후보마다 (manifest 안 위치, 새 크기, 새 mtime)을
/// 돌려준다. 아니면 `None` 이다(재색인해야 한다).
///
/// - 색인을 쓸 수 있고(짝·분석·판·설정이 같다), 건너뛴 폴더·이름 수가 같고, 추가·삭제가 없다.
/// - 바뀐 후보마다 둘 가운데 하나다.
///   - 색인된 파일이고 지금 바이트의 sha256 이 manifest 와 같다.
///   - 제외 폴더 아래 파일이다(내용과 무관하게 빠진다).
///
/// 제외 문자열·UTF-8 아님·읽기 실패로 빠졌던 후보는 내용이 바뀌면 판단이 바뀔 수 있으므로 재색인한다.
fn touched(
    corpus: &Corpus,
    check: &Check,
    manifest: &Manifest,
    scan: &Scan,
) -> Option<Vec<(usize, u64, i64)>> {
    if !check.usable()
        || check.skipped_changed
        || check.files.added != 0
        || check.files.removed != 0
        || check.files.changed == 0
    {
        return None;
    }
    let filter = Filter::new(&corpus.config);
    let mut root = Root::new(corpus.root()).ok()?;
    let mut out = Vec::new();
    for (i, file) in changed(scan, manifest) {
        let entry = &manifest.files[i];
        let same = match &entry.sha256 {
            Some(expected) => root
                .read(&file.relative)
                .is_ok_and(|bytes| hex(&Sha256::digest(&bytes)) == *expected),
            None => filter.excluded_by_dir(&entry.path),
        };
        if !same {
            return None;
        }
        out.push((i, file.size, file.mtime_ns));
    }
    (out.len() == check.files.changed).then_some(out)
}

/// manifest 의 (크기, mtime)만 고쳐 원자적으로 다시 쓴다. 색인과 `index_checksum` 은 그대로다. 부르는 쪽이 배타
/// 잠금을 쥐고 있어야 한다.
fn rewrite_stats(
    corpus: &Corpus,
    arm: Arm,
    loaded: &Loaded,
    updates: &[(usize, u64, i64)],
) -> Result<Loaded> {
    let mut manifest = loaded.manifest.clone();
    for &(i, size, mtime_ns) in updates {
        manifest.files[i].size = size;
        manifest.files[i].mtime_ns = mtime_ns;
    }
    let path = corpus.manifest_path(arm);
    manifest.write(&path)?;
    Manifest::load(&path)?.context("방금 쓴 manifest 가 없다")
}

/// 기본값 arm 의 색인이 아예 없고 다른 arm 에 `never` 로 쓸 수 있는 색인([`usable_index`])이 있으면,
/// `--refresh never` 오류에 붙일 안내. 기본값이 ws 에서 m-mixed 로 바뀐 뒤 옛 색인만 가진 사용자가 재색인 대신 그
/// 색인을 고를 수 있게 한다. "기본값이 바뀌었다"는 `--arm` 을 주지 않았을 때만 붙이고, MCP 서버에서는 서버를 그 arm
/// 으로 띄우라고 쓴다. 그 밖에는 빈 글이다.
fn default_arm_hint(corpus: &Corpus, arm: Arm, scan: &Scan, origin: ArmOrigin) -> String {
    let default = CliArm::DEFAULT;
    if arm != default.arm() || corpus.index_path(arm).exists() || corpus.manifest_path(arm).exists()
    {
        return String::new();
    }
    let usable: Vec<String> = CliArm::ALL
        .into_iter()
        .filter(|&other| other != default && usable_index(corpus, other, scan))
        .map(|other| format!("`--arm {}`", other.name()))
        .collect();
    if usable.is_empty() {
        return String::new();
    }
    let changed = if origin.defaulted {
        format!(". 기본값이 {} 로 바뀌었다", default.name())
    } else {
        String::new()
    };
    let list = usable.join("·");
    if origin.server {
        format!("{changed}. 있는 색인은 서버를 {list} 로 띄우면 쓸 수 있다")
    } else {
        format!("{changed}. 있는 색인은 {list} 로 쓸 수 있다")
    }
}

/// `arm` 의 색인(색인 파일과 manifest)이 있고 `never` 로 쓸 수 있는가([`Check::usable`]: 짝·분석·읽기 규칙 판·설정).
/// 색인 파일이 없으면 분석기를 싣지 않는다. 오류 경로에서만 부른다(m 은 사전 적재가 든다).
fn usable_index(corpus: &Corpus, arm: CliArm, scan: &Scan) -> bool {
    if !corpus.index_path(arm.arm()).exists() || !corpus.manifest_path(arm.arm()).exists() {
        return false;
    }
    let Ok(analysis) = Analyzer::new(arm.arm()).and_then(|a| a.fingerprint()) else {
        return false;
    };
    inspect(corpus, arm.arm(), &hex(&analysis), scan).0.usable()
}

/// 신선도를 확인하고, `refresh` 에 따라 재색인하거나 낡은 정도를 붙여 색인을 연다. `origin` 은 `never` 오류의 안내
/// 문구만 바꾼다.
pub fn prepare(
    corpus: &Corpus,
    analyzer: &Analyzer,
    analysis: &str,
    refresh: Refresh,
    origin: ArmOrigin,
    threads: usize,
    timings: &mut Timings,
) -> Result<Prepared> {
    let arm = analyzer.arm();
    let lock = open_lock(corpus)?;
    lock.lock_shared().context("공유 잠금을 잡지 못했다")?;
    timings.mark("lock");
    let current = scan(corpus.root())?;
    timings.mark("walk");
    let (mut check, loaded) = inspect(corpus, arm, analysis, &current);
    timings.mark("compare");
    if check.fresh()
        && let Some(index) = try_open(corpus, arm, &mut check)
    {
        timings.mark("open");
        lock.unlock()?;
        return Ok(Prepared {
            index,
            manifest: loaded.expect("최신이면 manifest 가 있다"),
            refresh_kind: None,
            refreshed: None,
            stale: None,
            touched: None,
        });
    }
    match refresh {
        Refresh::Never => {
            if !check.usable() {
                bail!(
                    "말뭉치 {} 의 {} 색인을 쓸 수 없다: {} — `hapax index --corpus {} --arm {}` 로 만들거나 --refresh auto 로 검색한다{}",
                    corpus.name,
                    arm.name(),
                    check.describe(),
                    corpus.name,
                    arm.name(),
                    default_arm_hint(corpus, arm, &current, origin)
                );
            }
            let loaded = loaded.expect("쓸 수 있으면 manifest 가 있다");
            // 내용이 그대로인 stat 변경뿐이면 최신으로 본다(never 는 manifest 를 고치지 않는다).
            let touched = touched(corpus, &check, &loaded.manifest, &current).map(|t| t.len());
            timings.mark("touch");
            let Some(index) = try_open(corpus, arm, &mut check) else {
                bail!(
                    "말뭉치 {} 의 {} 색인을 쓸 수 없다: {}",
                    corpus.name,
                    arm.name(),
                    check.describe()
                );
            };
            timings.mark("open");
            lock.unlock()?;
            Ok(Prepared {
                index,
                manifest: loaded,
                refresh_kind: None,
                refreshed: None,
                stale: touched.is_none().then_some(StaleReport {
                    added: check.files.added,
                    changed: check.files.changed,
                    removed: check.files.removed,
                    skipped: check.skipped_changed,
                }),
                touched,
            })
        }
        Refresh::Auto => {
            lock.unlock()?;
            lock.lock().context("배타 잠금을 잡지 못했다")?;
            timings.mark("lock");
            // 기다리는 사이 다른 프로세스가 다시 만들었을 수 있다.
            let walk = Instant::now();
            let current = scan(corpus.root())?;
            let walk_ms = walk.elapsed().as_secs_f64() * 1e3;
            timings.mark("walk");
            let (mut check, loaded) = inspect(corpus, arm, analysis, &current);
            timings.mark("compare");
            if check.fresh()
                && let Some(index) = try_open(corpus, arm, &mut check)
            {
                timings.mark("open");
                lock.unlock()?;
                return Ok(Prepared {
                    index,
                    manifest: loaded.expect("최신이면 manifest 가 있다"),
                    refresh_kind: None,
                    refreshed: None,
                    stale: None,
                    touched: None,
                });
            }
            // 내용이 그대로인 stat 변경뿐이면 manifest 의 (크기, mtime)만 고친다.
            if let Some(loaded) = &loaded
                && let Some(updates) = touched(corpus, &check, &loaded.manifest, &current)
                && let Some(index) = try_open(corpus, arm, &mut check)
            {
                let manifest = rewrite_stats(corpus, arm, loaded, &updates)?;
                timings.mark("touch");
                lock.unlock()?;
                return Ok(Prepared {
                    index,
                    manifest,
                    refresh_kind: Some(RefreshKind::Touch),
                    refreshed: None,
                    stale: None,
                    touched: Some(updates.len()),
                });
            }
            let base = loaded.as_ref().filter(|_| check.usable());
            let (report, manifest) = reindex(
                corpus,
                analyzer,
                analysis,
                threads,
                Walked {
                    scan: current,
                    walk_ms,
                },
                base,
                Reuse::Stat,
            )?;
            timings.mark("refresh");
            let index = Index::open(&corpus.index_path(arm))?;
            timings.mark("open");
            lock.unlock()?;
            Ok(Prepared {
                index,
                manifest,
                refresh_kind: Some(report.refresh_kind),
                refreshed: Some((check, report)),
                stale: None,
                touched: None,
            })
        }
    }
}

/// 재색인 분석 스레드 수 기본값: `available_parallelism()`, 상한 8. 분석은 코어 수에 거의 비례해 빨라지지만
/// 누적은 한 스레드라 그 위로는 얻는 것이 적고, 질의 중의 재색인이 기계를 다 차지하지 않게 한다.
pub fn default_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8)
}

/// 명시적 재색인: 배타 잠금을 잡고 무조건 색인 파일을 다시 쓴다. 이전 색인을 쓸 수 있으면 **내용 기준으로**
/// 병합하고([`Reuse::Content`]: 모든 후보를 읽어 원본 sha256 으로 견준다), `full` 이거나 쓸 수 없으면 전체
/// 재색인한다. 어느 쪽이든 바이트는 같은 폴더의 전체 재색인과 같다(I1, stat 과 무관하다). 그래서 크기·mtime 에
/// 드러나지 않아 `auto` 가 놓친 변경도 이 명령이 고친다.
pub fn index(
    corpus: &Corpus,
    analyzer: &Analyzer,
    analysis: &str,
    threads: usize,
    full: bool,
) -> Result<BuildReport> {
    let lock = open_lock(corpus)?;
    lock.lock().context("배타 잠금을 잡지 못했다")?;
    let result = (|| {
        let walk = Instant::now();
        let current = scan(corpus.root())?;
        let walked = Walked {
            scan: current,
            walk_ms: walk.elapsed().as_secs_f64() * 1e3,
        };
        let (check, loaded) = if full {
            (Check::default(), None)
        } else {
            inspect(corpus, analyzer.arm(), analysis, &walked.scan)
        };
        let base = loaded.as_ref().filter(|_| check.usable());
        let reuse = if full { Reuse::Nothing } else { Reuse::Content };
        reindex(corpus, analyzer, analysis, threads, walked, base, reuse)
    })();
    lock.unlock()?;
    Ok(result?.0)
}

/// 배타 잠금 아래서 걸은 결과와 걷기 시간.
struct Walked {
    scan: Scan,
    walk_ms: f64,
}

/// 다시 만든다: `base`(쓸 수 있는 이전 manifest)가 있고 `reuse` 가 [`Reuse::Nothing`] 이 아니면 병합하고, 아니거나
/// 병합이 실패하면 전체 재색인한다. 부르는 쪽이 배타 잠금을 쥐고 있어야 한다. 먼저 남은 임시 파일을 지운다.
fn reindex(
    corpus: &Corpus,
    analyzer: &Analyzer,
    analysis: &str,
    threads: usize,
    walked: Walked,
    base: Option<&Loaded>,
    reuse: Reuse,
) -> Result<(BuildReport, Loaded)> {
    let start = Instant::now();
    remove_leftover_tmp(corpus);
    let mut fallback = None;
    if let Some(base) = base.filter(|_| reuse != Reuse::Nothing) {
        match merge(
            corpus, analyzer, analysis, threads, &walked, base, reuse, start,
        ) {
            Ok(done) => return Ok(done),
            Err(e) => {
                let reason = format!("{e:#}");
                note!(
                    "hapax: {} {} 색인을 병합하지 못해 전체 재색인한다: {reason}",
                    corpus.name,
                    analyzer.arm().name()
                );
                fallback = Some(reason);
            }
        }
    }
    let mut out = rebuild(corpus, analyzer, analysis, threads, &walked, start)?;
    out.0.fallback = fallback;
    Ok(out)
}

/// 색인할 글과 manifest 의 후보 목록.
pub struct Collected {
    /// (docid, 색인되는 글), 문서 번호 순서.
    pub docs: Vec<(String, String)>,
    pub files: Vec<FileEntry>,
    pub counts: Counts,
}

/// 후보 하나를 읽은 결과.
enum Read {
    /// 색인한다: (원본 바이트 sha256, 색인 글, core 가 뺀 줄 수, CLI 가 더 뺀 줄 수).
    Indexed(String, String, usize, usize),
    ExcludedByContent,
    NonUtf8,
    Unreadable,
}

/// 읽은 바이트(원본 sha256 을 구해 둔 것)에서 색인 글을 만든다.
fn classify(filter: &Filter, file: &Current, bytes: Vec<u8>, sha256: String) -> Read {
    match String::from_utf8(bytes) {
        Err(_) => Read::NonUtf8,
        Ok(body) => match secret::index_text(filter, &file.path, &body) {
            Some((text, redacted, extra)) => Read::Indexed(sha256, text, redacted, extra),
            None => Read::ExcludedByContent,
        },
    }
}

impl Counts {
    /// 읽은 결과 하나를 센다(색인된 문서는 뺀 줄 수만).
    fn count(&mut self, read: &Read) {
        match read {
            Read::Indexed(_, _, redacted, extra) => {
                self.redacted_lines += redacted;
                self.redacted_lines_extra += extra;
            }
            Read::ExcludedByContent => self.excluded_by_content += 1,
            Read::NonUtf8 => self.skipped_non_utf8 += 1,
            Read::Unreadable => self.skipped_unreadable += 1,
        }
    }

    fn of_scan(scan: &Scan) -> Self {
        Self {
            skipped_links: scan.skipped.links,
            skipped_unreadable_dirs: scan.skipped.unreadable_dirs,
            skipped_non_utf8_names: scan.skipped.non_utf8_names,
            ..Self::default()
        }
    }
}

/// 재색인이 이전 색인의 문서를 무엇을 보고 다시 쓰는가.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reuse {
    /// 전체 재색인: 이전 색인을 쓰지 않는다. 모든 후보를 읽어 분석한다.
    Nothing,
    /// `auto` 병합: 이전에 색인됐고 (크기, mtime)이 같은 후보는 읽지 않고 이전 문서를 쓴다(신선도 판정과 같은 가정).
    /// 그 밖은 읽어서 원본 sha256 이 이전과 같으면 이전 문서를 쓴다.
    Stat,
    /// `hapax index` 병합: stat 을 믿지 않고 모든 후보를 읽는다. 원본 sha256 이 이전과 같으면 이전 문서를 쓴다. 그래서
    /// 크기·mtime 에 드러나지 않는 변경(같은 크기로 고치고 mtime 을 되돌림, 읽기 권한 변경)도 전체 재색인과 같이 반영한다.
    Content,
}

/// 후보 하나의 판정.
enum Verdict<'m> {
    /// 제외 폴더 아래다(읽지 않는다).
    ExcludedByDir,
    /// 이전 색인의 문서를 그대로 쓴다(이전 manifest 항목).
    Base(&'m FileEntry),
    /// 읽었다. 색인하거나 제외 사유로 센다.
    Read(Read),
}

/// 후보 하나를 판정한다. **전체 재색인과 두 병합이 모두 이 함수를 거친다**(읽기 규칙을 바꾸면 여기만 고친다).
///
/// 순서는 [`hapax_core::corpus::read`] 와 같다: 제외 폴더 → 읽기(루트 안의 정규 파일만, [`Root::read`]) → UTF-8 →
/// 비밀 줄·내용 제외. 병합은 읽기 앞뒤에서 이전 문서를 다시 쓸 수 있는지 본다([`Reuse`]).
///
/// - `before` 는 이전 manifest 에서 같은 경로의 항목이다. 이전에 색인된 항목만 다시 쓴다. 이전에 색인되지 않았던
///   후보(내용 제외·UTF-8 아님·읽기 실패)는 그 이유를 manifest 에 적지 않으므로 늘 다시 읽어 판정한다. 그래서 권한이
///   바뀌어 이제 읽히는 파일도 전체 재색인처럼 들어간다.
/// - 원본 sha256 이 이전과 같으면 색인 글도 같다(경로·설정·읽기 규칙 판이 같을 때만 병합하므로). 그래서 비밀 줄
///   판정 없이 이전 문서를 쓴다.
/// - 읽지 못하면 이전에 색인됐어도 전체 재색인처럼 읽기 실패로 센다. `Stat` 은 stat 이 같은 후보를 읽지 않으므로 이
///   경우를 모른다(README "한계").
///
/// `read` 에 읽은 후보 수를 더한다.
fn judge<'m>(
    root: &mut Root,
    filter: &Filter,
    file: &Current,
    before: Option<&'m FileEntry>,
    reuse: Reuse,
    read: &mut usize,
) -> Verdict<'m> {
    if filter.excluded_by_dir(&file.relative) {
        return Verdict::ExcludedByDir;
    }
    let before = before.filter(|b| reuse != Reuse::Nothing && b.doc.is_some());
    if reuse == Reuse::Stat
        && let Some(before) = before
        && (before.size, before.mtime_ns) == (file.size, file.mtime_ns)
    {
        return Verdict::Base(before);
    }
    *read += 1;
    // 걷기 뒤 링크로 바뀐 파일·폴더는 읽지 않는다(읽기 실패로 센다).
    let Ok(bytes) = root.read(&file.relative) else {
        return Verdict::Read(Read::Unreadable);
    };
    let sha256 = hex(&Sha256::digest(&bytes));
    if let Some(before) = before
        && before.sha256.as_deref() == Some(sha256.as_str())
    {
        return Verdict::Base(before);
    }
    Verdict::Read(classify(filter, file, bytes, sha256))
}

/// 판정([`judge`])을 걷기 순서로 모은 것.
struct Plan {
    /// manifest 의 후보 목록(제외된 것 포함, 걷기 순서).
    files: Vec<FileEntry>,
    counts: Counts,
    /// 최종 문서 열: 이전 docid(`Ok`) 또는 `texts` 안 번호(`Err`).
    order: Vec<Result<u32, usize>>,
    /// 새로 분석할 (docid, 색인 글), 최종 열 순서.
    texts: Vec<(String, String)>,
    /// 읽은 후보 수.
    read: usize,
}

/// 걸은 후보마다 [`judge`] 로 판정해 최종 문서 열·manifest 항목·셈을 만든다. `base` 는 다시 쓸 수 있는 이전
/// manifest 다(부르는 쪽이 [`Check::usable`] 을 확인했다). `Reuse::Nothing` 이면 보지 않는다.
///
/// 이전 문서는 걷기 순서(경로 순서)를 유지하므로 이전 docid 가 늘어나는 순서로 이어진다(`Builder::add_docs` 의 조건).
fn plan(corpus: &Corpus, scan: &Scan, base: Option<&Manifest>, reuse: Reuse) -> Result<Plan> {
    let filter = Filter::new(&corpus.config);
    let mut root = Root::new(corpus.root())
        .with_context(|| format!("말뭉치 루트 {} 를 열지 못했다", corpus.root().display()))?;
    let known: HashMap<&str, &FileEntry> = base
        .filter(|_| reuse != Reuse::Nothing)
        .map(|m| m.files.iter().map(|f| (f.path.as_str(), f)).collect())
        .unwrap_or_default();
    let mut out = Plan {
        files: Vec::with_capacity(scan.files.len()),
        counts: Counts::of_scan(scan),
        order: Vec::new(),
        texts: Vec::new(),
        read: 0,
    };
    for file in &scan.files {
        let mut entry = FileEntry::candidate(&file.relative, file.size, file.mtime_ns);
        let doc = u32::try_from(out.order.len()).context("문서가 너무 많다")?;
        let before = known.get(file.relative.as_str()).copied();
        match judge(&mut root, &filter, file, before, reuse, &mut out.read) {
            Verdict::ExcludedByDir => out.counts.excluded_by_dir += 1,
            Verdict::Base(before) => {
                entry.doc = Some(doc);
                entry.sha256.clone_from(&before.sha256);
                entry.text_sha256.clone_from(&before.text_sha256);
                (entry.redacted, entry.redacted_extra) = (before.redacted, before.redacted_extra);
                out.counts.redacted_lines += before.redacted;
                out.counts.redacted_lines_extra += before.redacted_extra;
                let old = before.doc.context("이전에 색인된 항목만 다시 쓴다")?;
                out.order.push(Ok(old));
            }
            Verdict::Read(read) => {
                out.counts.count(&read);
                if let Read::Indexed(sha256, text, redacted, extra) = read {
                    entry.doc = Some(doc);
                    entry.sha256 = Some(sha256);
                    entry.text_sha256 = Some(hex(&Sha256::digest(text.as_bytes())));
                    (entry.redacted, entry.redacted_extra) = (redacted, extra);
                    out.order.push(Err(out.texts.len()));
                    out.texts.push((docid(&file.relative), text));
                }
            }
        }
        out.files.push(entry);
    }
    let ids: Vec<(String, &str)> = out
        .files
        .iter()
        .filter(|f| f.doc.is_some())
        .map(|f| (docid(&f.path), f.path.as_str()))
        .collect();
    ensure_unique_docids(ids.iter().map(|(id, path)| (id.as_str(), *path)))?;
    Ok(out)
}

/// 걸은 후보를 [`hapax_core::corpus::read`] 와 같은 규칙·순서로 읽는다(전체 재색인의 입력). 다른 점은 넷이다.
///
/// - 파일을 바이트로 읽어 색인된 문서의 sha256 을 남긴다.
/// - 걷기 때 잰 (크기, mtime)을 후보마다 남긴다. 읽기 전에 잰 값이라, 읽는 사이 파일이 바뀌면 다음 질의가 낡았다고 본다.
/// - 색인 글에서 CLI 비밀 판정([`crate::secret`])에 걸린 줄을 더 뺀다.
/// - 루트 안의 정규 파일만 읽는다([`Root::read`]). 걷기 뒤 링크로 바뀐 것은 읽기 실패로 센다.
pub fn collect(corpus: &Corpus, scan: &Scan) -> Result<Collected> {
    let Plan {
        files,
        counts,
        texts,
        ..
    } = plan(corpus, scan, None, Reuse::Nothing)?;
    Ok(Collected {
        docs: texts,
        files,
        counts,
    })
}

/// 전체 재색인: 모든 후보를 읽어 모든 문서를 분석한다. 색인을 먼저 쓰고 manifest 를 나중에 쓴다(둘 사이에 끊기면
/// 짝이 깨진 것으로 보여 다음 질의가 다시 만든다).
fn rebuild(
    corpus: &Corpus,
    analyzer: &Analyzer,
    analysis: &str,
    threads: usize,
    walked: &Walked,
    start: Instant,
) -> Result<(BuildReport, Loaded)> {
    let read_start = Instant::now();
    let Plan {
        files,
        counts,
        texts: docs,
        read,
        ..
    } = plan(corpus, &walked.scan, None, Reuse::Nothing)?;
    let read_ms = read_start.elapsed().as_secs_f64() * 1e3;

    let mut builder =
        Builder::new(analyzer, threads)?.with_corpus_fingerprint(corpus_fingerprint(&files)?);
    builder.add(&docs)?;
    let analyzed = docs.len();
    // 글은 누적이 끝나면 쓸 데가 없다. 쓰기(정렬·사전)가 메모리를 가장 많이 쓰는 때라 먼저 버린다.
    drop(docs);
    let stats = builder.write(&corpus.index_path(analyzer.arm()))?;
    finish(
        corpus,
        analyzer.arm(),
        analysis,
        Finished {
            kind: RefreshKind::Full,
            stats,
            files,
            counts,
            analyzed,
            read_files: read,
            walk_ms: walked.walk_ms,
            read_ms,
            open_ms: 0.0,
            start,
        },
    )
}

/// 병합: 내용이 바뀐 문서만 분석해 이전 색인과 합친다. `base` 는 쓸 수 있는 이전 manifest 다(부르는 쪽이
/// [`Check::usable`] 을 확인했다). 어떤 후보를 읽는지는 `reuse` 가 정한다([`Reuse::Stat`]·[`Reuse::Content`]).
/// 최종 문서 열은 전체 재색인과 같은 판정([`judge`])·순서로 정한다.
#[allow(clippy::too_many_arguments)]
fn merge(
    corpus: &Corpus,
    analyzer: &Analyzer,
    analysis: &str,
    threads: usize,
    walked: &Walked,
    base: &Loaded,
    reuse: Reuse,
    start: Instant,
) -> Result<(BuildReport, Loaded)> {
    let arm = analyzer.arm();
    let read_start = Instant::now();
    let old = &base.manifest;
    let Plan {
        files,
        counts,
        order,
        texts,
        read,
    } = plan(corpus, &walked.scan, Some(old), reuse)?;
    let fingerprint = corpus_fingerprint(&files)?;
    let read_ms = read_start.elapsed().as_secs_f64() * 1e3;

    let open_start = Instant::now();
    let previous = Index::open(&corpus.index_path(arm))?;
    ensure!(
        hex(&previous.header().checksum) == old.index_checksum && previous.num_docs() == old.docs,
        "이전 색인이 manifest 와 짝이 아니다"
    );
    let open_ms = open_start.elapsed().as_secs_f64() * 1e3;

    let docs: Vec<Doc<&str, &str>> = order
        .iter()
        .map(|item| match *item {
            Ok(old) => Doc::Base(old),
            Err(i) => Doc::New(texts[i].0.as_str(), texts[i].1.as_str()),
        })
        .collect();
    let mut builder = Builder::new(analyzer, threads)?.with_base(&previous, fingerprint)?;
    builder.add_docs(&docs)?;
    let analyzed = texts.len();
    drop(docs);
    drop(texts);
    let stats = builder.write(&corpus.index_path(arm))?;
    drop(previous);
    finish(
        corpus,
        arm,
        analysis,
        Finished {
            kind: RefreshKind::Merge,
            stats,
            files,
            counts,
            analyzed,
            read_files: read,
            walk_ms: walked.walk_ms,
            read_ms,
            open_ms,
            start,
        },
    )
}

/// 색인을 쓴 뒤 manifest 를 쓰고 결과를 낸다.
struct Finished {
    kind: RefreshKind,
    stats: BuildStats,
    files: Vec<FileEntry>,
    counts: Counts,
    analyzed: usize,
    read_files: usize,
    walk_ms: f64,
    read_ms: f64,
    open_ms: f64,
    start: Instant,
}

fn finish(
    corpus: &Corpus,
    arm: Arm,
    analysis: &str,
    done: Finished,
) -> Result<(BuildReport, Loaded)> {
    let Finished {
        kind,
        stats,
        files,
        counts,
        analyzed,
        read_files,
        walk_ms,
        read_ms,
        open_ms,
        start,
    } = done;
    let manifest_start = Instant::now();
    let manifest = Manifest {
        format: MANIFEST_FORMAT,
        corpus: corpus.name.clone(),
        arm: arm.name().to_owned(),
        root: corpus.root().to_path_buf(),
        config_sha256: corpus.config_sha256.clone(),
        analysis_fingerprint: analysis.to_owned(),
        read_rules: hapax_core::corpus::READ_RULES_REVISION,
        secret_rules: secret::SECRET_RULES_REVISION,
        index_checksum: stats.checksum.clone(),
        created_at: now_rfc3339(),
        docs: stats.docs,
        counts: counts.clone(),
        files,
    };
    let manifest_path = corpus.manifest_path(arm);
    manifest.write(&manifest_path)?;
    let manifest_ms = manifest_start.elapsed().as_secs_f64() * 1e3;
    let loaded = Manifest::load(&manifest_path)?.context("방금 쓴 manifest 가 없다")?;
    let times = &stats.times;
    let report = BuildReport {
        corpus: corpus.name.clone(),
        arm: arm.name(),
        refresh_kind: kind,
        fallback: None,
        docs: stats.docs,
        analyzed,
        files: loaded.manifest.files.len(),
        read_files,
        counts,
        index_bytes: stats.bytes.total,
        manifest_bytes: file_len(&manifest_path),
        threads: stats.threads,
        walk_ms,
        read_ms,
        open_ms,
        analyze_ms: times.build_secs * 1e3,
        merge_ms: times.merge_secs * 1e3,
        write_ms: (times.write_secs - times.merge_secs) * 1e3 + manifest_ms,
        total_ms: walk_ms + start.elapsed().as_secs_f64() * 1e3,
        snapshot: loaded.snapshot().to_owned(),
    };
    Ok((report, loaded))
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// arm 하나의 상태.
#[derive(Debug, Clone, Serialize)]
pub struct ArmStatus {
    pub arm: &'static str,
    pub index: bool,
    pub fresh: bool,
    pub docs: Option<u32>,
    pub files: Option<usize>,
    pub index_bytes: Option<u64>,
    /// 색인 헤더의 형식 판(1·2·3). 판 1 캐시는 다음 병합 쓰기(파일이 바뀐 `auto` 질의, `hapax index`) 때 판 3 이 된다.
    pub index_format: Option<u32>,
    pub created_at: Option<String>,
    pub snapshot: Option<String>,
    pub stale: Option<StatusStale>,
    /// 색인을 쓸 수 없는 이유.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct StatusStale {
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    pub config: bool,
    pub skipped: bool,
    pub analysis: bool,
    pub rules: bool,
    pub pair_broken: bool,
}

/// 상태를 본다(다시 만들지 않는다). 색인 본문은 열지 않는다(헤더와 manifest 만).
pub fn status(corpus: &Corpus, arm: Arm, analysis: &str, current: &Scan) -> Result<ArmStatus> {
    let lock = open_lock(corpus)?;
    lock.lock_shared().context("공유 잠금을 잡지 못했다")?;
    let (check, loaded) = inspect(corpus, arm, analysis, current);
    let index_bytes = fs::metadata(corpus.index_path(arm)).ok().map(|m| m.len());
    let index_format = index::read_header(&corpus.index_path(arm))
        .ok()
        .map(|header| header.version);
    lock.unlock()?;
    let manifest = loaded.as_ref().map(|l| &l.manifest);
    Ok(ArmStatus {
        arm: arm.name(),
        index: index_bytes.is_some() && manifest.is_some(),
        fresh: check.fresh(),
        docs: manifest.map(|m| m.docs),
        files: manifest.map(|m| m.files.len()),
        index_bytes,
        index_format,
        created_at: manifest.map(|m| m.created_at.clone()),
        snapshot: loaded.as_ref().map(|l| l.snapshot().to_owned()),
        stale: (check.missing.is_none() && !check.fresh()).then_some(StatusStale {
            added: check.files.added,
            changed: check.files.changed,
            removed: check.files.removed,
            config: check.config_changed,
            skipped: check.skipped_changed,
            analysis: check.analysis_changed,
            rules: check.rules_changed,
            pair_broken: check.pair_broken,
        }),
        problem: check.missing,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hapax_core::corpus::read;

    /// CLI 가 색인하는 (docid, 글) 열이 `hapax_core::corpus::read` 와 같다(합성 폴더).
    #[cfg(unix)]
    #[test]
    fn collect_matches_corpus_read() {
        let root = std::env::temp_dir().join(format!("hapax-cli-collect-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (path, bytes) in [
            ("a/bom.md", "\u{feff}첫 줄\r\n둘째 줄\r\n".as_bytes()),
            (
                "a/secret.md",
                "앞 줄\npassword: Xy7pQ2rT9vW4zK8mN3bL\n뒷 줄".as_bytes(),
            ),
            ("a/latin1.md", &[0xC0, 0xFF, b'\n']),
            ("Archive/old.md", "보관".as_bytes()),
            ("b/mention.md", "ACME 언급".as_bytes()),
            ("a-b.md", "순서".as_bytes()),
            ("z.md", b""),
        ] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        std::os::unix::fs::symlink(root.join("a/bom.md"), root.join("link.md")).unwrap();
        let config = hapax_core::corpus::CorpusConfig {
            name: "t".into(),
            root: root.clone(),
            exclude_dirs: vec!["Archive/".into()],
            exclude_if_contains: vec!["acme".into()],
        };
        let corpus = Corpus {
            name: "t".into(),
            config_path: root.join("t.json"),
            config,
            config_sha256: String::new(),
            dir: root.join("cache"),
        };
        let collected = collect(&corpus, &scan(&root).unwrap()).unwrap();
        let notes = read(&corpus.config).unwrap();
        let expected: Vec<(String, String)> = notes
            .passages
            .iter()
            .map(|p| (p.docid.clone(), p.text.clone()))
            .collect();
        assert_eq!(collected.docs, expected);
        assert_eq!(
            collected.counts,
            Counts {
                excluded_by_dir: notes.excluded_by_dir,
                excluded_by_content: notes.excluded_by_content,
                redacted_lines: notes.redacted_lines,
                redacted_lines_extra: 0,
                skipped_non_utf8: notes.skipped_non_utf8,
                skipped_unreadable: notes.skipped_unreadable,
                skipped_links: notes.skipped.links,
                skipped_unreadable_dirs: notes.skipped.unreadable_dirs,
                skipped_non_utf8_names: notes.skipped.non_utf8_names,
            }
        );
        // 모든 후보(제외 포함)가 남고, 색인된 것만 문서 번호와 sha256 이 있다.
        assert_eq!(collected.files.len(), 7);
        let indexed: Vec<&FileEntry> = collected.files.iter().filter(|f| f.doc.is_some()).collect();
        assert_eq!(indexed.len(), expected.len());
        assert!(indexed.iter().all(|f| f.sha256.is_some()));
        fs::remove_dir_all(&root).unwrap();
    }
}
