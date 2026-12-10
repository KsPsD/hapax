//! `hapax` CLI 의 증분 재색인을 실제 편집으로 잰다. **말뭉치 사본에서만 돈다.** 그 사본의 파일을 고치고·더하고·
//! 지우므로, 실제 말뭉치를 고치는 길을 셋으로 막는다([`check_copy`]).
//!
//! 1. `--root` 에 표지 파일 [`MARKER`] 가 있고(숨김 파일이라 걷기가 보지 않는다), 그 내용(끝 개행 뺌)이 `--root` 를
//!    canonicalize 한 경로와 같다. 빈 파일·`touch` 로는 통과하지 못한다: `realpath <사본> > <사본>/.hapax-incr-copy`.
//! 2. `--corpus` 설정의 `root` 를 canonicalize 한 것이 `--root` 와 같다(편집하는 곳과 `hapax` 가 색인하는 곳이 같다).
//! 3. 편집할 파일을 고르는 manifest 의 `root` 가 `--root` 와 같고, 경로마다 평범한 상대 경로다(절대 경로·`..` 거부,
//!    CLI 의 [`plain_relative`]).
//!
//! 편집 종류마다 `trials` 번 다음을 한다.
//!
//! 1. 사본을 편집한다(파일 수정은 끝에 낱말 몇 개를 더한다, 추가는 색인된 파일 하나의 내용에 한 줄을 더해 새 경로로
//!    쓴다, 삭제는 색인된 파일 하나를 지운다).
//! 2. arm 마다 `hapax search <질의> --json --timings`(auto)를 새 프로세스로 띄워 벽시계·최대 RSS·단계 시간·
//!    재색인 보고서(걷기·읽기·열기·분석·병합·쓰기)를 잰다. 질의는 `queries` 의 `trial` 번째(질의 수로 나눈 나머지)다.
//!    질의가 하나면 모든 회차가 같은 질의다. 왕복에는 그 질의의 snippet(hit 파일 줄 재분석)이 들어가므로 질의 하나로
//!    잰 값은 그 질의의 값이다.
//! 3. 그 색인 파일의 sha256 과 manifest(만든 시각 뺌)를 남기고 `hapax index --full` 로 다시 만든 것과 견준다(그
//!    전체 재색인의 벽시계도 남긴다 — 같은 상태에서 병합과 전체를 견주는 값이다).
//!    병합 결과가 전체 재색인과 바이트로 같아야 한다(I1). 다음 편집은 이 전체 재색인 위에서 시작한다(바이트가 같으므로
//!    병합 결과 위에서 시작하는 것과 같다).
//!
//! 끝으로 파일 하나를 고친 뒤 `hapax index`(내용 기준 병합)와 `hapax index --full` 의 최대 RSS·벽시계를 `rss_runs`
//! 번 잰다.
//!
//! 출력은 집계 수치만이다. 경로·글·질의는 내지 않는다. 표본 원자료(qid·시간)는 `raw` 에만 쓴다.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use hapax_cli::guard::plain_relative;
use hapax_cli::paths::Corpus;

use crate::cli_latency::{Percentiles, percentiles};

/// 사본 루트에 있어야 하는 표지 파일.
pub const MARKER: &str = ".hapax-incr-copy";

/// 편집 종류.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    /// 색인된 파일 n 개의 끝에 낱말 몇 개를 더한다.
    Modify(usize),
    /// 새 파일 하나(색인된 파일 하나의 내용 + 한 줄).
    Add,
    /// 색인된 파일 하나를 지운다.
    Delete,
}

impl Edit {
    pub fn parse(text: &str) -> Result<Self> {
        Ok(match text {
            "add" => Self::Add,
            "delete" => Self::Delete,
            _ => match text.strip_prefix("modify-") {
                Some(n) => Self::Modify(n.parse().context("modify-<n>")?),
                None => bail!("편집은 modify-<n>·add·delete 다: {text:?}"),
            },
        })
    }

    pub fn name(self) -> String {
        match self {
            Self::Modify(n) => format!("modify-{n}"),
            Self::Add => "add".to_owned(),
            Self::Delete => "delete".to_owned(),
        }
    }
}

pub struct Options<'a> {
    pub bin: &'a Path,
    pub corpus: &'a str,
    /// 사본 루트(표지 파일이 있어야 한다)
    pub root: &'a Path,
    /// `<캐시>/corpora/<이름>`
    pub cache: PathBuf,
    pub arms: Vec<&'a str>,
    pub edits: Vec<Edit>,
    pub trials: usize,
    pub rss_runs: usize,
    /// (qid, 질의). 회차 t 는 `queries[t % len]` 을 쓴다
    pub queries: Vec<(String, String)>,
    /// 표본 원자료 JSONL(비공개 위치)
    pub raw: Option<&'a Path>,
    pub seed: u64,
}

/// 새 프로세스 하나의 결과.
struct Run {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    wall_ms: f64,
    max_rss_mb: f64,
}

/// 띄우고 기다린다(`wait4` 로 그 프로세스의 최대 RSS 를 얻는다). 실패하면 종료 코드만 보인다(stderr 에는 경로가 있을
/// 수 있다).
fn spawn(bin: &Path, args: &[&str], what: &str) -> Result<Run> {
    let start = Instant::now();
    let mut child = Command::new(bin)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("{} 를 띄우지 못했다", bin.display()))?;
    let mut out = child.stdout.take().context("stdout")?;
    let mut err = child.stderr.take().context("stderr")?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        out.read_to_end(&mut buf).map(|_| buf)
    });
    let mut stderr = Vec::new();
    err.read_to_end(&mut stderr)?;
    let mut status: libc::c_int = 0;
    // SAFETY: rusage 는 모든 칸이 정수인 C 구조체라 0 으로 채워도 된다.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: 방금 띄운 자식의 pid 를 한 번만 거둔다. 그 뒤 `child.wait()` 를 부르지 않는다.
    let rc = unsafe { libc::wait4(child.id() as libc::pid_t, &mut status, 0, &mut usage) };
    let wall_ms = start.elapsed().as_secs_f64() * 1e3;
    ensure!(rc >= 0, "wait4: {}", std::io::Error::last_os_error());
    let stdout = reader
        .join()
        .map_err(|_| anyhow::anyhow!("stdout 읽기 스레드가 panic 했다"))??;
    if !(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0) {
        bail!("{what} 가 실패했다(wait 상태 {status})");
    }
    Ok(Run {
        stdout,
        stderr,
        wall_ms,
        // 리눅스의 ru_maxrss 는 KiB 다.
        max_rss_mb: usage.ru_maxrss as f64 / 1024.0,
    })
}

/// splitmix64: 고를 파일을 정하는 작은 난수.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// 표지 파일을 확인하고 `root` 를 canonicalize 한 경로를 돌려준다. 표지 파일의 내용(끝 개행 하나 뺌)이 그 경로와
/// 같아야 한다.
fn check_marker(root: &Path) -> Result<PathBuf> {
    let canonical = fs::canonicalize(root)
        .with_context(|| format!("사본 루트 {} 를 찾지 못했다", root.display()))?;
    let marker = canonical.join(MARKER);
    let text = fs::read_to_string(&marker).with_context(|| {
        format!(
            "{} 에 표지 파일 {MARKER} 가 없다 — 이 명령은 사본만 고친다",
            root.display()
        )
    })?;
    let named = text.strip_suffix('\n').unwrap_or(&text);
    ensure!(
        Path::new(named) == canonical,
        "표지 파일 {} 의 내용이 사본 경로 {} 가 아니다 — `realpath <사본> > <사본>/{MARKER}` 로 만든다",
        marker.display(),
        canonical.display()
    );
    Ok(canonical)
}

/// `what` 의 루트(설정·manifest)를 canonicalize 한 것이 사본 루트(`copy`, canonicalize 한 것)와 같은가.
fn same_root(what: &str, other: &Path, copy: &Path) -> Result<()> {
    let other = fs::canonicalize(other)
        .with_context(|| format!("{what} 의 root {} 를 찾지 못했다", other.display()))?;
    ensure!(
        other == copy,
        "{what} 의 root {} 가 사본 {} 와 다르다 — 이 명령은 사본만 고친다",
        other.display(),
        copy.display()
    );
    Ok(())
}

/// 편집을 시작하기 전 확인([모듈 설명](self)의 1·2): 표지 파일을 먼저 보고, 그다음 `--corpus` 설정의 루트
/// (`corpus_root` 가 읽는다)를 본다. 사본 루트를 canonicalize 한 경로를 돌려준다.
fn check_copy(root: &Path, corpus_root: impl FnOnce() -> Result<PathBuf>) -> Result<PathBuf> {
    let copy = check_marker(root)?;
    same_root("말뭉치 설정", &corpus_root()?, &copy)?;
    Ok(copy)
}

/// manifest(JSON)에서 색인된 후보의 상대 경로들. manifest 의 `root` 가 사본(`copy`)과 같고 경로마다 평범한 상대
/// 경로여야 한다(`copy.join(경로)` 가 사본 밖으로 나가지 않게).
fn indexed_paths(manifest: &Value, copy: &Path) -> Result<Vec<String>> {
    let root = manifest["root"].as_str().context("manifest root")?;
    same_root("manifest", Path::new(root), copy)?;
    let mut out = Vec::new();
    for file in manifest["files"].as_array().context("manifest files")? {
        if file["doc"].is_null() {
            continue;
        }
        let path = file["path"].as_str().context("manifest path")?;
        ensure!(
            plain_relative(path),
            "manifest 에 평범한 상대 경로가 아닌 항목이 있다"
        );
        out.push(path.to_owned());
    }
    Ok(out)
}

/// 캐시의 manifest 에서 색인된 후보의 상대 경로들([`indexed_paths`]).
fn indexed(cache: &Path, arm: &str, copy: &Path) -> Result<Vec<String>> {
    let manifest: Value = serde_json::from_slice(&fs::read(manifest_path(cache, arm))?)?;
    indexed_paths(&manifest, copy)
}

fn manifest_path(cache: &Path, arm: &str) -> PathBuf {
    cache.join(format!("manifest-{arm}.json"))
}

/// 두 캐시 폴더가 같은 곳인지 본다(있으면 canonicalize 해서, 없으면 경로 그대로).
fn check_cache(cli: &Path, bench: &Path) -> Result<()> {
    let norm = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    ensure!(
        norm(cli) == norm(bench),
        "bench 의 캐시({})가 hapax 가 쓰는 캐시({})와 다르다 — --cache 를 빼거나 HAPAX_CACHE 와 맞춘다",
        bench.display(),
        cli.display()
    );
    Ok(())
}

fn index_path(cache: &Path, arm: &str) -> PathBuf {
    cache.join(format!("index-{arm}.idx"))
}

/// 서로 다른 `count` 개를 고른다.
fn pick(rng: &mut Rng, from: &[String], count: usize) -> Result<Vec<String>> {
    ensure!(count <= from.len(), "색인된 파일이 {count}개보다 적다");
    let mut chosen = std::collections::BTreeSet::new();
    while chosen.len() < count {
        chosen.insert((rng.next() % from.len() as u64) as usize);
    }
    Ok(chosen.into_iter().map(|i| from[i].clone()).collect())
}

/// 사본에 편집을 하나 한다. `tag` 는 편집마다 다른 낱말을 만든다(새 단어가 사전에 들어간다).
fn apply(root: &Path, files: &[String], edit: Edit, tag: &str, rng: &mut Rng) -> Result<()> {
    match edit {
        Edit::Modify(n) => {
            for (k, path) in pick(rng, files, n)?.iter().enumerate() {
                // 제자리 append 가 아니라 새 파일 → rename 으로 바꾼다. 사본이 하드링크(`cp -al`·
                // `rsync --link-dest`)로 만들어졌어도 원본 inode 는 그대로 남는다.
                let target = root.join(path);
                let mut bytes = fs::read(&target)?;
                write!(bytes, "\n\nhapax 증분 측정 낱말 {tag}x{k} 덧붙임\n")?;
                let mut tmp = target.clone().into_os_string();
                tmp.push(".hapax-incr-tmp");
                let tmp = PathBuf::from(tmp);
                fs::write(&tmp, &bytes)?;
                fs::rename(&tmp, &target)?;
            }
        }
        Edit::Add => {
            let source = &pick(rng, files, 1)?[0];
            let mut bytes = fs::read(root.join(source))?;
            bytes.extend_from_slice(format!("\n\nhapax 증분 측정 새 파일 {tag}\n").as_bytes());
            let dir = root.join("hapax-incr-added");
            fs::create_dir_all(&dir)?;
            fs::write(dir.join(format!("{tag}.md")), bytes)?;
        }
        Edit::Delete => fs::remove_file(root.join(&pick(rng, files, 1)?[0]))?,
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    Ok(hapax_core::analysis::hex(&Sha256::digest(fs::read(path)?)))
}

/// manifest 에서 만든 시각을 뺀 것.
fn manifest_without_time(cache: &Path, arm: &str) -> Result<Value> {
    let mut manifest: Value = serde_json::from_slice(&fs::read(manifest_path(cache, arm))?)?;
    manifest
        .as_object_mut()
        .context("manifest")?
        .remove("created_at");
    Ok(manifest)
}

#[derive(Debug, Clone, Serialize)]
pub struct Sample {
    pub edit: String,
    pub arm: String,
    pub trial: usize,
    /// 이 회차의 질의 qid
    pub qid: String,
    pub wall_ms: f64,
    pub max_rss_mb: f64,
    /// 같은 상태에서 `hapax index --full` 프로세스의 벽시계(병합과 견줄 값)
    pub full_wall_ms: f64,
    pub refresh_kind: Value,
    /// 프로세스 안 단계(ms): `--timings` 의 단계, 재색인 보고서의 단계(`refresh.*`), 같은 상태에서 `hapax index
    /// --full` 보고서의 합계(`full.total`)
    pub stages: BTreeMap<String, f64>,
    pub analyzed: Option<u64>,
    /// 병합 결과의 색인 sha256 == `hapax index --full` 의 sha256
    pub same_index: bool,
    /// manifest(만든 시각 뺌)도 같다
    pub same_manifest: bool,
}

#[derive(Debug, Serialize)]
pub struct Group {
    pub edit: String,
    pub arm: String,
    pub samples: usize,
    pub kinds: BTreeMap<String, usize>,
    pub same_index: usize,
    pub same_manifest: usize,
    pub wall: Percentiles,
    pub full_wall: Percentiles,
    pub max_rss_mb: Percentiles,
    pub analyzed: Percentiles,
    pub stages: BTreeMap<String, Percentiles>,
}

#[derive(Debug, Serialize)]
pub struct Rss {
    pub arm: String,
    /// 파일 하나를 고친 뒤 `hapax index`(내용 기준 병합)의 최대 RSS(MB)
    pub merge_mb: Vec<f64>,
    /// 그 프로세스의 벽시계(ms)
    pub merge_wall_ms: Vec<f64>,
    /// 그 보고서의 단계(ms): `total`·`read`(모든 후보 읽기·sha256)·`merge` 등
    pub merge_stages: Vec<BTreeMap<String, f64>>,
    pub merge_kind: Vec<Value>,
    /// 같은 상태에서 `hapax index --full` 의 최대 RSS(MB)
    pub full_mb: Vec<f64>,
    /// 그 프로세스의 벽시계(ms)
    pub full_wall_ms: Vec<f64>,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub corpus_files: usize,
    /// 돌려 쓴 질의 수
    pub queries: usize,
    pub groups: Vec<Group>,
    pub rss: Vec<Rss>,
}

/// 재색인 보고서(`hapax index --json`, `--timings` 의 `refresh`)의 단계 시간(ms). 키는 `_ms` 를 뗀 이름이다.
fn report_stages(report: &Value) -> BTreeMap<String, f64> {
    [
        "walk_ms",
        "read_ms",
        "open_ms",
        "analyze_ms",
        "merge_ms",
        "write_ms",
        "total_ms",
    ]
    .into_iter()
    .filter_map(|key| {
        Some((
            key.trim_end_matches("_ms").to_owned(),
            report[key].as_f64()?,
        ))
    })
    .collect()
}

/// stderr 의 `hapax-timings {...}` 에서 단계 시간과 재색인 보고서를 읽는다.
fn timings(stderr: &[u8]) -> Result<(BTreeMap<String, f64>, Option<u64>)> {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix("hapax-timings "))
        .context("--timings 줄이 없다")?;
    let value: Value = serde_json::from_str(line)?;
    let mut out = BTreeMap::new();
    for stage in value["stages"].as_array().context("stages")? {
        let name = stage["name"].as_str().context("단계 이름")?.to_owned();
        *out.entry(name).or_insert(0.0) += stage["ms"].as_f64().context("단계 시간")?;
    }
    out.insert(
        "total".to_owned(),
        value["total_ms"].as_f64().context("total_ms")?,
    );
    let refresh = &value["refresh"];
    for (name, ms) in report_stages(refresh) {
        out.insert(format!("refresh.{name}"), ms);
    }
    Ok((out, refresh["analyzed"].as_u64()))
}

pub fn run(options: &Options<'_>) -> Result<Summary> {
    let copy = check_copy(options.root, || {
        Ok(Corpus::load(options.corpus)?.root().to_path_buf())
    })?;
    let root = copy.as_path();
    // bench 가 읽는 캐시가 `hapax` 가 실제로 쓰는 캐시와 다르면 병합·`--full` 바이트 비교가 늘 "같음"이 된다.
    check_cache(&Corpus::load(options.corpus)?.dir, &options.cache)?;
    ensure!(!options.arms.is_empty() && options.trials > 0, "arm·trials");
    ensure!(!options.queries.is_empty(), "질의가 없다");
    let mut raw_out = match options.raw {
        Some(path) => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            Some(std::io::BufWriter::new(fs::File::create(path)?))
        }
        None => None,
    };
    let mut rng = Rng(options.seed);
    let search = |arm: &str, query: &str| -> Result<Run> {
        spawn(
            options.bin,
            &[
                "search",
                query,
                "--corpus",
                options.corpus,
                "--arm",
                arm,
                "--json",
                "--timings",
            ],
            "hapax search",
        )
    };
    let index = |arm: &str, full: bool| -> Result<Run> {
        let mut args = vec!["index", "--corpus", options.corpus, "--arm", arm, "--json"];
        if full {
            args.push("--full");
        }
        spawn(options.bin, &args, "hapax index")
    };
    // 최신으로 만들고 페이지 캐시를 데운다(질의마다 한 번, 첫 질의는 끝에 한 번 더).
    for &arm in &options.arms {
        for (_, query) in options.queries.iter().chain(options.queries.first()) {
            search(arm, query)?;
        }
    }
    let mut samples = Vec::new();
    for &edit in &options.edits {
        for trial in 0..options.trials {
            let files = indexed(&options.cache, options.arms[0], root)?;
            let tag = format!("q{}t{trial}", edit.name().replace('-', ""));
            apply(root, &files, edit, &tag, &mut rng)?;
            let (qid, query) = &options.queries[trial % options.queries.len()];
            for &arm in &options.arms {
                let run = search(arm, query)?;
                let response: Value = serde_json::from_slice(&run.stdout)?;
                let (mut stages, analyzed) = timings(&run.stderr)?;
                let merged = sha256_file(&index_path(&options.cache, arm))?;
                let merged_manifest = manifest_without_time(&options.cache, arm)?;
                let full_run = index(arm, true)?;
                let full_report: Value = serde_json::from_slice(&full_run.stdout)?;
                ensure!(
                    full_report["refresh_kind"] == "full",
                    "--full 이 전체 재색인을 하지 않았다"
                );
                stages.insert(
                    "full.total".to_owned(),
                    full_report["total_ms"]
                        .as_f64()
                        .context("--full total_ms")?,
                );
                let full = sha256_file(&index_path(&options.cache, arm))?;
                let full_manifest = manifest_without_time(&options.cache, arm)?;
                let sample = Sample {
                    edit: edit.name(),
                    arm: arm.to_owned(),
                    trial,
                    qid: qid.clone(),
                    wall_ms: run.wall_ms,
                    max_rss_mb: run.max_rss_mb,
                    full_wall_ms: full_run.wall_ms,
                    refresh_kind: response["refresh_kind"].clone(),
                    stages,
                    analyzed,
                    same_index: merged == full,
                    same_manifest: merged_manifest == full_manifest,
                };
                if let Some(raw) = raw_out.as_mut() {
                    serde_json::to_writer(&mut *raw, &sample)?;
                    raw.write_all(b"\n")?;
                }
                samples.push(sample);
                eprintln!(
                    "{} {arm} #{trial}: {:.0} ms · {} · 같음 {}",
                    edit.name(),
                    run.wall_ms,
                    response["refresh_kind"],
                    merged == full && merged_manifest == full_manifest
                );
            }
        }
    }

    if let Some(raw) = raw_out {
        raw.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    }

    let mut rss = Vec::new();
    for &arm in &options.arms {
        let mut entry = Rss {
            arm: arm.to_owned(),
            merge_mb: Vec::new(),
            merge_wall_ms: Vec::new(),
            merge_stages: Vec::new(),
            merge_kind: Vec::new(),
            full_mb: Vec::new(),
            full_wall_ms: Vec::new(),
        };
        for run in 0..options.rss_runs {
            let files = indexed(&options.cache, arm, root)?;
            apply(
                root,
                &files,
                Edit::Modify(1),
                &format!("rss{arm}{run}"),
                &mut rng,
            )?;
            let merged = index(arm, false)?;
            let report: Value = serde_json::from_slice(&merged.stdout)?;
            entry.merge_mb.push(merged.max_rss_mb);
            entry.merge_wall_ms.push(merged.wall_ms);
            entry.merge_stages.push(report_stages(&report));
            entry.merge_kind.push(report["refresh_kind"].clone());
            let full = index(arm, true)?;
            entry.full_mb.push(full.max_rss_mb);
            entry.full_wall_ms.push(full.wall_ms);
        }
        rss.push(entry);
    }

    let mut groups = Vec::new();
    for &edit in &options.edits {
        for &arm in &options.arms {
            let group: Vec<&Sample> = samples
                .iter()
                .filter(|s| s.edit == edit.name() && s.arm == arm)
                .collect();
            let mut kinds = BTreeMap::new();
            for s in &group {
                *kinds.entry(s.refresh_kind.to_string()).or_insert(0) += 1;
            }
            let mut stage_values: BTreeMap<String, Vec<f64>> = BTreeMap::new();
            for s in &group {
                for (name, ms) in &s.stages {
                    stage_values.entry(name.clone()).or_default().push(*ms);
                }
            }
            let values =
                |f: &dyn Fn(&Sample) -> f64| -> Vec<f64> { group.iter().map(|s| f(s)).collect() };
            groups.push(Group {
                edit: edit.name(),
                arm: arm.to_owned(),
                samples: group.len(),
                kinds,
                same_index: group.iter().filter(|s| s.same_index).count(),
                same_manifest: group.iter().filter(|s| s.same_manifest).count(),
                wall: percentiles(&values(&|s| s.wall_ms)),
                full_wall: percentiles(&values(&|s| s.full_wall_ms)),
                max_rss_mb: percentiles(&values(&|s| s.max_rss_mb)),
                analyzed: percentiles(&values(&|s| s.analyzed.unwrap_or(0) as f64)),
                stages: stage_values
                    .into_iter()
                    .map(|(name, v)| (name, percentiles(&v)))
                    .collect(),
            });
        }
    }
    Ok(Summary {
        corpus_files: indexed(&options.cache, options.arms[0], root)?.len(),
        queries: options.queries.len(),
        groups,
        rss,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_parse_and_name() {
        for text in ["modify-1", "modify-100", "add", "delete"] {
            assert_eq!(Edit::parse(text).unwrap().name(), text);
        }
        assert!(Edit::parse("modify-x").is_err());
        assert!(Edit::parse("rename").is_err());
    }

    #[test]
    fn pick_is_distinct_and_deterministic() {
        let files: Vec<String> = (0..50).map(|i| format!("f{i}.md")).collect();
        let a = pick(&mut Rng(7), &files, 10).unwrap();
        let b = pick(&mut Rng(7), &files, 10).unwrap();
        assert_eq!(a, b);
        let mut sorted = a.clone();
        sorted.dedup();
        assert_eq!(sorted.len(), 10);
        assert!(pick(&mut Rng(7), &files, 51).is_err());
    }

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hapax-bench-incr-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 하드링크 사본을 고쳐도 원본 파일은 바뀌지 않는다(제자리 쓰기가 아니라 rename).
    #[test]
    fn modify_breaks_hard_links() {
        let dir = temp("hardlink");
        let real = dir.join("real");
        let copy = dir.join("copy");
        fs::create_dir_all(&real).unwrap();
        fs::create_dir_all(&copy).unwrap();
        fs::write(real.join("a.md"), "원본\n").unwrap();
        fs::hard_link(real.join("a.md"), copy.join("a.md")).unwrap();
        apply(
            &copy,
            &["a.md".to_owned()],
            Edit::Modify(1),
            "t",
            &mut Rng(1),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(real.join("a.md")).unwrap(), "원본\n");
        assert!(
            fs::read_to_string(copy.join("a.md"))
                .unwrap()
                .contains("덧붙임")
        );
        assert!(!copy.join("a.md.hapax-incr-tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_must_be_the_one_hapax_uses() {
        let dir = temp("cache");
        let a = dir.join("a");
        fs::create_dir_all(&a).unwrap();
        assert!(check_cache(&a, &a).is_ok());
        assert!(check_cache(&a, &dir.join("b")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 표지 파일은 있기만 해서는 안 되고 사본 경로(canonicalize)를 담아야 한다.
    #[test]
    fn marker_must_name_the_copy() {
        let dir = temp("marker");
        let copy = dir.join("copy");
        let other = dir.join("other");
        fs::create_dir_all(&copy).unwrap();
        fs::create_dir_all(&other).unwrap();
        let canonical = fs::canonicalize(&copy).unwrap();
        let marker = copy.join(MARKER);
        assert!(check_marker(&copy).is_err(), "표지 없음");
        fs::write(&marker, "").unwrap();
        assert!(check_marker(&copy).is_err(), "빈 표지(touch)");
        fs::write(&marker, format!("{}\n", other.display())).unwrap();
        assert!(check_marker(&copy).is_err(), "다른 경로");
        fs::write(&marker, format!("{}\n\n", canonical.display())).unwrap();
        assert!(check_marker(&copy).is_err(), "개행은 하나만 뗀다");
        fs::write(&marker, format!("{}\n", canonical.display())).unwrap();
        assert_eq!(check_marker(&copy).unwrap(), canonical);
        fs::write(&marker, canonical.display().to_string()).unwrap();
        assert_eq!(check_marker(&copy).unwrap(), canonical);
        // 링크로 가리킨 사본도 canonicalize 해서 견준다.
        #[cfg(unix)]
        {
            let link = dir.join("link");
            std::os::unix::fs::symlink(&copy, &link).unwrap();
            assert_eq!(check_marker(&link).unwrap(), canonical);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// `--corpus` 설정의 루트가 사본과 다르면 거부한다(편집은 사본에, 색인은 다른 곳에 하는 일을 막는다).
    #[test]
    fn corpus_root_must_be_the_copy() {
        let dir = temp("config");
        let copy = dir.join("copy");
        let real = dir.join("real");
        fs::create_dir_all(&copy).unwrap();
        fs::create_dir_all(&real).unwrap();
        let canonical = fs::canonicalize(&copy).unwrap();
        fs::write(copy.join(MARKER), canonical.display().to_string()).unwrap();
        let error = check_copy(&copy, || Ok(real.clone())).unwrap_err();
        assert!(format!("{error:#}").contains("말뭉치 설정"), "{error:#}");
        assert!(check_copy(&copy, || Ok(dir.join("없음"))).is_err());
        assert_eq!(check_copy(&copy, || Ok(copy.clone())).unwrap(), canonical);
        // 표지 파일을 설정보다 먼저 본다(설정을 읽지 않는다).
        fs::remove_file(copy.join(MARKER)).unwrap();
        let error = check_copy(&copy, || panic!("설정을 읽었다")).unwrap_err();
        assert!(format!("{error:#}").contains(MARKER), "{error:#}");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// manifest 의 루트가 사본과 다르거나, 경로가 평범한 상대 경로가 아니면 거부한다.
    #[test]
    fn manifest_root_and_paths_are_checked() {
        let dir = temp("manifest");
        let copy = fs::canonicalize(&dir).unwrap();
        let manifest = |root: &Path, paths: &[(&str, bool)]| -> Value {
            serde_json::json!({
                "root": root,
                "files": paths.iter().map(|(p, indexed)| {
                    if *indexed {
                        serde_json::json!({"path": p, "doc": 0})
                    } else {
                        serde_json::json!({"path": p})
                    }
                }).collect::<Vec<_>>(),
            })
        };
        let good = manifest(
            &copy,
            &[("a.md", true), ("skip/b.md", false), ("c/d.md", true)],
        );
        assert_eq!(indexed_paths(&good, &copy).unwrap(), ["a.md", "c/d.md"]);
        let error = indexed_paths(&manifest(Path::new("/"), &[("a.md", true)]), &copy).unwrap_err();
        assert!(
            format!("{error:#}").contains("manifest 의 root"),
            "{error:#}"
        );
        for bad in ["../a.md", "/etc/a.md", "a/../../b.md", ""] {
            assert!(
                indexed_paths(&manifest(&copy, &[(bad, true)]), &copy).is_err(),
                "{bad}"
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 표지 파일이 없는 폴더는 고치지 않는다.
    #[test]
    fn refuses_a_folder_without_the_marker() {
        let dir = std::env::temp_dir().join(format!("hapax-bench-incr-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.md"), "글").unwrap();
        let options = Options {
            bin: Path::new("/nonexistent/hapax"),
            corpus: "t",
            root: &dir,
            cache: dir.join("cache"),
            arms: vec!["ws"],
            edits: vec![Edit::Delete],
            trials: 1,
            rss_runs: 0,
            queries: vec![("q".to_owned(), "q".to_owned())],
            raw: None,
            seed: 1,
        };
        let error = run(&options).unwrap_err();
        assert!(format!("{error:#}").contains(MARKER), "{error:#}");
        assert_eq!(fs::read_to_string(dir.join("a.md")).unwrap(), "글");
        fs::remove_dir_all(&dir).unwrap();
    }
}
