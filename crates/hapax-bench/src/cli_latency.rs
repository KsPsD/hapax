//! `hapax` CLI 를 새 프로세스로 띄워 재색인 시간·1회 왕복 지연·auto 재색인 왕복을 잰다.
//!
//! - 재색인: `hapax index --full --json` 을 `index_runs` 번 돌려 단계(걷기·읽기·분석·쓰기)마다 중앙값·범위를 낸다.
//!   `--full` 이라 병합하지 않고 모든 문서를 분석한다.
//! - 1회 왕복("cold" = 새 프로세스, 페이지 캐시는 데운 상태): 질의마다 `hapax search --json --timings
//!   --refresh never` 를 띄워 spawn 부터 종료까지의 벽시계와 프로세스 안 단계 시간을 잰다. `never` 는 신선도
//!   확인(걷기·stat 대조)을 `auto` 와 똑같이 하되 낡았어도 재색인하지 않는다. 측정 중 말뭉치가 바뀌면 그 표본은
//!   `stale` 로 세어 따로 보인다.
//! - auto 왕복 두 가지. 원본 노트는 건드리지 않고 manifest 의 색인된 후보 하나를 고쳐 상태를 만든다. 고칠 때는
//!   CLI 와 같은 `.lock` 배타 잠금을 잡고 같은 원자적 쓰기를 한다.
//!   - edit: mtime 을 1 ns 옮기고 sha256 도 바꿔 "파일 하나의 내용이 바뀐" 상태를 만든다. auto 는 그 파일만 읽어
//!     다시 분석하고 이전 색인과 병합한다(파일 내용은 그대로라 색인 바이트도 그대로다). 실제 편집(추가·수정·삭제)으로
//!     재는 것은 [`crate::cli_incremental`] 이다.
//!   - touch: mtime 만 1 ns 옮겨 "내용이 그대로인 stat 변경"을 만든다. auto 는 그 파일만 읽어 sha256 을 확인하고
//!     manifest 의 (크기, mtime)만 고친다.
//!
//! 출력은 집계 수치만이다. 질의 글·경로·snippet 은 화면에 내지 않는다. 표본 원자료(qid·시간)는 `raw` 에만 쓴다.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use hapax_cli::manifest::{Manifest, private_file};
use hapax_eval::stats::quantile_sorted;
use serde::Serialize;
use serde_json::Value;

pub struct Options<'a> {
    pub bin: &'a Path,
    pub corpus: &'a str,
    pub arm: &'a str,
    /// (qid, 질의)
    pub topics: Vec<(String, String)>,
    pub warmup: usize,
    pub passes: usize,
    pub index_runs: usize,
    /// edit·touch 를 각각 몇 번 하나
    pub refresh_trials: usize,
    pub threads: usize,
    /// `<캐시>/corpora/<이름>/manifest-<arm>.json`
    pub manifest: PathBuf,
    /// 표본 원자료(JSONL, 비공개 위치)
    pub raw: Option<&'a Path>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Spread {
    pub median: f64,
    pub min: f64,
    pub max: f64,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Percentiles {
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub corpus: String,
    pub arm: String,
    pub files: usize,
    pub docs: u64,
    /// 걸어 본 `.md` 후보 바이트 합 / 색인된 문서 바이트 합
    pub corpus_bytes: u64,
    pub indexed_bytes: u64,
    pub index_bytes: u64,
    pub manifest_bytes: u64,
    /// 단계별 재색인 시간(ms)과 `hapax index` 프로세스 벽시계
    pub index: BTreeMap<String, Spread>,
    pub latency: Latency,
    pub refresh: Vec<RefreshSample>,
}

#[derive(Debug, Serialize)]
pub struct Latency {
    pub samples: usize,
    /// spawn → 종료 벽시계(ms)
    pub wall: Percentiles,
    /// 프로세스 안 단계(ms)
    pub stages: BTreeMap<String, Percentiles>,
    /// 측정 중 말뭉치가 바뀌어 `stale` 이 붙은 표본 수
    pub stale_samples: usize,
    pub truncated_samples: usize,
    pub mean_hits: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RefreshSample {
    /// "edit"(내용 변경 → 재색인) 또는 "touch"(stat 만 → manifest 만 고침)
    pub kind: &'static str,
    pub wall_ms: f64,
    pub refreshed: bool,
    pub stages: BTreeMap<String, f64>,
}

#[derive(Debug, Serialize)]
struct RawSample<'a> {
    kind: &'a str,
    corpus: &'a str,
    arm: &'a str,
    pass: usize,
    qid: &'a str,
    wall_ms: f64,
    took_ms: f64,
    hits: usize,
    stale: bool,
    truncated: bool,
    refreshed: bool,
    stages: &'a BTreeMap<String, f64>,
}

pub(crate) fn percentiles(values: &[f64]) -> Percentiles {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    Percentiles {
        p50: quantile_sorted(&sorted, 0.5),
        p95: quantile_sorted(&sorted, 0.95),
        max: sorted.last().copied().unwrap_or(f64::NAN),
    }
}

fn spread(values: &[f64]) -> Spread {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    Spread {
        median: quantile_sorted(&sorted, 0.5),
        min: sorted.first().copied().unwrap_or(f64::NAN),
        max: sorted.last().copied().unwrap_or(f64::NAN),
    }
}

/// 띄우고 기다린다. 실패하면 종료 코드만 보인다(stderr 에는 질의 글이나 경로가 있을 수 있다).
fn spawn(bin: &Path, args: &[&str], what: &str) -> Result<(Output, f64)> {
    let start = Instant::now();
    let out = Command::new(bin)
        .args(args)
        .output()
        .with_context(|| format!("{} 를 띄우지 못했다", bin.display()))?;
    let wall = start.elapsed().as_secs_f64() * 1e3;
    if !out.status.success() {
        bail!("{what} 가 실패했다(종료 코드 {:?})", out.status.code());
    }
    Ok((out, wall))
}

/// stderr 의 `hapax-timings {...}` 줄에서 단계 시간을 읽는다.
fn stages(stderr: &[u8]) -> Result<BTreeMap<String, f64>> {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix("hapax-timings "))
        .context("--timings 줄이 없다")?;
    let value: Value = serde_json::from_str(line)?;
    let mut out = BTreeMap::new();
    for stage in value["stages"].as_array().context("stages 가 없다")? {
        let name = stage["name"].as_str().context("단계 이름")?.to_owned();
        let ms = stage["ms"].as_f64().context("단계 시간")?;
        *out.entry(name).or_insert(0.0) += ms;
    }
    out.insert(
        "total".to_owned(),
        value["total_ms"].as_f64().context("total_ms")?,
    );
    Ok(out)
}

/// manifest 의 색인된 후보 하나(`pick` 번째)를 낡게 만든다. CLI 와 같은 `.lock` 배타 잠금 아래서 같은 원자적
/// 쓰기(임시 파일 → fsync → rename)로 다시 쓴다. `edit` 이면 sha256 도 바꿔 내용이 바뀐 것으로 보이게 한다.
fn nudge(manifest_path: &Path, pick: usize, edit: bool) -> Result<()> {
    let dir = manifest_path
        .parent()
        .context("manifest 경로에 폴더가 없다")?;
    let lock = private_file(&dir.join(".lock"), false)?;
    lock.lock().context("배타 잠금을 잡지 못했다")?;
    let mut manifest = Manifest::load(manifest_path)?
        .context("manifest 가 없다")?
        .manifest;
    let indexed: Vec<usize> = (0..manifest.files.len())
        .filter(|&i| manifest.files[i].doc.is_some())
        .collect();
    ensure!(!indexed.is_empty(), "manifest 에 색인된 후보가 없다");
    let entry = &mut manifest.files[indexed[pick % indexed.len()]];
    entry.mtime_ns += 1;
    if edit {
        entry.sha256 = Some("0".repeat(64));
    }
    manifest.write(manifest_path)?;
    lock.unlock()?;
    Ok(())
}

fn search_args<'a>(options: &'a Options<'a>, query: &'a str, refresh: &'a str) -> Vec<&'a str> {
    vec![
        "search",
        query,
        "--corpus",
        options.corpus,
        "--arm",
        options.arm,
        "--json",
        "--timings",
        "--refresh",
        refresh,
    ]
}

pub fn run(options: &Options<'_>) -> Result<Summary> {
    ensure!(!options.topics.is_empty(), "질의가 없다");
    let threads = options.threads.to_string();
    let mut raw_out = match options.raw {
        Some(path) => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            Some(std::io::BufWriter::new(fs::File::create(path)?))
        }
        None => None,
    };

    // 1. 재색인
    let mut index_stages: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut last_report = Value::Null;
    for _ in 0..options.index_runs.max(1) {
        let (out, wall) = spawn(
            options.bin,
            &[
                "index",
                "--corpus",
                options.corpus,
                "--arm",
                options.arm,
                "--threads",
                &threads,
                "--json",
                "--full",
            ],
            "hapax index --full",
        )?;
        let report: Value = serde_json::from_slice(&out.stdout)?;
        for key in ["walk_ms", "read_ms", "analyze_ms", "write_ms", "total_ms"] {
            index_stages
                .entry(key.to_owned())
                .or_default()
                .push(report[key].as_f64().context(key)?);
        }
        index_stages
            .entry("process_wall_ms".to_owned())
            .or_default()
            .push(wall);
        last_report = report;
    }
    let manifest: Value = serde_json::from_slice(&fs::read(&options.manifest)?)?;
    let files = manifest["files"].as_array().context("manifest files")?;
    let corpus_bytes = files.iter().filter_map(|f| f["size"].as_u64()).sum();
    let indexed_bytes = files
        .iter()
        .filter(|f| !f["doc"].is_null())
        .filter_map(|f| f["size"].as_u64())
        .sum();

    // 2. 1회 왕복(변경 없음)
    for _ in 0..options.warmup {
        for (_, query) in &options.topics {
            spawn(
                options.bin,
                &search_args(options, query, "never"),
                "예열 검색",
            )?;
        }
    }
    let mut walls = Vec::new();
    let mut by_stage: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let (mut stale_samples, mut truncated_samples, mut hits_total) = (0usize, 0usize, 0usize);
    for pass in 0..options.passes {
        for (qid, query) in &options.topics {
            let (out, wall) = spawn(
                options.bin,
                &search_args(options, query, "never"),
                &format!("검색 {qid}"),
            )?;
            let response: Value = serde_json::from_slice(&out.stdout)?;
            let timing = stages(&out.stderr)?;
            let hits = response["hits"].as_array().map_or(0, Vec::len);
            let stale = !response["index_stale"].is_null();
            let truncated = response["truncated"] == true;
            stale_samples += usize::from(stale);
            truncated_samples += usize::from(truncated);
            hits_total += hits;
            walls.push(wall);
            for (name, ms) in &timing {
                by_stage.entry(name.clone()).or_default().push(*ms);
            }
            if let Some(raw) = raw_out.as_mut() {
                serde_json::to_writer(
                    &mut *raw,
                    &RawSample {
                        kind: "search",
                        corpus: options.corpus,
                        arm: options.arm,
                        pass,
                        qid,
                        wall_ms: wall,
                        took_ms: response["took_ms"].as_f64().unwrap_or(f64::NAN),
                        hits,
                        stale,
                        truncated,
                        refreshed: response["refreshed"] == true,
                        stages: &timing,
                    },
                )?;
                raw.write_all(b"\n")?;
            }
        }
    }

    // 3. 파일 하나가 바뀐 뒤(edit) · stat 만 바뀐 뒤(touch) auto 왕복
    let mut refresh = Vec::new();
    for (trial, kind) in (0..options.refresh_trials).flat_map(|t| [(t, "edit"), (t, "touch")]) {
        nudge(&options.manifest, trial, kind == "edit")?;
        let (qid, query) = &options.topics[trial % options.topics.len()];
        let (out, wall) = spawn(
            options.bin,
            &search_args(options, query, "auto"),
            &format!("auto 검색 {qid}"),
        )?;
        let response: Value = serde_json::from_slice(&out.stdout)?;
        let timing = stages(&out.stderr)?;
        let refreshed = response["refreshed"] == true;
        if let Some(raw) = raw_out.as_mut() {
            serde_json::to_writer(
                &mut *raw,
                &RawSample {
                    kind,
                    corpus: options.corpus,
                    arm: options.arm,
                    pass: trial,
                    qid,
                    wall_ms: wall,
                    took_ms: response["took_ms"].as_f64().unwrap_or(f64::NAN),
                    hits: response["hits"].as_array().map_or(0, Vec::len),
                    stale: !response["index_stale"].is_null(),
                    truncated: response["truncated"] == true,
                    refreshed,
                    stages: &timing,
                },
            )?;
            raw.write_all(b"\n")?;
        }
        refresh.push(RefreshSample {
            kind,
            wall_ms: wall,
            refreshed,
            stages: timing,
        });
    }
    if let Some(raw) = raw_out {
        raw.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    }

    let samples = walls.len();
    Ok(Summary {
        corpus: options.corpus.to_owned(),
        arm: options.arm.to_owned(),
        files: files.len(),
        docs: last_report["docs"].as_u64().unwrap_or(0),
        corpus_bytes,
        indexed_bytes,
        index_bytes: last_report["index_bytes"].as_u64().unwrap_or(0),
        manifest_bytes: last_report["manifest_bytes"].as_u64().unwrap_or(0),
        index: index_stages
            .iter()
            .map(|(k, v)| (k.clone(), spread(v)))
            .collect(),
        latency: Latency {
            samples,
            wall: percentiles(&walls),
            stages: by_stage
                .iter()
                .map(|(k, v)| (k.clone(), percentiles(v)))
                .collect(),
            stale_samples,
            truncated_samples,
            mean_hits: hits_total as f64 / samples.max(1) as f64,
        },
        refresh,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_are_read_from_the_timings_line() {
        let stderr = b"hapax: something\nhapax-timings {\"total_ms\":12.5,\"stages\":[{\"name\":\"walk\",\"ms\":3.0},{\"name\":\"open\",\"ms\":4.5}]}\n";
        let got = stages(stderr).unwrap();
        assert_eq!(got["walk"], 3.0);
        assert_eq!(got["open"], 4.5);
        assert_eq!(got["total"], 12.5);
        assert!(stages(b"no timings").is_err());
    }

    #[test]
    fn percentiles_use_linear_interpolation() {
        let values: Vec<f64> = (1..=20).map(f64::from).collect();
        let p = percentiles(&values);
        assert_eq!(p.p50, 10.5);
        assert!((p.p95 - 19.05).abs() < 1e-12);
        assert_eq!(p.max, 20.0);
        let s = spread(&[3.0, 1.0, 2.0]);
        assert_eq!((s.median, s.min, s.max), (2.0, 1.0, 3.0));
    }

    /// edit 은 mtime 과 sha256 을, touch 는 mtime 만 바꾼다. 색인된 후보만 고르고, 다시 쓴 manifest 는 CLI 가
    /// 그대로 읽는다(같은 형식·같은 키 순서).
    #[test]
    fn nudge_rewrites_one_indexed_entry() {
        use hapax_cli::manifest::{Counts, FileEntry, MANIFEST_FORMAT};
        let dir = std::env::temp_dir().join(format!("hapax-bench-nudge-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("manifest-ws.json");
        let entry = |p: &str, doc: Option<u32>| FileEntry {
            doc,
            sha256: doc.map(|_| "a".repeat(64)),
            text_sha256: doc.map(|_| "b".repeat(64)),
            ..FileEntry::candidate(p, 1, 100)
        };
        let manifest = Manifest {
            format: MANIFEST_FORMAT,
            corpus: "t".into(),
            arm: "ws".into(),
            root: "/r".into(),
            config_sha256: String::new(),
            analysis_fingerprint: String::new(),
            read_rules: 1,
            secret_rules: 1,
            index_checksum: String::new(),
            created_at: String::new(),
            docs: 1,
            counts: Counts::default(),
            files: vec![entry("excluded.md", None), entry("a.md", Some(0))],
        };
        manifest.write(&path).unwrap();
        nudge(&path, 0, false).unwrap();
        let touched = Manifest::load(&path).unwrap().unwrap().manifest;
        assert_eq!(touched.files[0], manifest.files[0]);
        assert_eq!(touched.files[1].mtime_ns, 101);
        assert_eq!(touched.files[1].sha256, manifest.files[1].sha256);
        nudge(&path, 0, true).unwrap();
        let edited = Manifest::load(&path).unwrap().unwrap().manifest;
        assert_eq!(edited.files[1].mtime_ns, 102);
        assert_eq!(
            edited.files[1].sha256.as_deref(),
            Some("0".repeat(64).as_str())
        );
        assert!(dir.join(".lock").exists());
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.contains(".tmp-"))
            .collect();
        assert!(names.is_empty(), "{names:?}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
