//! W3 비교 팔(G·M-mixed)의 색인: 불변조건, oracle 대조, 헤더의 arm 번호, 바이트 고정.

use std::sync::OnceLock;

use hapax_core::analysis::{Analyzer, Arm, hex};
use hapax_core::index::{self, Index};
use hapax_core::oracle::Oracle;
use hapax_core::search::{Bm25, Hit, Searcher};
use proptest::prelude::*;
use sha2::{Digest, Sha256};

fn g() -> &'static Analyzer {
    static G: OnceLock<Analyzer> = OnceLock::new();
    G.get_or_init(|| Analyzer::new(Arm::G).unwrap())
}

fn mixed() -> &'static Analyzer {
    static MIXED: OnceLock<Analyzer> = OnceLock::new();
    MIXED.get_or_init(|| Analyzer::new(Arm::MMixed).unwrap())
}

/// 복합어·활용형·공백 접기·줄바꿈 경계·한자·라틴이 섞인 작은 말뭉치.
const CORPUS: [(&str, &str); 8] = [
    ("d0", "재무제표를 봤던 사람들은 재무 제표를 다시 봤다"),
    ("d1", "무궁화 꽃이 피었습니다. 수영장에선 갔다"),
    ("d2", ""),
    (
        "d3",
        "Rust 로 만든 검색 엔진 hapax, rust RUST 대한민국 憲法",
    ),
    ("d4", "재무\n제표 가 나 다 쿠버네티스 마운자로 스테이블코인"),
    ("d5", "!!! ... ???"),
    (
        "d6",
        "검색 엔진 색인 사전 포스팅 위치 간격 VByte 체크섬 원자 교체 검색",
    ),
    ("d7", "학교에서는 공부했었다 그랬었는데요 했던 거예요"),
];

const QUERIES: [&str; 8] = [
    "재무제표",
    "재무 제표",
    "무궁화",
    "수영장",
    "쿠버네티스",
    "검색 엔진 검색",
    "rust hapax 憲法",
    "없는말",
];

fn oracle(analyzer: &Analyzer, docs: &[(&str, &str)]) -> Oracle {
    let tokens: Vec<_> = docs
        .iter()
        .map(|(_, text)| analyzer.tokens(text).unwrap())
        .collect();
    Oracle::from_docs(tokens.iter().map(Vec::as_slice))
}

fn same_hits(engine: &[Hit], oracle: &[Hit]) -> bool {
    engine.len() == oracle.len()
        && engine
            .iter()
            .zip(oracle)
            .all(|(a, b)| a.doc == b.doc && a.score.to_bits() == b.score.to_bits())
}

#[test]
fn invariants_and_oracle_on_fixed_corpus() {
    for analyzer in [g(), mixed()] {
        let raw = index::build_bytes(analyzer, &CORPUS, 2).unwrap();
        assert_eq!(raw, index::build_bytes(analyzer, &CORPUS, 1).unwrap());
        let index = Index::from_bytes(raw).unwrap();
        assert_eq!(index.arm(), analyzer.arm());
        assert_eq!(index.header().analysis, analyzer.fingerprint().unwrap());
        let report = index.check_invariants().unwrap();
        let oracle = oracle(analyzer, &CORPUS);
        assert_eq!(report.total_tokens, oracle.total_tokens());
        for doc in 0..CORPUS.len() as u32 {
            assert_eq!(index.doc_len(doc).unwrap(), oracle.doc_len(doc));
        }
        for (k1, b) in [(1.2, 0.75), (0.9, 0.4), (0.0, 0.0), (2.0, 1.0)] {
            let params = Bm25::new(k1, b).unwrap();
            let mut searcher = Searcher::new(&index, params);
            for query in QUERIES {
                let terms = analyzer.terms(query).unwrap();
                for k in [1, 2, 3, 10] {
                    let engine = searcher.search(&terms, k).unwrap();
                    let expected = oracle.search(&terms, params, k).unwrap();
                    assert!(
                        same_hits(&engine, &expected),
                        "{:?} {query:?} k={k} ({k1}, {b}): {engine:?} != {expected:?}",
                        analyzer.arm()
                    );
                }
            }
        }
    }
}

/// G: "재무 제표"(공백 접기)와 "재무\n제표"(줄바꿈 경계)는 다르다. M-mixed: 복합어 원형이 같은 위치에 있다.
#[test]
fn postings_show_the_arm_rules() {
    let index = Index::from_bytes(index::build_bytes(g(), &CORPUS, 1).unwrap()).unwrap();
    // d0 의 "재무제표를 … 재무 제표를" 은 두 번 다 "무제" 를 낸다. d4 의 "재무\n제표" 는 내지 않는다.
    let decoded = index.term("무제").unwrap().unwrap().decode_all().unwrap();
    assert_eq!(
        decoded
            .iter()
            .map(|(d, p)| (*d, p.len()))
            .collect::<Vec<_>>(),
        [(0, 2)]
    );
    assert_eq!(index.term("재무").unwrap().unwrap().df, 2);

    let index = Index::from_bytes(index::build_bytes(mixed(), &CORPUS, 1).unwrap()).unwrap();
    let original = index.term("무궁화").unwrap().unwrap().decode_all().unwrap();
    let first = index.term("무궁").unwrap().unwrap().decode_all().unwrap();
    assert_eq!(original, first, "원형과 첫 조각은 같은 문서·위치");
    assert_eq!(original, [(1, vec![0])]);
    assert!(
        index.term("에선").unwrap().is_none(),
        "조사 덩어리 원형은 버린다"
    );
}

/// 헤더의 arm 번호: G 2·M-mixed 3. 모르는 번호(4)는 체크섬을 다시 맞춰도 열지 않는다 — 옛 바이너리가 새 번호를
/// 모를 때와 같은 길이다.
#[test]
fn header_codes_and_unknown_codes() {
    let raw = index::build_bytes(g(), &CORPUS, 1).unwrap();
    assert_eq!(raw[44], 2);
    let raw_mixed = index::build_bytes(mixed(), &CORPUS, 1).unwrap();
    assert_eq!(raw_mixed[44], 3);
    let rechecksum = |mut raw: Vec<u8>, code: u8| {
        raw[44] = code;
        let mut hasher = Sha256::new();
        hasher.update(&raw[..8]);
        hasher.update(&raw[40..]);
        let checksum: [u8; 32] = hasher.finalize().into();
        raw[8..40].copy_from_slice(&checksum);
        raw
    };
    let error = Index::from_bytes(rechecksum(raw.clone(), 4))
        .err()
        .map(|e| format!("{e:#}"))
        .expect("모르는 arm 번호인데 열렸다");
    assert!(error.contains("arm"), "{error}");
    // 번호만 ws 로 바꾼 파일은 열리지만, 분석 fingerprint 가 달라 G 로도 ws 로도 쓰지 않는다.
    let forged = Index::from_bytes(rechecksum(raw, 0)).unwrap();
    let header = forged.header();
    assert!(index::ensure_header(header, Arm::G, &g().fingerprint().unwrap()).is_err());
    let ws = Analyzer::new(Arm::Ws).unwrap();
    assert!(index::ensure_header(header, Arm::Ws, &ws.fingerprint().unwrap()).is_err());
}

/// 작은 고정 말뭉치의 G·M-mixed 색인 바이트(ws·M 은 `index.rs` 의 `index_bytes_are_pinned`). 판 3(W5 PR 1)에서 판 3
/// 값으로 바꿨다(256 B 판 3 헤더 — 이 말뭉치는 df ≤ B 라 블록 표는 없다). 판 1 로 내린 바이트(`to_legacy_bytes`)의 값은
/// 판 3 전 이 시험의 값 그대로다(색인 부호화는 바뀌지 않았다).
#[test]
fn index_bytes_are_pinned() {
    for (analyzer, expected, legacy) in [
        (g(), "bb1cf4f8e00b732a", "ed04fc673dfa4558"),
        (mixed(), "cc869b6ef08e7bbf", "d85444782e8010d9"),
    ] {
        for threads in [1, 3] {
            let bytes = index::build_bytes(analyzer, &CORPUS, threads).unwrap();
            let down = Index::from_bytes(bytes.clone())
                .unwrap()
                .to_legacy_bytes()
                .unwrap();
            assert_eq!(
                (
                    &hex(&Sha256::digest(&bytes))[..16],
                    &hex(&Sha256::digest(&down))[..16]
                ),
                (expected, legacy),
                "{:?} 스레드 {threads}",
                analyzer.arm()
            );
        }
    }
}

/// 한글 음절·한자·라틴과 경계(공백·줄바꿈·구두점), G 가 공백·없는 글자로 보는 글자(채움·이체자 선택자·방점)를
/// 섞은 무작위 글.
fn text_strategy() -> impl Strategy<Value = String> {
    let pieces = prop::sample::select(vec![
        "가", "나", "다", "재무", "제표", "검색", "엔진", "大韓", "法", "a", "B", "c1", " ", " ",
        "  ", "\n", ", ", "ㆍ", "\t", "😀", "\u{3164}", "\u{FE0F}", "\u{302E}",
    ]);
    prop::collection::vec(pieces, 0..30).prop_map(|p| p.concat())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// G: 엔진 top-k = oracle top-k (docid, 점수 비트). 질의도 같은 분석이다.
    #[test]
    fn g_engine_matches_oracle_on_random_corpus(
        texts in prop::collection::vec(text_strategy(), 0..30),
        queries in prop::collection::vec(text_strategy(), 1..5),
        k in 1usize..12,
        k1 in 0.0f64..3.0,
        b in 0.0f64..=1.0,
    ) {
        let ids: Vec<String> = (0..texts.len()).map(|i| format!("doc-{i}")).collect();
        let docs: Vec<(&str, &str)> = ids.iter().map(String::as_str).zip(texts.iter().map(String::as_str)).collect();
        let raw = index::build_bytes(g(), &docs, 2).unwrap();
        prop_assert_eq!(&raw, &index::build_bytes(g(), &docs, 1).unwrap());
        let index = Index::from_bytes(raw).unwrap();
        index.check_invariants().unwrap();
        let oracle = oracle(g(), &docs);
        let params = Bm25::new(k1, b).unwrap();
        let mut searcher = Searcher::new(&index, params);
        for query in &queries {
            let terms = g().terms(query).unwrap();
            let engine = searcher.search(&terms, k).unwrap();
            let expected = oracle.search(&terms, params, k).unwrap();
            prop_assert!(same_hits(&engine, &expected), "{:?}: {:?} != {:?}", terms, engine, expected);
        }
    }
}
