//! 가지치기 검색(MaxScore)의 시험.
//!
//! - I-10: 가지치기 top-k = 전수 top-k, (docid, 순위, 점수 비트)까지. 고정 말뭉치(작은 B·기본 B, 등록 채점 다섯,
//!   적대 매개변수, k = 1..N+1)와 proptest(작은 B, 같은 글 문서의 동점, 큰 tf, BM25·BM25+ 적대 매개변수).
//! - I-11: `bound-audit` 기능으로 빌드하면 같은 시험이 상한 위반 0 과 감시 범위(맞은 문서 모두·포스팅 모두)를 단언한다.
//! - 디스패치: 판 1·2 색인, BM25F, `with_lengths`, 질의 단어 1,025 개, Σdf < T 는 전수로 간다. 기본 전략은 전수다.
//! - `counters` 기능으로 빌드하면 가지치기가 실제로 디코드·채점을 줄이는지 본다.

use std::sync::OnceLock;

use hapax_core::analysis::{Analyzer, Arm};
use hapax_core::fields::Layout;
use hapax_core::index::{Builder, Index};
use hapax_core::search::{
    BOUND_AUDIT, Bm25, Bm25F, Bm25Plus, Fallback, Hit, Route, Scorer, Searcher, Strategy,
    group_terms,
};
use proptest::prelude::*;
use proptest::sample::select;
// 이름 `Strategy` 는 검색 전략이다. proptest 의 트레이트는 메서드만 쓴다.
use proptest::strategy::Strategy as _;

fn ws() -> &'static Analyzer {
    static WS: OnceLock<Analyzer> = OnceLock::new();
    WS.get_or_init(|| Analyzer::new(Arm::Ws).unwrap())
}

fn build(docs: &[(String, String)], layout: Layout, log2: u8) -> Index {
    let mut builder = Builder::new(ws(), 1)
        .unwrap()
        .with_layout(layout)
        .unwrap()
        .with_block_log2(log2)
        .unwrap();
    builder.add(docs).unwrap();
    Index::from_bytes(builder.to_bytes().unwrap().0).unwrap()
}

fn bits(hits: &[Hit]) -> Vec<(u32, u64)> {
    hits.iter().map(|h| (h.doc, h.score.to_bits())).collect()
}

fn scorer(k1: f64, b: f64, delta: Option<f64>) -> Scorer {
    let bm25 = Bm25::new(k1, b).unwrap();
    match delta {
        None => bm25.into(),
        Some(delta) => Bm25Plus::new(bm25, delta).unwrap().into(),
    }
}

/// 등록한 채점 다섯(설계 5.1).
fn registered() -> Vec<Scorer> {
    vec![
        scorer(0.9, 0.4, None),
        scorer(1.2, 0.75, None),
        scorer(0.6, 0.3, None),
        scorer(0.9, 0.4, Some(1.0)),
        scorer(1.2, 0.4, Some(1.0)),
    ]
}

/// 적대 매개변수(설계 2.5): k1 0 이면 몫이 tf·dl 와 상관없이 같아 동점이 많고, k1 1e−20 은 q 가 k1 + 1 을 끝자리
/// 하나 넘는 경우, b 의 서브노멀은 norm 안에 서브노멀이 생기는 경우다.
const K1S: [f64; 5] = [0.0, 1e-20, 1e-3, 0.9, 1e6];
const BS: [f64; 4] = [0.0, 5e-324, 0.4, 1.0];
const DELTAS: [Option<f64>; 4] = [None, Some(0.0), Some(1.0), Some(1e6)];

fn adversarial() -> Vec<Scorer> {
    let mut out = Vec::new();
    for k1 in K1S {
        for b in BS {
            for delta in DELTAS {
                out.push(scorer(k1, b, delta));
            }
        }
    }
    out
}

/// 맞은 문서 수(전수, k 무한).
fn matching(index: &Index, scorer: Scorer, terms: &[String]) -> usize {
    Searcher::new(index, scorer)
        .search(terms, usize::MAX)
        .unwrap()
        .len()
}

fn sum_df(index: &Index, terms: &[String]) -> u64 {
    group_terms(terms)
        .iter()
        .map(|q| index.term(q.term).unwrap().map_or(0, |p| u64::from(p.df)))
        .sum()
}

/// 전수 검색기와 `strategy` 검색기의 top-k 가 (docid, 순위, 점수 비트)까지 같은지 본다. 가지칠 수 있는 색인·채점이면
/// 길이 MaxScore 인지도 본다. `bound-audit` 빌드면 위반 0 과 감시 범위(맞은 문서 모두, 질의 단어 포스팅 모두)를 본다.
fn check_same(
    index: &Index,
    scorer: Scorer,
    strategy: Strategy,
    queries: &[Vec<String>],
    ks: &[usize],
    expect: Route,
) -> Result<(), TestCaseError> {
    let mut full = Searcher::new(index, scorer);
    let mut pruned = Searcher::new(index, scorer).with_strategy(strategy);
    for terms in queries {
        let matched = if BOUND_AUDIT {
            matching(index, scorer, terms)
        } else {
            0
        };
        for &k in ks {
            let a = full.search(terms, k).unwrap();
            prop_assert_eq!(
                full.last_stats().route,
                Route::Exhaustive(Fallback::Requested)
            );
            let b = pruned.search(terms, k).unwrap();
            let stats = pruned.last_stats();
            prop_assert_eq!(
                bits(&a),
                bits(&b),
                "{:?} {:?} {:?} k {}",
                scorer,
                strategy,
                terms,
                k
            );
            prop_assert_eq!(stats.route, expect, "{:?} {:?} k {}", scorer, terms, k);
            if BOUND_AUDIT && stats.route == Route::MaxScore {
                let audit = stats.audit;
                prop_assert_eq!(
                    audit.violations(),
                    0,
                    "{:?} {:?} k {}: {:?}",
                    scorer,
                    terms,
                    k,
                    audit
                );
                // k = 0 이면 순회하지 않는다.
                if k > 0 {
                    prop_assert_eq!(audit.docs as usize, matched, "{:?} k {}", terms, k);
                    prop_assert_eq!(audit.postings, sum_df(index, terms), "{:?}", terms);
                }
            }
        }
    }
    Ok(())
}

/// 결정적 말뭉치. 낱말 `w0`..`w{vocab−1}` 를 Zipf 꼴(로그 균등)로 뽑고, 문서 아홉에 여덟은 `흔함` 을 넣는다(MIRACL
/// M·M-mixed 의 흔한 형태소처럼 목록 하나가 질의 포스팅 대부분을 차지하게). 문서 넷에 하나는 앞 문서의 글을 그대로
/// 복사해 동점을 만들고, 몇 문서는 한 낱말을 많이 되풀이한다(큰 tf). 빈 문서도 있다.
fn skewed_corpus(docs: usize, vocab: usize, seed: u64) -> Vec<(String, String)> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(1);
    let mut next = move || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut out: Vec<(String, String)> = Vec::with_capacity(docs);
    for i in 0..docs {
        let r = next();
        let text = if i > 0 && r < 0.25 {
            let from = (next() * i as f64) as usize;
            out[from].1.clone()
        } else if r < 0.27 {
            String::new()
        } else {
            let mut words = Vec::new();
            if next() < 0.89 {
                words.push("흔함".to_owned());
            }
            let len = 1 + (next() * 24.0) as usize;
            for _ in 0..len {
                let w = ((vocab as f64).powf(next()) as usize).saturating_sub(1);
                words.push(format!("w{w}"));
            }
            if next() < 0.04 {
                let w = (next() * 4.0) as usize;
                words.extend(std::iter::repeat_n(format!("w{w}"), 60));
            }
            words.join(" ")
        };
        out.push((format!("d{i:04}"), text));
    }
    out
}

fn queries(texts: &[&str]) -> Vec<Vec<String>> {
    texts.iter().map(|q| ws().terms(q).unwrap()).collect()
}

/// 고정 말뭉치 질의: 흔한 단어 + 드문 단어(MaxScore 가 흔한 목록을 비필수로 돌린다), 같은 단어 되풀이(c_t), 사전에
/// 없는 단어, 드문 단어 하나, 긴 질의.
const FIXED_QUERIES: [&str; 9] = [
    "흔함 w3",
    "흔함 w0 w7 w40",
    "w0 w0 w1 흔함 흔함",
    "흔함 없는낱말 w12 w60",
    "w97",
    "흔함",
    "w1 w2 w3 w4 w5 w6 w7 w8 w9 w10 w11 w12 흔함",
    "없는낱말",
    "w5 w0 흔함 w150 w2",
];

/// I-10 고정 말뭉치: 문서 200, B 1·2·4·128, 등록 채점 다섯 × k = 1..N+1.
#[test]
fn maxscore_equals_exhaustive_on_fixed_corpus() {
    let docs = skewed_corpus(200, 160, 7);
    let queries = queries(&FIXED_QUERIES);
    for log2 in [0, 1, 2, 7] {
        let index = build(&docs, Layout::Single, log2);
        let ks: Vec<usize> = (0..=index.num_docs() as usize + 1).collect();
        for scorer in registered() {
            for strategy in [Strategy::MaxScore, Strategy::AUTO] {
                check_same(&index, scorer, strategy, &queries, &ks, Route::MaxScore).unwrap();
            }
        }
    }
}

/// I-10 고정 말뭉치 × 적대 매개변수 80가지(k1 5 × b 4 × δ 4), B 1·4, k 몇 개.
#[test]
fn maxscore_equals_exhaustive_with_adversarial_parameters() {
    let docs = skewed_corpus(160, 120, 11);
    let queries = queries(&FIXED_QUERIES);
    for log2 in [0, 2] {
        let index = build(&docs, Layout::Single, log2);
        let n = index.num_docs() as usize;
        let ks = [1, 2, 3, 5, 10, 20, 50, n, n + 1, usize::MAX];
        for scorer in adversarial() {
            check_same(
                &index,
                scorer,
                Strategy::MaxScore,
                &queries,
                &ks,
                Route::MaxScore,
            )
            .unwrap();
        }
    }
}

/// 필드 색인(판 3 first-line)에서 BM25·BM25+ 는 필드 블록을 읽지 않고 가지친다. BM25F 는 전수다(블록 상한 없음).
#[test]
fn field_index_prunes_bm25_and_falls_back_for_bm25f() {
    let docs: Vec<(String, String)> = skewed_corpus(150, 100, 3)
        .into_iter()
        .enumerate()
        .map(|(i, (id, text))| (id, format!("제목{} w{}\n{text}", i % 5, i % 9)))
        .collect();
    let queries = queries(&["흔함 w3", "제목1 흔함 w0", "w8 w2 흔함 제목4"]);
    for log2 in [1, 7] {
        let index = build(&docs, Layout::FirstLine, log2);
        let ks: Vec<usize> = (1..=index.num_docs() as usize + 1).collect();
        for scorer in registered() {
            check_same(
                &index,
                scorer,
                Strategy::MaxScore,
                &queries,
                &ks,
                Route::MaxScore,
            )
            .unwrap();
        }
        for delta in [None, Some(1.0)] {
            let mut params = Bm25F::new(Layout::FirstLine, 0.9, &[0.75, 0.4], &[2.0, 1.0]).unwrap();
            if let Some(delta) = delta {
                params = params.with_delta(delta).unwrap();
            }
            check_same(
                &index,
                params.into(),
                Strategy::MaxScore,
                &queries,
                &ks,
                Route::Exhaustive(Fallback::Scorer),
            )
            .unwrap();
        }
    }
}

/// 판 1·2 고정 픽스처(블록 표 없음)는 전략과 상관없이 전수다. 결과는 같은 입력의 판 3 가지치기 결과와 같다.
#[test]
fn legacy_formats_fall_back_to_exhaustive() {
    let v1 = Index::from_bytes(include_bytes!("fixtures/v1-ws.idx").to_vec()).unwrap();
    let v2 = Index::from_bytes(include_bytes!("fixtures/v2-ws-first-line.idx").to_vec()).unwrap();
    assert_eq!((v1.format_version(), v2.format_version()), (1, 2));
    let queries = queries(&["공통", "검색 공통", "반복 반복 검색", "p70 p33 f3"]);
    for index in [&v1, &v2] {
        let ks: Vec<usize> = (1..=index.num_docs() as usize + 1).step_by(7).collect();
        for scorer in registered() {
            for strategy in [Strategy::MaxScore, Strategy::AUTO] {
                check_same(
                    index,
                    scorer,
                    strategy,
                    &queries,
                    &ks,
                    Route::Exhaustive(Fallback::Format),
                )
                .unwrap();
            }
        }
    }
}

/// 디스패치: 기본 전략은 전수, `with_lengths` 는 전수(길이 함수가 항등이어도), Σdf < T 면 전수(Auto), 질의 단어
/// 1,025 개는 전수이고 1,024 개는 가지친다.
#[test]
fn dispatch_routes() {
    let docs: Vec<(String, String)> = (0..1100)
        .map(|i| {
            let text = format!("흔함 t{i} t{} t{}", (i * 7) % 1100, i % 13);
            (format!("d{i:04}"), text)
        })
        .collect();
    let index = build(&docs, Layout::Single, 2);
    let bm25 = scorer(0.9, 0.4, None);
    let terms = ws().terms("흔함 t5 t6").unwrap();

    // 기본은 전수.
    let mut searcher = Searcher::new(&index, bm25);
    assert_eq!(searcher.strategy(), Strategy::Exhaustive);
    let expected = searcher.search(&terms, 10).unwrap();
    assert_eq!(
        searcher.last_stats().route,
        Route::Exhaustive(Fallback::Requested)
    );

    // with_lengths 는 상한이 없다.
    let mut lengths =
        Searcher::with_lengths(&index, bm25, |dl| dl).with_strategy(Strategy::MaxScore);
    assert_eq!(bits(&lengths.search(&terms, 10).unwrap()), bits(&expected));
    assert_eq!(
        lengths.last_stats().route,
        Route::Exhaustive(Fallback::Lengths)
    );

    // Auto: Σdf < T 면 전수, T ≤ Σdf 면 가지친다.
    let total = sum_df(&index, &terms);
    for (t, route) in [
        (0, Route::MaxScore),
        (total, Route::MaxScore),
        (total + 1, Route::Exhaustive(Fallback::Postings)),
    ] {
        let mut auto =
            Searcher::new(&index, bm25).with_strategy(Strategy::Auto { min_postings: t });
        assert_eq!(bits(&auto.search(&terms, 10).unwrap()), bits(&expected));
        assert_eq!(auto.last_stats().route, route, "T {t}");
    }
    // MaxScore 는 Σdf 를 보지 않는다.
    let mut maxscore = Searcher::new(&index, bm25).with_strategy(Strategy::MaxScore);
    maxscore.search(&terms, 10).unwrap();
    assert_eq!(maxscore.last_stats().route, Route::MaxScore);
    maxscore.set_strategy(Strategy::Exhaustive);
    maxscore.search(&terms, 10).unwrap();
    assert_eq!(
        maxscore.last_stats().route,
        Route::Exhaustive(Fallback::Requested)
    );

    // 질의 단어(묶은 뒤) 1,024 개는 가지치고 1,025 개는 전수다(`MAX_PRUNE_TERMS`). 같은 단어를 되풀이해도 묶은 수로
    // 센다.
    for (count, route) in [
        (1024, Route::MaxScore),
        (1025, Route::Exhaustive(Fallback::Terms)),
    ] {
        let mut terms: Vec<String> = (0..count).map(|i| format!("t{i}")).collect();
        terms.extend((0..50).map(|i| format!("t{i}")));
        assert_eq!(group_terms(&terms).len(), count);
        let mut full = Searcher::new(&index, bm25);
        let mut pruned = Searcher::new(&index, bm25).with_strategy(Strategy::MaxScore);
        for k in [1, 10, 100, 2000] {
            assert_eq!(
                bits(&pruned.search(&terms, k).unwrap()),
                bits(&full.search(&terms, k).unwrap()),
                "{count} 단어 k {k}"
            );
            assert_eq!(pruned.last_stats().route, route, "{count} 단어");
        }
    }

    // 빈 질의·사전에 없는 단어뿐인 질의·k 0.
    let mut pruned = Searcher::new(&index, bm25).with_strategy(Strategy::MaxScore);
    assert!(pruned.search(&[], 10).unwrap().is_empty());
    assert!(pruned.search(&["없음".to_owned()], 10).unwrap().is_empty());
    assert!(pruned.search(&terms, 0).unwrap().is_empty());
    assert_eq!(pruned.last_stats().route, Route::MaxScore);
}

/// 셈(`counters`): 흔한 단어 + 드문 단어 질의에서 MaxScore 는 전수보다 디코드·채점·끝까지 채점한 문서가 적다. 전수
/// 길의 셈은 디코드 = 지난 포스팅 = 몫 = Σdf 다. MaxScore 의 지난 포스팅은 디코드 이하다(블록을 통째로 푼다).
#[cfg(feature = "counters")]
#[test]
fn maxscore_counts_less_work() {
    let docs = skewed_corpus(3000, 400, 5);
    let index = build(&docs, Layout::Single, 3);
    let bm25 = scorer(0.9, 0.4, None);
    let mut full = Searcher::new(&index, bm25);
    let mut pruned = Searcher::new(&index, bm25).with_strategy(Strategy::MaxScore);
    let (mut decoded, mut scored, mut evaluated, mut postings) = (0, 0, 0, 0);
    let (mut seeks, mut entries, mut full_evaluated) = (0, 0, 0);
    for query in ["흔함 w37", "흔함 w120 w3", "흔함 w2 w250"] {
        let terms = ws().terms(query).unwrap();
        full.search(&terms, 10).unwrap();
        let c = full.last_stats().counts;
        assert_eq!(
            (c.decoded, c.scanned, c.scored),
            (c.postings, c.postings, c.postings),
            "{query}"
        );
        assert_eq!(c.postings, sum_df(&index, &terms));
        full_evaluated += c.evaluated;
        pruned.search(&terms, 10).unwrap();
        let c = pruned.last_stats().counts;
        assert_eq!(c.postings, sum_df(&index, &terms));
        assert!(c.decoded <= c.postings, "{query}: {c:?}");
        // 필수 커서는 모든 자리에 머물고 비필수 커서는 목표 자리까지 지난다. 셋 다 디코드한 블록 안이다.
        assert!(
            c.scanned <= c.decoded && c.scored <= c.scanned,
            "{query}: {c:?}"
        );
        decoded += c.decoded;
        scored += c.scored;
        evaluated += c.evaluated;
        postings += c.postings;
        seeks += c.seeks;
        entries += c.table_entries;
    }
    assert!(
        decoded < postings && scored < postings / 2 && evaluated < full_evaluated / 2,
        "디코드 {decoded} 몫 {scored} 평가 {evaluated} / Σdf {postings}, 전수 평가 {full_evaluated}"
    );
    assert!(seeks > 0 && entries > 0);
}

/// `counters` 를 끄면 셈은 0 이다(기본 빌드의 셈 비용 0).
#[cfg(not(feature = "counters"))]
#[test]
fn counts_are_zero_without_the_feature() {
    const { assert!(!hapax_core::search::COUNTERS) };
    let docs = skewed_corpus(100, 50, 1);
    let index = build(&docs, Layout::Single, 2);
    let mut pruned =
        Searcher::new(&index, scorer(0.9, 0.4, None)).with_strategy(Strategy::MaxScore);
    pruned.search(&ws().terms("흔함 w3").unwrap(), 5).unwrap();
    assert_eq!(pruned.last_stats().counts, Default::default());
}

/// 감시 기능이 실제로 켜졌는지(`cargo test --features bound-audit` 에서 I-11 이 빈 단언이 되지 않게).
#[cfg(feature = "bound-audit")]
#[test]
fn bound_audit_is_on() {
    const { assert!(BOUND_AUDIT) };
    let docs = skewed_corpus(300, 100, 9);
    let index = build(&docs, Layout::Single, 2);
    let terms = ws().terms("흔함 w5 w30").unwrap();
    let mut pruned =
        Searcher::new(&index, scorer(0.9, 0.4, None)).with_strategy(Strategy::MaxScore);
    pruned.search(&terms, 3).unwrap();
    let audit = pruned.last_stats().audit;
    assert!(audit.docs > 0 && audit.postings > 0, "{audit:?}");
    assert_eq!(audit.violations(), 0, "{audit:?}");
}

/// 무작위 말뭉치: 낱말 `a`..`h` 를 고르게 섞되 `a` 가 흔하다. 같은 글 문서(동점)와 큰 tf 문서를 섞는다.
fn corpus_strategy() -> impl proptest::strategy::Strategy<Value = Vec<(String, String)>> {
    let word = prop_oneof![
        6 => Just("a"),
        2 => Just("b"),
        2 => Just("c"),
        1 => Just("d"),
        1 => Just("e"),
        1 => Just("f"),
        1 => Just("g"),
        1 => Just("h"),
    ];
    let doc = prop_oneof![
        8 => prop::collection::vec(word, 0..10).prop_map(|w| w.join(" ")),
        1 => (select(vec!["a", "b", "e"]), 30usize..200)
            .prop_map(|(w, n)| vec![w; n].join(" ")),
    ];
    prop::collection::vec((doc, prop::option::of(0usize..64)), 1..48).prop_map(|items| {
        let mut texts: Vec<String> = Vec::with_capacity(items.len());
        for (text, copy) in items {
            // 앞 문서의 글을 그대로 쓰면 같은 점수(동점)가 생긴다.
            let text = match copy {
                Some(from) if !texts.is_empty() && from % 3 == 0 => {
                    texts[from % texts.len()].clone()
                }
                _ => text,
            };
            texts.push(text);
        }
        texts
            .into_iter()
            .enumerate()
            .map(|(i, t)| (format!("d{i}"), t))
            .collect()
    })
}

fn scorer_strategy() -> impl proptest::strategy::Strategy<Value = Scorer> {
    (
        select(K1S.to_vec()),
        select(BS.to_vec()),
        select(DELTAS.to_vec()),
    )
        .prop_map(|(k1, b, delta)| scorer(k1, b, delta))
}

fn query_strategy() -> impl proptest::strategy::Strategy<Value = Vec<String>> {
    prop::collection::vec(
        select(vec!["a", "b", "c", "d", "e", "f", "g", "h", "x"]),
        1..7,
    )
    .prop_map(|w| w.into_iter().map(String::from).collect())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// I-10 proptest: 작은 B(log2 0·1·2), 동점, 큰 tf, 적대 매개변수, k = 1..N+1.
    #[test]
    fn maxscore_equals_exhaustive_random(
        docs in corpus_strategy(),
        log2 in 0u8..=2,
        scorers in prop::collection::vec(scorer_strategy(), 1..4),
        queries in prop::collection::vec(query_strategy(), 1..5),
    ) {
        let index = build(&docs, Layout::Single, log2);
        let ks: Vec<usize> = (1..=index.num_docs() as usize + 1).collect();
        // 토큰이 하나도 없는 말뭉치는 avgdl 0 이라 상한이 없다(전수).
        let expect = if index.total_tokens() == 0 {
            Route::Exhaustive(Fallback::Scorer)
        } else {
            Route::MaxScore
        };
        for scorer in scorers {
            check_same(&index, scorer, Strategy::MaxScore, &queries, &ks, expect)?;
        }
    }
}
