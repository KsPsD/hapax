//! 판 2(필드 색인)와 BM25F·BM25F+ 의 시험.
//!
//! - 고정 바이트: 고정 말뭉치 × layout `first-line`·`note` × 분석기 ws·M.
//! - I-1·I-2: `check_invariants`(필드 블록·필드 길이)와 proptest.
//! - I-3: 판 2 의 문서 블록·위치 블록 바이트 = 같은 입력의 판 1 바이트.
//! - I-4: 판 2 색인에서 낸 BM25·BM25+ = 판 1 색인의 것(docid, 점수 비트).
//! - I-6: 엔진 = oracle(BM25F·BM25F+, k+1 경계 동점까지).
//! - I-7: δ = 0 이면 BM25F+ = BM25F(비트).
//! - I-8: 단어 몫의 범위와 tf_f·w_f 단조성.
//! - 손으로 센 BM25F 고정값, 거부 시험.
//!
//! I-5(병합 = 전체)는 `tests/merge.rs` 가 layout 셋 모두로 본다.

use std::sync::OnceLock;

use hapax_core::analysis::{Analyzer, Arm, hex};
use hapax_core::fields::Layout;
use hapax_core::index::{self, Builder, Doc, FORMAT_VERSION, Index};
use hapax_core::oracle::Oracle;
use hapax_core::search::{Bm25, Bm25F, Bm25Plus, Hit, Scorer, Searcher};
use proptest::prelude::*;
use sha2::{Digest, Sha256};

fn analyzer(arm: Arm) -> &'static Analyzer {
    static WS: OnceLock<Analyzer> = OnceLock::new();
    static M: OnceLock<Analyzer> = OnceLock::new();
    static G: OnceLock<Analyzer> = OnceLock::new();
    static MIXED: OnceLock<Analyzer> = OnceLock::new();
    let cell = match arm {
        Arm::Ws => &WS,
        Arm::M => &M,
        Arm::G => &G,
        Arm::MMixed => &MIXED,
    };
    cell.get_or_init(|| Analyzer::new(arm).unwrap())
}

fn ws() -> &'static Analyzer {
    analyzer(Arm::Ws)
}

const FIELD_LAYOUTS: [Layout; 2] = [Layout::FirstLine, Layout::Note];

fn build<I: AsRef<str> + Sync, T: AsRef<str> + Sync>(
    analyzer: &Analyzer,
    layout: Layout,
    docs: &[(I, T)],
    threads: usize,
) -> Vec<u8> {
    let mut builder = Builder::new(analyzer, threads)
        .unwrap()
        .with_layout(layout)
        .unwrap();
    builder.add(docs).unwrap();
    builder.to_bytes().unwrap().0
}

fn open(bytes: Vec<u8>) -> Index {
    Index::from_bytes(bytes).unwrap()
}

/// 필드 묶음으로 센 oracle.
fn field_oracle(analyzer: &Analyzer, layout: Layout, docs: &[(&str, &str)]) -> Oracle {
    let mut oracle = Oracle::new(None);
    for (_, text) in docs {
        oracle.add_doc(&layout.tokens(analyzer, text).unwrap());
    }
    oracle
}

fn bits(hits: &[Hit]) -> Vec<(u32, u64)> {
    hits.iter().map(|h| (h.doc, h.score.to_bits())).collect()
}

/// 체크섬을 다시 맞춘다(조작 파일을 만드는 시험용).
fn rechecksum(raw: &mut [u8]) {
    let mut hasher = Sha256::new();
    hasher.update(&raw[..8]);
    hasher.update(&raw[40..]);
    let checksum: [u8; 32] = hasher.finalize().into();
    raw[8..40].copy_from_slice(&checksum);
}

fn bm25f(layout: Layout, k1: f64, b: &[f64], w: &[f64], delta: Option<f64>) -> Scorer {
    let params = Bm25F::new(layout, k1, b, w).unwrap();
    match delta {
        None => params.into(),
        Some(delta) => params.with_delta(delta).unwrap().into(),
    }
}

/// 노트 모양의 작은 말뭉치(합성 글): 첫 줄, front matter, H1·H2, 펜스 안 `#`, 빈 글, 첫 줄만 있는 글.
const NOTES: [(&str, &str); 8] = [
    (
        "n0",
        "검색 엔진\n# 검색 엔진 설계\n본문 검색 색인 사전\n## 포스팅\n위치 간격",
    ),
    (
        "n1",
        "형태소\n---\ntags: [검색]\n---\n# 분석기\n형태소 분석기는 검색을 돕는다",
    ),
    ("n2", ""),
    ("n3", "제목만"),
    (
        "n4",
        "rust\n```\n# 펜스 안\n```\nRust 로 만든 검색 엔진 rust RUST",
    ),
    ("n5", "길이\n\n점수\n===\nBM25 는 문서 길이로 점수를 낸다"),
    ("n6", "검색 엔진\n검색 엔진"),
    ("n7", "검색 엔진\n검색 엔진"),
];

// ── 고정 바이트 ──────────────────────────────────────────────────────────────────────────────────────

/// 고정 말뭉치: 여러 바이트 VByte 를 덮는다. 첫 줄의 드문 낱말이 간격 70(필드 블록 값 `간격 << 1` 이 2바이트), title
/// tf 1 과 여럿, 헤딩 줄, 빈 글, 긴 본문(위치 간격 3바이트).
fn pinned_corpus() -> Vec<(String, String)> {
    let mut docs: Vec<(String, String)> = (0..90usize)
        .map(|i| {
            let mut title = format!("공통 w{}", i % 7);
            if i.is_multiple_of(3) {
                title.push_str(" 검색 검색");
            }
            if [0, 70, 89].contains(&i) {
                title.push_str(" 드문낱말");
            }
            let heading = if i.is_multiple_of(4) {
                "\n## 엔진 머리 검색"
            } else {
                ""
            };
            (
                format!("d{i:02}"),
                format!(
                    "{title}\n# 첫 머리 w{}{heading}\n본문 검색 엔진 낱말",
                    i % 5
                ),
            )
        })
        .collect();
    docs[5].1.clear();
    docs[6].1 = "Rust 😀\nx_y ... 형태소 RUST".to_owned();
    docs[40].1 = format!(
        "멀리 제목\n{}",
        (0..17_100usize)
            .map(|p| match p {
                0 | 17_000 => "멀리".to_owned(),
                p if p.is_multiple_of(200) => "마디".to_owned(),
                p => format!("t{}", p % 50),
            })
            .collect::<Vec<_>>()
            .join(" ")
    );
    docs
}

/// 필드 색인 바이트의 sha256(고정 말뭉치 × layout 둘 × 분석기 둘, 스레드 수와 무관). 헤더·사전·문서 블록·필드 블록·
/// 위치·필드 길이·블록 표의 부호화가 바뀌면 이 값이 바뀐다. 그때는 `FORMAT_VERSION` 을 올리고 값을 고친다. layout
/// 규칙이 바뀌어도 바뀌지만 그쪽은 `fingerprints_are_pinned` 가 먼저 알린다.
///
/// 판 3(W5 PR 1)에서 판 3 값을 새로 박았다(판 3 헤더, df > B 인 단어의 블록 표 — 이 말뭉치는 df ≤ 90 이라 기본 B 에서는
/// 표가 없다). 필드 블록·문서 블록·위치 부호화는 그대로다: 같은 색인을 판 2 로 내린 바이트(`to_legacy_bytes`)의 sha256 은
/// 판 3 전의 이 시험 값 그대로다.
#[test]
fn field_index_bytes_are_pinned() {
    let docs = pinned_corpus();
    // (분석기, layout, 판 3 sha256, 판 2 로 내린 바이트의 sha256 = 판 3 전 값)
    let cases = [
        (
            Arm::Ws,
            Layout::FirstLine,
            "c3a2ce815cd53699c829de8837bb70d3e22b426017556777737592e4d14aa549",
            "0241d2158c4b6ab58fc46db4455959f03e572be1a51a225b361ba2dc078c5a80",
        ),
        (
            Arm::Ws,
            Layout::Note,
            "f310fd5c2c8935bb0bfa32384d69d9238ad8923ee24f4eb573a43bbac6b33867",
            "023ea6985356ca7588b823df7a416b43a0777059e93d96a6a12ce7117534d502",
        ),
        (
            Arm::M,
            Layout::FirstLine,
            "bfcba48b8562631d2e73fb5ae4d26c0b5189fe5186a4c4d735ead640bce95a22",
            "bdc213a50d7da8ecd6d3b444eef3a6df6779aa6d14c07ed5979c9a362f2acadf",
        ),
        (
            Arm::M,
            Layout::Note,
            "d6ef405ea06b4169500bf46108c487e76d9236ae6cfb0b5861f85c7a03b651fa",
            "50ff128fee491ffb4483cfc6097ab4974a009e49732e85067c4f9bdf6888dd34",
        ),
    ];
    let mut got = Vec::new();
    let mut want = Vec::new();
    for (arm, layout, expected, legacy) in cases {
        for threads in [1, 3] {
            let raw = build(analyzer(arm), layout, &docs, threads);
            let index = open(raw.clone());
            assert_eq!(index.header().version, FORMAT_VERSION);
            index.check_invariants().unwrap();
            let down = index.to_legacy_bytes().unwrap();
            got.push(format!(
                "{arm:?} {layout:?} {} {}",
                hex(&Sha256::digest(&raw)),
                hex(&Sha256::digest(&down))
            ));
            want.push(format!("{arm:?} {layout:?} {expected} {legacy}"));
        }
    }
    assert_eq!(
        got, want,
        "부호화를 바꿨으면 FORMAT_VERSION 을 올리고 이 값을 고쳐라"
    );
}

/// 필드 블록 항목의 바이트를 손으로 박는다(F = 2 의 tf 1 표지, F = 3 의 mask).
#[test]
fn field_block_bytes_by_hand() {
    // first-line, ws: "a" 는 d0 title tf 1, d1 title tf 3(+ 본문 1), d2 본문에만.
    let docs = [("d0", "a\nb"), ("d1", "a a a\na"), ("d2", "b\na")];
    let index = open(build(ws(), Layout::FirstLine, &docs, 1));
    let a = index.term("a").unwrap().unwrap();
    // 간격 0 << 1 | 1, 간격 1 << 1 | 0 · tf 3
    assert_eq!(a.field_block(), [0b1, 0b10, 3]);
    let mut reader = a.fields();
    assert_eq!(reader.next_entry().unwrap(), Some((0, [1, 0, 0])));
    assert_eq!(reader.next_entry().unwrap(), Some((1, [3, 0, 0])));
    assert_eq!(reader.next_entry().unwrap(), None);
    // "b" 는 d2 의 title 에 tf 1: 간격 2 << 1 | 1.
    assert_eq!(
        index.term("b").unwrap().unwrap().field_block(),
        [(2 << 1) | 1]
    );
    // note, ws: "h" 는 d0 의 heading 에 2번, d1 의 title(H1)에 1번과 heading 에 1번.
    let docs = [("d0", "x\n## h h"), ("d1", "y\n# h\n## h z")];
    let index = open(build(ws(), Layout::Note, &docs, 1));
    let h = index.term("h").unwrap().unwrap();
    // d0: 간격 0 << 2 | 0b10, tf_heading 2. d1: 간격 1 << 2 | 0b11, tf_title 1, tf_heading 1.
    assert_eq!(h.field_block(), [0b10, 2, (1 << 2) | 0b11, 1, 1]);
    assert_eq!(index.field_len(0, 0).unwrap(), 1);
    assert_eq!(index.field_len(0, 1).unwrap(), 2);
    assert_eq!(index.field_len(0, 2).unwrap(), 0);
    assert_eq!(index.field_len(1, 0).unwrap(), 2);
    assert_eq!(index.field_len(1, 1).unwrap(), 2);
    assert_eq!(index.field_len(1, 2).unwrap(), 0);
    assert!(index.field_len(1, 3).is_err());
    assert!(index.field_len(2, 0).is_err());
    assert_eq!(index.field_total(0).unwrap(), 3);
    assert_eq!(index.field_total(1).unwrap(), 4);
    assert_eq!(index.layout(), Layout::Note);
    assert_eq!(index.num_fields(), 3);
}

// ── I-1·I-2·I-3·I-4 ──────────────────────────────────────────────────────────────────────────────────

/// 판 2 의 문서 블록·위치 블록·문서 길이·id 가 같은 입력의 판 1 과 바이트가 같다(I-3). 단어 집합·df·N·Σ dl 도 같다.
fn assert_same_blocks(single: &Index, fields: &Index) -> Result<(), TestCaseError> {
    prop_assert_eq!(single.num_terms(), fields.num_terms());
    prop_assert_eq!(single.num_docs(), fields.num_docs());
    prop_assert_eq!(single.total_tokens(), fields.total_tokens());
    let mut terms = 0;
    fields
        .for_each_term(|term, postings| {
            let term = std::str::from_utf8(term).unwrap();
            let other = single.term(term)?.expect("판 1 에도 있다");
            assert_eq!(postings.df, other.df, "{term}");
            assert_eq!(postings.doc_block(), other.doc_block(), "{term}");
            assert_eq!(
                postings.position_block()?,
                other.position_block()?,
                "{term}"
            );
            assert!(other.field_block().is_empty());
            terms += 1;
            Ok(())
        })
        .unwrap();
    prop_assert_eq!(terms, single.num_terms());
    for doc in 0..single.num_docs() {
        prop_assert_eq!(single.doc_len(doc).unwrap(), fields.doc_len(doc).unwrap());
        prop_assert_eq!(
            single.external_id(doc).unwrap(),
            fields.external_id(doc).unwrap()
        );
    }
    Ok(())
}

#[test]
fn fixed_corpus_blocks_and_bm25_match_single() {
    let docs = pinned_corpus();
    for arm in [Arm::Ws, Arm::M, Arm::MMixed] {
        let single = open(index::build_bytes(analyzer(arm), &docs, 2).unwrap());
        for layout in FIELD_LAYOUTS {
            let fields = open(build(analyzer(arm), layout, &docs, 2));
            let report = fields.check_invariants().unwrap();
            let summary = report.fields.as_ref().unwrap();
            assert!(summary.entries > 0);
            assert_eq!(
                summary.lens.iter().sum::<u64>(),
                fields.total_tokens(),
                "I-1"
            );
            assert_same_blocks(&single, &fields).unwrap();
            for scorer in [
                Scorer::from(Bm25::new(0.9, 0.4).unwrap()),
                Bm25Plus::new(Bm25::new(1.2, 0.75).unwrap(), 1.0)
                    .unwrap()
                    .into(),
            ] {
                for query in ["검색", "검색 엔진 머리", "멀리 마디 t3", "드문낱말 w3"]
                {
                    let terms = analyzer(arm).terms(query).unwrap();
                    let a = Searcher::new(&single, scorer).search(&terms, 1000).unwrap();
                    let b = Searcher::new(&fields, scorer).search(&terms, 1000).unwrap();
                    assert_eq!(bits(&a), bits(&b), "I-4 {arm:?} {layout:?} {query}");
                }
            }
        }
    }
}

/// 줄·헤딩·펜스 표지를 섞은 무작위 글.
fn text_strategy() -> impl Strategy<Value = String> {
    let piece = prop::sample::select(vec![
        "가",
        "나",
        "검색",
        "엔진",
        "a",
        "B",
        "rust",
        "😀",
        "x_y",
        "...",
        "\n",
        "\n",
        "\n# ",
        "\n## ",
        "\n---\n",
        "\n```\n",
        "\n===\n",
        " ",
        "재무제표",
    ]);
    prop::collection::vec(piece, 0..30).prop_map(|p| p.join(" "))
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
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// I-1·I-2(check_invariants)·I-3(블록 바이트)·I-4(BM25·BM25+ 비트)를 무작위 말뭉치·layout 둘·분석기 넷으로.
    #[test]
    fn field_index_matches_single_index(
        texts in prop::collection::vec(text_strategy(), 0..25),
        queries in queries_strategy(),
        k1 in 0.0f64..3.0,
        b in 0.0f64..=1.0,
        delta in 0.0f64..3.0,
    ) {
        let docs: Vec<(String, &str)> = texts.iter().enumerate().map(|(i, t)| (format!("d{i}"), t.as_str())).collect();
        for arm in Arm::ALL {
            let analyzer = analyzer(arm);
            let single = open(index::build_bytes(analyzer, &docs, 2).unwrap());
            for layout in FIELD_LAYOUTS {
                let raw = build(analyzer, layout, &docs, 2);
                prop_assert_eq!(&raw, &build(analyzer, layout, &docs, 1));
                let fields = open(raw);
                fields.check_invariants().unwrap();
                // I-1: 문서마다 Σ_f len_f = dl, 필드 길이 = 필드 토큰 수.
                for (d, (_, text)) in docs.iter().enumerate() {
                    let expected = layout.tokens(analyzer, text).unwrap().lengths();
                    let got: Vec<u32> = (0..layout.fields().len()).map(|f| fields.field_len(d as u32, f).unwrap()).collect();
                    prop_assert_eq!(&got, &expected);
                    prop_assert_eq!(got.iter().sum::<u32>(), fields.doc_len(d as u32).unwrap());
                }
                assert_same_blocks(&single, &fields)?;
                for scorer in [
                    Scorer::from(Bm25::new(k1, b).unwrap()),
                    Bm25Plus::new(Bm25::new(k1, b).unwrap(), delta).unwrap().into(),
                ] {
                    let mut a = Searcher::new(&single, scorer);
                    let mut c = Searcher::new(&fields, scorer);
                    for query in &queries {
                        let terms = analyzer.terms(&query.join(" ")).unwrap();
                        prop_assert_eq!(bits(&a.search(&terms, 50).unwrap()), bits(&c.search(&terms, 50).unwrap()));
                    }
                }
            }
        }
    }
}

// ── 손으로 센 BM25F ─────────────────────────────────────────────────────────────────────────────────

/// ws, `first-line` 으로 센 말뭉치(N 3):
///
/// | 문서 | 글 | title | body |
/// |---|---|---|---|
/// | d0 | `a b\nc` | a, b (2) | c (1) |
/// | d1 | `c\na a c` | c (1) | a, a, c (3) |
/// | d2 | `d\nc` | d (1) | c (1) |
///
/// avglen: title 4/3, body 5/3. k1 1, b = (0.5, 0), w = (2, 1).
/// B_title = 0.5 + 0.5·len/(4/3) = 0.5 + 3len/8: d0 5/4, d1·d2 7/8 → inv_title = 2/B: 8/5, 16/7, 16/7.
/// B_body = 1 → inv_body = 1. q = 2x/(x + 1).
/// df: a 2 → idf ln(1 + 1.5/2.5) = ln 1.6. c 3 → idf ln(1 + 0.5/3.5) = ln(8/7).
/// - "a": d0 x = 8/5 → q 16/13. d1 x = 2 → q 4/3.
/// - "c": d0 x = 1 → q 1. d1 x = 16/7 + 1 = 23/7 → q 23/15. d2 x = 1 → q 1.
#[test]
fn bm25f_matches_hand_counted_scores() {
    let docs = [("d0", "a b\nc"), ("d1", "c\na a c"), ("d2", "d\nc")];
    let index = open(build(ws(), Layout::FirstLine, &docs, 1));
    let oracle = field_oracle(ws(), Layout::FirstLine, &docs);
    let (ln16, ln87) = (1.6f64.ln(), (8.0f64 / 7.0).ln());
    // (docid, BM25F, BM25F+ δ 1)
    let expected: [(u32, f64, f64); 3] = [
        (
            1,
            4.0 / 3.0 * ln16 + 23.0 / 15.0 * ln87,
            7.0 / 3.0 * ln16 + 38.0 / 15.0 * ln87,
        ),
        (
            0,
            16.0 / 13.0 * ln16 + ln87,
            29.0 / 13.0 * ln16 + 2.0 * ln87,
        ),
        (2, ln87, 2.0 * ln87),
    ];
    let terms = ws().terms("a c").unwrap();
    for delta in [None, Some(1.0)] {
        let scorer = bm25f(Layout::FirstLine, 1.0, &[0.5, 0.0], &[2.0, 1.0], delta);
        let engine = Searcher::new(&index, scorer).search(&terms, 10).unwrap();
        assert_eq!(
            bits(&engine),
            bits(&oracle.search(&terms, scorer, 10).unwrap())
        );
        assert_eq!(engine.len(), 3);
        for (hit, &(doc, plain, plus)) in engine.iter().zip(&expected) {
            let want = if delta.is_some() { plus } else { plain };
            assert_eq!(hit.doc, doc, "{engine:?}");
            assert!(
                (hit.score - want).abs() <= 1e-12 * want,
                "d{doc}: {} != {want}",
                hit.score
            );
        }
    }
    // w = 1, b 0 인 BM25F 는 필드가 둘이어도 B = 1 이라 x = tf 다: BM25 (k1, b 0) 과 수식이 같다.
    let flat = bm25f(Layout::FirstLine, 1.0, &[0.0, 0.0], &[1.0, 1.0], None);
    let bm25 = Bm25::new(1.0, 0.0).unwrap();
    let a = Searcher::new(&index, flat).search(&terms, 10).unwrap();
    let b = Searcher::new(&index, bm25).search(&terms, 10).unwrap();
    for (x, y) in a.iter().zip(&b) {
        assert_eq!(x.doc, y.doc);
        assert!((x.score - y.score).abs() <= 1e-12 * y.score);
    }
}

// ── I-6·I-7: 엔진 = oracle ──────────────────────────────────────────────────────────────────────────

/// 엔진 top-k 와 oracle top-(k+1) 의 앞 k 개가 (docid, 점수 비트)까지 같은지. 경계 동점이 있었으면 `true`.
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
            scorer.describe()
        ))
    }
}

const QUERIES: [&str; 6] = [
    "검색",
    "검색 엔진 검색",
    "엔진",
    "형태소 분석기는 검색을 어떻게 돕나요?",
    "rust 길이 점수",
    "없는",
];

/// 매개변수 조합(필드 번호 순 b·w). 극단(b 1, w 큰 값·작은 값)을 넣는다.
fn theta(layout: Layout) -> Vec<(f64, Vec<f64>, Vec<f64>)> {
    match layout {
        Layout::FirstLine => vec![
            (0.9, vec![0.4, 0.4], vec![1.0, 1.0]),
            (0.9, vec![0.5, 0.4], vec![2.0, 1.0]),
            (1.2, vec![1.0, 0.75], vec![8.0, 1.0]),
            (0.0, vec![0.0, 0.0], vec![1.0, 1.0]),
            (2.0, vec![1.0, 1.0], vec![1e6, 1e-6]),
        ],
        _ => vec![
            (0.9, vec![0.4, 0.4, 0.4], vec![1.0, 1.0, 1.0]),
            (0.9, vec![0.5, 0.75, 0.4], vec![2.0, 3.0, 1.0]),
            (1.2, vec![1.0, 0.0, 0.75], vec![8.0, 5.0, 1.0]),
            (2.0, vec![1.0, 1.0, 1.0], vec![1e6, 1e-6, 1.0]),
        ],
    }
}

/// I-6: 고정 말뭉치에서 엔진 = oracle(k = 1..N+1, oracle 은 k+1). 같은 글 둘(n6·n7)이 경계 동점을 만든다 — 조합마다
/// 경계 동점이 실제로 있었는지 단언한다. I-7: δ = 0 인 BM25F+ 는 BM25F 와 비트가 같다.
#[test]
fn bm25f_engine_matches_oracle_with_k_plus_one() {
    for arm in [Arm::Ws, Arm::M, Arm::MMixed] {
        let analyzer = analyzer(arm);
        for layout in FIELD_LAYOUTS {
            let index = open(build(analyzer, layout, &NOTES, 2));
            let oracle = field_oracle(analyzer, layout, &NOTES);
            for (k1, b, w) in theta(layout) {
                for delta in [None, Some(0.0), Some(1.0), Some(3.0)] {
                    let scorer = bm25f(layout, k1, &b, &w, delta);
                    let mut searcher = Searcher::new(&index, scorer);
                    let mut tied = 0usize;
                    for query in QUERIES {
                        let terms = analyzer.terms(query).unwrap();
                        for k in 1..=NOTES.len() + 1 {
                            tied += usize::from(
                                check_k_plus_one(&mut searcher, &oracle, &terms, scorer, k)
                                    .unwrap_or_else(|e| panic!("{arm:?} {layout:?}: {e}")),
                            );
                        }
                    }
                    assert!(
                        tied > 0,
                        "{arm:?} {layout:?} {}: 경계 동점이 없다",
                        scorer.describe()
                    );
                    if delta == Some(0.0) {
                        let plain = bm25f(layout, k1, &b, &w, None);
                        for query in QUERIES {
                            let terms = analyzer.terms(query).unwrap();
                            let want =
                                bits(&Searcher::new(&index, plain).search(&terms, 100).unwrap());
                            assert_eq!(bits(&searcher.search(&terms, 100).unwrap()), want, "I-7");
                            assert_eq!(
                                bits(&oracle.search(&terms, scorer, 100).unwrap()),
                                want,
                                "I-7 oracle"
                            );
                        }
                    }
                }
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// I-6: BM25F·BM25F+ 엔진 top-k = oracle top-(k+1) 의 앞 k 개(무작위 말뭉치·θ). I-7: δ = 0 이면 BM25F 와 비트가
    /// 같다(엔진·oracle). BM25 계열도 필드 oracle 과 같다.
    #[test]
    fn bm25f_engine_matches_oracle_on_random_corpus(
        texts in prop::collection::vec(text_strategy(), 0..30),
        queries in queries_strategy(),
        k in 1usize..12,
        k1 in 0.0f64..3.0,
        b in prop::collection::vec(0.0f64..=1.0, 3),
        w in prop::collection::vec(0.01f64..20.0, 3),
        delta in 0.0f64..3.0,
        note in any::<bool>(),
    ) {
        let layout = if note { Layout::Note } else { Layout::FirstLine };
        let f = layout.fields().len();
        let docs: Vec<(String, &str)> = texts.iter().enumerate().map(|(i, t)| (format!("d{i}"), t.as_str())).collect();
        let pairs: Vec<(&str, &str)> = docs.iter().map(|(i, t)| (i.as_str(), *t)).collect();
        let index = open(build(ws(), layout, &docs, 2));
        let oracle = field_oracle(ws(), layout, &pairs);
        let scorer = bm25f(layout, k1, &b[..f], &w[..f], Some(delta));
        let plain = bm25f(layout, k1, &b[..f], &w[..f], None);
        let zero = bm25f(layout, k1, &b[..f], &w[..f], Some(0.0));
        let bm25 = Scorer::from(Bm25::new(k1, b[0]).unwrap());
        let mut searchers = [scorer, plain, bm25, zero].map(|s| Searcher::new(&index, s));
        for query in &queries {
            let terms = ws().terms(&query.join(" ")).unwrap();
            for (searcher, s) in searchers.iter_mut().zip([scorer, plain, bm25]) {
                if let Err(e) = check_k_plus_one(searcher, &oracle, &terms, s, k) {
                    prop_assert!(false, "{}", e);
                }
            }
            let want = bits(&searchers[1].search(&terms, k).unwrap());
            prop_assert_eq!(bits(&searchers[3].search(&terms, k).unwrap()), want.clone());
            prop_assert_eq!(bits(&oracle.search(&terms, zero, k).unwrap()), want);
            for term in &terms {
                prop_assert_eq!(index.term(term).unwrap().map_or(0, |p| p.df), oracle.df(term));
            }
        }
    }
}

// ── I-8: 단어 몫의 범위와 단조성 ─────────────────────────────────────────────────────────────────────

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    /// I-8: 단어가 있는 문서의 BM25F(+) 몫은 0 보다 크고 `c_t·idf·(k1+1+δ)` 보다 작다(k1 > 0). tf_f 를 하나 늘리거나
    /// w_f 를 키우면 몫이 줄지 않는다.
    ///
    /// 범위: k1 ≥ 0.1, tf_f ≤ 300, w_f ∈ [0.01, 100], len_f ≤ 10^5, avglen_f ≥ 1 이라 x ≤ 3 · 300 · 100 · 10^5 ≈ 10^10
    /// 이다. 그러면 `x + k1` 에서 k1 이 x 의 2^-52 배보다 훨씬 커(k1 / x ≥ 10^-11) q 가 k1 + 1 로 반올림되지 않는다 —
    /// 엄격한 `<` 가 f64 에서도 성립하는 범위다. 단조성은 tf_f + 1 이나 w_f × 1.5 처럼 x 가 끝자리보다 크게 움직이는
    /// 변화만 본다(x 의 상대 변화 ≥ 1/(3·300·100·…) 이 아니라, 바뀐 필드 항 하나가 x 의 2^-40 배보다 커지게 tf_f·inv 의
    /// 범위를 잡았다).
    #[test]
    fn bm25f_term_score_is_positive_bounded_and_monotone(
        count in 1u32..6,
        n in 1u32..2_000_000,
        df_frac in 0.0f64..=1.0,
        tfs in prop::collection::vec(0u32..300, 3),
        lens_extra in prop::collection::vec(0u32..100_000, 3),
        avglen in prop::collection::vec(1.0f64..1_000.0, 3),
        b in prop::collection::vec(0.0f64..=1.0, 3),
        w in prop::collection::vec(0.01f64..100.0, 3),
        k1 in 0.1f64..3.0,
        delta in prop::option::of(0.0f64..10.0),
        bump in 0usize..3,
    ) {
        let mut tfs = tfs;
        if tfs.iter().all(|&t| t == 0) {
            tfs[2] = 1;
        }
        let df = 1 + ((f64::from(n - 1) * df_frac) as u32).min(n - 1);
        let weight = Bm25::weight(count, n, df);
        let params = Bm25F::new(Layout::Note, k1, &b, &w).unwrap();
        let params = match delta {
            None => params,
            Some(delta) => params.with_delta(delta).unwrap(),
        };
        // 필드에 단어가 tf_f 번 있으면 len_f ≥ tf_f 다. 아래에서 tf_f + 1 도 보므로 len_f ≥ tf_f + 1.
        let lens: Vec<u32> = tfs.iter().zip(&lens_extra).map(|(&t, &e)| t + 1 + e).collect();
        let inv: Vec<f64> = (0..3).map(|f| params.inv(f, lens[f], avglen[f])).collect();
        let score = params.term_score(weight, &tfs, &inv);
        let bound = weight * ((k1 + 1.0) + delta.unwrap_or(0.0));
        prop_assert!(score > 0.0 && score.is_finite(), "{score}");
        prop_assert!(score < bound, "{score} !< {bound}");
        // tf_f 하나를 늘린다(같은 문서·같은 inv).
        let mut more = tfs.clone();
        more[bump] += 1;
        let up = params.term_score(weight, &more, &inv);
        prop_assert!(up >= score, "tf {bump}: {score} → {up}");
        // w_f 를 1.5배로(inv 를 다시 계산).
        let mut heavier = w.clone();
        heavier[bump] *= 1.5;
        let mut heavy = Bm25F::new(Layout::Note, k1, &b, &heavier).unwrap();
        if let Some(delta) = delta {
            heavy = heavy.with_delta(delta).unwrap();
        }
        let inv: Vec<f64> = (0..3).map(|f| heavy.inv(f, lens[f], avglen[f])).collect();
        let up = heavy.term_score(weight, &tfs, &inv);
        prop_assert!(up >= score, "w {bump}: {score} → {up}");
    }
}

/// k1 = 0 이면 포화가 계단이다(q = 1): 몫이 상한 `c_t·idf·(k1+1+δ)` 와 같다.
#[test]
fn zero_k1_reaches_the_bound_exactly() {
    for delta in [None, Some(1.0)] {
        let mut params = Bm25F::new(Layout::FirstLine, 0.0, &[1.0, 0.5], &[3.0, 1.0]).unwrap();
        if let Some(delta) = delta {
            params = params.with_delta(delta).unwrap();
        }
        let weight = Bm25::weight(2, 100, 7);
        let inv = [params.inv(0, 4, 2.5), params.inv(1, 9, 7.0)];
        for tfs in [[1, 0], [0, 3], [2, 2]] {
            assert_eq!(
                params.term_score(weight, &tfs, &inv),
                weight * (1.0 + delta.unwrap_or(0.0))
            );
        }
    }
}

// ── 거부 ─────────────────────────────────────────────────────────────────────────────────────────────

#[test]
fn bad_bm25f_parameters_are_rejected() {
    let ok = |b: &[f64], w: &[f64]| Bm25F::new(Layout::FirstLine, 0.9, b, w);
    assert!(ok(&[0.4, 0.4], &[1.0, 1.0]).is_ok());
    assert!(ok(&[0.0, 1.0], &[Bm25F::MIN_WEIGHT, Bm25F::MAX_WEIGHT]).is_ok());
    for w in [
        0.0,
        -0.0,
        -1.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        Bm25F::MIN_WEIGHT * 0.5,
        Bm25F::MAX_WEIGHT * 1.0001,
    ] {
        let error = ok(&[0.4, 0.4], &[w, 1.0]).unwrap_err().to_string();
        assert!(error.contains("title 의 w"), "{w}: {error}");
        let error = ok(&[0.4, 0.4], &[1.0, w]).unwrap_err().to_string();
        assert!(error.contains("body 의 w"), "{w}: {error}");
    }
    for b in [-0.1, 1.1, f64::NAN, f64::INFINITY] {
        let error = ok(&[b, 0.4], &[1.0, 1.0]).unwrap_err().to_string();
        assert!(error.contains("title 의 b"), "{b}: {error}");
    }
    assert!(ok(&[0.4], &[1.0, 1.0]).is_err(), "필드 수와 다르다");
    assert!(
        ok(&[0.4, 0.4], &[1.0, 1.0, 1.0]).is_err(),
        "필드 수와 다르다"
    );
    assert!(Bm25F::new(Layout::FirstLine, -1.0, &[0.4, 0.4], &[1.0, 1.0]).is_err());
    assert!(Bm25F::new(Layout::FirstLine, f64::NAN, &[0.4, 0.4], &[1.0, 1.0]).is_err());
    let params = ok(&[0.4, 0.4], &[1.0, 1.0]).unwrap();
    for delta in [-1.0, f64::NAN, f64::INFINITY, Bm25Plus::MAX_DELTA * 2.0] {
        assert!(params.with_delta(delta).is_err(), "{delta}");
    }
    assert_eq!(
        params.with_delta(-0.0).unwrap().delta().unwrap().to_bits(),
        0
    );
    // 이름 조각(run 이름)과 설명.
    let scorer =
        Scorer::from(Bm25F::new(Layout::Note, 0.9, &[0.5, -0.0, 0.4], &[2.0, 1.5, 1.0]).unwrap());
    assert_eq!(scorer.name(), "bm25f");
    assert_eq!(scorer.label(), "bm25f_note-k1_0.9-b_0.5_0_0.4-w_2_1.5_1");
    let plus = Scorer::from(params.with_delta(1.0).unwrap());
    assert_eq!(plus.name(), "bm25f+");
    assert_eq!(
        plus.label(),
        "bm25f_first-line-k1_0.9-b_0.4_0.4-w_1_1-delta_1"
    );
    assert_eq!(
        plus.describe(),
        "bm25f first-line, k1 0.9, b [0.4, 0.4], w [1, 1], δ 1"
    );
    assert_eq!(plus.delta(), Some(1.0));
    // BM25 계열의 이름 조각은 그 전과 같다.
    let bm25 = Bm25::new(0.9, 0.4).unwrap();
    assert_eq!(Scorer::from(bm25).label(), "k1_0.9-b_0.4");
    assert_eq!(
        Scorer::from(Bm25Plus::new(bm25, 1.0).unwrap()).label(),
        "k1_0.9-b_0.4-delta_1"
    );
    assert_eq!(Scorer::from(bm25).describe(), "k1 0.9, b 0.4");
}

/// 검색기는 BM25F 의 layout 이 색인과 다르면 거부한다. 판 1 색인은 `single` BM25F(필드 하나)를 받는다.
#[test]
fn searcher_rejects_a_different_layout() {
    let index = open(build(ws(), Layout::FirstLine, &NOTES, 1));
    let note = bm25f(Layout::Note, 0.9, &[0.4; 3], &[1.0; 3], None);
    let error = Searcher::try_new(&index, note).err().unwrap().to_string();
    assert!(error.contains("layout"), "{error}");
    let single = open(index::build_bytes(ws(), &NOTES, 1).unwrap());
    let flat = bm25f(Layout::Single, 0.9, &[0.4], &[1.0], None);
    let terms = ws().terms("검색 엔진").unwrap();
    let hits = Searcher::try_new(&single, flat)
        .unwrap()
        .search(&terms, 10)
        .unwrap();
    let mut oracle = Oracle::new(None);
    for (_, text) in NOTES {
        oracle.add_doc(&ws().tokens(text).unwrap());
    }
    assert_eq!(bits(&hits), bits(&oracle.search(&terms, flat, 10).unwrap()));
    assert!(Searcher::try_new(&single, note).is_err());
    // oracle 도 필드 수가 다르면 오류다.
    assert!(oracle.search(&terms, note, 10).is_err());
}

/// 헤더 바이트를 바꾸고 체크섬을 다시 맞춘 파일.
fn forged(raw: &[u8], at: usize, value: &[u8]) -> Vec<u8> {
    let mut raw = raw.to_vec();
    raw[at..at + value.len()].copy_from_slice(value);
    rechecksum(&mut raw);
    raw
}

fn open_error(raw: Vec<u8>) -> String {
    format!(
        "{:#}",
        Index::from_bytes(raw).err().expect("열리면 안 된다")
    )
}

#[test]
fn malformed_headers_are_rejected() {
    // 지금 코드가 쓰는 색인은 둘 다 판 3 이다(note 는 F 3, single 은 F 1). 판 3 헤더만의 칸은 `tests/format_v3.rs`.
    let v2 = build(ws(), Layout::Note, &NOTES, 1);
    let v1 = index::build_bytes(ws(), &NOTES, 1).unwrap();
    assert!(Index::from_bytes(v2.clone()).is_ok());
    // 필드 색인을 판 1 로 읽기: 판 번호만 1 로 바꾸면 F·layout·B 칸이 판 1 의 예약 바이트라 거부한다.
    let error = open_error(forged(&v2, 40, &1u32.to_le_bytes()));
    assert!(error.contains("예약 바이트"), "{error}");
    // 필드 하나 색인을 판 2 로: 판 2 에는 F = 1 이 없다.
    let error = open_error(forged(&v1, 40, &2u32.to_le_bytes()));
    assert!(error.contains("필드 수 1 가 2..=4 밖"), "{error}");
    // 모르는 판.
    let error = open_error(forged(&v2, 40, &4u32.to_le_bytes()));
    assert!(error.contains("형식 판 4"), "{error}");
    // F 범위 밖.
    for f in [0u8, 5, 255] {
        let error = open_error(forged(&v2, 45, &[f]));
        assert!(error.contains(&format!("필드 수 {f}")), "{f}: {error}");
    }
    // F 1 은 single(layout 코드 0)에만 쓴다.
    let error = open_error(forged(&v2, 45, &[1]));
    assert!(error.contains("layout 코드가 2"), "{error}");
    // F 가 layout 의 필드 수와 다르다(note 는 3).
    for f in [2u8, 4] {
        let error = open_error(forged(&v2, 45, &[f]));
        assert!(error.contains("layout note 의 필드 수 3"), "{f}: {error}");
    }
    // layout 코드 0(single 은 F 1 에만)·범위 밖.
    for code in [0u8, 3, 255] {
        let error = open_error(forged(&v2, 46, &[code]));
        assert!(
            error.contains(&format!("layout 코드 {code}")),
            "{code}: {error}"
        );
    }
    // first-line(코드 1, 필드 둘)인데 F 3.
    let error = open_error(forged(&v2, 46, &[1]));
    assert!(error.contains("layout first-line 의 필드 수 2"), "{error}");
    // 47 은 판 3 의 log2 B 다. 범위 밖이면 열지 않는다. 범위 안의 다른 값으로 바꾸면 열리지만(열 때는 포스팅을 보지
    // 않는다) 블록 표가 있어야 할 단어의 머리를 잘못 읽어 `check_invariants` 가 거부한다.
    let error = open_error(forged(&v2, 47, &[17]));
    assert!(error.contains("log2 B 17"), "{error}");
    let index = open(forged(&v2, 47, &[0]));
    assert!(index.check_invariants().is_err());
    // 잘린 파일.
    assert!(Index::from_bytes(v2[..v2.len() - 1].to_vec()).is_err());
    // 본문 밖 필드 길이의 합이 dl 을 넘는다(n0 의 title 길이를 키운다).
    let index = open(v2.clone());
    let (start, _) = index.header().fields.as_ref().unwrap().lens;
    let error = open_error(forged(&v2, start as usize, &1000u32.to_le_bytes()));
    assert!(error.contains("본문 밖 필드 길이의 합"), "{error}");
    // 읽기 헤더도 필드 색인(판 3)을 안다.
    let dir = std::env::temp_dir().join(format!("hapax-fields-header-{}", std::process::id()));
    let path = dir.join("x.idx");
    let mut builder = Builder::new(ws(), 1)
        .unwrap()
        .with_layout(Layout::Note)
        .unwrap();
    builder.add(&NOTES).unwrap();
    let stats = builder.write(&path).unwrap();
    assert_eq!(stats.layout, Some("note"));
    let header = index::read_header(&path).unwrap();
    assert_eq!(&header, index.header());
    index::ensure_layout(&header, Layout::Note).unwrap();
    assert!(index::ensure_layout(&header, Layout::FirstLine).is_err());
    assert!(index::ensure_layout(&header, Layout::Single).is_err());
    let single = open(v1);
    index::ensure_layout(single.header(), Layout::Single).unwrap();
    assert!(index::ensure_layout(single.header(), Layout::Note).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 조작한 필드 블록: 본문 밖 tf 합이 tf 를 넘으면 검사·검색이 오류다.
#[test]
fn forged_field_block_is_an_error() {
    // first-line, ws: "a" 는 d0 title 에 tf 2(문서 블록 tf 2, 필드 블록 tf 2).
    let docs = [("d0", "a a\nb"), ("d1", "c\na")];
    let mut raw = build(ws(), Layout::FirstLine, &docs, 1);
    let index = open(raw.clone());
    let a = index.term("a").unwrap().unwrap();
    assert_eq!(a.field_block(), [0, 2]);
    // 항목: df 2 · 문서 블록 3 B · 필드 블록 2 B · 문서 블록 [0 << 1 | 0, 2, 1 << 1 | 1] · 필드 블록 [0, 2] · …
    let entry = [2u8, 3, 2, 0, 2, 3, 0, 2];
    let (start, len) = index.header().sections[1];
    let postings = &raw[start as usize..(start + len) as usize];
    let found: Vec<usize> = postings
        .windows(entry.len())
        .enumerate()
        .filter(|(_, w)| *w == entry)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(found.len(), 1);
    raw[start as usize + found[0] + 7] = 3; // 필드 tf 2 → 3
    rechecksum(&mut raw);
    let index = open(raw);
    let error = format!("{:#}", index.check_invariants().unwrap_err());
    assert!(error.contains("넘는다"), "{error}");
    let scorer = bm25f(Layout::FirstLine, 0.9, &[0.4, 0.4], &[1.0, 1.0], None);
    let error = Searcher::new(&index, scorer)
        .search(&["a".to_owned()], 10)
        .unwrap_err();
    assert!(format!("{error:#}").contains("넘는다"), "{error:#}");
    // BM25 는 필드 블록을 읽지 않는다.
    assert!(
        Searcher::new(&index, Bm25::new(0.9, 0.4).unwrap())
            .search(&["a".to_owned()], 10)
            .is_ok()
    );
}

/// 병합은 이전 색인과 layout·판·layout 지문이 같아야 한다.
#[test]
fn merge_requires_the_same_layout() {
    let fp = [3u8; 32];
    let plan = [Doc::<&str, &str>::Base(0)];
    let try_merge = |base: &Index, layout: Layout| -> String {
        let result = Builder::new(ws(), 1)
            .unwrap()
            .with_layout(layout)
            .unwrap()
            .with_base(base, fp)
            .and_then(|mut builder| {
                builder.add_docs(&plan)?;
                builder.to_bytes()
            });
        format!("{:#}", result.expect_err("병합하면 안 된다"))
    };
    let note = build(ws(), Layout::Note, &NOTES, 1);
    let single = open(index::build_bytes(ws(), &NOTES, 1).unwrap());
    let error = try_merge(&open(note.clone()), Layout::FirstLine);
    assert!(error.contains("layout"), "{error}");
    let error = try_merge(&open(note.clone()), Layout::Single);
    assert!(error.contains("layout"), "{error}");
    let error = try_merge(&single, Layout::Note);
    assert!(error.contains("layout"), "{error}");
    // layout 지문이 다르다(규칙 판이 바뀐 옛 색인을 흉내 낸다).
    let error = try_merge(&open(forged(&note, 128, &[0xAB; 32])), Layout::Note);
    assert!(error.contains("layout fingerprint"), "{error}");
    // 같으면 병합한다.
    let base = open(note);
    let mut builder = Builder::new(ws(), 1)
        .unwrap()
        .with_layout(Layout::Note)
        .unwrap()
        .with_base(&base, fp)
        .unwrap();
    builder.add_docs(&plan).unwrap();
    open(builder.to_bytes().unwrap().0)
        .check_invariants()
        .unwrap();
    // layout 은 with_base·문서보다 먼저 정한다.
    let error = Builder::new(ws(), 1)
        .unwrap()
        .with_base(&single, fp)
        .unwrap()
        .with_layout(Layout::Note)
        .err()
        .unwrap();
    assert!(error.to_string().contains("먼저"), "{error}");
}

/// 포스팅 구역에서 `pattern` 을 하나만 찾아 그 안 `at` 번째 바이트를 `value` 로 바꾸고 체크섬을 다시 맞춘다.
fn patch_postings(raw: &[u8], pattern: &[u8], at: usize, value: u8) -> Vec<u8> {
    let index = open(raw.to_vec());
    let (start, len) = index.header().sections[1];
    let postings = &raw[start as usize..(start + len) as usize];
    let found: Vec<usize> = postings
        .windows(pattern.len())
        .enumerate()
        .filter(|(_, w)| *w == pattern)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(found.len(), 1, "항목 {pattern:?} 을 하나만 찾아야 한다");
    let mut raw = raw.to_vec();
    raw[start as usize + found[0] + at] = value;
    rechecksum(&mut raw);
    raw
}

/// 위조한 색인이 `check_invariants` 와 BM25F 검색(단어 "a"·"h") 둘 다에서 `needle` 을 담은 오류를 내는지 본다.
fn assert_rejected(raw: Vec<u8>, layout: Layout, term: &str, needle: &str) {
    let index = open(raw);
    let error = format!("{:#}", index.check_invariants().unwrap_err());
    assert!(error.contains(needle), "검사: {error}");
    let f = layout.fields().len();
    let scorer = bm25f(layout, 0.9, &vec![0.4; f], &vec![1.0; f], None);
    let error = Searcher::new(&index, scorer)
        .search(&[term.to_owned()], 10)
        .unwrap_err();
    assert!(format!("{error:#}").contains(needle), "검색: {error:#}");
}

/// I-2 의 나머지 갈래(리뷰 r1 LOW-3): 필드 블록 docid ∉ 문서 블록, mask 0(F = 3), 둘째 항목 간격 0, F = 2 에서 따로
/// 적힌 tf 1, Σ_t tf_f ≠ len_f(필드 길이만 바꾼 파일).
#[test]
fn forged_field_blocks_are_rejected() {
    // docid ∉ 문서 블록. "a": d0 title tf 2, d2 본문 tf 1. 항목: df 2 · 3 · 2 · 문서 블록 [0, 2, 2 << 1 | 1] ·
    // 필드 블록 [0, 2]. 필드 블록의 첫 간격을 1(d1, 문서 블록에 없다)로 바꾼다.
    let docs = [("d0", "a a\nb"), ("d1", "c\nb"), ("d2", "c\na")];
    let raw = build(ws(), Layout::FirstLine, &docs, 1);
    let entry = [2u8, 3, 2, 0, 2, 5, 0, 2];
    let bad = patch_postings(&raw, &entry, 6, 1 << 1);
    assert_rejected(bad, Layout::FirstLine, "a", "문서 블록에 없다");
    // F = 2 에서 따로 적힌 tf 1(tf 1 은 표지 비트로만 쓴다).
    let bad = patch_postings(&raw, &entry, 7, 1);
    assert_rejected(bad, Layout::FirstLine, "a", "따로 적힌 tf 가 1");

    // 둘째 항목 간격 0. "a": d0·d1 title tf 1. 필드 블록 [0 << 1 | 1, 1 << 1 | 1] → 둘째를 0 << 1 | 1 로.
    let docs = [("d0", "a\nx"), ("d1", "a\ny")];
    let raw = build(ws(), Layout::FirstLine, &docs, 1);
    let entry = [2u8, 2, 2, 1, 3, 1, 3];
    let bad = patch_postings(&raw, &entry, 6, 1);
    assert_rejected(bad, Layout::FirstLine, "a", "간격이 0");

    // mask 0(F = 3). "h": d0 heading tf 2. 항목: df 1 · 2 · 2 · 문서 블록 [0, 2] · 필드 블록 [0b10, 2].
    let docs = [("d0", "x\n## h h")];
    let raw = build(ws(), Layout::Note, &docs, 1);
    let entry = [1u8, 2, 2, 0, 2, 0b10, 2];
    let bad = patch_postings(&raw, &entry, 5, 0);
    assert_rejected(bad, Layout::Note, "h", "mask 가 0");

    // Σ_t tf_f ≠ len_f: d0 의 title 길이 2 를 1 로(Σ 본문 밖 ≤ dl 이라 열린다).
    let docs = [("d0", "a b\nc"), ("d1", "d\ne")];
    let raw = build(ws(), Layout::FirstLine, &docs, 1);
    let (start, _) = open(raw.clone()).header().fields.as_ref().unwrap().lens;
    let index = open(forged(&raw, start as usize, &1u32.to_le_bytes()));
    let error = format!("{:#}", index.check_invariants().unwrap_err());
    assert!(error.contains("필드 0 의 Σ tf 2 가 필드 길이 1"), "{error}");
}

/// 리뷰 r1 LOW-1: 필드 길이를 0 으로 위조하면(그 필드에 tf ≥ 1, b_f = 1) B_f = 0 → inv = inf → 몫이 NaN 이다. BM25F
/// 검색은 NaN 을 1위로 내지 않고 오류를 낸다. BM25 는 필드 길이를 읽지 않아 그대로 돈다.
#[test]
fn bm25f_rejects_non_finite_scores() {
    let docs = [("d0", "a\nb"), ("d1", "c\nd"), ("d2", "a\nc")];
    let raw = build(ws(), Layout::FirstLine, &docs, 1);
    let (start, _) = open(raw.clone()).header().fields.as_ref().unwrap().lens;
    let index = open(forged(&raw, start as usize, &0u32.to_le_bytes()));
    assert!(index.check_invariants().is_err());
    let terms = ws().terms("a").unwrap();
    let scorer = bm25f(Layout::FirstLine, 0.9, &[1.0, 0.4], &[1.0, 1.0], None);
    let error = Searcher::new(&index, scorer)
        .search(&terms, 10)
        .unwrap_err();
    assert!(format!("{error:#}").contains("유한하지 않다"), "{error:#}");
    let hits = Searcher::new(&index, Bm25::new(0.9, 0.4).unwrap())
        .search(&terms, 10)
        .unwrap();
    assert!(hits.iter().all(|h| h.score.is_finite()));
}

/// 리뷰 r1 LOW-4: 극단 θ 의 I-8. 가장 작은 몫(w_f 하한, b_f 1, len_f / avglen_f ≈ 2^31, k1 상한, df = N)도 0 보다
/// 크고, 큰 몫도 유한하다: b_f 0(inv = w) 갈래와, x 가 가장 큰 갈래(w 상한, b_f 1, len_f 1, avglen 2^32 → inv =
/// w · 2^32, tf u32::MAX 둘, k1·δ 상한, 가장 큰 가중치).
#[test]
fn extreme_theta_scores_stay_positive_and_finite() {
    let n = (1u32 << 31) - 1;
    let avglen = f64::from(u32::MAX) / f64::from(n);
    // 하한: 처음 닿음 판정(몫 > 0)이 지켜진다.
    let low = Bm25F::new(
        Layout::FirstLine,
        Bm25::MAX_K1,
        &[1.0, 1.0],
        &[Bm25F::MIN_WEIGHT, Bm25F::MIN_WEIGHT],
    )
    .unwrap();
    let inv = [low.inv(0, u32::MAX, avglen), low.inv(1, u32::MAX, avglen)];
    let weight = Bm25::weight(1, n, n);
    for tfs in [[1, 0], [0, 1], [1, 1]] {
        let score = low.term_score(weight, &tfs, &inv);
        assert!(score > 0.0 && score.is_finite(), "{tfs:?}: {score}");
    }
    // 상한: 유한하다.
    let high = Bm25F::new(
        Layout::FirstLine,
        Bm25::MAX_K1,
        &[0.0, 0.0],
        &[Bm25F::MAX_WEIGHT, Bm25F::MAX_WEIGHT],
    )
    .unwrap()
    .with_delta(Bm25Plus::MAX_DELTA)
    .unwrap();
    let inv = [high.inv(0, 1, avglen), high.inv(1, 1, avglen)];
    let weight = Bm25::weight(u32::MAX, n, 1);
    let score = high.term_score(weight, &[u32::MAX, u32::MAX], &inv);
    assert!(score.is_finite() && score > 0.0, "{score}");
    // x 가 가장 큰 경우: b_f 1, len_f 1, avglen 2^32.
    let widest = Bm25F::new(
        Layout::FirstLine,
        Bm25::MAX_K1,
        &[1.0, 1.0],
        &[Bm25F::MAX_WEIGHT, Bm25F::MAX_WEIGHT],
    )
    .unwrap()
    .with_delta(Bm25Plus::MAX_DELTA)
    .unwrap();
    let inv = [
        widest.inv(0, 1, 4294967296.0),
        widest.inv(1, 1, 4294967296.0),
    ];
    assert!(inv.iter().all(|v| v.is_finite()), "{inv:?}");
    let score = widest.term_score(weight, &[u32::MAX, u32::MAX], &inv);
    assert!(score.is_finite() && score > 0.0, "{score}");
}
