//! hapax 엔진(`hapax-core`)으로 MIRACL-ko 를 색인·검색하고, oracle 과 대조한다.
//!
//! 문서 글과 순서는 tantivy 베이스라인과 같다([`miracl::read_corpus`] — `제목\n본문`, 매니페스트 순서).
//! 색인은 `$CACHE/miracl-ko/core-<arm>.idx` 하나다.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use hapax_core::analysis::{Analyzer, Arm, hex};
use hapax_core::index::{self, Index};
use hapax_core::oracle::Oracle;
use hapax_core::search::{Bm25, Bm25Plus, Hit, Scorer, Searcher, group_terms};
use serde_json::{Value, json};
use sha2::Digest as _;

use crate::baseline::Hits;
use crate::miracl::{self, Split};

/// MIRACL 입력 열(매니페스트 순서의 (docid, `제목\n본문`))의 sha256. 매니페스트와 문서 구성 규칙이 정하면 정해지는
/// 값이라 [`miracl::corpus_fingerprint`] 와 짝으로 고정한다. `core-search` 는 말뭉치를 다시 읽지 않고 이 값으로
/// 색인이 지금 말뭉치에서 나온 것인지 본다.
///
/// 매니페스트나 `compose`(문서 글 만들기)를 바꾸면 첫 값이 바뀌어 거른다(`core-index` 가 새 입력 값을 알린다).
/// `read_corpus` 의 다른 변경(읽는 JSON 필드, 행 거르기, 정규화 등)은 두 값 어디에도 들어가지 않아 **거르지 못한다**.
/// 그런 변경 뒤에는 `core-index` 를 다시 돌려야 한다(`core-oracle-check` 의 (N, Σ dl) 대조가 대부분 잡는다).
const MIRACL_INPUT: (&str, &str) = (
    "b4a6455fac7784d70c48161a36f26fd8b2c4215b8ed5b255ba5e66e86070aacb",
    "2441b4f49608c89e8b66907ea769a52ee97b99cff6a785b4ba2ae68f2c55121b",
);

/// 한 번에 분석하는 문서 수(oracle).
const BATCH: usize = 16_384;

pub fn index_path(data: &Path, arm: Arm) -> PathBuf {
    data.join(format!("core-{}.idx", arm.name()))
}

fn expected_input() -> Result<&'static str> {
    let corpus = miracl::corpus_fingerprint()?;
    ensure!(
        corpus == MIRACL_INPUT.0,
        "말뭉치 fingerprint {corpus} 가 고정값 {} 과 다르다 — core-index 를 다시 돌리고 MIRACL_INPUT 을 고쳐라",
        MIRACL_INPUT.0
    );
    Ok(MIRACL_INPUT.1)
}

/// 색인이 지금 분석기·지금 말뭉치에서 나온 것인지 본다.
pub(crate) fn check_index(index: &Index, analyzer: &Analyzer) -> Result<()> {
    index::ensure_header(index.header(), analyzer.arm(), &analyzer.fingerprint()?)?;
    let corpus = hex(&index.header().corpus);
    let expected = expected_input()?;
    ensure!(
        corpus == expected,
        "색인의 말뭉치 fingerprint {corpus} 가 MIRACL 입력 열 {expected} 과 다르다 — core-index 를 다시 돌려라"
    );
    Ok(())
}

/// `core-index`: 색인을 만들고, 다시 열어 불변조건을 확인한다.
pub fn core_index(data: &Path, arm: Arm, threads: usize) -> Result<Value> {
    miracl::verify(data)?;
    let start = Instant::now();
    let passages = miracl::read_corpus(data)?;
    let load_secs = start.elapsed().as_secs_f64();
    eprintln!("말뭉치 {}개 적재 {load_secs:.1}s", passages.len());
    let analyzer = Analyzer::new(arm)?;
    let docs: Vec<(&str, &str)> = passages
        .iter()
        .map(|p| (p.docid.as_str(), p.text.as_str()))
        .collect();
    let path = index_path(data, arm);
    let mut builder = index::Builder::new(&analyzer, threads)?;
    builder.add(&docs)?;
    // 입력 열이 고정값과 다르면 쓰기 전에 멈춘다. 그래야 쓰던 색인이 남는다.
    let input = hex(&builder.corpus_fingerprint());
    let expected = expected_input().with_context(|| {
        format!(
            "이번 입력 열 sha256 은 {input} 이다. {} 는 건드리지 않았다",
            path.display()
        )
    })?;
    ensure!(
        input == expected,
        "입력 열 sha256 {input} 이 고정값 {expected} 과 다르다 — `compose` 를 바꿨으면 MIRACL_INPUT 을 고쳐라. \
         {} 는 건드리지 않았다",
        path.display()
    );
    let stats = builder.write(&path)?;
    eprintln!(
        "색인 {} ({} B, 빌드 {:.1}s + 쓰기 {:.1}s)",
        path.display(),
        stats.bytes.total,
        stats.times.build_secs,
        stats.times.write_secs
    );
    let start = Instant::now();
    let index = Index::open(&path)?;
    let open_secs = start.elapsed().as_secs_f64();
    let start = Instant::now();
    let report = index.check_invariants()?;
    let check_secs = start.elapsed().as_secs_f64();
    Ok(json!({
        "build": stats,
        "load_secs": load_secs,
        "open_secs": open_secs,
        "invariants": report,
        "check_secs": check_secs,
    }))
}

/// tantivy 의 1바이트 길이 양자화(fieldnorm id)를 거친 길이.
fn tantivy_length(dl: u32) -> u32 {
    use tantivy::fieldnorm::FieldNormReader;
    FieldNormReader::id_to_fieldnorm(FieldNormReader::fieldnorm_to_id(dl))
}

/// 엔진 명령의 채점: `delta` 가 없으면 BM25, 있으면 그 δ 의 BM25+ 다.
pub(crate) fn scorer(k1: f64, b: f64, delta: Option<f64>) -> Result<Scorer> {
    let bm25 = Bm25::new(k1, b)?;
    Ok(match delta {
        None => Scorer::Bm25(bm25),
        Some(delta) => Scorer::Bm25Plus(Bm25Plus::new(bm25, delta)?),
    })
}

/// 엔진 run 의 조건 이름 `core-<팔>-k1_<k1>-b_<b>`. BM25+ 면 `-delta_<δ>` 를 붙인다(δ 를 주지 않은 run 의 이름은
/// 그 전과 같다). δ 는 [`Bm25Plus::new`] 가 정리한 값(−0 → 0)이다.
pub(crate) fn variant(arm: Arm, scorer: Scorer) -> String {
    let Bm25 { k1, b } = scorer.bm25();
    let mut name = format!("core-{}-k1_{k1}-b_{b}", arm.name());
    if let Some(delta) = scorer.delta() {
        name.push_str(&format!("-delta_{delta}"));
    }
    name
}

pub struct SearchArgs {
    pub arm: Arm,
    pub split: Split,
    pub k1: f64,
    pub b: f64,
    /// BM25+ 의 δ(없으면 BM25)
    pub delta: Option<f64>,
    pub k: usize,
    pub out: Option<PathBuf>,
    /// 실험: 채점 길이를 tantivy 처럼 1바이트로 양자화한다
    pub tantivy_lengths: bool,
    /// 질의별 지연(ms, 둘째 바퀴)을 쓸 파일(qid 탭 ms). RRF 지연을 구성 팔의 합으로 낼 때 쓴다
    pub latencies: Option<PathBuf>,
}

/// `core-search`: 질의를 돌려 TREC run 을 쓴다. 지연은 단일 스레드에서 질의 분석 + 검색 + 외부 id 회수를
/// 잰다. 같은 질의 묶음을 한 번 돌려 데운 뒤 두 번째 바퀴만 남긴다(베이스라인 `search` 와 같은 방식).
pub fn core_search(cache: &Path, data: &Path, args: &SearchArgs) -> Result<Value> {
    ensure!(args.k >= 1, "k 는 1 이상이어야 한다");
    // 매개변수는 색인을 열기 전에 본다(잘못된 값이면 곧바로 멈춘다).
    let scorer = scorer(args.k1, args.b, args.delta)?;
    let analyzer = Analyzer::new(args.arm)?;
    let path = index_path(data, args.arm);
    let start = Instant::now();
    let index = Index::open(&path)?;
    let open_secs = start.elapsed().as_secs_f64();
    check_index(&index, &analyzer)?;
    let mut searcher = if args.tantivy_lengths {
        Searcher::with_lengths(&index, scorer, tantivy_length)
    } else {
        Searcher::new(&index, scorer)
    };
    let topics = miracl::read_topics(data, args.split)?;

    let mut results: Vec<(String, Hits)> = Vec::with_capacity(topics.len());
    let mut latencies = Vec::with_capacity(topics.len());
    let mut postings = Vec::with_capacity(topics.len());
    let mut total_terms = 0usize;
    let mut empty_queries = 0usize;
    for round in 0..2 {
        for (qid, query) in &topics {
            let start = Instant::now();
            let terms = analyzer.terms(query)?;
            let hits = searcher
                .search(&terms, args.k)?
                .into_iter()
                .map(|hit| Ok((index.external_id(hit.doc)?.to_owned(), hit.score)))
                .collect::<Result<Hits>>()?;
            let elapsed = start.elapsed().as_secs_f64() * 1e3;
            if round == 1 {
                // 채점한 포스팅 수(질의 단어 df 의 합, 중복 단어는 한 번) — 잰 시간 밖에서 센다.
                let mut scored = 0u64;
                for query in group_terms(&terms) {
                    scored += index.term(query.term)?.map_or(0, |p| u64::from(p.df));
                }
                postings.push(scored as f64);
                latencies.push(elapsed);
                total_terms += terms.len();
                empty_queries += usize::from(terms.is_empty());
                results.push((qid.clone(), hits));
            }
        }
    }
    if let Some(path) = &args.latencies {
        let rows: Vec<(&str, f64)> = results
            .iter()
            .map(|(qid, _)| qid.as_str())
            .zip(latencies.iter().copied())
            .collect();
        crate::arms::write_latencies(path, &rows)?;
    }
    latencies.sort_unstable_by(f64::total_cmp);
    let postings_mean = postings.iter().sum::<f64>() / postings.len().max(1) as f64;
    postings.sort_unstable_by(f64::total_cmp);

    let variant = format!(
        "{}{}",
        variant(args.arm, scorer),
        if args.tantivy_lengths { "-tlen" } else { "" }
    );
    let out = args.out.clone().unwrap_or_else(|| {
        cache
            .join("runs")
            .join(format!("miracl-ko-{}-{variant}.run", args.split.name()))
    });
    crate::write_run(&out, &format!("hapax-{variant}"), &results)?;
    let run_sha256 = format!("{:x}", sha2::Sha256::digest(std::fs::read(&out)?));
    eprintln!(
        "run {} — 평가: hapax-eval eval --qrels {} --run {}",
        out.display(),
        miracl::qrels_path(data, args.split).display(),
        out.display()
    );
    let mut stats = json!({
        "arm": args.arm.name(),
        "split": args.split.name(),
        "k1": args.k1,
        "b": args.b,
        "k": args.k,
        "tantivy_lengths": args.tantivy_lengths,
        "queries": topics.len(),
        "mean_terms": total_terms as f64 / topics.len().max(1) as f64,
        "empty_queries": empty_queries,
        "p50_ms": hapax_eval::stats::quantile_sorted(&latencies, 0.50),
        "p95_ms": hapax_eval::stats::quantile_sorted(&latencies, 0.95),
        "max_ms": latencies.last().copied().unwrap_or(f64::NAN),
        "postings_mean": postings_mean,
        "postings_p50": hapax_eval::stats::quantile_sorted(&postings, 0.50),
        "postings_p95": hapax_eval::stats::quantile_sorted(&postings, 0.95),
        "open_secs": open_secs,
        "index_bytes": index.size(),
        "run": out.display().to_string(),
        "run_sha256": run_sha256,
    });
    add_scorer(&mut stats, scorer);
    Ok(stats)
}

/// BM25+ 면 JSON 객체에 `scorer`·`delta` 를 더한다. BM25 면 그대로 둔다(δ 를 주지 않은 출력은 그 전과 같다).
pub(crate) fn add_scorer(object: &mut Value, scorer: Scorer) {
    if let (Some(delta), Some(map)) = (scorer.delta(), object.as_object_mut()) {
        map.insert("scorer".to_owned(), json!(scorer.name()));
        map.insert("delta".to_owned(), json!(delta));
    }
}

pub struct OracleArgs {
    pub arm: Arm,
    pub splits: Vec<Split>,
    /// 앞에서부터 이만큼(0 이면 전부)
    pub queries: usize,
    pub k: usize,
    pub params: Vec<(f64, f64)>,
    /// BM25+ 의 δ(없으면 BM25). 모든 (k1, b) 에 같이 쓴다
    pub delta: Option<f64>,
    pub threads: usize,
}

/// `core-oracle-check`: 엔진 top-k 와 oracle top-k 가 (docid, 점수 비트)까지 같은지 본다. 다르면 첫 어긋남을
/// 보이고 실패한다. oracle 은 색인 파일을 쓰지 않고 말뭉치를 다시 분석해 질의 단어의 tf·df·dl 을 센다.
pub fn core_oracle_check(data: &Path, args: &OracleArgs) -> Result<Value> {
    ensure!(args.k >= 1, "k 는 1 이상이어야 한다");
    // 모든 (k1, b)·δ 를 색인을 열고 oracle 을 만들기(말뭉치 재분석, 1분 남짓) 전에 본다.
    let scorers = args
        .params
        .iter()
        .map(|&(k1, b)| scorer(k1, b, args.delta))
        .collect::<Result<Vec<_>>>()?;
    let analyzer = Analyzer::new(args.arm)?;
    let index = Index::open(&index_path(data, args.arm))?;
    check_index(&index, &analyzer)?;

    let mut topics = Vec::new();
    let mut by_split = serde_json::Map::new();
    for &split in &args.splits {
        let mut list = miracl::read_topics(data, split)?;
        if args.queries > 0 {
            list.truncate(args.queries - topics.len().min(args.queries));
        }
        by_split.insert(split.name().to_owned(), json!(list.len()));
        topics.extend(list);
    }
    if args.queries > 0 && topics.len() < args.queries {
        eprintln!(
            "질의 {}개를 원했지만 고른 분할에 {}개뿐이다 — 있는 것만 쓴다",
            args.queries,
            topics.len()
        );
    }
    let queries: Vec<(String, Vec<String>)> = topics
        .iter()
        .map(|(qid, text)| Ok((qid.clone(), analyzer.terms(text)?)))
        .collect::<Result<_>>()?;
    let keep: HashSet<String> = queries
        .iter()
        .flat_map(|(_, t)| t.iter().cloned())
        .collect();

    let start = Instant::now();
    let passages = miracl::read_corpus(data)?;
    let mut oracle = Oracle::new(Some(keep.clone()));
    for batch in passages.chunks(BATCH) {
        let texts: Vec<&str> = batch.iter().map(|p| p.text.as_str()).collect();
        for tokens in analyzer.tokens_batch(&texts, args.threads)? {
            oracle.add_doc(&tokens);
        }
    }
    drop(passages);
    let oracle_build_secs = start.elapsed().as_secs_f64();
    ensure!(
        oracle.num_docs() == index.num_docs() && oracle.total_tokens() == index.total_tokens(),
        "oracle 의 (N, Σ dl) = ({}, {}) 가 색인의 ({}, {}) 와 다르다",
        oracle.num_docs(),
        oracle.total_tokens(),
        index.num_docs(),
        index.total_tokens()
    );
    for term in &keep {
        let df = index.term(term)?.map_or(0, |p| p.df);
        ensure!(
            df == oracle.df(term),
            "단어 {term:?} 의 df 가 색인 {df}, oracle {} 로 다르다",
            oracle.df(term)
        );
    }

    let mut checks = Vec::new();
    for &scorer in &scorers {
        let Bm25 { k1, b } = scorer.bm25();
        let start = Instant::now();
        let mut searcher = Searcher::new(&index, scorer);
        let engine: Vec<Vec<Hit>> = queries
            .iter()
            .map(|(_, terms)| searcher.search(terms, args.k))
            .collect::<Result<_>>()?;
        let engine_secs = start.elapsed().as_secs_f64();
        let start = Instant::now();
        // oracle 은 k+1 개를 구해 k 번째와 k+1 번째가 같은 점수인지(경계 동점)도 센다.
        let mut expected = oracle_search_all(
            &oracle,
            &queries,
            scorer,
            args.k.saturating_add(1),
            args.threads,
        )?;
        let oracle_secs = start.elapsed().as_secs_f64();
        let mut hits = 0usize;
        let mut full = 0usize;
        let mut tied_boundary = 0usize;
        for (((qid, _), engine), expected) in queries.iter().zip(&engine).zip(&mut expected) {
            // 상위 k 경계에 동점이 걸쳐 있으면 동점 규칙(docid 오름차순)까지 맞아야 같다.
            tied_boundary += usize::from(
                expected.len() > args.k
                    && expected[args.k - 1].score.to_bits() == expected[args.k].score.to_bits(),
            );
            expected.truncate(args.k);
            if let Some(message) = first_difference(&index, engine, expected)? {
                bail!("({}) 질의 {qid}: {message}", describe(scorer));
            }
            hits += engine.len();
            full += usize::from(engine.len() == args.k);
        }
        let mut check = json!({
            "k1": k1,
            "b": b,
            "queries": queries.len(),
            "identical": queries.len(),
            "hits": hits,
            "queries_with_k_hits": full,
            "queries_with_tie_at_k": tied_boundary,
            "engine_secs": engine_secs,
            "oracle_secs": oracle_secs,
        });
        add_scorer(&mut check, scorer);
        checks.push(check);
        eprintln!(
            "({}) 질의 {}개 모두 같다 — hit {hits}개(docid·점수 비트)",
            describe(scorer),
            queries.len()
        );
    }
    Ok(json!({
        "arm": args.arm.name(),
        "k": args.k,
        "queries": by_split,
        "docs": index.num_docs(),
        "total_tokens": index.total_tokens(),
        "query_terms": keep.len(),
        "oracle_build_secs": oracle_build_secs,
        "checks": checks,
    }))
}

/// `--k1`·`--b` 를 짝짓는다. 둘 다 없으면 (1.2, 0.75) 하나다. 하나만 주거나 개수가 다르면 오류다
/// (기본값과 조용히 짝짓지 않는다).
pub fn param_pairs(k1: &[f64], b: &[f64]) -> Result<Vec<(f64, f64)>> {
    match (k1.is_empty(), b.is_empty()) {
        (true, true) => Ok(vec![(1.2, 0.75)]),
        (false, false) => {
            ensure!(
                k1.len() == b.len(),
                "--k1 {}개와 --b {}개는 짝이 맞아야 한다",
                k1.len(),
                b.len()
            );
            Ok(k1.iter().copied().zip(b.iter().copied()).collect())
        }
        _ => bail!("--k1 과 --b 는 둘 다 주거나 둘 다 빼야 한다(둘 다 빼면 (1.2, 0.75))"),
    }
}

/// 사람이 읽는 매개변수: `k1 0.9, b 0.4`(BM25), `k1 0.9, b 0.4, δ 1`(BM25+).
fn describe(scorer: Scorer) -> String {
    let Bm25 { k1, b } = scorer.bm25();
    match scorer.delta() {
        None => format!("k1 {k1}, b {b}"),
        Some(delta) => format!("k1 {k1}, b {b}, δ {delta}"),
    }
}

fn oracle_search_all(
    oracle: &Oracle,
    queries: &[(String, Vec<String>)],
    scorer: Scorer,
    k: usize,
    threads: usize,
) -> Result<Vec<Vec<Hit>>> {
    let chunk = queries.len().div_ceil(threads.max(1)).max(1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = queries
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .map(|(_, terms)| oracle.search(terms, scorer, k))
                        .collect::<Result<Vec<_>>>()
                })
            })
            .collect();
        let mut out = Vec::with_capacity(queries.len());
        for handle in handles {
            out.extend(
                handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("oracle 스레드가 panic 했다"))??,
            );
        }
        Ok(out)
    })
}

fn first_difference(index: &Index, engine: &[Hit], expected: &[Hit]) -> Result<Option<String>> {
    let describe = |hit: Option<&Hit>| -> Result<String> {
        Ok(match hit {
            Some(hit) => format!(
                "{} (docid {}, 점수 {} = {:#018x})",
                index.external_id(hit.doc)?,
                hit.doc,
                hit.score,
                hit.score.to_bits()
            ),
            None => "없음".to_owned(),
        })
    };
    for rank in 0..engine.len().max(expected.len()) {
        let (a, b) = (engine.get(rank), expected.get(rank));
        let same = match (a, b) {
            (Some(a), Some(b)) => a.doc == b.doc && a.score.to_bits() == b.score.to_bits(),
            _ => false,
        };
        if !same {
            return Ok(Some(format!(
                "{}위가 다르다 — 엔진 {}, oracle {} (엔진 {}개, oracle {}개)",
                rank + 1,
                describe(a)?,
                describe(b)?,
                engine.len(),
                expected.len()
            )));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> Index {
        let analyzer = Analyzer::new(Arm::Ws).unwrap();
        let docs = [("a", "x y"), ("b", "y z"), ("c", "z x")];
        Index::from_bytes(index::build_bytes(&analyzer, &docs, 1).unwrap()).unwrap()
    }

    fn hits(list: &[(u32, f64)]) -> Vec<Hit> {
        list.iter()
            .map(|&(doc, score)| Hit { doc, score })
            .collect()
    }

    #[test]
    fn first_difference_catches_order_ulp_and_length() {
        let index = index();
        let expected = hits(&[(0, 2.0), (1, 1.5), (2, 1.0)]);
        assert_eq!(
            first_difference(&index, &expected, &expected).unwrap(),
            None
        );

        // 순서만 다르다: 같은 hit 집합, 2·3위가 바뀌었다.
        let swapped = hits(&[(0, 2.0), (2, 1.0), (1, 1.5)]);
        let message = first_difference(&index, &swapped, &expected)
            .unwrap()
            .unwrap();
        assert!(message.starts_with("2위가 다르다"), "{message}");

        // 점수 비트가 1 ulp 다르다: docid·순서는 같다.
        let mut ulp = expected.clone();
        ulp[1].score = f64::from_bits(ulp[1].score.to_bits() + 1);
        assert_ne!(ulp[1].score, expected[1].score);
        let message = first_difference(&index, &ulp, &expected).unwrap().unwrap();
        assert!(message.starts_with("2위가 다르다"), "{message}");

        // 길이가 다르다: 앞은 모두 같고 한쪽이 짧다.
        let short = &expected[..2];
        let message = first_difference(&index, short, &expected).unwrap().unwrap();
        assert!(
            message.starts_with("3위가 다르다") && message.contains("엔진 없음"),
            "{message}"
        );
        let message = first_difference(&index, &expected, short).unwrap().unwrap();
        assert!(message.contains("oracle 없음"), "{message}");
    }

    #[test]
    fn delta_names_the_run_only_when_given() {
        let name = |arm, k1, b, delta| variant(arm, scorer(k1, b, delta).unwrap());
        // δ 를 주지 않으면 이름은 그 전과 같다.
        assert_eq!(name(Arm::M, 0.9, 0.4, None), "core-m-k1_0.9-b_0.4");
        assert_eq!(
            name(Arm::MMixed, 1.2, 0.75, None),
            "core-m-mixed-k1_1.2-b_0.75"
        );
        assert_eq!(
            name(Arm::M, 0.9, 0.4, Some(1.0)),
            "core-m-k1_0.9-b_0.4-delta_1"
        );
        assert_eq!(
            name(Arm::G, 0.9, 0.4, Some(0.25)),
            "core-g-k1_0.9-b_0.4-delta_0.25"
        );
        assert_eq!(
            name(Arm::M, 0.9, 0.4, Some(-0.0)),
            "core-m-k1_0.9-b_0.4-delta_0"
        );

        assert_eq!(
            scorer(0.9, 0.4, None).unwrap(),
            Scorer::Bm25(Bm25::new(0.9, 0.4).unwrap())
        );
        let plus = scorer(0.9, 0.4, Some(1.0)).unwrap();
        assert_eq!((plus.name(), plus.delta()), ("bm25+", Some(1.0)));
        for bad in [-1.0, f64::NAN, f64::INFINITY] {
            assert!(scorer(0.9, 0.4, Some(bad)).is_err(), "{bad}");
        }
        assert_eq!(describe(plus), "k1 0.9, b 0.4, δ 1");

        let mut object = json!({ "k1": 0.9 });
        add_scorer(&mut object, scorer(0.9, 0.4, None).unwrap());
        assert_eq!(object, json!({ "k1": 0.9 }));
        add_scorer(&mut object, plus);
        assert_eq!(
            object,
            json!({ "k1": 0.9, "scorer": "bm25+", "delta": 1.0 })
        );
    }

    /// 잘못된 δ·(k1, b) 는 색인·말뭉치를 건드리기 전에 멈춘다: 없는 데이터 폴더여도 매개변수 오류가 먼저 난다.
    #[test]
    fn bad_parameters_stop_before_the_index_is_opened() {
        let nowhere =
            std::env::temp_dir().join(format!("hapax-engine-nowhere-{}", std::process::id()));
        assert!(!nowhere.exists());
        let oracle = |params: Vec<(f64, f64)>, delta| {
            let args = OracleArgs {
                arm: Arm::M,
                splits: vec![Split::Dev],
                queries: 0,
                k: 100,
                params,
                delta,
                threads: 1,
            };
            format!("{:#}", core_oracle_check(&nowhere, &args).unwrap_err())
        };
        let error = oracle(vec![(1.2, 0.75), (0.9, 0.4)], Some(1e7));
        assert!(error.contains("0 이상"), "{error}");
        // 둘째 쌍만 잘못돼도 첫 쌍을 대조하기 전에 멈춘다.
        let error = oracle(vec![(0.9, 0.4), (0.9, 1.5)], None);
        assert!(error.contains("b 1.5"), "{error}");
        let args = SearchArgs {
            arm: Arm::M,
            split: Split::Dev,
            k1: 0.9,
            b: 0.4,
            delta: Some(f64::NAN),
            k: 100,
            out: None,
            tantivy_lengths: false,
            latencies: None,
        };
        let error = format!("{:#}", core_search(&nowhere, &nowhere, &args).unwrap_err());
        assert!(error.contains("0 이상"), "{error}");
    }

    #[test]
    fn k1_and_b_must_come_in_pairs() {
        assert_eq!(param_pairs(&[], &[]).unwrap(), [(1.2, 0.75)]);
        assert_eq!(
            param_pairs(&[1.2, 0.9], &[0.75, 0.4]).unwrap(),
            [(1.2, 0.75), (0.9, 0.4)]
        );
        assert!(param_pairs(&[0.9], &[]).is_err(), "--k1 만 주면 오류");
        assert!(param_pairs(&[], &[0.4]).is_err(), "--b 만 주면 오류");
        assert!(
            param_pairs(&[1.2, 0.9], &[0.75]).is_err(),
            "개수가 다르면 오류"
        );
    }
}
