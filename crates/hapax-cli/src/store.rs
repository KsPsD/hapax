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

use std::fs::{self, File};
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use hapax_core::analysis::{Analyzer, Arm, hex};
use hapax_core::corpus::{Filter, docid, ensure_unique_docids};
use hapax_core::index::{self, Builder, Index};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::guard::Root;
use crate::manifest::{
    Counts, FileDiff, FileEntry, Loaded, MANIFEST_FORMAT, Manifest, Scan, changed, diff,
    now_rfc3339, private_dir, private_file, scan,
};
use crate::paths::Corpus;
use crate::secret;
use crate::timing::Timings;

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

/// 재색인 결과.
#[derive(Debug, Clone, Serialize)]
pub struct BuildReport {
    pub corpus: String,
    pub arm: &'static str,
    pub docs: u32,
    /// 걸어 본 `.md` 후보 수(제외된 것 포함).
    pub files: usize,
    pub counts: Counts,
    pub index_bytes: u64,
    pub manifest_bytes: u64,
    pub threads: usize,
    pub walk_ms: f64,
    pub read_ms: f64,
    /// 분석·누적(`threads` 스레드 분석과 한 스레드 누적이 겹친다)
    pub analyze_ms: f64,
    /// 색인 정렬·사전·쓰기·fsync 와 manifest 쓰기
    pub write_ms: f64,
    pub total_ms: f64,
    pub snapshot: String,
}

/// 검색할 준비가 된 색인.
pub struct Prepared {
    pub index: Index,
    pub manifest: Loaded,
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
            check.missing = Some("색인이 없다".to_owned());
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

/// 신선도를 확인하고, `refresh` 에 따라 재색인하거나 낡은 정도를 붙여 색인을 연다.
pub fn prepare(
    corpus: &Corpus,
    analyzer: &Analyzer,
    analysis: &str,
    refresh: Refresh,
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
            refreshed: None,
            stale: None,
            touched: None,
        });
    }
    match refresh {
        Refresh::Never => {
            if !check.usable() {
                bail!(
                    "말뭉치 {} 의 {} 색인을 쓸 수 없다: {} — `hapax index --corpus {} --arm {}` 로 만들거나 --refresh auto 로 검색한다",
                    corpus.name,
                    arm.name(),
                    check.describe(),
                    corpus.name,
                    arm.name()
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
            let current = scan(corpus.root())?;
            let (mut check, loaded) = inspect(corpus, arm, analysis, &current);
            if check.fresh()
                && let Some(index) = try_open(corpus, arm, &mut check)
            {
                timings.mark("refresh");
                lock.unlock()?;
                return Ok(Prepared {
                    index,
                    manifest: loaded.expect("최신이면 manifest 가 있다"),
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
                    refreshed: None,
                    stale: None,
                    touched: Some(updates.len()),
                });
            }
            let (report, manifest) = rebuild(corpus, analyzer, analysis, threads, Some(current))?;
            timings.mark("refresh");
            let index = Index::open(&corpus.index_path(arm))?;
            timings.mark("open");
            lock.unlock()?;
            Ok(Prepared {
                index,
                manifest,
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

/// 명시적 재색인: 배타 잠금을 잡고 무조건 다시 만든다.
pub fn index(
    corpus: &Corpus,
    analyzer: &Analyzer,
    analysis: &str,
    threads: usize,
) -> Result<BuildReport> {
    let lock = open_lock(corpus)?;
    lock.lock().context("배타 잠금을 잡지 못했다")?;
    let result = rebuild(corpus, analyzer, analysis, threads, None);
    lock.unlock()?;
    Ok(result?.0)
}

/// 색인할 글과 manifest 의 후보 목록.
pub struct Collected {
    /// (docid, 색인되는 글), 문서 번호 순서.
    pub docs: Vec<(String, String)>,
    pub files: Vec<FileEntry>,
    pub counts: Counts,
}

/// 걸은 후보를 [`hapax_core::corpus::read`] 와 같은 규칙·순서로 읽는다. 다른 점은 셋이다.
///
/// - 파일을 바이트로 읽어 색인된 문서의 sha256 을 남긴다.
/// - 걷기 때 잰 (크기, mtime)을 후보마다 남긴다. 읽기 전에 잰 값이라, 읽는 사이 파일이 바뀌면 다음 질의가 낡았다고 본다.
/// - 색인 글에서 CLI 비밀 판정([`crate::secret`])에 걸린 줄을 더 뺀다.
/// - 루트 안의 정규 파일만 읽는다([`Root::read`]). 걷기 뒤 링크로 바뀐 것은 읽기 실패로 센다.
pub fn collect(corpus: &Corpus, scan: &Scan) -> Result<Collected> {
    let filter = Filter::new(&corpus.config);
    let mut root = Root::new(corpus.root())
        .with_context(|| format!("말뭉치 루트 {} 를 열지 못했다", corpus.root().display()))?;
    let mut out = Collected {
        docs: Vec::new(),
        files: Vec::with_capacity(scan.files.len()),
        counts: Counts {
            skipped_links: scan.skipped.links,
            skipped_unreadable_dirs: scan.skipped.unreadable_dirs,
            skipped_non_utf8_names: scan.skipped.non_utf8_names,
            ..Counts::default()
        },
    };
    for file in &scan.files {
        let mut entry = FileEntry {
            path: file.relative.clone(),
            size: file.size,
            mtime_ns: file.mtime_ns,
            doc: None,
            sha256: None,
        };
        if filter.excluded_by_dir(&file.relative) {
            out.counts.excluded_by_dir += 1;
        } else {
            // 걷기 뒤 링크로 바뀐 파일·폴더는 읽지 않는다(읽기 실패로 센다).
            match root.read(&file.relative).map(String::from_utf8) {
                Err(_) => out.counts.skipped_unreadable += 1,
                Ok(Err(_)) => out.counts.skipped_non_utf8 += 1,
                Ok(Ok(body)) => match secret::index_text(&filter, &file.path, &body) {
                    Some((text, redacted, extra)) => {
                        out.counts.redacted_lines += redacted;
                        out.counts.redacted_lines_extra += extra;
                        entry.doc =
                            Some(u32::try_from(out.docs.len()).context("문서가 너무 많다")?);
                        entry.sha256 = Some(hex(&Sha256::digest(body.as_bytes())));
                        out.docs.push((docid(&file.relative), text));
                    }
                    None => out.counts.excluded_by_content += 1,
                },
            }
        }
        out.files.push(entry);
    }
    ensure_unique_docids(
        out.files
            .iter()
            .filter(|f| f.doc.is_some())
            .zip(&out.docs)
            .map(|(f, (id, _))| (id.as_str(), f.path.as_str())),
    )?;
    Ok(out)
}

/// 다시 만든다. 부르는 쪽이 배타 잠금을 쥐고 있어야 한다. 먼저 남은 임시 파일을 지운다. 색인을 먼저 쓰고
/// manifest 를 나중에 쓴다(둘 사이에 끊기면 짝이 깨진 것으로 보여 다음 질의가 다시 만든다).
fn rebuild(
    corpus: &Corpus,
    analyzer: &Analyzer,
    analysis: &str,
    threads: usize,
    scanned: Option<Scan>,
) -> Result<(BuildReport, Loaded)> {
    let arm = analyzer.arm();
    let start = Instant::now();
    remove_leftover_tmp(corpus);
    let current = match scanned {
        Some(current) => current,
        None => scan(corpus.root())?,
    };
    let walk_ms = start.elapsed().as_secs_f64() * 1e3;
    let read_start = Instant::now();
    let Collected {
        docs,
        files,
        counts,
    } = collect(corpus, &current)?;
    let read_ms = read_start.elapsed().as_secs_f64() * 1e3;

    let index_path = corpus.index_path(arm);
    let mut builder = Builder::new(analyzer, threads)?;
    builder.add(&docs)?;
    // 글은 누적이 끝나면 쓸 데가 없다. 쓰기(정렬·사전)가 메모리를 가장 많이 쓰는 때라 먼저 버린다.
    drop(docs);
    let stats = builder.write(&index_path)?;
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
    let report = BuildReport {
        corpus: corpus.name.clone(),
        arm: arm.name(),
        docs: stats.docs,
        files: loaded.manifest.files.len(),
        counts,
        index_bytes: stats.bytes.total,
        manifest_bytes: file_len(&manifest_path),
        threads: stats.threads,
        walk_ms,
        read_ms,
        analyze_ms: stats.times.build_secs * 1e3,
        write_ms: stats.times.write_secs * 1e3 + manifest_ms,
        total_ms: start.elapsed().as_secs_f64() * 1e3,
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
    lock.unlock()?;
    let manifest = loaded.as_ref().map(|l| &l.manifest);
    Ok(ArmStatus {
        arm: arm.name(),
        index: index_bytes.is_some() && manifest.is_some(),
        fresh: check.fresh(),
        docs: manifest.map(|m| m.docs),
        files: manifest.map(|m| m.files.len()),
        index_bytes,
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
