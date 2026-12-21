//! hapax 엔진(`hapax-core`)으로 MIRACL-ko 를 색인·검색하고, oracle 과 대조한다.
//!
//! 문서 글과 순서는 tantivy 베이스라인과 같다([`miracl::read_corpus`] — `제목\n본문`, 매니페스트 순서).
//! 색인은 `$CACHE/miracl-ko/core-<arm>.idx`(layout `single`)와 필드 색인 `core-<arm>-<layout>.idx` 다. 지금 코드가
//! 쓰는 색인은 둘 다 형식 판 3 이고, 판 3 전에 만든 판 1·2 색인도 그대로 읽는다.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use hapax_core::analysis::{Analyzer, Arm, hex};
use hapax_core::fields::{FieldTokens, Layout};
use hapax_core::index::{self, Index};
use hapax_core::oracle::Oracle;
use hapax_core::search::{Bm25, Bm25F, Bm25Plus, Hit, Scorer, Searcher, Strategy, group_terms};
use rayon::prelude::*;
use serde_json::{Value, json};

use crate::ab_mcp::sha256_file;
use crate::baseline::{Condition, Hits};
use crate::miracl::{self, Split};
use crate::prune_check::{add_strategy, route_counts};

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

/// [`MIRACL_INPUT`] 의 A1(`--text no-title`, 본문만) 짝: ([`miracl::corpus_fingerprint_with`], 입력 열 sha256).
const MIRACL_INPUT_NO_TITLE: (&str, &str) = (
    "2dffbba924ae6deff9bbe7856a5f7dd12d6e79caa8db6ca3f19d828362b8e64b",
    "6030d6a809954f81e9c0c142c8839db4a447a776e936d8f6d290ba4b8de4d36b",
);

/// 색인 글 규칙. `full` 은 지금 색인 글(노트 `파일 이름\n본문`, MIRACL `title\ntext`)이고, `no-title` 은 제목 줄을
/// 뺀 글이다(설계안 3.1 의 A1). 노트는 [`hapax_core::corpus::file_text`](첫 줄이 파일 이름일 때만 뗀다), MIRACL 은
/// `text` 만이다. `no-title` 은 layout `single` 에만 쓴다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum Text {
    #[default]
    Full,
    NoTitle,
}

impl Text {
    pub fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::NoTitle => "no-title",
        }
    }

    /// 색인 파일 이름·variant 에 붙이는 조각. `full` 은 빈 글이다(그 전 이름 그대로).
    pub fn tag(self) -> &'static str {
        match self {
            Self::Full => "",
            Self::NoTitle => "-notitle",
        }
    }

    /// `no-title` 은 layout `single` 에만 쓴다(제목 줄을 뺀 글에서 첫 줄을 title 로 나누면 뜻이 없다).
    pub fn check_layout(self, layout: Layout) -> Result<()> {
        ensure!(
            self == Self::Full || layout == Layout::Single,
            "--text {} 는 --layout single 에만 쓴다(A1 은 BM25 single 색인이다)",
            self.name()
        );
        Ok(())
    }
}

/// JSON 객체에 `text` 를 더한다(`full` 이면 그대로 둔다 — 그 전 출력과 같다).
pub(crate) fn add_text(object: &mut Value, text: Text) {
    if text != Text::Full
        && let Some(map) = object.as_object_mut()
    {
        map.insert("text".to_owned(), json!(text.name()));
    }
}

/// 한 번에 분석하는 문서 수(oracle).
const BATCH: usize = 16_384;

/// run 조건 파일(`<run>.cond.json`)에서 그 run 을 낸 색인의 헤더 checksum 칸 이름(`core-tune` 출력의 `inputs` 와 같은
/// 이름). hapax 엔진 색인으로 낸 run(`core-search`·`notes-core-search`)만 이 칸이 있다. 이 칸을 쓰기 전(W5 전)의
/// 조건 파일에는 없으므로 읽는 쪽은 없어도 받는다. 팔마다 색인이 다른 것이 정상이라 run 끼리 같아야 한다고 보지 않는다.
pub(crate) const INDEX_CHECKSUM: &str = "index_checksum";

/// 색인 헤더의 checksum(64자 hex, `sha256(파일[0..8] ‖ 파일[40..])`). 파일을 다시 해시하지 않고 헤더 칸을 쓴다 —
/// [`Index::open`]([`Index::from_bytes`])이 열 때 이 칸을 파일 바이트에서 다시 계산한 값과 견주고, 다르면 열지
/// 않으므로 연 색인의 이 값은 이미 확인된 것이다.
pub(crate) fn index_checksum(index: &Index) -> String {
    hex(&index.header().checksum)
}

/// 색인 경로. `single` 은 `core-<arm>.idx` 그대로이고, 필드 색인은 `core-<arm>-<layout>.idx` 라 single 과
/// 섞이지 않는다.
pub fn index_path(data: &Path, arm: Arm, layout: Layout) -> PathBuf {
    data.join(index_file(arm, layout))
}

/// 색인 글 규칙까지 받는 [`index_path`]. `no-title` 은 `core-<arm>-notitle.idx` 다.
pub fn index_path_with(data: &Path, arm: Arm, layout: Layout, text: Text) -> PathBuf {
    data.join(index_file_with(arm, layout, text))
}

/// 색인 파일 이름([`index_path_with`]). `full` 은 [`index_file`] 그대로다.
pub fn index_file_with(arm: Arm, layout: Layout, text: Text) -> String {
    match text {
        Text::Full => index_file(arm, layout),
        Text::NoTitle => format!("core-{}{}.idx", arm.name(), text.tag()),
    }
}

/// 색인 파일 이름([`index_path`]).
pub fn index_file(arm: Arm, layout: Layout) -> String {
    match layout {
        Layout::Single => format!("core-{}.idx", arm.name()),
        _ => format!("core-{}-{}.idx", arm.name(), layout.name()),
    }
}

fn expected_input_with(text: Text) -> Result<&'static str> {
    let pinned = match text {
        Text::Full => MIRACL_INPUT,
        Text::NoTitle => MIRACL_INPUT_NO_TITLE,
    };
    let corpus = miracl::corpus_fingerprint_with(text)?;
    ensure!(
        corpus == pinned.0,
        "말뭉치 fingerprint({}) {corpus} 가 고정값 {} 과 다르다 — core-index 를 다시 돌리고 MIRACL_INPUT 을 고쳐라",
        text.name(),
        pinned.0
    );
    Ok(pinned.1)
}

/// 색인이 지금 분석기·지금 layout 규칙·지금 말뭉치에서 나온 것인지 본다.
pub(crate) fn check_index(index: &Index, analyzer: &Analyzer, layout: Layout) -> Result<()> {
    check_index_with(index, analyzer, layout, Text::Full)
}

/// 색인 글 규칙까지 보는 [`check_index`]. A1 색인의 말뭉치 fingerprint 는 본문만의 입력 열이라 `full` 과 다르다.
pub(crate) fn check_index_with(
    index: &Index,
    analyzer: &Analyzer,
    layout: Layout,
    text: Text,
) -> Result<()> {
    index::ensure_header(index.header(), analyzer.arm(), &analyzer.fingerprint()?)?;
    index::ensure_layout(index.header(), layout)?;
    let corpus = hex(&index.header().corpus);
    let expected = expected_input_with(text)?;
    ensure!(
        corpus == expected,
        "색인의 말뭉치 fingerprint {corpus} 가 MIRACL 입력 열({}) {expected} 과 다르다 — core-index 를 다시 돌려라",
        text.name()
    );
    Ok(())
}

/// `core-index`: 색인을 만들고, 다시 열어 불변조건을 확인한다. `layout` 이 `single` 이 아니면 필드 색인이다.
/// `compare_single` 이면 같은 분석기의 single 색인과 문서 블록·위치 블록·문서 길이·id 를 견준다(I-3). `text` 가
/// `no-title` 이면 본문만 색인한다(A1, `core-<arm>-notitle.idx`).
pub fn core_index(
    data: &Path,
    arm: Arm,
    layout: Layout,
    text: Text,
    threads: usize,
    compare_single: bool,
) -> Result<Value> {
    ensure!(
        !(compare_single && layout == Layout::Single),
        "--compare-single 은 필드 색인(--layout first-line·note)에만 쓴다 — single 은 자기 자신과 견주게 된다"
    );
    text.check_layout(layout)?;
    miracl::verify(data)?;
    let start = Instant::now();
    let passages = miracl::read_corpus_with(data, text)?;
    let load_secs = start.elapsed().as_secs_f64();
    eprintln!("말뭉치 {}개 적재 {load_secs:.1}s", passages.len());
    let analyzer = Analyzer::new(arm)?;
    let docs: Vec<(&str, &str)> = passages
        .iter()
        .map(|p| (p.docid.as_str(), p.text.as_str()))
        .collect();
    let path = index_path_with(data, arm, layout, text);
    let mut builder = index::Builder::new(&analyzer, threads)?.with_layout(layout)?;
    builder.add(&docs)?;
    // 입력 열이 고정값과 다르면 쓰기 전에 멈춘다. 그래야 쓰던 색인이 남는다.
    let input = hex(&builder.corpus_fingerprint());
    let expected = expected_input_with(text).with_context(|| {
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
    let mut out = json!({
        "build": stats,
        "load_secs": load_secs,
        "open_secs": open_secs,
        "invariants": report,
        "check_secs": check_secs,
    });
    add_text(&mut out, text);
    add_field_sizes(&mut out, &report);
    if compare_single {
        let single = Index::open(&index_path(data, arm, Layout::Single))?;
        check_index(&single, &analyzer, Layout::Single)?;
        out["i3"] = compare_blocks(&single, &index)?;
    }
    Ok(out)
}

/// 필드 색인이면 필드 블록 부호화의 크기 견줌을 더한다. F = 2(`first-line`)의 필드 블록은 본문 밖 필드가 하나라
/// 있음 표지(mask 비트)가 늘 1 이다. 그 비트를 tf 1 표지로 쓰면(지금 부호화) tf_0 = 1 인 항목마다 tf 바이트 하나를
/// 아낀다. `mask_and_tf` 는 설계안 그대로(mask 비트 + tf 를 늘 적는) 부호화의 크기다.
pub(crate) fn add_field_sizes(out: &mut Value, report: &index::InvariantReport) {
    let (Some(fields), Some(field_blocks)) = (&report.fields, report.bytes.field_blocks) else {
        return;
    };
    if fields.tf_one.len() == 1 {
        out["field_block_encodings"] = json!({
            "tf_one_flag": field_blocks,
            "mask_and_tf": field_blocks + fields.tf_one[0],
            "entries": fields.entries,
            "tf_one_entries": fields.tf_one[0],
        });
    }
}

/// I-3: 필드 색인 `fields` 의 단어마다 문서 블록·위치 블록 바이트, df 가 single 색인 `single` 과 같고, 단어 집합·N·Σ dl·
/// 문서 길이·외부 id 도 같은지 본다. 다르면 첫 어긋남으로 실패한다.
pub(crate) fn compare_blocks(single: &Index, fields: &Index) -> Result<Value> {
    ensure!(
        single.num_terms() == fields.num_terms()
            && single.num_docs() == fields.num_docs()
            && single.total_tokens() == fields.total_tokens(),
        "단어 수·N·Σ dl 이 다르다: single ({}, {}, {}), 필드 ({}, {}, {})",
        single.num_terms(),
        single.num_docs(),
        single.total_tokens(),
        fields.num_terms(),
        fields.num_docs(),
        fields.total_tokens()
    );
    let mut terms = 0u64;
    let mut doc_bytes = 0u64;
    let mut position_bytes = 0u64;
    fields.for_each_term(|term, postings| {
        let text = String::from_utf8_lossy(term);
        let other = single
            .term(&text)?
            .with_context(|| format!("single 색인에 단어 {text:?} 가 없다"))?;
        ensure!(postings.df == other.df, "단어 {text:?} 의 df 가 다르다");
        ensure!(
            postings.doc_block() == other.doc_block(),
            "단어 {text:?} 의 문서 블록이 다르다"
        );
        let (a, b) = (postings.position_block()?, other.position_block()?);
        ensure!(a == b, "단어 {text:?} 의 위치 블록이 다르다");
        terms += 1;
        doc_bytes += postings.doc_block().len() as u64;
        position_bytes += a.len() as u64;
        Ok(())
    })?;
    for doc in 0..single.num_docs() {
        ensure!(
            single.doc_len(doc)? == fields.doc_len(doc)?
                && single.external_id(doc)? == fields.external_id(doc)?,
            "문서 {doc} 의 길이·id 가 다르다"
        );
    }
    Ok(json!({
        "terms": terms,
        "docs": single.num_docs(),
        "doc_block_bytes": doc_bytes,
        "position_block_bytes": position_bytes,
        "identical": true,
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

/// BM25F(+) 채점: 필드 번호 순 `b`·`w`(layout 의 필드 수만큼), `delta` 가 있으면 BM25F+.
pub(crate) fn fields_scorer(
    layout: Layout,
    k1: f64,
    b: &[f64],
    w: &[f64],
    delta: Option<f64>,
) -> Result<Scorer> {
    let params = Bm25F::new(layout, k1, b, w)?;
    Ok(match delta {
        None => params.into(),
        Some(delta) => params.with_delta(delta)?.into(),
    })
}

/// 명령행의 채점 인자로 채점을 고른다. `field_b`·`field_w` 를 주면 BM25F(+)(`b` 는 주지 않는다), 아니면 BM25(+)
/// (`b` 가 있어야 한다).
pub(crate) fn pick_scorer(
    layout: Layout,
    k1: f64,
    b: Option<f64>,
    field_b: &[f64],
    field_w: &[f64],
    delta: Option<f64>,
) -> Result<Scorer> {
    match (field_b.is_empty() && field_w.is_empty(), b) {
        (true, Some(b)) => scorer(k1, b, delta),
        (true, None) => bail!("--b 를 주거나(BM25) --field-b·--field-w 를 줘야 한다(BM25F)"),
        (false, Some(_)) => bail!("BM25F(--field-b·--field-w)에는 --b 를 주지 않는다"),
        (false, None) => fields_scorer(layout, k1, field_b, field_w, delta),
    }
}

/// 쉼표로 나눈 수 목록(`0.5,0.4`).
pub fn parse_list(text: &str) -> Result<Vec<f64>> {
    text.split(',')
        .map(|part| {
            part.trim()
                .parse::<f64>()
                .with_context(|| format!("{part:?} 는 수가 아니다({text:?})"))
        })
        .collect()
}

/// 엔진 run 의 조건 이름 `core-<팔>-<채점 이름 조각>`([`Scorer::label`]). BM25 는 `core-<팔>-k1_<k1>-b_<b>`, BM25+ 면
/// `-delta_<δ>` 를 붙인다(δ 를 주지 않은 run 의 이름은 그 전과 같다). δ 는 [`Bm25Plus::new`] 가 정리한 값(−0 → 0)이다.
/// BM25F 는 `core-<팔>-bm25f_<layout>-k1_<k1>-b_<b…>-w_<w…>[-delta_<δ>]` 다.
#[cfg(test)]
pub(crate) fn variant(arm: Arm, scorer: Scorer) -> String {
    variant_with(arm, Text::Full, scorer)
}

/// 색인 글 규칙까지 넣은 [`variant`]: `no-title`(A1)은 `core-<팔>-notitle-<채점 이름 조각>` 이다. `full` 은 그 전
/// 이름 그대로다.
pub(crate) fn variant_with(arm: Arm, text: Text, scorer: Scorer) -> String {
    format!("core-{}{}-{}", arm.name(), text.tag(), scorer.label())
}

pub struct SearchArgs {
    pub arm: Arm,
    /// 색인의 layout
    pub layout: Layout,
    /// 색인 글 규칙(`no-title` 이면 A1 색인 `core-<arm>-notitle.idx`)
    pub text: Text,
    pub split: Split,
    pub k1: f64,
    /// BM25(+) 의 b. BM25F 면 `None`
    pub b: Option<f64>,
    /// BM25F 의 필드별 b·w(필드 번호 순). 비었으면 BM25(+)
    pub field_b: Vec<f64>,
    pub field_w: Vec<f64>,
    /// BM25+ 의 δ(없으면 BM25)
    pub delta: Option<f64>,
    pub k: usize,
    pub out: Option<PathBuf>,
    /// 실험: 채점 길이를 tantivy 처럼 1바이트로 양자화한다
    pub tantivy_lengths: bool,
    /// 질의별 지연(ms, 둘째 바퀴)을 쓸 파일(qid 탭 ms). RRF 지연을 구성 팔의 합으로 낼 때 쓴다
    pub latencies: Option<PathBuf>,
    /// 검색 전략(결과는 같다)
    pub strategy: Strategy,
}

/// `core-search`: 질의를 돌려 TREC run 을 쓴다. 지연은 단일 스레드에서 질의 분석 + 검색 + 외부 id 회수를
/// 잰다. 같은 질의 묶음을 한 번 돌려 데운 뒤 두 번째 바퀴만 남긴다(베이스라인 `search` 와 같은 방식).
pub fn core_search(cache: &Path, data: &Path, args: &SearchArgs) -> Result<Value> {
    ensure!(args.k >= 1, "k 는 1 이상이어야 한다");
    // 매개변수는 색인을 열기 전에 본다(잘못된 값이면 곧바로 멈춘다).
    let scorer = pick_scorer(
        args.layout,
        args.k1,
        args.b,
        &args.field_b,
        &args.field_w,
        args.delta,
    )?;
    ensure!(
        !(args.tantivy_lengths && scorer.fields().is_some()),
        "--tantivy-lengths 는 BM25(+) 만 받는다"
    );
    args.text.check_layout(args.layout)?;
    let analyzer = Analyzer::new(args.arm)?;
    let path = index_path_with(data, args.arm, args.layout, args.text);
    let start = Instant::now();
    let index = Index::open(&path)?;
    let open_secs = start.elapsed().as_secs_f64();
    check_index_with(&index, &analyzer, args.layout, args.text)?;
    let mut searcher = if args.tantivy_lengths {
        Searcher::with_lengths(&index, scorer, tantivy_length)
    } else {
        Searcher::try_new(&index, scorer)?
    }
    .with_strategy(args.strategy);
    let topics_sha256 = sha256_file(&miracl::topics_path(data, args.split))?;
    let topics = miracl::read_topics(data, args.split)?;

    let mut results: Vec<(String, Hits)> = Vec::with_capacity(topics.len());
    let mut latencies = Vec::with_capacity(topics.len());
    let mut postings = Vec::with_capacity(topics.len());
    let mut total_terms = 0usize;
    let mut empty_queries = 0usize;
    let mut routes = Vec::with_capacity(topics.len());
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
                routes.push(searcher.last_stats().route);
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
        variant_with(args.arm, args.text, scorer),
        if args.tantivy_lengths { "-tlen" } else { "" }
    );
    // 필드 색인에서 낸 BM25(+) run 은 tag 가 single run 과 같다(I-4 로 바이트를 견준다). 기본 파일 이름에만 색인의
    // layout 을 붙여 single run 을 덮지 않게 한다.
    let on_layout = match (args.layout, scorer.fields()) {
        (Layout::Single, _) | (_, Some(_)) => String::new(),
        (layout, None) => format!("-on_{}", layout.name()),
    };
    // 전략은 run 바이트를 바꾸지 않는다(tag 그대로). 기본 파일 이름에만 붙여 전수 run 을 덮지 않게 한다.
    let on_strategy = match args.strategy {
        Strategy::Exhaustive => String::new(),
        strategy => format!("-s_{}", strategy.name()),
    };
    let out = args.out.clone().unwrap_or_else(|| {
        cache.join("runs").join(format!(
            "miracl-ko-{}-{variant}{on_layout}{on_strategy}.run",
            args.split.name()
        ))
    });
    crate::write_run(&out, &format!("hapax-{variant}"), &results)?;
    let run_sha256 = sha256_file(&out)?;
    let cond = miracl_condition(
        &MiraclRun {
            args,
            scorer,
            variant: &variant,
            analysis: &analyzer.fingerprint()?,
            index: &index,
            queries: topics.len(),
        },
        &run_sha256,
        &topics_sha256,
    )?;
    std::fs::write(
        crate::run_condition_path(&out),
        serde_json::to_string_pretty(&cond)?,
    )?;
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
    add_layout(&mut stats, args.layout);
    add_text(&mut stats, args.text);
    add_scorer(&mut stats, scorer);
    add_strategy(&mut stats, args.strategy);
    if args.strategy != Strategy::Exhaustive {
        stats["routes"] = json!(route_counts(routes));
    }
    Ok(stats)
}

/// `core-search` 한 번의 조건([`miracl_condition`] 의 입력).
struct MiraclRun<'a> {
    args: &'a SearchArgs,
    scorer: Scorer,
    /// run 의 variant(tag 는 `hapax-<variant>`)
    variant: &'a str,
    /// 분석 fingerprint
    analysis: &'a [u8; 32],
    index: &'a Index,
    queries: usize,
}

/// `core-search` 가 run 옆에 쓰는 조건 파일(`<run>.cond.json`). 이름·꼴은 노트 `notes-core-search` 와 같다:
/// `condition`(variant·분석 fingerprint·말뭉치), `k`, `engine`, `arm`, `k1`·`b`, `run_sha256`, `topics_sha256`·
/// `queries`, `index_checksum`, 그리고 기본값이 아닐 때만 `layout`·`text`·`scorer`(·`delta`·`field_b`·`field_w`).
/// MIRACL 이라 `split` 이 더 있고, `--tantivy-lengths` 면 `tantivy_lengths: true` 가 든다.
///
/// `condition.corpus` 는 MIRACL 말뭉치 지문([`miracl::corpus_fingerprint`] — tantivy 기준선 색인의 `corpus` 와 같은
/// 값)이고 색인 글 규칙(`--text`)과 상관없이 같다. 노트 조건 파일이 A0·A1 모두 같은 사본(`notes:<sha256>`)을 적는 것과
/// 같은 뜻이다(같은 문서 모음, variant·`text` 로 갈린다). 색인 자체는 `index_checksum` 이 가리킨다.
fn miracl_condition(run: &MiraclRun<'_>, run_sha256: &str, topics_sha256: &str) -> Result<Value> {
    let args = run.args;
    let condition = Condition {
        variant: run.variant.to_owned(),
        analyzer: hex(run.analysis),
        corpus: miracl::corpus_fingerprint()?,
    };
    let mut cond = json!({
        "condition": condition,
        "k": args.k,
        "engine": crate::arms::ENGINE,
        "arm": args.arm.name(),
        "split": args.split.name(),
        "k1": args.k1,
        "b": args.b,
        "run_sha256": run_sha256,
        "topics_sha256": topics_sha256,
        "queries": run.queries,
        INDEX_CHECKSUM: index_checksum(run.index),
    });
    if args.tantivy_lengths {
        cond["tantivy_lengths"] = json!(true);
    }
    add_layout(&mut cond, args.layout);
    add_text(&mut cond, args.text);
    add_scorer(&mut cond, run.scorer);
    add_strategy(&mut cond, args.strategy);
    Ok(cond)
}

/// 색인 layout 이 `single` 이 아니면 JSON 객체에 `layout` 을 더한다(single 색인의 출력은 그 전과 같다).
pub(crate) fn add_layout(object: &mut Value, layout: Layout) {
    if layout != Layout::Single
        && let Some(map) = object.as_object_mut()
    {
        map.insert("layout".to_owned(), json!(layout.name()));
    }
}

/// BM25+ 면 JSON 객체에 `scorer`·`delta` 를 더한다. BM25F(+) 면 `scorer`·`field_b`·`field_w`(·`delta`)를 더하고
/// 쓰지 않는 `b` 칸을 뺀다. BM25 면 그대로 둔다(δ 를 주지 않은 출력은 그 전과 같다).
pub(crate) fn add_scorer(object: &mut Value, scorer: Scorer) {
    let Some(map) = object.as_object_mut() else {
        return;
    };
    if let Some(params) = scorer.fields() {
        map.remove("b");
        map.insert("scorer".to_owned(), json!(scorer.name()));
        map.insert("field_b".to_owned(), json!(params.b()));
        map.insert("field_w".to_owned(), json!(params.w()));
        if let Some(delta) = scorer.delta() {
            map.insert("delta".to_owned(), json!(delta));
        }
    } else if let Some(delta) = scorer.delta() {
        map.insert("scorer".to_owned(), json!(scorer.name()));
        map.insert("delta".to_owned(), json!(delta));
    }
}

/// BM25F 의 (k1, 필드별 b, 필드별 w).
pub type FieldParams = (f64, Vec<f64>, Vec<f64>);

pub struct OracleArgs {
    pub arm: Arm,
    /// 색인의 layout. `single` 이 아니면 oracle 도 필드마다 센다
    pub layout: Layout,
    /// BM25F 의 (k1, 필드별 b, 필드별 w). 비었으면 `params` 의 BM25(+) 다
    pub fields: Vec<FieldParams>,
    pub splits: Vec<Split>,
    /// 앞에서부터 이만큼(0 이면 전부)
    pub queries: usize,
    pub k: usize,
    pub params: Vec<(f64, f64)>,
    /// BM25+ 의 δ(없으면 BM25). 모든 (k1, b) 에 같이 쓴다
    pub delta: Option<f64>,
    pub threads: usize,
    /// 엔진의 검색 전략(oracle 은 늘 전수)
    pub strategy: Strategy,
}

/// `core-oracle-check`: 엔진 top-k 와 oracle top-k 가 (docid, 점수 비트)까지 같은지 본다. 다르면 첫 어긋남을
/// 보이고 실패한다. oracle 은 색인 파일을 쓰지 않고 말뭉치를 다시 분석해 질의 단어의 tf·df·dl 을 센다.
pub fn core_oracle_check(data: &Path, args: &OracleArgs) -> Result<Value> {
    ensure!(args.k >= 1, "k 는 1 이상이어야 한다");
    // 모든 (k1, b)·δ 를 색인을 열고 oracle 을 만들기(말뭉치 재분석, 1분 남짓) 전에 본다.
    let scorers = if args.fields.is_empty() {
        args.params
            .iter()
            .map(|&(k1, b)| scorer(k1, b, args.delta))
            .collect::<Result<Vec<_>>>()?
    } else {
        args.fields
            .iter()
            .map(|(k1, b, w)| fields_scorer(args.layout, *k1, b, w, args.delta))
            .collect::<Result<Vec<_>>>()?
    };
    let analyzer = Analyzer::new(args.arm)?;
    let index = Index::open(&index_path(data, args.arm, args.layout))?;
    check_index(&index, &analyzer, args.layout)?;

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
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(args.threads.max(1))
        .build()
        .context("분석 스레드를 만들지 못했다")?;
    for batch in passages.chunks(BATCH) {
        let texts: Vec<&str> = batch.iter().map(|p| p.text.as_str()).collect();
        if args.layout == Layout::Single {
            for tokens in analyzer.tokens_batch(&texts, args.threads)? {
                oracle.add_doc(&tokens);
            }
        } else {
            // 필드 색인: 필드마다 tf_f·len_f 를 토큰에서 바로 센다(엔진은 필드 블록·필드 길이 표를 읽는다).
            let fields: Vec<FieldTokens> = pool.install(|| {
                texts
                    .par_iter()
                    .map(|text| args.layout.tokens(&analyzer, text))
                    .collect::<Result<_>>()
            })?;
            for doc in &fields {
                oracle.add_doc(doc);
            }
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
        let start = Instant::now();
        let mut searcher = Searcher::try_new(&index, scorer)?.with_strategy(args.strategy);
        let mut routes = Vec::with_capacity(queries.len());
        let engine: Vec<Vec<Hit>> = queries
            .iter()
            .map(|(_, terms)| {
                let hits = searcher.search(terms, args.k);
                routes.push(searcher.last_stats().route);
                hits
            })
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
        let mut check = match (scorer.bm25(), scorer.fields()) {
            (Some(Bm25 { k1, b }), _) => json!({ "k1": k1, "b": b }),
            (None, Some(params)) => json!({ "k1": params.k1() }),
            (None, None) => bail!("모르는 채점 {}", scorer.name()),
        };
        let extra = json!({
            "queries": queries.len(),
            "identical": queries.len(),
            "hits": hits,
            "queries_with_k_hits": full,
            "queries_with_tie_at_k": tied_boundary,
            "engine_secs": engine_secs,
            "oracle_secs": oracle_secs,
        });
        if let (Some(map), Value::Object(extra)) = (check.as_object_mut(), extra) {
            map.extend(extra);
        }
        add_scorer(&mut check, scorer);
        if args.strategy != Strategy::Exhaustive {
            check["routes"] = json!(route_counts(routes));
        }
        checks.push(check);
        eprintln!(
            "({}) 질의 {}개 모두 같다 — hit {hits}개(docid·점수 비트)",
            describe(scorer),
            queries.len()
        );
    }
    let mut report = json!({
        "arm": args.arm.name(),
        "k": args.k,
        "queries": by_split,
        "docs": index.num_docs(),
        "total_tokens": index.total_tokens(),
        "query_terms": keep.len(),
        "oracle_build_secs": oracle_build_secs,
        "checks": checks,
    });
    add_layout(&mut report, args.layout);
    add_strategy(&mut report, args.strategy);
    Ok(report)
}

/// `--k1` 과 `--field-b`·`--field-w`(쉼표 목록)를 순서대로 짝짓는다(BM25F). 셋 다 같은 수여야 한다. 셋 다 비면
/// 빈 목록(BM25 다).
pub fn field_params(
    k1: &[f64],
    field_b: &[String],
    field_w: &[String],
) -> Result<Vec<FieldParams>> {
    if field_b.is_empty() && field_w.is_empty() {
        return Ok(Vec::new());
    }
    ensure!(
        k1.len() == field_b.len() && k1.len() == field_w.len(),
        "BM25F 는 --k1 {}개·--field-b {}개·--field-w {}개가 짝이 맞아야 한다",
        k1.len(),
        field_b.len(),
        field_w.len()
    );
    k1.iter()
        .zip(field_b)
        .zip(field_w)
        .map(|((&k1, b), w)| Ok((k1, parse_list(b)?, parse_list(w)?)))
        .collect()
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

/// 사람이 읽는 매개변수([`Scorer::describe`]): `k1 0.9, b 0.4`(BM25), `k1 0.9, b 0.4, δ 1`(BM25+).
fn describe(scorer: Scorer) -> String {
    scorer.describe()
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
                layout: Layout::Single,
                fields: Vec::new(),
                splits: vec![Split::Dev],
                queries: 0,
                k: 100,
                params,
                delta,
                threads: 1,
                strategy: Strategy::Exhaustive,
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
            layout: Layout::Single,
            text: Text::Full,
            split: Split::Dev,
            k1: 0.9,
            b: Some(0.4),
            field_b: Vec::new(),
            field_w: Vec::new(),
            delta: Some(f64::NAN),
            k: 100,
            out: None,
            tantivy_lengths: false,
            latencies: None,
            strategy: Strategy::Exhaustive,
        };
        let error = format!("{:#}", core_search(&nowhere, &nowhere, &args).unwrap_err());
        assert!(error.contains("0 이상"), "{error}");
    }

    /// BM25F: 이름 조각·채점 인자·출력 칸. BM25·BM25+ 의 이름은 그대로다.
    #[test]
    fn bm25f_names_arguments_and_output() {
        let f = |b: &[f64], w: &[f64], delta| {
            pick_scorer(Layout::FirstLine, 0.9, None, b, w, delta).unwrap()
        };
        assert_eq!(
            variant(Arm::MMixed, f(&[0.5, 0.4], &[2.0, 1.0], None)),
            "core-m-mixed-bm25f_first-line-k1_0.9-b_0.5_0.4-w_2_1"
        );
        assert_eq!(
            variant(Arm::M, f(&[1.0, 0.4], &[8.0, 1.0], Some(1.0))),
            "core-m-bm25f_first-line-k1_0.9-b_1_0.4-w_8_1-delta_1"
        );
        // BM25(+)는 layout 과 상관없이 그 전 이름이다(필드 색인에서 낸 run 의 tag 가 single run 과 같다).
        let bm25 = pick_scorer(Layout::FirstLine, 0.9, Some(0.4), &[], &[], None).unwrap();
        assert_eq!(variant(Arm::M, bm25), "core-m-k1_0.9-b_0.4");
        // 인자 짝.
        assert!(pick_scorer(Layout::FirstLine, 0.9, None, &[], &[], None).is_err());
        assert!(
            pick_scorer(
                Layout::FirstLine,
                0.9,
                Some(0.4),
                &[0.4, 0.4],
                &[1.0, 1.0],
                None
            )
            .is_err()
        );
        assert!(pick_scorer(Layout::FirstLine, 0.9, None, &[0.4, 0.4], &[0.0, 1.0], None).is_err());
        assert!(pick_scorer(Layout::Note, 0.9, None, &[0.4, 0.4], &[1.0, 1.0], None).is_err());
        assert_eq!(parse_list("0.5, 0.4").unwrap(), [0.5, 0.4]);
        assert!(parse_list("0.5,x").is_err());
        let pairs = field_params(
            &[0.9, 1.2],
            &["0.5,0.4".into(), "1,0.75".into()],
            &["2,1".into(), "8,1".into()],
        )
        .unwrap();
        assert_eq!(pairs[1], (1.2, vec![1.0, 0.75], vec![8.0, 1.0]));
        assert!(field_params(&[], &[], &[]).unwrap().is_empty());
        assert!(field_params(&[0.9], &["0.5,0.4".into()], &[]).is_err());
        // 출력 칸: BM25F 는 b 를 빼고 field_b·field_w 를 적는다.
        let mut object = json!({ "k1": 0.9, "b": null });
        add_scorer(&mut object, f(&[0.5, 0.4], &[2.0, 1.0], Some(1.0)));
        assert_eq!(
            object,
            json!({ "k1": 0.9, "scorer": "bm25f+", "field_b": [0.5, 0.4], "field_w": [2.0, 1.0], "delta": 1.0 })
        );
        add_layout(&mut object, Layout::Single);
        assert!(object.get("layout").is_none());
        add_layout(&mut object, Layout::Note);
        assert_eq!(object["layout"], "note");
        // 파일 이름: single 은 그 전 이름, 필드 색인은 layout 을 붙인다.
        assert_eq!(index_file(Arm::M, Layout::Single), "core-m.idx");
        assert_eq!(
            index_file(Arm::MMixed, Layout::FirstLine),
            "core-m-mixed-first-line.idx"
        );
        // 잘못된 BM25F 매개변수는 색인을 열기 전에 멈춘다.
        let nowhere =
            std::env::temp_dir().join(format!("hapax-engine-nowhere-f-{}", std::process::id()));
        let args = OracleArgs {
            arm: Arm::M,
            layout: Layout::FirstLine,
            fields: vec![
                (0.9, vec![0.5, 0.4], vec![2.0, 1.0]),
                (0.9, vec![0.5, 0.4], vec![0.0, 1.0]),
            ],
            splits: vec![Split::Dev],
            queries: 0,
            k: 100,
            params: vec![(1.2, 0.75)],
            delta: None,
            threads: 1,
            strategy: Strategy::Exhaustive,
        };
        let error = format!("{:#}", core_oracle_check(&nowhere, &args).unwrap_err());
        assert!(error.contains("title 의 w 0"), "{error}");
        // --compare-single 은 필드 색인에만(리뷰 r1 LOW-6). 말뭉치를 읽기 전에 멈춘다.
        let error = format!(
            "{:#}",
            core_index(&nowhere, Arm::M, Layout::Single, Text::Full, 1, true).unwrap_err()
        );
        assert!(error.contains("--compare-single"), "{error}");
        let error = format!(
            "{:#}",
            crate::arms::notes_core_index(&nowhere, Arm::M, Layout::Single, Text::Full, 1, true)
                .unwrap_err()
        );
        assert!(error.contains("--compare-single"), "{error}");
    }

    /// MIRACL `core-search` 가 run 옆에 쓰는 조건 파일. 합성 말뭉치를 색인하되 헤더의 말뭉치 fingerprint 만 MIRACL
    /// 입력 열 고정값으로 준다(`core-search` 는 말뭉치를 다시 읽지 않고 그 값만 본다). `index_checksum` 이 연 색인의
    /// 헤더 값과 같고, 칸의 꼴이 노트 `notes-core-search` 와 같으며, 팔마다 다른 색인 checksum 을 `unjudged` 의 조건
    /// 대조가 그대로 받는지 본다.
    #[test]
    fn core_search_writes_a_condition_file_with_the_index_checksum() {
        use std::fs;
        let tmp = std::env::temp_dir().join(format!("hapax-engine-cond-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let data = tmp.join("miracl-ko");
        fs::create_dir_all(data.join("topics")).unwrap();
        let topics_path = miracl::topics_path(&data, Split::Dev);
        fs::write(&topics_path, "q1\t무궁화 꽃\nq2\t검색 엔진\nq3\t없는말\n").unwrap();
        let topics_sha256 = sha256_file(&topics_path).unwrap();
        let analyzer = Analyzer::new(Arm::Ws).unwrap();
        let docs = [
            ("d1#0", "무궁화\n무궁화 꽃이 피었습니다"),
            ("d2#0", "검색\n검색 엔진은 bm25 로 찾는다"),
            ("d3#0", "꽃\n꽃 이름과 꽃 색"),
        ];
        let build = |layout: Layout, text: Text| {
            let pinned = match text {
                Text::Full => MIRACL_INPUT.1,
                Text::NoTitle => MIRACL_INPUT_NO_TITLE.1,
            };
            let mut builder = index::Builder::new(&analyzer, 1)
                .unwrap()
                .with_layout(layout)
                .unwrap()
                .with_corpus_fingerprint(crate::arms::snapshot_bytes(pinned).unwrap());
            builder.add(&docs).unwrap();
            let path = index_path_with(&data, Arm::Ws, layout, text);
            builder.write(&path).unwrap();
            hex(&Index::open(&path).unwrap().header().checksum)
        };
        let a0_checksum = build(Layout::Single, Text::Full);
        let a1_checksum = build(Layout::Single, Text::NoTitle);
        let f_checksum = build(Layout::FirstLine, Text::Full);
        assert_eq!(a0_checksum.len(), 64);
        assert!(a0_checksum != a1_checksum && a0_checksum != f_checksum);

        let search = |name: &str, layout, text, b, fields: (Vec<f64>, Vec<f64>), delta, tlen| {
            let out = tmp.join(format!("runs/{name}.run"));
            let args = SearchArgs {
                arm: Arm::Ws,
                layout,
                text,
                split: Split::Dev,
                k1: 0.9,
                b,
                field_b: fields.0,
                field_w: fields.1,
                delta,
                k: 10,
                out: Some(out.clone()),
                tantivy_lengths: tlen,
                latencies: None,
                strategy: Strategy::Exhaustive,
            };
            let stats = core_search(&tmp, &data, &args).unwrap();
            let cond: Value =
                serde_json::from_str(&fs::read_to_string(crate::run_condition_path(&out)).unwrap())
                    .unwrap();
            assert_eq!(cond["run_sha256"], sha256_file(&out).unwrap());
            assert_eq!(cond["run_sha256"], stats["run_sha256"]);
            // tag 열은 hapax-<condition.variant>(노트 run 과 같은 짝).
            let run = fs::read_to_string(&out).unwrap();
            let tag = run
                .lines()
                .next()
                .unwrap()
                .split_whitespace()
                .nth(5)
                .unwrap();
            assert_eq!(
                tag,
                format!("hapax-{}", cond["condition"]["variant"].as_str().unwrap())
            );
            (out, cond)
        };
        let none = || (Vec::new(), Vec::new());

        // A0(BM25, single 색인): 기본값 칸(layout·text·scorer·tantivy_lengths)은 없다.
        let (a0, cond) = search(
            "a0",
            Layout::Single,
            Text::Full,
            Some(0.4),
            none(),
            None,
            false,
        );
        let corpus = miracl::corpus_fingerprint().unwrap();
        assert_eq!(
            cond,
            json!({
                "condition": {
                    "variant": "core-ws-k1_0.9-b_0.4",
                    "analyzer": hex(&analyzer.fingerprint().unwrap()),
                    "corpus": corpus,
                },
                "k": 10,
                "engine": "hapax-core",
                "arm": "ws",
                "split": "dev",
                "k1": 0.9,
                "b": 0.4,
                "run_sha256": sha256_file(&a0).unwrap(),
                "topics_sha256": topics_sha256,
                "queries": 3,
                "index_checksum": a0_checksum,
            })
        );

        // A1: 색인이 달라 checksum 이 다르고, 사본(condition.corpus)은 A0 와 같다(variant·text 로 갈린다).
        let (a1, cond) = search(
            "a1",
            Layout::Single,
            Text::NoTitle,
            Some(0.4),
            none(),
            None,
            false,
        );
        assert_eq!(cond["index_checksum"], a1_checksum);
        assert_eq!(cond["text"], "no-title");
        assert_eq!(cond["condition"]["corpus"], corpus);
        assert_eq!(cond["condition"]["variant"], "core-ws-notitle-k1_0.9-b_0.4");

        // BM25F+ (필드 색인): 필드 색인의 checksum, 채점 칸은 노트 조건 파일과 같은 꼴(b 대신 field_b·field_w).
        let fields = (vec![0.5, 0.4], vec![2.0, 1.0]);
        let (_, cond) = search(
            "fp",
            Layout::FirstLine,
            Text::Full,
            None,
            fields,
            Some(1.0),
            false,
        );
        assert_eq!(cond["index_checksum"], f_checksum);
        assert_eq!(
            (&cond["layout"], &cond["scorer"], &cond["delta"]),
            (&json!("first-line"), &json!("bm25f+"), &json!(1.0))
        );
        assert_eq!(
            (&cond["field_b"], &cond["field_w"]),
            (&json!([0.5, 0.4]), &json!([2.0, 1.0]))
        );
        assert!(cond.get("b").is_none());

        // --tantivy-lengths 는 variant(-tlen)와 칸으로 남는다.
        let (_, cond) = search(
            "tlen",
            Layout::Single,
            Text::Full,
            Some(0.4),
            none(),
            None,
            true,
        );
        assert_eq!(cond["tantivy_lengths"], true);
        assert_eq!(cond["condition"]["variant"], "core-ws-k1_0.9-b_0.4-tlen");
        assert_eq!(cond["index_checksum"], a0_checksum);

        // train split 과 필드 색인에서 낸 BM25(field 인자 없음). topics_sha256 은 그 split 의 질의 파일이고, variant 는
        // A0 와 같으며 layout·index_checksum 만 다르다.
        let train_topics = miracl::topics_path(&data, Split::Train);
        fs::write(&train_topics, "q9\t꽃 색\n").unwrap();
        let out = tmp.join("runs/train-bm25-on-first-line.run");
        let args = SearchArgs {
            arm: Arm::Ws,
            layout: Layout::FirstLine,
            text: Text::Full,
            split: Split::Train,
            k1: 0.9,
            b: Some(0.4),
            field_b: Vec::new(),
            field_w: Vec::new(),
            delta: None,
            k: 10,
            out: Some(out.clone()),
            tantivy_lengths: false,
            latencies: None,
            strategy: Strategy::Exhaustive,
        };
        core_search(&tmp, &data, &args).unwrap();
        let cond: Value =
            serde_json::from_str(&fs::read_to_string(crate::run_condition_path(&out)).unwrap())
                .unwrap();
        assert_eq!(cond["split"], "train");
        assert_eq!(cond["topics_sha256"], sha256_file(&train_topics).unwrap());
        assert_ne!(cond["topics_sha256"], json!(topics_sha256));
        assert_eq!(cond["layout"], "first-line");
        assert_eq!(cond["index_checksum"], f_checksum);
        assert_eq!(cond["condition"]["variant"], "core-ws-k1_0.9-b_0.4");
        assert!(cond.get("scorer").is_none());

        // 읽는 쪽: `hapax-eval unjudged` 의 조건 대조는 팔마다 다른 index_checksum 을 그대로 받는다(그 칸을 견주지
        // 않는다). 칸이 없는 옛 조건 파일과 섞여도 받는다.
        let read = |run: &Path| -> Value {
            serde_json::from_str(&fs::read_to_string(crate::run_condition_path(run)).unwrap())
                .unwrap()
        };
        let (a0_cond, a1_cond) = (read(&a0), read(&a1));
        let mut old = a0_cond.clone();
        old.as_object_mut().unwrap().remove(INDEX_CHECKSUM);
        let (a0_sha, a1_sha) = (sha256_file(&a0).unwrap(), sha256_file(&a1).unwrap());
        use hapax_eval::unjudged::{RunSource, check_conditions};
        let source = |name, sha256, condition| RunSource {
            name,
            file: Some(name),
            sha256,
            condition: Some(condition),
        };
        let checked = check_conditions(
            &[
                source("a0.run", &a0_sha, &a0_cond),
                source("a1.run", &a1_sha, &a1_cond),
                source("old.run", &a0_sha, &old),
            ],
            &topics_sha256,
        )
        .unwrap();
        assert_eq!(checked.as_deref(), Some(corpus.as_str()));
        fs::remove_dir_all(&tmp).unwrap();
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
