//! 채점 종류([`Scorer`])의 시험: 손으로 센 BM25+ 고정값, 엔진 = oracle(I-6), δ = 0 이면 BM25 와 비트가 같다(I-7),
//! 단어 몫의 범위와 tf 단조성(I-8), δ 거부.

use std::sync::OnceLock;

use hapax_core::analysis::{Analyzer, Arm};
use hapax_core::index::{self, Index};
use hapax_core::oracle::Oracle;
use hapax_core::search::{Bm25, Bm25Plus, Hit, Scorer, Searcher};
use proptest::prelude::*;

fn ws() -> &'static Analyzer {
    static WS: OnceLock<Analyzer> = OnceLock::new();
    WS.get_or_init(|| Analyzer::new(Arm::Ws).unwrap())
}

fn m() -> &'static Analyzer {
    static M: OnceLock<Analyzer> = OnceLock::new();
    M.get_or_init(|| Analyzer::new(Arm::M).unwrap())
}

fn build(analyzer: &Analyzer, docs: &[(&str, &str)]) -> (Index, Oracle) {
    let index = Index::from_bytes(index::build_bytes(analyzer, docs, 2).unwrap()).unwrap();
    let tokens: Vec<_> = docs
        .iter()
        .map(|(_, text)| analyzer.tokens(text).unwrap())
        .collect();
    (index, Oracle::from_docs(tokens.iter().map(Vec::as_slice)))
}

fn plus(k1: f64, b: f64, delta: f64) -> Scorer {
    Bm25Plus::new(Bm25::new(k1, b).unwrap(), delta)
        .unwrap()
        .into()
}

/// BM25 계열 채점의 단어 몫(`Scorer::term_score` 는 crate 밖에 없다 — 갈래의 함수를 부른다).
fn term_score(scorer: Scorer, weight: f64, tf: u32, norm: f64) -> f64 {
    match scorer {
        Scorer::Bm25(params) => params.term_score(weight, tf, norm),
        Scorer::Bm25Plus(params) => params.term_score(weight, tf, norm),
        _ => unreachable!("BM25 계열만"),
    }
}

/// BM25 계열 채점의 길이 정규화.
fn norm(scorer: Scorer, dl: u32, avgdl: f64) -> f64 {
    scorer.bm25().expect("BM25 계열만").norm(dl, avgdl)
}

fn bits(hits: &[Hit]) -> Vec<(u32, u64)> {
    hits.iter().map(|h| (h.doc, h.score.to_bits())).collect()
}

/// 엔진 top-k 와 oracle top-(k+1) 의 앞 k 개가 (docid, 점수 비트)까지 같은지 본다. oracle 을 하나 더 구하는 것은
/// k 번째와 k+1 번째가 동점일 때(경계 동점) docid 오름차순으로 자른 결과까지 같아야 하기 때문이다. 경계 동점이
/// 있었으면 `true`.
fn check_k_plus_one(
    searcher: &mut Searcher<'_>,
    oracle: &Oracle,
    terms: &[String],
    scorer: Scorer,
    k: usize,
) -> Result<bool, String> {
    let engine = searcher.search(terms, k).unwrap();
    let mut expected = oracle.search(terms, scorer, k + 1).unwrap();
    let tied = expected.len() > k && expected[k - 1].score.to_bits() == expected[k].score.to_bits();
    expected.truncate(k);
    if bits(&engine) == bits(&expected) {
        Ok(tied)
    } else {
        Err(format!(
            "{} {terms:?} k={k}: {engine:?} != {expected:?}",
            scorer.name()
        ))
    }
}

// ── 손으로 센 고정값 ──────────────────────────────────────────────────────────────────────────────────

/// ws 로 센 말뭉치(N 3, Σ dl 12, avgdl 4):
///
/// | 문서 | 글 | dl | tf |
/// |---|---|--:|---|
/// | d0 | `a b` | 2 | a 1, b 1 |
/// | d1 | `a a c d` | 4 | a 2, c 1, d 1 |
/// | d2 | `c c c c c c` | 6 | c 6 |
///
/// df: a 2, b 1, c 2. idf(df 2) = ln(1 + 1.5/2.5) = ln 1.6, idf(df 1) = ln(1 + 2.5/1.5) = ln(8/3).
/// k1 1, b 0.5 이면 norm = 0.5 + 0.5·dl/4 = 0.75(d0)·1(d1)·1.25(d2), q = 2tf/(tf + norm).
/// 손으로 센 기대값: (docid, BM25+ 점수, BM25 점수).
type Expected = (u32, f64, f64);

const HAND: [(&str, &str); 3] = [("d0", "a b"), ("d1", "a a c d"), ("d2", "c c c c c c")];

#[test]
fn bm25_plus_matches_hand_counted_scores() {
    let (index, oracle) = build(ws(), &HAND);
    assert_eq!((index.num_docs(), index.total_tokens()), (3, 12));
    let scorer = plus(1.0, 0.5, 1.0);
    let bm25 = Scorer::from(Bm25::new(1.0, 0.5).unwrap());
    let (ln16, ln83) = (1.6f64.ln(), (8.0f64 / 3.0).ln());
    // (질의, 순위 순서의 [`Expected`])
    let cases: [(&str, &[Expected]); 2] = [
        // "a c": d0 a q 8/7. d1 a q 4/3 + c q 1. d2 c q 12/7.25 = 48/29.
        //   BM25+ 는 단어마다 (q + 1) 이라 d0 15/7, d1 (7/3 + 2) = 13/3, d2 77/29 (모두 × ln 1.6).
        (
            "a c",
            &[
                (1, 13.0 / 3.0 * ln16, 7.0 / 3.0 * ln16),
                (2, 77.0 / 29.0 * ln16, 48.0 / 29.0 * ln16),
                (0, 15.0 / 7.0 * ln16, 8.0 / 7.0 * ln16),
            ],
        ),
        // "b a a": a 는 c_t 2. d0 b (8/7 + 1)·ln(8/3) + a 2·(8/7 + 1)·ln 1.6. d1 a 2·(4/3 + 1)·ln 1.6. d2 는 없다.
        //   δ 도 c_t 배가 된다(가중치 c_t·idf 를 (q + δ) 에 곱한다).
        (
            "b a a",
            &[
                (
                    0,
                    15.0 / 7.0 * ln83 + 30.0 / 7.0 * ln16,
                    8.0 / 7.0 * ln83 + 16.0 / 7.0 * ln16,
                ),
                (1, 14.0 / 3.0 * ln16, 8.0 / 3.0 * ln16),
            ],
        ),
    ];
    for (query, expected) in cases {
        let terms = ws().terms(query).unwrap();
        for scorer in [scorer, bm25] {
            let engine = Searcher::new(&index, scorer).search(&terms, 10).unwrap();
            let from_oracle = oracle.search(&terms, scorer, 10).unwrap();
            assert_eq!(bits(&engine), bits(&from_oracle), "{query}");
            assert_eq!(engine.len(), expected.len(), "{query}: {engine:?}");
            for (hit, &(doc, plus_score, bm25_score)) in engine.iter().zip(expected) {
                let want = if scorer.delta().is_some() {
                    plus_score
                } else {
                    bm25_score
                };
                assert_eq!(hit.doc, doc, "{query} {}: {engine:?}", scorer.name());
                assert!(
                    (hit.score - want).abs() <= 1e-12 * want,
                    "{query} {} d{doc}: {} != {want}",
                    scorer.name(),
                    hit.score
                );
            }
        }
    }
    // 소수로도 박아 둔다(ln 1.6 = 0.4700036292457356, ln(8/3) = 0.9808292530117262).
    let mut searcher = Searcher::new(&index, scorer);
    for (query, top) in [("a c", 2.0366823933981877), ("b a a", 4.116078238935423)] {
        let hits = searcher.search(&ws().terms(query).unwrap(), 1).unwrap();
        assert!((hits[0].score - top).abs() < 1e-12, "{query}: {hits:?}");
    }
}

/// δ 는 단어가 있는 문서에만 더한다: 질의 단어가 하나도 없는 문서는 BM25+ 에서도 나오지 않고, 맞은 문서 집합은
/// BM25 와 같다.
#[test]
fn delta_is_added_only_where_the_term_occurs() {
    let (index, _) = build(ws(), &HAND);
    let terms = ws().terms("b").unwrap();
    let hits = Searcher::new(&index, plus(1.0, 0.5, 5.0))
        .search(&terms, 10)
        .unwrap();
    assert_eq!(hits.iter().map(|h| h.doc).collect::<Vec<_>>(), [0]);
    let none = Searcher::new(&index, plus(1.0, 0.5, 5.0))
        .search(&ws().terms("없는 z").unwrap(), 10)
        .unwrap();
    assert!(none.is_empty());
}

// ── I-6: 엔진 = oracle ────────────────────────────────────────────────────────────────────────────────

const CORPUS: [(&str, &str); 9] = [
    ("d0", "형태소 분석기는 검색을 돕는다. 검색 검색 검색!"),
    ("d1", "BM25 는 단어 빈도와 문서 길이로 점수를 낸다"),
    ("d2", ""),
    ("d3", "Rust 로 만든 검색 엔진 hapax, rust RUST"),
    (
        "d4",
        "긴 문서: 검색 엔진 색인 사전 포스팅 위치 간격 VByte 체크섬 원자 교체 검색 엔진 엔진 길이 점수",
    ),
    ("d5", "!!! ... ???"),
    // 같은 글 셋: 어느 θ·δ 에서도 점수가 같아 경계 동점을 만든다.
    ("d6", "검색 엔진"),
    ("d7", "검색 엔진"),
    ("d8", "검색 엔진"),
];

const QUERIES: [&str; 7] = [
    "검색",
    "검색 엔진 검색",
    "엔진",
    "BM25 점수 문서 길이",
    "rust hapax",
    "형태소 분석기는 검색을 어떻게 돕나요?",
    "없는",
];

#[test]
fn engine_matches_oracle_with_k_plus_one_on_fixed_corpus() {
    for analyzer in [ws(), m()] {
        let (index, oracle) = build(analyzer, &CORPUS);
        for (k1, b) in [(1.2, 0.75), (0.9, 0.4), (0.0, 0.0), (2.0, 1.0)] {
            for delta in [0.0, 0.25, 1.0, 3.0] {
                let scorer = plus(k1, b, delta);
                let mut searcher = Searcher::new(&index, scorer);
                assert_eq!(searcher.scorer(), scorer);
                let mut tied = 0usize;
                for query in QUERIES {
                    let terms = analyzer.terms(query).unwrap();
                    for k in 1..=CORPUS.len() + 1 {
                        tied += usize::from(
                            check_k_plus_one(&mut searcher, &oracle, &terms, scorer, k)
                                .unwrap_or_else(|e| {
                                    panic!("{:?} ({k1}, {b}, {delta}): {e}", analyzer.arm())
                                }),
                        );
                    }
                }
                // 같은 글 셋이 이 (분석기, θ, δ) 에서도 경계 동점을 만들었는지 — 동점 규칙(docid 오름차순)까지
                // 견줬다는 뜻이다.
                assert!(
                    tied > 0,
                    "{:?} ({k1}, {b}, {delta}): 경계 동점이 없다",
                    analyzer.arm()
                );
            }
        }
    }
}

/// 작은 낱말 집합으로 무작위 말뭉치를 만든다. 낱말이 적어 동점·긴 포스팅·한 문서 안 반복이 자주 생긴다.
fn corpus_strategy() -> impl Strategy<Value = Vec<String>> {
    let words = prop::sample::select(vec![
        "가", "나", "다", "검색", "엔진", "a", "B", "c1", "Rust", "rust", "😀", "x_y", "...",
    ]);
    let doc = prop::collection::vec(words, 0..30).prop_map(|w| w.join(" "));
    prop::collection::vec(doc, 0..40)
}

fn queries_strategy() -> impl Strategy<Value = Vec<Vec<&'static str>>> {
    prop::collection::vec(
        prop::collection::vec(
            prop::sample::select(vec![
                "가", "나", "검색", "엔진", "a", "b", "rust", "없음", "😀", "x",
            ]),
            0..6,
        ),
        1..6,
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// I-6: BM25+ 엔진 top-k = oracle top-(k+1) 의 앞 k 개(docid, 점수 비트). df 도 같다.
    /// I-7: δ = 0 인 BM25+ 는 엔진·oracle 모두 BM25 와 (docid, 점수 비트)가 같다.
    #[test]
    fn bm25_plus_engine_matches_oracle_and_zero_delta_is_bm25(
        texts in corpus_strategy(),
        queries in queries_strategy(),
        k in 1usize..12,
        k1 in 0.0f64..3.0,
        b in 0.0f64..=1.0,
        delta in 0.0f64..3.0,
    ) {
        let ids: Vec<String> = (0..texts.len()).map(|i| format!("doc-{i}")).collect();
        let docs: Vec<(&str, &str)> = ids.iter().map(String::as_str).zip(texts.iter().map(String::as_str)).collect();
        let (index, oracle) = build(ws(), &docs);
        let bm25 = Scorer::from(Bm25::new(k1, b).unwrap());
        let (scorer, zero) = (plus(k1, b, delta), plus(k1, b, 0.0));
        let mut searcher = Searcher::new(&index, scorer);
        let mut base = Searcher::new(&index, bm25);
        let mut zeroed = Searcher::new(&index, zero);
        for query in &queries {
            let terms = ws().terms(&query.join(" ")).unwrap();
            if let Err(e) = check_k_plus_one(&mut searcher, &oracle, &terms, scorer, k) {
                prop_assert!(false, "{}", e);
            }
            let want = bits(&base.search(&terms, k).unwrap());
            prop_assert_eq!(bits(&zeroed.search(&terms, k).unwrap()), want.clone());
            prop_assert_eq!(bits(&oracle.search(&terms, zero, k).unwrap()), want);
            for term in &terms {
                prop_assert_eq!(index.term(term).unwrap().map_or(0, |p| p.df), oracle.df(term));
            }
        }
    }
}

// ── I-7: δ = 0 이면 BM25 ──────────────────────────────────────────────────────────────────────────────

/// 고정 말뭉치에서 BM25(1.2, 0.75)·(0.9, 0.4)의 결과와 δ = 0 인 BM25+ 의 결과가 비트까지 같다. 맞은 문서 전부다.
#[test]
fn zero_delta_is_bm25_on_fixed_corpus() {
    for analyzer in [ws(), m()] {
        let (index, oracle) = build(analyzer, &CORPUS);
        for (k1, b) in [(1.2, 0.75), (0.9, 0.4), (0.0, 0.0), (2.0, 1.0)] {
            let bm25 = Scorer::from(Bm25::new(k1, b).unwrap());
            let zero = plus(k1, b, 0.0);
            for query in QUERIES {
                let terms = analyzer.terms(query).unwrap();
                let want = bits(&Searcher::new(&index, bm25).search(&terms, 100).unwrap());
                let engine = Searcher::new(&index, zero).search(&terms, 100).unwrap();
                assert_eq!(bits(&engine), want, "{query} ({k1}, {b})");
                assert_eq!(bits(&oracle.search(&terms, zero, 100).unwrap()), want);
                // δ > 0 이면 맞은 문서의 점수가 모두 커진다(맞은 문서 집합은 같다).
                let bigger = Searcher::new(&index, plus(k1, b, 1.0))
                    .search(&terms, 100)
                    .unwrap();
                let mut docs: Vec<_> = bigger.iter().map(|h| h.doc).collect();
                let mut base: Vec<_> = engine.iter().map(|h| h.doc).collect();
                docs.sort_unstable();
                base.sort_unstable();
                assert_eq!(docs, base, "{query}");
                for hit in &bigger {
                    let old = engine.iter().find(|h| h.doc == hit.doc).unwrap();
                    assert!(hit.score > old.score, "{query} d{}", hit.doc);
                }
            }
        }
    }
}

// ── I-8: 단어 몫의 범위와 tf 단조성 ───────────────────────────────────────────────────────────────────

/// k1 = 0 이면 포화가 계단이다(q = 1 = k1 + 1). 그때 몫은 상한 `c_t·idf·(k1+1+δ)` 와 **같다** — 아래 proptest 의
/// 엄격한 부등식은 수학적으로 k1 > 0 에서만이고, f64 에서는 norm 이 tf 에 비해 아주 작지 않을 때만이다(k1 ≥ 0.1 로 둔다).
#[test]
fn zero_k1_reaches_the_bound_exactly() {
    for delta in [0.0, 1.0] {
        let scorer = plus(0.0, 0.75, delta);
        let weight = Bm25::weight(2, 100, 7);
        for (tf, dl) in [(1, 1), (3, 50), (40, 40)] {
            let norm = norm(scorer, dl, 9.5);
            assert_eq!(norm, 0.0);
            let bound = weight * ((0.0 + 1.0) + delta);
            assert_eq!(term_score(scorer, weight, tf, norm), bound);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// I-8: tf ≥ 1 인 문서의 단어 몫은 0 보다 크고 `c_t·idf·(k1+1+δ)` 보다 작다(k1 > 0). tf 를 늘리면 몫이 줄지 않는다.
    /// BM25(δ 없음)와 BM25+ 둘 다. 범위는 반올림이 부등식을 뒤집지 않을 만큼(norm ≥ 1e-4, tf ≤ 300)이다.
    #[test]
    fn term_score_is_positive_bounded_and_monotone_in_tf(
        count in 1u32..6,
        n in 1u32..2_000_000,
        df_frac in 0.0f64..=1.0,
        tf in 1u32..300,
        extra in 0u32..2_000,
        avgdl in 1.0f64..1_000.0,
        k1 in 0.1f64..3.0,
        b in 0.0f64..=1.0,
        delta in prop::option::of(0.0f64..10.0),
    ) {
        let df = 1 + ((f64::from(n - 1) * df_frac) as u32).min(n - 1);
        let bm25 = Bm25::new(k1, b).unwrap();
        let scorer = match delta {
            None => Scorer::from(bm25),
            Some(delta) => plus(k1, b, delta),
        };
        let weight = Bm25::weight(count, n, df);
        let bound = weight * ((k1 + 1.0) + delta.unwrap_or(0.0));
        // 단어가 tf 번 있는 문서는 dl ≥ tf 다. 아래에서 tf + 1 도 보므로 dl ≥ tf + 1 로 둔다.
        let dl = tf + 1 + extra;
        let norm = norm(scorer, dl, avgdl);
        let score = term_score(scorer, weight, tf, norm);
        prop_assert!(score > 0.0 && score.is_finite(), "{score}");
        prop_assert!(score < bound, "{score} !< {bound}");
        // 같은 문서(같은 dl·norm)에서 tf 만 늘린다.
        let more = term_score(scorer, weight, tf + 1, norm);
        prop_assert!(more >= score, "tf {tf} → {}: {score} → {more}", tf + 1);
        // δ 는 BM25 몫 위에 있다: BM25+ ≥ BM25, 그 차는 c_t·idf·δ 에 가깝다.
        let base = bm25.term_score(weight, tf, norm);
        if let Some(delta) = delta {
            prop_assert!(score >= base);
            prop_assert!((score - base - weight * delta).abs() <= 1e-9 * bound);
        } else {
            prop_assert_eq!(score.to_bits(), base.to_bits());
        }
    }

    /// I-7(몫 단위): δ = 0 인 BM25+ 의 몫은 BM25 의 몫과 비트가 같다. 가중치·tf·norm 을 넓게 고른다.
    #[test]
    fn zero_delta_term_score_has_bm25_bits(
        weight in 1e-10f64..1e11,
        tf in 1u32..=u32::MAX,
        norm in 0.0f64..1e12,
        k1 in 0.0f64..=Bm25::MAX_K1,
        b in 0.0f64..=1.0,
    ) {
        let bm25 = Bm25::new(k1, b).unwrap();
        let zero = Bm25Plus::new(bm25, 0.0).unwrap();
        prop_assert_eq!(
            zero.term_score(weight, tf, norm).to_bits(),
            bm25.term_score(weight, tf, norm).to_bits()
        );
    }
}
