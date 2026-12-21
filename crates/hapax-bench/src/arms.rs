//! W3 분석기 팔: hapax 엔진 팔(ws·m·g·m-mixed)의 (k1, b) 격자 조정, RRF 합치기, 노트 사본 위 run.
//!
//! ```sh
//! hapax-bench core-tune --arm g                         # MIRACL train 격자 → 고른 (k1, b)
//! hapax-bench core-search --arm g --split dev --k1 0.9 --b 0.4 --latencies g.lat.tsv
//! hapax-bench core-fuse --run g.run --run m.run --latencies g.lat.tsv --latencies m.lat.tsv --out rrf.run
//!
//! # 노트 사본(판정 풀용, 출력은 비공개)
//! hapax-bench notes-core-index  --corpus corpus.json --arm g
//! hapax-bench notes-core-search --corpus corpus.json --arm g --k1 0.9 --b 0.4 --topics topics.tsv --out g.run
//! hapax-bench notes-fuse --corpus corpus.json --run g.run --run m.run --out rrf-g-m.run
//! ```

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use hapax_core::analysis::{Analyzer, Arm, hex};
use hapax_core::fields::Layout;
use hapax_core::fusion;
use hapax_core::index::{self, Index};
use hapax_core::search::{Bm25, Scorer, Searcher};
use hapax_eval::trec::{Qrels, Run};
use hapax_eval::{Evaluation, Metric};
use serde_json::{Value, json};
use sha2::Digest as _;

use crate::baseline::{Condition, Hits};
use crate::engine::Text;
use crate::miracl::{self, Split};
use crate::notes;

/// hapax 엔진의 팔. `hapax_core::analysis::Arm` 은 명령행에 ws·m 만 내놓으므로(G·M-mixed 는 비교 팔), 엔진
/// 명령(`core-*`·`notes-core-*`)은 이 값을 받는다. `hapax` CLI 의 팔(ws·m·m-mixed)은 `hapax_cli::arm::CliArm` 이다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum EngineArm {
    Ws,
    M,
    G,
    MMixed,
}

impl EngineArm {
    pub fn arm(self) -> Arm {
        match self {
            Self::Ws => Arm::Ws,
            Self::M => Arm::M,
            Self::G => Arm::G,
            Self::MMixed => Arm::MMixed,
        }
    }
}

/// 조정 격자의 기본값과 동점일 때 가까움을 재는 중심.
pub const GRID_K1: [f64; 4] = [0.6, 0.9, 1.2, 1.5];
pub const GRID_B: [f64; 5] = [0.3, 0.4, 0.5, 0.6, 0.75];
pub const GRID_CENTER: (f64, f64) = (0.9, 0.4);

/// 격자 한 점의 결과.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct GridPoint {
    pub k1: f64,
    pub b: f64,
    pub ndcg10: f64,
    pub recall20: f64,
    pub recall100: f64,
    pub mrr10: f64,
}

/// 목적 함수(nDCG@10)가 가장 큰 점. 동점(f64 로 같은 평균)이면 중심 (0.9, 0.4) 에 유클리드 거리로 가까운 점,
/// 그래도 같으면 k1·b 가 작은 점이다. 거리는 1/100 단위로 반올림한 정수의 제곱합으로 잰다 — f64 로 빼면
/// |0.6 − 0.9| 와 |1.2 − 0.9| 처럼 같은 거리가 ulp 만큼 갈려 동점 규칙이 우연에 걸린다.
pub fn choose(grid: &[GridPoint], center: (f64, f64)) -> Option<GridPoint> {
    let units = |x: f64| (x * 100.0).round() as i64;
    let distance = |p: &GridPoint| {
        let (dk, db) = (units(p.k1) - units(center.0), units(p.b) - units(center.1));
        dk * dk + db * db
    };
    grid.iter().copied().min_by(|x, y| {
        y.ndcg10
            .total_cmp(&x.ndcg10)
            .then(distance(x).cmp(&distance(y)))
            .then(x.k1.total_cmp(&y.k1))
            .then(x.b.total_cmp(&y.b))
    })
}

pub struct TuneArgs {
    pub arm: Arm,
    pub split: Split,
    pub k1: Vec<f64>,
    pub b: Vec<f64>,
    pub k: usize,
    pub threads: usize,
}

/// `core-tune`: 색인 하나를 열어 격자의 (k1, b) 마다 분할의 모든 질의를 돌리고 지표를 낸다. run 파일은 쓰지 않는다
/// (고른 점의 run 은 `core-search` 로 만든다). 격자 점을 스레드로 나눈다(점마다 검색기·누적기가 따로다).
pub fn core_tune(data: &Path, args: &TuneArgs) -> Result<Value> {
    ensure!(args.k >= 1, "k 는 1 이상이어야 한다");
    // 격자 점은 색인을 열기 전에 본다(다른 명령과 같다).
    let mut points = Vec::new();
    for &k1 in &args.k1 {
        for &b in &args.b {
            points.push(Bm25::new(k1, b)?);
        }
    }
    ensure!(!points.is_empty(), "격자가 비었다");
    let analyzer = Analyzer::new(args.arm)?;
    let index = Index::open(&crate::engine::index_path(data, args.arm, Layout::Single))?;
    crate::engine::check_index(&index, &analyzer, Layout::Single)?;
    let qrels = Qrels::from_path(&miracl::qrels_path(data, args.split))?;
    let queries: Vec<(String, Vec<String>)> = miracl::read_topics(data, args.split)?
        .into_iter()
        .map(|(qid, text)| Ok((qid, analyzer.terms(&text)?)))
        .collect::<Result<_>>()?;
    let start = Instant::now();
    let chunk = points.len().div_ceil(args.threads.max(1));
    let metrics = [
        Metric::Ndcg(10),
        Metric::Recall(20),
        Metric::Recall(100),
        Metric::Mrr(10),
    ];
    let grid: Vec<GridPoint> = std::thread::scope(|scope| {
        let handles: Vec<_> = points
            .chunks(chunk)
            .map(|part| {
                let (index, queries, qrels) = (&index, &queries, &qrels);
                scope.spawn(move || -> Result<Vec<GridPoint>> {
                    part.iter()
                        .map(|&params| {
                            let mut searcher = Searcher::new(index, params);
                            let mut rankings = BTreeMap::new();
                            for (qid, terms) in queries {
                                let ids = searcher
                                    .search(terms, args.k)?
                                    .into_iter()
                                    .map(|hit| Ok(index.external_id(hit.doc)?.to_owned()))
                                    .collect::<Result<Vec<_>>>()?;
                                rankings.insert(qid.clone(), ids);
                            }
                            let eval =
                                Evaluation::new(qrels, &Run::from_rankings(rankings)?, &metrics);
                            let mean = |m| eval.mean(m).unwrap_or(f64::NAN);
                            Ok(GridPoint {
                                k1: params.k1,
                                b: params.b,
                                ndcg10: mean(Metric::Ndcg(10)),
                                recall20: mean(Metric::Recall(20)),
                                recall100: mean(Metric::Recall(100)),
                                mrr10: mean(Metric::Mrr(10)),
                            })
                        })
                        .collect()
                })
            })
            .collect();
        let mut out = Vec::new();
        for handle in handles {
            out.extend(
                handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("격자 스레드가 panic 했다"))??,
            );
        }
        Ok::<_, anyhow::Error>(out)
    })?;
    let chosen = choose(&grid, GRID_CENTER).context("격자가 비었다")?;
    Ok(json!({
        "arm": args.arm.name(),
        "split": args.split.name(),
        "queries": queries.len(),
        "k": args.k,
        "objective": "ndcg@10",
        "tie_break": "(0.9, 0.4) 에 가까운 점(1/100 단위 정수 유클리드), 그다음 작은 k1·b",
        "grid": grid,
        "chosen": chosen,
        "secs": start.elapsed().as_secs_f64(),
    }))
}

/// 질의마다 (qid, 결과).
type Rankings = Vec<(String, Hits)>;

/// run 들을 질의마다 RRF 로 합친다. 질의는 어느 run 에든 있는 것 모두(qid 순서)다. 질의마다 합친 시간(ms)도 낸다.
pub fn fuse_runs(
    runs: &[Run],
    rrf_k: u32,
    depth: usize,
    limit: usize,
) -> Result<(Rankings, Vec<f64>)> {
    let qids: BTreeSet<&str> = runs.iter().flat_map(Run::qids).collect();
    let mut results = Vec::with_capacity(qids.len());
    let mut times = Vec::with_capacity(qids.len());
    for qid in qids {
        let lists: Vec<&[String]> = runs.iter().map(|run| run.ranking(qid)).collect();
        let start = Instant::now();
        let fused = fusion::fuse(&lists, rrf_k, depth)?;
        let hits: Hits = fused
            .into_iter()
            .take(limit)
            .map(|f| (f.doc.clone(), f.score))
            .collect();
        times.push(start.elapsed().as_secs_f64() * 1e3);
        results.push((qid.to_owned(), hits));
    }
    Ok((results, times))
}

/// `core-search --latencies` 가 쓴 질의별 지연(qid 탭 ms).
fn read_latencies(path: &Path) -> Result<HashMap<String, f64>> {
    let mut out = HashMap::new();
    for (qid, ms) in crate::pool::read_unique_pairs(path)? {
        let ms: f64 = ms
            .parse()
            .with_context(|| format!("{}: {qid} 의 지연 {ms:?}", path.display()))?;
        out.insert(qid, ms);
    }
    Ok(out)
}

/// 질의별 지연 파일을 쓴다(qid 탭 ms, 질의 순서).
pub fn write_latencies(path: &Path, rows: &[(&str, f64)]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut text = String::new();
    for (qid, ms) in rows {
        text.push_str(&format!("{qid}\t{ms}\n"));
    }
    fs::write(path, text)?;
    Ok(())
}

pub struct FuseArgs<'a> {
    pub runs: &'a [PathBuf],
    pub latencies: &'a [PathBuf],
    pub rrf_k: u32,
    pub depth: usize,
    pub k: usize,
    /// 질의 집합이 다른 run 도 합친다([`ensure_same_qids`]).
    pub allow_ragged: bool,
    pub out: &'a Path,
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", sha2::Sha256::digest(bytes))
}

fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
    Ok(sha256_hex(&bytes))
}

/// run 들의 질의(qid) 집합이 모두 같은지 본다. 다르면 멈추고, `allow_ragged` 면 어느 run 에는 없는 질의를 돌려준다.
///
/// 결과가 하나도 없는 질의는 run 에 줄이 없으므로, 같은 질의 파일로 만든 run 끼리도 집합이 다를 수 있다(MIRACL ws 는
/// dev 1·train 7 질의). 그런 run 을 일부러 합칠 때만 `allow_ragged` 를 준다.
pub fn ensure_same_qids(
    labels: &[String],
    runs: &[Run],
    allow_ragged: bool,
) -> Result<Vec<String>> {
    let sets: Vec<BTreeSet<&str>> = runs.iter().map(|run| run.qids().collect()).collect();
    let union: BTreeSet<&str> = sets.iter().flatten().copied().collect();
    let ragged: Vec<String> = union
        .iter()
        .filter(|qid| sets.iter().any(|set| !set.contains(*qid)))
        .map(|qid| (*qid).to_owned())
        .collect();
    if !ragged.is_empty() && !allow_ragged {
        let detail: Vec<String> = labels
            .iter()
            .zip(&sets)
            .map(|(label, set)| {
                let missing: Vec<&str> = union.difference(set).copied().take(3).collect();
                format!(
                    "{label}: 질의 {}개, 없는 질의 {}개 {missing:?}",
                    set.len(),
                    union.len() - set.len()
                )
            })
            .collect();
        bail!(
            "합칠 run 들의 질의 집합이 다르다 — {}. 다른 질의 파일로 만든 run 이 섞였을 수 있다. 결과가 없는 \
             질의라 줄이 빠진 것이면 --allow-ragged 로 합친다",
            detail.join(" / ")
        );
    }
    Ok(ragged)
}

fn quantiles(mut values: Vec<f64>) -> Value {
    values.sort_unstable_by(f64::total_cmp);
    json!({
        "p50_ms": hapax_eval::stats::quantile_sorted(&values, 0.50),
        "p95_ms": hapax_eval::stats::quantile_sorted(&values, 0.95),
        "max_ms": values.last().copied().unwrap_or(f64::NAN),
    })
}

/// `core-fuse`: MIRACL run 들을 RRF 로 합쳐 run 을 쓴다. `--latencies` 를 run 마다 주면(같은 순서) 질의마다
/// 구성 팔 지연의 합 + 합치는 시간의 분위수를 낸다(팔을 차례로 도는 1스레드 RRF 의 지연).
pub fn core_fuse(args: &FuseArgs<'_>) -> Result<Value> {
    ensure!(args.runs.len() >= 2, "합칠 run 이 둘 이상이어야 한다");
    ensure!(args.k >= 1, "k 는 1 이상이어야 한다");
    ensure!(
        args.latencies.is_empty() || args.latencies.len() == args.runs.len(),
        "--latencies 는 run 마다 하나씩(같은 순서) 주거나 빼야 한다"
    );
    let runs = args
        .runs
        .iter()
        .map(|path| Run::from_path(path))
        .collect::<Result<Vec<_>>>()?;
    let labels: Vec<String> = args.runs.iter().map(|p| p.display().to_string()).collect();
    let ragged = ensure_same_qids(&labels, &runs, args.allow_ragged)?;
    // 데우기 한 바퀴 뒤 두 번째 바퀴의 시간을 쓴다(core-search 와 같은 방식).
    fuse_runs(&runs, args.rrf_k, args.depth, args.k)?;
    let (results, times) = fuse_runs(&runs, args.rrf_k, args.depth, args.k)?;
    crate::write_run(args.out, "hapax-rrf", &results)?;
    let mut total = Value::Null;
    if !args.latencies.is_empty() {
        let tables = args
            .latencies
            .iter()
            .map(|p| read_latencies(p))
            .collect::<Result<Vec<_>>>()?;
        let mut sums = Vec::with_capacity(results.len());
        for ((qid, _), fuse_ms) in results.iter().zip(&times) {
            let mut sum = *fuse_ms;
            for (table, path) in tables.iter().zip(args.latencies) {
                sum += table
                    .get(qid)
                    .with_context(|| format!("{} 에 질의 {qid} 의 지연이 없다", path.display()))?;
            }
            sums.push(sum);
        }
        total = quantiles(sums);
    }
    Ok(json!({
        "runs": args.runs.iter().map(|p| Ok(json!({
            "file": p.display().to_string(),
            "sha256": sha256_file(p)?,
        }))).collect::<Result<Vec<_>>>()?,
        "rrf_k": args.rrf_k,
        "depth": args.depth,
        "k": args.k,
        "queries": results.len(),
        "ragged_queries": ragged.len(),
        "fuse": quantiles(times),
        "total": total,
        "run": args.out.display().to_string(),
        "run_sha256": sha256_file(args.out)?,
    }))
}

/// `core-query-terms`: MIRACL 질의를 팔의 분석기로 분석해 `qid<탭>단어 단어 …` 로 쓴다(색인 불필요). 팔끼리
/// 질의 분석이 갈리는 질의를 골라 지표 차이를 나눠 볼 때 쓴다.
pub fn core_query_terms(data: &Path, arm: Arm, split: Split, out: &Path) -> Result<Value> {
    let analyzer = Analyzer::new(arm)?;
    let topics = miracl::read_topics(data, split)?;
    let mut text = String::new();
    let mut total = 0usize;
    for (qid, query) in &topics {
        let terms = analyzer.terms(query)?;
        total += terms.len();
        text.push_str(&format!("{qid}\t{}\n", terms.join(" ")));
    }
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(out, text)?;
    Ok(json!({
        "arm": arm.name(),
        "split": split.name(),
        "queries": topics.len(),
        "terms_mean": total as f64 / topics.len().max(1) as f64,
        "out": out.display().to_string(),
    }))
}

// ── 노트 사본 ──────────────────────────────────────────────────────────────────────────────────────

/// 노트 사본의 hapax 엔진 색인 경로: `$CACHE/notes/<이름>/core-<팔>.idx`(판 1), 필드 색인은
/// `core-<팔>-<layout>.idx`(판 2).
pub fn notes_index_path(base: &Path, arm: Arm, layout: Layout) -> PathBuf {
    notes_index_path_with(base, arm, layout, Text::Full)
}

/// 색인 글 규칙까지 받는 [`notes_index_path`]. A1(`no-title`)은 `core-<팔>-notitle.idx` 다.
pub fn notes_index_path_with(base: &Path, arm: Arm, layout: Layout, text: Text) -> PathBuf {
    base.join(crate::engine::index_file_with(arm, layout, text))
}

/// 노트 A1 지문에 넣는 [`notes::file_text`] 탐침: (상대 경로, 사본 글). 첫 줄이 이름, 이름만, 이름이 아닌 첫 줄.
const FILE_TEXT_PROBES: [(&str, &str); 3] =
    [("a/T.md", "T\nX"), ("a/T.md", "T"), ("a/T.md", "Y\nX")];

/// 노트 색인 헤더의 말뭉치 fingerprint. `full` 은 사본 sha256 그대로다. `no-title`(A1)은
/// sha256(`hapax-notes-text-no-title\0` ‖ 탐침마다 `file_text` 출력 ‖ `\0` ‖ 사본 sha256 32바이트)다. `full`
/// 색인과 겹치지 않고, `file_text` 규칙이 탐침에서 달라지면 지문도 달라진다.
fn notes_corpus_bytes(fingerprint: &str, text: Text) -> Result<[u8; 32]> {
    let snapshot = snapshot_bytes(fingerprint)?;
    Ok(match text {
        Text::Full => snapshot,
        Text::NoTitle => {
            let mut hasher = sha2::Sha256::new();
            hasher.update(format!("hapax-notes-text-{}\0", text.name()).as_bytes());
            for (relative, body) in FILE_TEXT_PROBES {
                hasher.update(notes::file_text(relative, body).as_bytes());
                hasher.update([0]);
            }
            hasher.update(snapshot);
            hasher.finalize().into()
        }
    })
}

/// 사본 sha256(16진수 64자)을 색인 헤더의 말뭉치 fingerprint 32바이트로.
pub(crate) fn snapshot_bytes(fingerprint: &str) -> Result<[u8; 32]> {
    ensure!(
        fingerprint.len() == 64 && fingerprint.bytes().all(|b| b.is_ascii_hexdigit()),
        "사본 fingerprint {fingerprint:?} 가 sha256 16진수가 아니다"
    );
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&fingerprint[2 * i..2 * i + 2], 16)?;
    }
    Ok(out)
}

/// `notes-core-index`: 얼린 노트 사본을 hapax 엔진으로 색인한다. 헤더의 말뭉치 fingerprint 는 사본 파일의 sha256 이다.
/// `layout` 이 `single` 이 아니면 판 2(필드 색인)다. 출력은 집계(크기·시간·불변조건)뿐이다. `compare_single` 이면 같은
/// 분석기의 판 1 색인과 문서 블록·위치 블록을 견준다(I-3).
///
/// `text` 가 `no-title` 이면 A1 색인이다: 문서 글에서 첫 줄(파일 이름 줄)을 [`notes::file_text`] 로 떼고
/// `core-<팔>-notitle.idx` 에 쓴다. 헤더의 말뭉치 fingerprint 는 [`notes_corpus_bytes`] 다.
pub fn notes_core_index(
    base: &Path,
    arm: Arm,
    layout: Layout,
    text: Text,
    threads: usize,
    compare_single: bool,
) -> Result<Value> {
    ensure!(
        !(compare_single && layout == Layout::Single),
        "--compare-single 은 판 2 필드 색인(--layout first-line·note)에만 쓴다 — single 은 판 1 이라 자기 자신과 견주게 된다"
    );
    text.check_layout(layout)?;
    let snapshot = notes::read_snapshot(base)?;
    let analyzer = Analyzer::new(arm)?;
    let docs: Vec<(&str, &str)> = snapshot
        .passages
        .iter()
        .zip(&snapshot.paths)
        .map(|(p, (_, relative))| {
            let body = match text {
                Text::Full => p.text.as_str(),
                Text::NoTitle => notes::file_text(relative, &p.text),
            };
            (p.docid.as_str(), body)
        })
        .collect();
    let mut builder = index::Builder::new(&analyzer, threads)?
        .with_layout(layout)?
        .with_corpus_fingerprint(notes_corpus_bytes(&snapshot.fingerprint, text)?);
    builder.add(&docs)?;
    let path = notes_index_path_with(base, arm, layout, text);
    let stats = builder.write(&path)?;
    let mut out = json!({
        "arm": arm.name(),
        "docs": docs.len(),
        "snapshot": snapshot.fingerprint,
        "index": path.display().to_string(),
        "build": stats,
    });
    crate::engine::add_text(&mut out, text);
    if layout != Layout::Single || compare_single {
        let start = Instant::now();
        let index = Index::open(&path)?;
        let open_secs = start.elapsed().as_secs_f64();
        let report = index.check_invariants()?;
        crate::engine::add_field_sizes(&mut out, &report);
        out["open_secs"] = json!(open_secs);
        out["invariants"] = serde_json::to_value(&report)?;
        if compare_single {
            let single = Index::open(&notes_index_path(base, arm, Layout::Single))?;
            index::ensure_header(single.header(), arm, &analyzer.fingerprint()?)?;
            ensure!(
                single.header().corpus == index.header().corpus,
                "판 1 색인이 다른 사본에서 나왔다 — notes-core-index 를 다시 돌려라"
            );
            out["i3"] = crate::engine::compare_blocks(&single, &index)?;
        }
    }
    Ok(out)
}

/// 노트 사본의 색인이 지금 분석기·layout·사본(`full` 색인 글)에서 나온 것인지 본다.
pub(crate) fn check_notes_index(
    index: &Index,
    analyzer: &Analyzer,
    layout: Layout,
    snapshot: &str,
) -> Result<()> {
    index::ensure_header(index.header(), analyzer.arm(), &analyzer.fingerprint()?)?;
    index::ensure_layout(index.header(), layout)?;
    ensure!(
        index.header().corpus == notes_corpus_bytes(snapshot, Text::Full)?,
        "색인이 다른 사본(지금 사본 {snapshot})이나 다른 색인 글 규칙으로 만든 것이다 — notes-core-index 를 다시 돌려라"
    );
    Ok(())
}

/// hapax 엔진 run 의 조건. `pool` 은 `condition.corpus` 가 지금 사본(`notes:<sha256>`)인지 본다.
fn engine_condition(
    arm: Arm,
    text: Text,
    scorer: Scorer,
    analysis: &[u8; 32],
    snapshot: &str,
) -> Condition {
    Condition {
        variant: crate::engine::variant_with(arm, text, scorer),
        analyzer: hex(analysis),
        corpus: format!("notes:{snapshot}"),
    }
}

pub struct NotesSearchArgs<'a> {
    pub arm: Arm,
    /// 색인의 layout(`single` 이면 판 1 색인)
    pub layout: Layout,
    /// 색인 글 규칙(`no-title` 이면 A1 색인)
    pub text: Text,
    pub k1: f64,
    /// BM25(+) 의 b. BM25F 면 `None`
    pub b: Option<f64>,
    /// BM25F 의 필드별 b·w(필드 번호 순). 비었으면 BM25(+)
    pub field_b: Vec<f64>,
    pub field_w: Vec<f64>,
    /// BM25+ 의 δ(없으면 BM25)
    pub delta: Option<f64>,
    pub topics: &'a Path,
    pub k: usize,
    pub out: &'a Path,
}

/// `notes-core-search`: 노트 사본의 hapax 엔진 색인으로 질의 TSV 를 돌려 TREC run 과 `<run>.cond.json` 을 쓴다.
/// 색인이 지금 분석기·지금 사본에서 나온 것이 아니면 멈춘다.
pub fn notes_core_search(base: &Path, args: &NotesSearchArgs<'_>) -> Result<Value> {
    ensure!(args.k >= 1, "k 는 1 이상이어야 한다");
    // 매개변수는 사본·색인을 읽기 전에 본다(잘못된 값이면 곧바로 멈춘다).
    let scorer = crate::engine::pick_scorer(
        args.layout,
        args.k1,
        args.b,
        &args.field_b,
        &args.field_w,
        args.delta,
    )?;
    args.text.check_layout(args.layout)?;
    let snapshot = notes::fingerprint(&base.join(notes::SNAPSHOT_FILE))?;
    let analyzer = Analyzer::new(args.arm)?;
    let analysis = analyzer.fingerprint()?;
    let path = notes_index_path_with(base, args.arm, args.layout, args.text);
    let index = Index::open(&path).with_context(|| {
        format!(
            "{} — notes-core-index --arm {} --layout {} --text {} 를 먼저 돌려라",
            path.display(),
            args.arm.name(),
            args.layout.name(),
            args.text.name()
        )
    })?;
    index::ensure_header(index.header(), args.arm, &analysis)?;
    index::ensure_layout(index.header(), args.layout)?;
    ensure!(
        index.header().corpus == notes_corpus_bytes(&snapshot, args.text)?,
        "{} 는 다른 사본이나 다른 색인 글 규칙(지금 --text {})으로 만든 색인이다(지금 사본 {snapshot}) — \
         notes-core-index 를 다시 돌려라",
        path.display(),
        args.text.name()
    );
    let topics_sha256 = sha256_file(args.topics)?;
    let topics = crate::pool::read_unique_pairs(args.topics)?;
    let mut searcher = Searcher::try_new(&index, scorer)?;
    let mut results: Vec<(String, Hits)> = Vec::with_capacity(topics.len());
    let mut empty = 0usize;
    for (qid, query) in &topics {
        let terms = analyzer.terms(query)?;
        empty += usize::from(terms.is_empty());
        let hits = searcher
            .search(&terms, args.k)?
            .into_iter()
            .map(|hit| Ok((index.external_id(hit.doc)?.to_owned(), hit.score)))
            .collect::<Result<Hits>>()?;
        results.push((qid.clone(), hits));
    }
    let condition = engine_condition(args.arm, args.text, scorer, &analysis, &snapshot);
    crate::write_run(args.out, &engine_tag(&condition.variant), &results)?;
    let run_sha256 = sha256_file(args.out)?;
    let mut cond = json!({
        "condition": condition,
        "k": args.k,
        "engine": ENGINE,
        "arm": args.arm.name(),
        "k1": args.k1,
        "b": args.b,
        "run_sha256": run_sha256,
        "topics_sha256": topics_sha256,
        "queries": topics.len(),
        (crate::engine::INDEX_CHECKSUM): crate::engine::index_checksum(&index),
    });
    crate::engine::add_layout(&mut cond, args.layout);
    crate::engine::add_text(&mut cond, args.text);
    crate::engine::add_scorer(&mut cond, scorer);
    fs::write(
        crate::run_condition_path(args.out),
        serde_json::to_string_pretty(&cond)?,
    )?;
    let mut report = json!({
        "arm": args.arm.name(),
        "k1": args.k1,
        "b": args.b,
        "queries": topics.len(),
        "empty_queries": empty,
        "snapshot": snapshot,
        "run_sha256": run_sha256,
    });
    crate::engine::add_layout(&mut report, args.layout);
    crate::engine::add_text(&mut report, args.text);
    crate::engine::add_scorer(&mut report, scorer);
    Ok(report)
}

/// hapax 엔진 run 의 조건 파일(`notes-core-search`, MIRACL `core-search`)이 `engine` 에 적는 값.
pub(crate) const ENGINE: &str = "hapax-core";

/// hapax 엔진 run 의 tag 열: `hapax-<variant>`.
fn engine_tag(variant: &str) -> String {
    format!("hapax-{variant}")
}

/// run 줄들의 tag 열(여섯째 칸) 가운데 `expected` 와 다른 것 하나. 형식 검사는 [`Run::parse`] 가 한다.
fn foreign_tag<'a>(bytes: &'a [u8], expected: &str) -> Option<&'a str> {
    std::str::from_utf8(bytes)
        .ok()?
        .lines()
        .filter_map(|line| line.split_whitespace().nth(5))
        .find(|tag| *tag != expected)
}

/// `<run>.cond.json` 을 읽는다.
fn read_condition(run: &Path) -> Result<Value> {
    let path = crate::run_condition_path(run);
    let text = fs::read_to_string(&path).with_context(|| {
        format!(
            "{} 가 없다 — 조건 파일이 있는 run(notes-core-search·notes-fuse·notes-search)만 받는다",
            path.display()
        )
    })?;
    serde_json::from_str(&text).with_context(|| format!("{} 를 읽지 못했다", path.display()))
}

/// 조건 파일에 `run_sha256` 이 있으면 run 바이트의 sha256(`actual`)과 견줘 다르면 오류, 같으면 `true` 다. 그 칸이
/// 없으면(그 칸을 쓰기 전의 조건 파일) `false`.
fn check_run_sha256(run: &Path, cond: &Value, actual: &str) -> Result<bool> {
    let Some(expected) = cond.get("run_sha256") else {
        return Ok(false);
    };
    ensure!(
        expected.as_str() == Some(actual),
        "{} 의 바이트(sha256 {actual})가 조건 파일이 적은 run({expected})과 다르다 — 조건 파일을 쓴 뒤 run 이 \
         바뀌었다. run 을 다시 만들어라",
        run.display()
    );
    Ok(true)
}

pub struct NotesFuseArgs<'a> {
    pub runs: &'a [PathBuf],
    pub rrf_k: u32,
    pub depth: usize,
    pub k: usize,
    /// 다른 질의 파일(`topics_sha256`·질의 수)로 만든 run 도 합친다.
    pub allow_ragged: bool,
    pub out: &'a Path,
}

/// `notes-fuse`: 같은 노트 사본에서 나온 hapax 엔진 run 들을 RRF 로 합쳐 run 과 `<run>.cond.json` 을 쓴다.
///
/// 구성 run 마다 `notes-core-search` 가 쓴 조건 파일이 있어야 하고, 다음 가운데 하나라도 어긋나면 멈춘다.
/// - 사본: `condition.corpus` 가 지금 사본이다.
/// - 바이트: run 의 sha256 이 조건 파일의 `run_sha256` 이다(그 칸이 없는 옛 조건 파일도 멈춘다).
/// - tag: run 의 tag 열이 모두 `hapax-<condition.variant>` 다.
/// - 깊이: 조건 파일의 `k` ≥ `depth`(더 얕은 run 이면 RRF 가 조용히 얕아진다).
/// - 질의: 모든 구성 run 의 `topics_sha256`·`queries` 가 같다(`allow_ragged` 면 넘어간다). run 줄의 qid 집합이 아니라
///   질의 파일을 견준다 — 결과가 없는 질의는 run 에 줄이 없어서 같은 질의 파일로 만든 팔끼리도 줄 집합이 다를 수 있다.
/// - 같은 조건(variant)을 두 번 넣지 않는다.
///
/// 합친 run 의 조건 파일은 합친 run 의 sha256·질의 정보와 구성 run 의 파일 이름·sha256·조건·질의 정보, 구성 run 의
/// 조건 파일에 있으면 그 색인 헤더 checksum(`components[].index_checksum`)을 담는다. 합친 run 은 색인이 여럿이라
/// 맨 위에는 `index_checksum` 을 두지 않는다.
pub fn notes_fuse(base: &Path, args: &NotesFuseArgs<'_>) -> Result<Value> {
    ensure!(args.runs.len() >= 2, "합칠 run 이 둘 이상이어야 한다");
    ensure!(args.k >= 1, "k 는 1 이상이어야 한다");
    let snapshot = notes::fingerprint(&base.join(notes::SNAPSHOT_FILE))?;
    let corpus_now = format!("notes:{snapshot}");
    let mut components = Vec::new();
    let mut variants = Vec::new();
    let mut topic_sets: Vec<(Value, Value)> = Vec::new();
    let mut runs = Vec::new();
    for path in args.runs {
        let cond = read_condition(path)?;
        let condition = cond
            .get("condition")
            .context("조건 파일에 condition 이 없다")?;
        ensure!(
            cond["engine"] == ENGINE,
            "{} 는 hapax 엔진 run 이 아니다 — notes-core-search 가 만든 run 만 합친다(RRF run 을 다시 합치지 않는다)",
            path.display()
        );
        let corpus = condition["corpus"].as_str().unwrap_or("");
        ensure!(
            corpus == corpus_now,
            "{} 는 다른 사본({corpus})에서 나온 run 이다. 지금 사본은 {corpus_now}",
            path.display()
        );
        let variant = condition["variant"].as_str().unwrap_or("?").to_owned();
        if variants.contains(&variant) {
            bail!("같은 조건({variant})의 run 을 두 번 합치려 한다");
        }
        // 읽은 바이트와 해시한 바이트가 같게 한 번만 읽는다.
        let bytes = fs::read(path)?;
        let sha256 = sha256_hex(&bytes);
        ensure!(
            check_run_sha256(path, &cond, &sha256)?,
            "{} 의 조건 파일에 run_sha256 이 없다 — notes-core-search 로 run 을 다시 만들어라",
            path.display()
        );
        let tag = engine_tag(&variant);
        if let Some(other) = foreign_tag(&bytes, &tag) {
            bail!(
                "{} 의 tag 열({other})이 조건 파일의 variant({tag})와 다르다",
                path.display()
            );
        }
        let k = cond["k"].as_u64().context("조건 파일에 k 가 없다")?;
        ensure!(
            k >= args.depth as u64,
            "{} 는 질의당 {k}개만 담는다 — RRF 깊이 {} 보다 얕다(--k {} 이상으로 다시 만들어라)",
            path.display(),
            args.depth,
            args.depth
        );
        let topic = (cond["topics_sha256"].clone(), cond["queries"].clone());
        ensure!(
            topic.0.is_string() && topic.1.is_u64(),
            "{} 의 조건 파일에 topics_sha256·queries 가 없다",
            path.display()
        );
        let mut component = json!({
            "file": path.file_name().map(|n| n.to_string_lossy().into_owned()),
            "sha256": sha256,
            "condition": condition,
            "k": k,
            "topics_sha256": topic.0,
            "queries": topic.1,
        });
        // 구성 run 의 색인 헤더 checksum 을 그 조건 파일에서 옮긴다. 그 칸이 없는 옛 조건 파일(W5 전)이면 이 칸도
        // 없다 — 합치기는 막지 않는다(색인은 팔마다 달라 run 끼리 견줄 값이 아니다).
        if let Some(checksum) = cond.get(crate::engine::INDEX_CHECKSUM) {
            component[crate::engine::INDEX_CHECKSUM] = checksum.clone();
        }
        components.push(component);
        topic_sets.push(topic);
        variants.push(variant);
        runs.push(Run::parse(bytes.as_slice()).with_context(|| path.display().to_string())?);
    }
    let ragged = topic_sets.iter().any(|t| *t != topic_sets[0]);
    if ragged && !args.allow_ragged {
        let detail: Vec<String> = args
            .runs
            .iter()
            .zip(&topic_sets)
            .map(|(path, (sha, queries))| {
                format!(
                    "{}: 질의 {queries}개, topics sha256 {}",
                    path.display(),
                    sha.as_str().unwrap_or("?").get(..16).unwrap_or("?")
                )
            })
            .collect();
        bail!(
            "구성 run 들의 질의 파일이 다르다 — {}. 일부러 섞는 것이면 --allow-ragged",
            detail.join(" / ")
        );
    }
    let (topics_sha256, queries) = if ragged {
        (Value::Null, Value::Null)
    } else {
        topic_sets[0].clone()
    };
    let (results, _) = fuse_runs(&runs, args.rrf_k, args.depth, args.k)?;
    let variant = format!(
        "rrf-k{}-d{}({})",
        args.rrf_k,
        args.depth,
        variants.join("+")
    );
    crate::write_run(args.out, "hapax-rrf", &results)?;
    let run_sha256 = sha256_file(args.out)?;
    let cond = json!({
        "condition": Condition {
            variant,
            analyzer: "rrf".to_owned(),
            corpus: corpus_now,
        },
        "k": args.k,
        "rrf": { "k": args.rrf_k, "depth": args.depth },
        "run_sha256": run_sha256,
        "topics_sha256": topics_sha256,
        "queries": queries,
        "ragged": ragged,
        "components": components,
    });
    fs::write(
        crate::run_condition_path(args.out),
        serde_json::to_string_pretty(&cond)?,
    )?;
    Ok(json!({
        "queries": results.len(),
        "snapshot": snapshot,
        "components": args.runs.len(),
        "ragged": ragged,
        "run_sha256": run_sha256,
    }))
}

/// `pool` 에 넣을 run 들을 읽고 조건 파일과 대조한다. 돌려주는 값은 `pool.json` 의 `runs` 칸이다(run 마다 파일 이름·
/// sha256·조건). 다음 가운데 하나라도 어긋나면 멈춘다.
/// - 사본: 조건 파일의 `condition.corpus` 가 지금 사본(`corpus_now`)이다.
/// - 바이트: 조건 파일에 `run_sha256` 이 있으면 run 바이트의 sha256 과 같다. 없으면(그 칸을 쓰기 전의 조건 파일,
///   `notes-search` 의 tantivy run) 지금처럼 받는다.
/// - RRF 의 구성 run: RRF run 의 `components[]` 마다, 같은 호출에 넘긴 run 가운데 파일 이름이나 조건이 같은 run 이
///   있으면 그중 하나는 sha256 이 `components[].sha256` 과 같아야 한다. 그런 run 이 없으면 대조하지 않는다.
/// - 질의 파일: [`check_topics_sha256`].
pub fn pool_run_records(
    runs: &[PathBuf],
    corpus_now: &str,
    topics_sha256: &str,
) -> Result<Vec<Value>> {
    let mut records = Vec::with_capacity(runs.len());
    let mut conds = Vec::with_capacity(runs.len());
    for path in runs {
        let cond = read_condition(path)?;
        let corpus_of_run = cond["condition"]["corpus"].as_str().unwrap_or("");
        ensure!(
            corpus_of_run == corpus_now,
            "{} 는 다른 사본({corpus_of_run})에서 나온 run 이다. 지금 사본은 {corpus_now}",
            path.display()
        );
        check_topics_sha256(path, &cond, topics_sha256)?;
        let bytes = fs::read(path).with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
        let sha256 = sha256_hex(&bytes);
        check_run_sha256(path, &cond, &sha256)?;
        records.push(json!({
            "file": path.file_name().map(|n| n.to_string_lossy().into_owned()),
            "sha256": sha256,
            "condition": cond["condition"],
        }));
        conds.push(cond);
    }
    for (path, cond) in runs.iter().zip(&conds) {
        let Some(components) = cond.get("components").and_then(Value::as_array) else {
            continue;
        };
        for component in components {
            let same: Vec<&Value> = records
                .iter()
                .filter(|r| {
                    r["file"] == component["file"] || r["condition"] == component["condition"]
                })
                .collect();
            if !same.is_empty() && !same.iter().any(|r| r["sha256"] == component["sha256"]) {
                bail!(
                    "{} 는 구성 run {}(sha256 {})로 합친 run 인데, 같이 넣은 같은 이름·조건의 run 은 sha256 이 다르다 \
                     ({}) — 구성 run 을 다시 만들었으면 RRF run 도 다시 만들어라",
                    path.display(),
                    component["file"],
                    component["sha256"],
                    same.iter()
                        .map(|r| r["sha256"].as_str().unwrap_or("?"))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
    }
    Ok(records)
}

/// `pool` 에 넣을 run 이 `pool --topics` 와 같은 질의 파일로 만든 것인지 본다(`topics_sha256` 은 그 파일 바이트의
/// sha256). 질의 글만 고친 파일은 qid 가 같아서, 이것을 보지 않으면 run 은 옛 글로 찾고 판정자는 새 글을 본다.
/// - 조건 파일의 `topics_sha256` 이 문자열이면 `topics_sha256` 과 같아야 한다.
/// - RRF run 은 `components[].topics_sha256` 마다도 견준다. 구성 run 들의 질의 파일이 달라(`notes-fuse --allow-ragged`)
///   `topics_sha256` 이 null 인 RRF run 은 구성 하나는 반드시 어긋나므로 풀에 넣지 않는다.
/// - 그 칸이 없는 조건 파일(그 칸을 쓰기 전의 조건 파일, `notes-search` 의 tantivy run)은 지금처럼 받는다.
fn check_topics_sha256(path: &Path, cond: &Value, topics_sha256: &str) -> Result<()> {
    let short = |sha: &str| sha.get(..16).unwrap_or(sha).to_owned();
    if let Some(run_topics) = cond["topics_sha256"].as_str() {
        ensure!(
            run_topics == topics_sha256,
            "{} 는 다른 질의 파일(topics sha256 {})로 만든 run 이다. --topics 는 {} — 판정자가 보는 질의 글과 run 이 \
             찾은 질의 글이 다를 수 있다. 이 질의 파일로 run 을 다시 만들어라",
            path.display(),
            short(run_topics),
            short(topics_sha256)
        );
    }
    let components = cond.get("components").and_then(Value::as_array);
    for component in components.into_iter().flatten() {
        let Some(component_topics) = component["topics_sha256"].as_str() else {
            continue;
        };
        ensure!(
            component_topics == topics_sha256,
            "{} 의 구성 run {} 은 다른 질의 파일(topics sha256 {})로 만들었다. --topics 는 {} — 구성 run 을 이 질의 \
             파일로 다시 만들고 RRF run 도 다시 만들어라",
            path.display(),
            component["file"].as_str().unwrap_or("?"),
            short(component_topics),
            short(topics_sha256)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::CorpusConfig;

    fn point(k1: f64, b: f64, ndcg10: f64) -> GridPoint {
        GridPoint {
            k1,
            b,
            ndcg10,
            recall20: 0.0,
            recall100: 0.0,
            mrr10: 0.0,
        }
    }

    #[test]
    fn choose_takes_the_best_then_the_nearest_to_the_center() {
        let grid = [
            point(0.6, 0.3, 0.40),
            point(1.2, 0.5, 0.45),
            point(0.9, 0.75, 0.44),
        ];
        assert_eq!(choose(&grid, GRID_CENTER).unwrap(), grid[1]);
        // 동점: (1.2, 0.4) 는 중심에서 0.3, (0.9, 0.75) 는 0.35 → 앞의 것.
        let tied = [
            point(0.9, 0.75, 0.45),
            point(1.2, 0.4, 0.45),
            point(0.6, 0.3, 0.1),
        ];
        assert_eq!(choose(&tied, GRID_CENTER).unwrap(), tied[1]);
        // 거리까지 같으면 k1 이 작은 쪽: (0.6, 0.4) 와 (1.2, 0.4) 는 둘 다 0.3.
        let same = [point(1.2, 0.4, 0.45), point(0.6, 0.4, 0.45)];
        assert_eq!(choose(&same, GRID_CENTER).unwrap(), same[1]);
        assert!(choose(&[], GRID_CENTER).is_none());
    }

    #[test]
    fn snapshot_bytes_parse_hex() {
        let hex64 = "00ff".repeat(16);
        let bytes = snapshot_bytes(&hex64).unwrap();
        assert_eq!((bytes[0], bytes[1], bytes[31]), (0x00, 0xff, 0xff));
        assert!(snapshot_bytes("abc").is_err());
        assert!(snapshot_bytes(&"zz".repeat(32)).is_err());
    }

    /// 합성 노트 말뭉치: 사본 → 엔진 색인(G·M) → run·조건 → RRF run·조건. 사본이 바뀌면 검색·합치기가 멈춘다.
    #[test]
    fn notes_runs_and_fusion_on_a_synthetic_corpus() {
        let tmp = std::env::temp_dir().join(format!("hapax-arms-notes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let root = tmp.join("notes");
        fs::create_dir_all(root.join("재무")).unwrap();
        fs::write(
            root.join("재무/제표.md"),
            "# 재무 제표\n재무제표를 읽는 법. 손익 계산서와 대차 대조표.\n",
        )
        .unwrap();
        fs::write(
            root.join("검색.md"),
            "# 검색 엔진\nhapax 는 BM25 로 노트를 찾는다. 형태소 분석기와 bigram.\n",
        )
        .unwrap();
        fs::write(root.join("꽃.md"), "무궁화 꽃이 피었습니다\n").unwrap();
        let config =
            CorpusConfig::from_json(&json!({ "name": "synthetic", "root": root }).to_string())
                .unwrap();
        let base = crate::notes_dir(&tmp.join("cache"), &config);
        let fingerprint = notes::write_snapshot(&base, &notes::read(&config).unwrap()).unwrap();
        let topics = tmp.join("topics.tsv");
        fs::write(&topics, "q1\t재무 제표\nq2\t무궁화\nq3\t검색 엔진 bm25\n").unwrap();

        let mut outs = Vec::new();
        for arm in [Arm::G, Arm::M] {
            let index = notes_core_index(&base, arm, Layout::Single, Text::Full, 2, false).unwrap();
            assert_eq!(index["docs"], 3);
            let out = tmp.join(format!("runs/{}.run", arm.name()));
            let report = notes_core_search(
                &base,
                &NotesSearchArgs {
                    arm,
                    layout: Layout::Single,
                    text: Text::Full,
                    k1: 0.9,
                    b: Some(0.4),
                    field_b: Vec::new(),
                    field_w: Vec::new(),
                    delta: None,
                    topics: &topics,
                    k: 100,
                    out: &out,
                },
            )
            .unwrap();
            assert_eq!(report["queries"], 3);
            let cond = read_condition(&out).unwrap();
            assert_eq!(cond["condition"]["corpus"], format!("notes:{fingerprint}"));
            assert_eq!(cond["arm"], arm.name());
            assert_eq!(cond["run_sha256"], sha256_file(&out).unwrap());
            assert_eq!(cond["run_sha256"], report["run_sha256"]);
            assert_eq!(cond["topics_sha256"], sha256_file(&topics).unwrap());
            assert_eq!(cond["queries"], 3);
            // run 을 낸 색인의 헤더 checksum(Index::open 이 확인한 값).
            let index = Index::open(&notes_index_path(&base, arm, Layout::Single)).unwrap();
            assert_eq!(cond["index_checksum"], hex(&index.header().checksum));
            assert_eq!(cond["index_checksum"].as_str().unwrap().len(), 64);
            let run = Run::from_path(&out).unwrap();
            assert_eq!(run.ranking("q1")[0], notes::docid("재무/제표.md"));
            assert_eq!(run.ranking("q2")[0], notes::docid("꽃.md"));
            outs.push(out);
        }

        let fuse = |runs: &[PathBuf], depth: usize, allow_ragged: bool, out: &Path| {
            notes_fuse(
                &base,
                &NotesFuseArgs {
                    runs,
                    rrf_k: 60,
                    depth,
                    k: 100,
                    allow_ragged,
                    out,
                },
            )
        };
        let fused = tmp.join("runs/rrf.run");
        let report = fuse(&outs, 100, false, &fused).unwrap();
        assert_eq!(report["queries"], 3);
        let cond = read_condition(&fused).unwrap();
        assert_eq!(cond["condition"]["corpus"], format!("notes:{fingerprint}"));
        assert_eq!(cond["components"].as_array().unwrap().len(), 2);
        assert_eq!(
            cond["components"][0]["sha256"],
            sha256_file(&outs[0]).unwrap()
        );
        assert_eq!(cond["components"][0]["k"], 100);
        // 구성 run 마다 그 조건 파일의 색인 checksum 을 옮긴다. 팔마다 색인이 다르다. 맨 위에는 없다.
        for (component, out) in cond["components"].as_array().unwrap().iter().zip(&outs) {
            let own = read_condition(out).unwrap()["index_checksum"].clone();
            assert!(own.is_string());
            assert_eq!(component["index_checksum"], own);
        }
        assert_ne!(
            cond["components"][0]["index_checksum"],
            cond["components"][1]["index_checksum"]
        );
        assert!(cond.get("index_checksum").is_none());
        assert_eq!(cond["run_sha256"], sha256_file(&fused).unwrap());
        assert_eq!(cond["topics_sha256"], sha256_file(&topics).unwrap());
        assert_eq!(
            (&cond["queries"], &cond["ragged"]),
            (&json!(3), &json!(false))
        );
        assert!(
            cond["condition"]["variant"]
                .as_str()
                .unwrap()
                .starts_with("rrf-k60-d100(core-g-k1_0.9-b_0.4+core-m-")
        );
        let run = Run::from_path(&fused).unwrap();
        assert_eq!(run.ranking("q1")[0], notes::docid("재무/제표.md"));
        let error_of = |runs: &[PathBuf], depth: usize| {
            format!(
                "{:#}",
                fuse(runs, depth, false, &tmp.join("runs/x.run")).unwrap_err()
            )
        };
        // 같은 run 을 두 번 합치지 않는다.
        let twice = [outs[0].clone(), outs[0].clone()];
        assert!(error_of(&twice, 100).contains("두 번"));
        // RRF run 은 다시 합치지 않는다.
        assert!(
            error_of(&[fused.clone(), outs[1].clone()], 100).contains("hapax 엔진 run 이 아니다")
        );

        // 구성 run 을 조건 파일 옆에 고쳐 둔 경우들. `variant` 는 그대로 두고 run·조건만 바꾼 사본을 만든다.
        let copy_with = |name: &str, run: &[u8], edit: &dyn Fn(&mut Value)| {
            let path = tmp.join(format!("runs/{name}.run"));
            fs::write(&path, run).unwrap();
            let mut cond = read_condition(&outs[0]).unwrap();
            edit(&mut cond);
            fs::write(crate::run_condition_path(&path), cond.to_string()).unwrap();
            vec![path, outs[1].clone()]
        };
        let g_bytes = fs::read(&outs[0]).unwrap();
        // 바이트: 조건 파일을 쓴 뒤 run 이 바뀌었다.
        let mut changed = g_bytes.clone();
        changed.extend_from_slice(b"q9 Q0 nx 1 1 hapax-core-g-k1_0.9-b_0.4\n");
        let runs = copy_with("changed", &changed, &|_| {});
        assert!(error_of(&runs, 100).contains("바뀌었다"));
        // 색인 checksum 칸이 없는 옛 조건 파일(W5 전)의 run 도 합친다. 그 구성 run 의 칸만 빠진다.
        let pre_w5 = copy_with("pre-w5", &g_bytes, &|cond| {
            cond.as_object_mut().unwrap().remove("index_checksum");
        });
        let fused_pre_w5 = tmp.join("runs/rrf-pre-w5.run");
        fuse(&pre_w5, 100, false, &fused_pre_w5).unwrap();
        let cond = read_condition(&fused_pre_w5).unwrap();
        assert!(cond["components"][0].get("index_checksum").is_none());
        assert_eq!(
            cond["components"][1]["index_checksum"],
            read_condition(&outs[1]).unwrap()["index_checksum"]
        );
        // 바이트: run_sha256 이 없는 옛 조건 파일.
        let runs = copy_with("old", &g_bytes, &|cond| {
            cond.as_object_mut().unwrap().remove("run_sha256");
        });
        assert!(error_of(&runs, 100).contains("run_sha256 이 없다"));
        // tag: 다른 조건의 run 에 이 조건 파일을 붙였다.
        let retagged = String::from_utf8(g_bytes.clone())
            .unwrap()
            .replace("hapax-core-g-k1_0.9-b_0.4", "hapax-core-g-k1_1.2-b_0.75");
        let sha = sha256_hex(retagged.as_bytes());
        let runs = copy_with("retagged", retagged.as_bytes(), &|cond| {
            cond["run_sha256"] = json!(sha);
        });
        assert!(error_of(&runs, 100).contains("tag 열"));
        // 깊이: k 10 run 은 depth 100 RRF 에 넣지 않는다. depth 10 이면 된다.
        let shallow = tmp.join("runs/g-k10.run");
        notes_core_search(
            &base,
            &NotesSearchArgs {
                arm: Arm::G,
                layout: Layout::Single,
                text: Text::Full,
                k1: 0.9,
                b: Some(0.4),
                field_b: Vec::new(),
                field_w: Vec::new(),
                delta: None,
                topics: &topics,
                k: 10,
                out: &shallow,
            },
        )
        .unwrap();
        let runs = [shallow, outs[1].clone()];
        assert!(error_of(&runs, 100).contains("얕다"));
        fuse(&runs, 10, false, &tmp.join("runs/rrf-d10.run")).unwrap();
        // 질의: 다른 질의 파일로 만든 run 은 --allow-ragged 로만 합친다.
        let topics2 = tmp.join("topics2.tsv");
        fs::write(&topics2, "q1\t재무 제표\nq2\t무궁화\n").unwrap();
        let m2 = tmp.join("runs/m-topics2.run");
        notes_core_search(
            &base,
            &NotesSearchArgs {
                arm: Arm::M,
                layout: Layout::Single,
                text: Text::Full,
                k1: 0.9,
                b: Some(0.4),
                field_b: Vec::new(),
                field_w: Vec::new(),
                delta: None,
                topics: &topics2,
                k: 100,
                out: &m2,
            },
        )
        .unwrap();
        let runs = [outs[0].clone(), m2];
        assert!(error_of(&runs, 100).contains("질의 파일이 다르다"));
        let ragged = tmp.join("runs/rrf-ragged.run");
        assert_eq!(fuse(&runs, 100, true, &ragged).unwrap()["ragged"], true);
        let cond = read_condition(&ragged).unwrap();
        assert_eq!(
            (&cond["topics_sha256"], &cond["queries"]),
            (&Value::Null, &Value::Null)
        );
        assert_eq!(cond["components"][1]["queries"], 2);

        // pool: 조건 파일의 run_sha256 과 RRF 의 구성 sha256, run 의 질의 파일과 --topics 를 대조한다.
        let corpus_now = format!("notes:{fingerprint}");
        let topics_sha = sha256_file(&topics).unwrap();
        let pool_records = |runs: &[PathBuf]| pool_run_records(runs, &corpus_now, &topics_sha);
        let pool_error = |runs: &[PathBuf]| format!("{:#}", pool_records(runs).unwrap_err());
        let all = [outs[0].clone(), outs[1].clone(), fused.clone()];
        let records = pool_records(&all).unwrap();
        assert_eq!(records.len(), 3);
        assert_eq!(records[2]["sha256"], sha256_file(&fused).unwrap());
        // 구성 run 이 같은 호출에 없으면 대조하지 않는다.
        pool_records(&[outs[1].clone(), fused.clone()]).unwrap();
        // 색인 checksum 칸이 있는 조건 파일과 없는 옛 조건 파일을 같이 받는다(run 끼리 그 칸을 견주지 않는다).
        let mut with_old = pre_w5.clone();
        with_old.extend([fused_pre_w5.clone(), fused.clone()]);
        assert_eq!(pool_records(&with_old).unwrap().len(), 4);
        // 질의 파일: 질의 수·qid 는 같고 글만 고친 질의 파일로 만든 run 은 받지 않는다(notes-fuse 는 이미 멈춘다).
        let edited = tmp.join("topics-edited.tsv");
        fs::write(
            &edited,
            "q1\t재무 제표\nq2\t무궁화 꽃\nq3\t검색 엔진 bm25\n",
        )
        .unwrap();
        let g_edited = tmp.join("runs/g-edited.run");
        notes_core_search(
            &base,
            &NotesSearchArgs {
                arm: Arm::G,
                layout: Layout::Single,
                text: Text::Full,
                k1: 0.9,
                b: Some(0.4),
                field_b: Vec::new(),
                field_w: Vec::new(),
                delta: None,
                topics: &edited,
                k: 100,
                out: &g_edited,
            },
        )
        .unwrap();
        let error = pool_error(&[g_edited.clone(), outs[1].clone()]);
        assert!(
            error.contains("g-edited.run 는 다른 질의 파일") && error.contains(&topics_sha[..16]),
            "{error}"
        );
        // 그 질의 파일로 pool 을 만들면 받는다.
        let edited_sha = sha256_file(&edited).unwrap();
        pool_run_records(std::slice::from_ref(&g_edited), &corpus_now, &edited_sha).unwrap();
        // 고친 질의 파일로 만든 run 끼리 합친 RRF 도 받지 않는다.
        let m_edited = tmp.join("runs/m-edited.run");
        notes_core_search(
            &base,
            &NotesSearchArgs {
                arm: Arm::M,
                layout: Layout::Single,
                text: Text::Full,
                k1: 0.9,
                b: Some(0.4),
                field_b: Vec::new(),
                field_w: Vec::new(),
                delta: None,
                topics: &edited,
                k: 100,
                out: &m_edited,
            },
        )
        .unwrap();
        let rrf_edited = tmp.join("runs/rrf-edited.run");
        fuse(&[g_edited, m_edited], 100, false, &rrf_edited).unwrap();
        assert!(pool_error(&[rrf_edited]).contains("rrf-edited.run 는 다른 질의 파일"));
        // ragged RRF run(topics_sha256 null)은 구성 run 마다 견준다: 질의 2개 파일로 만든 구성 run 에서 멈춘다.
        let error = pool_error(std::slice::from_ref(&ragged));
        assert!(
            error.contains("구성 run m-topics2.run 은 다른 질의 파일"),
            "{error}"
        );
        // run_sha256·topics_sha256 이 없는 옛 조건 파일(tantivy run 등)은 지금처럼 받는다.
        let old = tmp.join("runs/tantivy.run");
        fs::write(&old, "q1 Q0 nx 1 1.5 tantivy-m\n").unwrap();
        fs::write(
            crate::run_condition_path(&old),
            json!({ "condition": { "variant": "m", "analyzer": "x", "corpus": corpus_now }, "k": 10 })
                .to_string(),
        )
        .unwrap();
        pool_records(&[old.clone(), fused.clone()]).unwrap();
        // 조건 파일을 쓴 뒤 바뀐 run 은 받지 않는다.
        let changed = tmp.join("runs/changed.run");
        assert!(pool_error(&[changed]).contains("바뀌었다"));
        // RRF 를 만든 뒤 구성 run 을 다른 θ 로 같은 이름에 다시 만들면, 옛 RRF 와 같이 넣지 않는다.
        notes_core_search(
            &base,
            &NotesSearchArgs {
                arm: Arm::G,
                layout: Layout::Single,
                text: Text::Full,
                k1: 1.2,
                b: Some(0.75),
                field_b: Vec::new(),
                field_w: Vec::new(),
                delta: None,
                topics: &topics,
                k: 100,
                out: &outs[0],
            },
        )
        .unwrap();
        assert!(pool_error(&all).contains("구성 run"));
        // 이름을 바꾼 사본이라도 조건이 같으면 대조한다: 바이트가 같으면 통과, 다르면 멈춘다.
        let renamed = tmp.join("runs/m-renamed.run");
        fs::copy(&outs[1], &renamed).unwrap();
        fs::copy(
            crate::run_condition_path(&outs[1]),
            crate::run_condition_path(&renamed),
        )
        .unwrap();
        pool_records(&[renamed.clone(), fused.clone()]).unwrap();
        let m_cond = read_condition(&renamed).unwrap();
        fs::write(&renamed, "q1 Q0 nx 1 1 hapax-x\n").unwrap();
        let mut cond = m_cond.clone();
        cond["run_sha256"] = json!(sha256_file(&renamed).unwrap());
        fs::write(crate::run_condition_path(&renamed), cond.to_string()).unwrap();
        assert!(pool_error(&[renamed, fused.clone()]).contains("구성 run"));
        // 다시 만든 G run 으로는 RRF 를 다시 만들 수 있다.
        fuse(&outs, 100, false, &fused).unwrap();
        pool_records(&all).unwrap();

        // 사본이 바뀌면: 옛 색인으로 검색하지 않고, 옛 run 을 합치지 않는다.
        fs::write(root.join("새.md"), "새 노트\n").unwrap();
        notes::write_snapshot(&base, &notes::read(&config).unwrap()).unwrap();
        let error = notes_core_search(
            &base,
            &NotesSearchArgs {
                arm: Arm::G,
                layout: Layout::Single,
                text: Text::Full,
                k1: 0.9,
                b: Some(0.4),
                field_b: Vec::new(),
                field_w: Vec::new(),
                delta: None,
                topics: &topics,
                k: 10,
                out: &tmp.join("runs/stale.run"),
            },
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("다른 사본"), "{error:#}");
        let error = fuse(&outs, 100, false, &tmp.join("runs/stale-rrf.run")).unwrap_err();
        assert!(format!("{error:#}").contains("다른 사본"), "{error:#}");
        fs::remove_dir_all(&tmp).unwrap();
    }

    /// `--delta`: 주면 run 이름·tag·조건 파일에 δ 가 들어가고, 빼면 조건 파일의 칸이 그 전과 같다.
    #[test]
    fn notes_core_search_records_delta_only_when_given() {
        let tmp = std::env::temp_dir().join(format!("hapax-arms-delta-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let root = tmp.join("notes");
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("검색.md"),
            "# 검색 엔진\nBM25 로 노트를 찾는다.\n",
        )
        .unwrap();
        fs::write(
            root.join("긴.md"),
            format!("# 긴 글\n{}검색\n", "낱말 ".repeat(200)),
        )
        .unwrap();
        let config =
            CorpusConfig::from_json(&json!({ "name": "synthetic", "root": root }).to_string())
                .unwrap();
        let base = crate::notes_dir(&tmp.join("cache"), &config);
        notes::write_snapshot(&base, &notes::read(&config).unwrap()).unwrap();
        let topics = tmp.join("topics.tsv");
        fs::write(&topics, "q1\t검색 엔진\nq2\t낱말\n").unwrap();
        notes_core_index(&base, Arm::M, Layout::Single, Text::Full, 1, false).unwrap();
        let search = |delta: Option<f64>, out: &Path| {
            notes_core_search(
                &base,
                &NotesSearchArgs {
                    arm: Arm::M,
                    layout: Layout::Single,
                    text: Text::Full,
                    k1: 0.9,
                    b: Some(0.4),
                    field_b: Vec::new(),
                    field_w: Vec::new(),
                    delta,
                    topics: &topics,
                    k: 100,
                    out,
                },
            )
        };
        let keys = |cond: &Value| -> Vec<String> {
            let mut keys: Vec<String> = cond.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            keys
        };

        let bm25 = tmp.join("runs/bm25.run");
        let report = search(None, &bm25).unwrap();
        assert!(report.get("delta").is_none() && report.get("scorer").is_none());
        let cond = read_condition(&bm25).unwrap();
        assert_eq!(
            keys(&cond),
            [
                "arm",
                "b",
                "condition",
                "engine",
                "index_checksum",
                "k",
                "k1",
                "queries",
                "run_sha256",
                "topics_sha256"
            ]
        );
        assert_eq!(cond["condition"]["variant"], "core-m-k1_0.9-b_0.4");
        assert!(
            fs::read_to_string(&bm25)
                .unwrap()
                .lines()
                .all(|line| line.ends_with(" hapax-core-m-k1_0.9-b_0.4"))
        );

        let plus = tmp.join("runs/plus.run");
        let report = search(Some(1.0), &plus).unwrap();
        assert_eq!(
            (&report["scorer"], &report["delta"]),
            (&json!("bm25+"), &json!(1.0))
        );
        let cond = read_condition(&plus).unwrap();
        assert_eq!(cond["condition"]["variant"], "core-m-k1_0.9-b_0.4-delta_1");
        assert_eq!(
            (&cond["scorer"], &cond["delta"]),
            (&json!("bm25+"), &json!(1.0))
        );
        let text = fs::read_to_string(&plus).unwrap();
        assert!(
            text.lines()
                .all(|line| line.ends_with(" hapax-core-m-k1_0.9-b_0.4-delta_1"))
        );
        // 같은 문서가 맞고 점수만 커진다(단어가 있는 문서마다 c_t·idf·δ).
        let (a, b) = (
            Run::from_path(&bm25).unwrap(),
            Run::from_path(&plus).unwrap(),
        );
        for qid in ["q1", "q2"] {
            let mut x = a.ranking(qid).to_vec();
            let mut y = b.ranking(qid).to_vec();
            x.sort();
            y.sort();
            assert_eq!(x, y, "{qid}");
        }
        // 다른 조건이라 같이 합칠 수 있다.
        let fused = tmp.join("runs/rrf.run");
        notes_fuse(
            &base,
            &NotesFuseArgs {
                runs: &[bm25, plus],
                rrf_k: 60,
                depth: 100,
                k: 100,
                allow_ragged: false,
                out: &fused,
            },
        )
        .unwrap();
        assert_eq!(
            read_condition(&fused).unwrap()["condition"]["variant"],
            "rrf-k60-d100(core-m-k1_0.9-b_0.4+core-m-k1_0.9-b_0.4-delta_1)"
        );
        // 받지 않는 δ 는 run 을 쓰기 전에 멈춘다.
        let bad = tmp.join("runs/bad.run");
        let error = search(Some(-1.0), &bad).unwrap_err();
        assert!(format!("{error:#}").contains("0 이상"), "{error:#}");
        assert!(!bad.exists());
        // 사본·색인을 읽기 전에 본다: 없는 폴더여도 δ 오류가 먼저 난다.
        let error = notes_core_search(
            &tmp.join("nowhere"),
            &NotesSearchArgs {
                arm: Arm::M,
                layout: Layout::Single,
                text: Text::Full,
                k1: 0.9,
                b: Some(0.4),
                field_b: Vec::new(),
                field_w: Vec::new(),
                delta: Some(f64::INFINITY),
                topics: &topics,
                k: 100,
                out: &bad,
            },
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("0 이상"), "{error:#}");
        fs::remove_dir_all(&tmp).unwrap();
    }

    /// `core-tune` 은 격자 점을 색인을 열기 전에 본다(PR #22 fix 보고): 없는 데이터 폴더여도 격자 오류가 먼저 난다.
    #[test]
    fn core_tune_checks_the_grid_before_opening_the_index() {
        let nowhere =
            std::env::temp_dir().join(format!("hapax-arms-tune-nowhere-{}", std::process::id()));
        assert!(!nowhere.exists());
        let tune = |k1: Vec<f64>, b: Vec<f64>| {
            let args = TuneArgs {
                arm: Arm::M,
                split: Split::Train,
                k1,
                b,
                k: 100,
                threads: 1,
            };
            format!("{:#}", core_tune(&nowhere, &args).unwrap_err())
        };
        let error = tune(vec![0.9, 1.2], vec![0.4, 1.5]);
        assert!(error.contains("b 1.5"), "{error}");
        let error = tune(vec![-1.0], vec![0.4]);
        assert!(error.contains("k1"), "{error}");
        let error = tune(Vec::new(), vec![0.4]);
        assert!(error.contains("격자가 비었다"), "{error}");
        // 격자가 맞으면 그다음에야 색인을 찾는다.
        let error = tune(vec![0.9], vec![0.4]);
        assert!(error.contains("core-m.idx"), "{error}");
    }

    /// A1(`--text no-title`): 노트 색인 글에서 첫 줄(파일 이름)만 뗀다. 색인 파일·헤더 지문·variant·조건 파일이
    /// A0 와 갈린다.
    #[test]
    fn notes_no_title_index_drops_the_file_name_line() {
        let tmp = std::env::temp_dir().join(format!("hapax-arms-notitle-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let root = tmp.join("notes");
        fs::create_dir_all(root.join("모음")).unwrap();
        fs::write(root.join("모음/무궁화.md"), "꽃이 피었습니다\n둘째 줄 꽃\n").unwrap();
        fs::write(root.join("장미.md"), "# 장미\n가시가 있는 꽃\n").unwrap();
        let config =
            CorpusConfig::from_json(&json!({ "name": "synthetic", "root": root }).to_string())
                .unwrap();
        let base = crate::notes_dir(&tmp.join("cache"), &config);
        let fingerprint = notes::write_snapshot(&base, &notes::read(&config).unwrap()).unwrap();
        let full = notes_core_index(&base, Arm::Ws, Layout::Single, Text::Full, 1, false).unwrap();
        assert!(full.get("text").is_none());
        let a1 = notes_core_index(&base, Arm::Ws, Layout::Single, Text::NoTitle, 1, false).unwrap();
        assert_eq!(a1["text"], "no-title");
        assert!(
            a1["index"]
                .as_str()
                .unwrap()
                .ends_with("core-ws-notitle.idx")
        );
        let full_index = Index::open(&notes_index_path(&base, Arm::Ws, Layout::Single)).unwrap();
        let a1_index = Index::open(&notes_index_path_with(
            &base,
            Arm::Ws,
            Layout::Single,
            Text::NoTitle,
        ))
        .unwrap();
        // 파일 이름에만 있는 단어(무궁화)는 A1 에 없고, 본문 단어는 그대로다. H1(# 장미)은 본문이라 남는다.
        assert!(full_index.term("무궁화").unwrap().is_some());
        assert!(a1_index.term("무궁화").unwrap().is_none());
        assert_eq!(a1_index.term("장미").unwrap().unwrap().df, 1);
        assert_eq!(
            a1_index.term("꽃").unwrap().unwrap().df,
            full_index.term("꽃").unwrap().unwrap().df
        );
        assert_eq!(a1_index.num_docs(), full_index.num_docs());
        // 문서마다 줄어든 길이 = 파일 이름 줄의 토큰 수(무궁화 1, 장미 1).
        assert_eq!(full_index.total_tokens() - a1_index.total_tokens(), 2);
        // A1 지문의 고정값(탐침 출력 "X", "", "Y\nX" 가 들어간다).
        assert_eq!(
            hex(&notes_corpus_bytes(&"00".repeat(32), Text::NoTitle).unwrap()),
            "8a5cc895b6a0c669a91a64fa6e699846fc8d646e2bee30554ece46fe5d015955"
        );
        // 헤더 지문: A1 은 사본 sha256 이 아니다.
        assert_eq!(
            full_index.header().corpus,
            snapshot_bytes(&fingerprint).unwrap()
        );
        assert_ne!(a1_index.header().corpus, full_index.header().corpus);
        // run: variant·tag·조건 파일이 A1 을 드러낸다.
        let topics = tmp.join("topics.tsv");
        fs::write(&topics, "q1\t꽃\nq2\t무궁화\n").unwrap();
        let search = |text, out: &Path| {
            notes_core_search(
                &base,
                &NotesSearchArgs {
                    arm: Arm::Ws,
                    layout: Layout::Single,
                    text,
                    k1: 0.9,
                    b: Some(0.4),
                    field_b: Vec::new(),
                    field_w: Vec::new(),
                    delta: None,
                    topics: &topics,
                    k: 10,
                    out,
                },
            )
        };
        let a1_run = tmp.join("runs/a1.run");
        let report = search(Text::NoTitle, &a1_run).unwrap();
        assert_eq!(report["text"], "no-title");
        let cond = read_condition(&a1_run).unwrap();
        assert_eq!(cond["condition"]["variant"], "core-ws-notitle-k1_0.9-b_0.4");
        assert_eq!(cond["text"], "no-title");
        assert_eq!(cond["condition"]["corpus"], format!("notes:{fingerprint}"));
        assert!(
            fs::read_to_string(&a1_run)
                .unwrap()
                .lines()
                .all(|line| line.ends_with(" hapax-core-ws-notitle-k1_0.9-b_0.4"))
        );
        let run = Run::from_path(&a1_run).unwrap();
        assert!(
            run.ranking("q2").is_empty(),
            "A1 은 파일 이름 단어로 찾지 못한다"
        );
        let a0_run = tmp.join("runs/a0.run");
        search(Text::Full, &a0_run).unwrap();
        assert_eq!(
            Run::from_path(&a0_run).unwrap().ranking("q2"),
            [notes::docid("모음/무궁화.md")]
        );
        assert!(read_condition(&a0_run).unwrap().get("text").is_none());
        // 두 run 은 조건이 달라 같이 합칠 수 있고, 풀에도 같이 들어간다(같은 사본).
        notes_fuse(
            &base,
            &NotesFuseArgs {
                runs: &[a0_run.clone(), a1_run.clone()],
                rrf_k: 60,
                depth: 10,
                k: 10,
                allow_ragged: false,
                out: &tmp.join("runs/rrf.run"),
            },
        )
        .unwrap();
        // A1 색인 파일을 A0 자리에 두면 헤더 지문이 달라 멈춘다.
        fs::copy(
            notes_index_path_with(&base, Arm::Ws, Layout::Single, Text::NoTitle),
            notes_index_path(&base, Arm::Ws, Layout::Single),
        )
        .unwrap();
        let error = format!("{:#}", search(Text::Full, &a0_run).unwrap_err());
        assert!(error.contains("색인 글 규칙"), "{error}");
        // A1 은 판 1 에만.
        let error = format!(
            "{:#}",
            notes_core_index(&base, Arm::Ws, Layout::Note, Text::NoTitle, 1, false).unwrap_err()
        );
        assert!(error.contains("--layout single"), "{error}");
        fs::remove_dir_all(&tmp).unwrap();
    }

    /// MIRACL 쪽 RRF: run 파일 둘과 질의별 지연으로 합친 run 과 합계 지연을 낸다.
    #[test]
    fn core_fuse_writes_the_run_and_sums_latencies() {
        let tmp = std::env::temp_dir().join(format!("hapax-arms-fuse-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let a = tmp.join("a.run");
        let b = tmp.join("b.run");
        fs::write(&a, "q1 Q0 d1 1 3.0 a\nq1 Q0 d2 2 2.0 a\nq2 Q0 d9 1 1.0 a\n").unwrap();
        fs::write(&b, "q1 Q0 d2 1 5.0 b\nq1 Q0 d3 2 4.0 b\n").unwrap();
        let la = tmp.join("a.lat.tsv");
        let lb = tmp.join("b.lat.tsv");
        write_latencies(&la, &[("q1", 2.0), ("q2", 4.0)]).unwrap();
        write_latencies(&lb, &[("q1", 10.0), ("q2", 20.0)]).unwrap();
        let out = tmp.join("rrf.run");
        let runs = [a, b];
        let latencies = [la, lb];
        let fuse = |allow_ragged: bool| {
            core_fuse(&FuseArgs {
                runs: &runs,
                latencies: &latencies,
                rrf_k: 60,
                depth: 100,
                k: 100,
                allow_ragged,
                out: &out,
            })
        };
        // b 에는 q2 가 없다: 질의 집합이 다르면 --allow-ragged 없이는 합치지 않는다.
        let error = fuse(false).unwrap_err().to_string();
        assert!(
            error.contains("--allow-ragged") && error.contains("q2"),
            "{error}"
        );
        assert!(!out.exists());
        let report = fuse(true).unwrap();
        assert_eq!(report["queries"], 2);
        assert_eq!(report["ragged_queries"], 1);
        let total = report["total"]["max_ms"].as_f64().unwrap();
        assert!((24.0..25.0).contains(&total), "{total}");
        let run = Run::from_path(&out).unwrap();
        // d2: 1/62 + 1/61 > d1: 1/61 > d3: 1/62.
        assert_eq!(run.ranking("q1"), ["d2", "d1", "d3"]);
        assert_eq!(run.ranking("q2"), ["d9"]);
        // 지연 파일의 질의가 모자라면 오류다.
        write_latencies(&latencies[1], &[("q1", 10.0)]).unwrap();
        let error = fuse(true).unwrap_err();
        assert!(error.to_string().contains("q2"), "{error}");
        // 질의 집합이 같으면 그냥 합친다.
        fs::write(&runs[1], "q1 Q0 d2 1 5.0 b\nq2 Q0 d3 1 4.0 b\n").unwrap();
        write_latencies(&latencies[1], &[("q1", 10.0), ("q2", 20.0)]).unwrap();
        assert_eq!(fuse(false).unwrap()["ragged_queries"], 0);
        fs::remove_dir_all(&tmp).unwrap();
    }
}
