//! 색인·검색의 불변조건과 oracle 대조.

use std::sync::OnceLock;

use hapax_core::analysis::{Analyzer, Arm, hex};
use hapax_core::index::{self, DEFAULT_BLOCK_LOG2, HEADER_LEN, Index};
use hapax_core::oracle::Oracle;
use hapax_core::search::{Bm25, Hit, Searcher};
use proptest::prelude::*;
use sha2::{Digest, Sha256};

fn ws() -> &'static Analyzer {
    static WS: OnceLock<Analyzer> = OnceLock::new();
    WS.get_or_init(|| Analyzer::new(Arm::Ws).unwrap())
}

fn m() -> &'static Analyzer {
    static M: OnceLock<Analyzer> = OnceLock::new();
    M.get_or_init(|| Analyzer::new(Arm::M).unwrap())
}

const CORPUS: [(&str, &str); 6] = [
    ("d0", "형태소 분석기는 검색을 돕는다. 검색 검색 검색!"),
    ("d1", "BM25 는 단어 빈도와 문서 길이로 점수를 낸다"),
    ("d2", ""),
    ("d3", "Rust 로 만든 검색 엔진 hapax, rust RUST"),
    (
        "d4",
        "긴 문서: 검색 엔진 색인 사전 포스팅 위치 간격 VByte 체크섬 원자 교체 검색",
    ),
    ("d5", "!!! ... ???"),
];

fn bytes(analyzer: &Analyzer, docs: &[(&str, &str)]) -> Vec<u8> {
    index::build_bytes(analyzer, docs, 2).unwrap()
}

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
fn invariants_hold_and_header_matches_input() {
    for analyzer in [ws(), m()] {
        let index = Index::from_bytes(bytes(analyzer, &CORPUS)).unwrap();
        let report = index.check_invariants().unwrap();
        let oracle = oracle(analyzer, &CORPUS);
        assert_eq!(index.num_docs(), 6);
        assert_eq!(index.arm(), analyzer.arm());
        assert_eq!(index.total_tokens(), oracle.total_tokens());
        assert_eq!(report.total_tokens, oracle.total_tokens());
        for doc in 0..6 {
            assert_eq!(index.doc_len(doc).unwrap(), oracle.doc_len(doc));
            assert_eq!(index.external_id(doc).unwrap(), CORPUS[doc as usize].0);
        }
        assert_eq!(index.doc_len(2).unwrap(), 0);
        assert_eq!(index.doc_len(5).unwrap(), 0);
        assert!(index.doc_len(6).is_err());
        assert!(index.doc_len(u32::MAX).is_err());
        assert!(index.external_id(6).is_err());
        assert_eq!(
            index.header().analysis,
            analyzer.fingerprint().unwrap(),
            "헤더에 분석 fingerprint"
        );
        let bytes = report.bytes;
        assert_eq!(
            bytes.header
                + bytes.terms_fst
                + bytes.postings
                + bytes.doc_lens
                + bytes.id_offsets
                + bytes.ids,
            bytes.total
        );
        assert_eq!(
            bytes.postings_heads
                + bytes.block_tables.unwrap()
                + bytes.doc_blocks
                + bytes.position_blocks,
            bytes.postings
        );
    }
}

/// ws 의 "검색" 은 d0 에 3번(위치 4·5·6 — "검색을" 은 다른 어절), d3 에 1번, d4 에 2번 나온다.
#[test]
fn postings_and_positions_decode() {
    let index = Index::from_bytes(bytes(ws(), &CORPUS)).unwrap();
    let postings = index.term("검색").unwrap().unwrap();
    assert_eq!(postings.df, 3);
    let decoded = postings.decode_all().unwrap();
    assert_eq!(
        decoded,
        [(0, vec![4, 5, 6]), (3, vec![3]), (4, vec![2, 13])]
    );
    assert!(index.term("없는단어").unwrap().is_none());
    // 대소문자는 접힌다.
    assert_eq!(
        index.term("rust").unwrap().unwrap().decode_all().unwrap(),
        [(3, vec![0, 6, 7])]
    );
}

#[test]
fn same_input_gives_same_bytes() {
    for analyzer in [ws(), m()] {
        let a = bytes(analyzer, &CORPUS);
        let b = index::build_bytes(analyzer, &CORPUS, 1).unwrap();
        assert_eq!(a, b, "스레드 수와 상관없이 같은 바이트");
    }
}

#[test]
fn file_write_is_atomic_and_matches_bytes() {
    let dir = std::env::temp_dir().join(format!("hapax-core-write-{}", std::process::id()));
    let path = dir.join("x.idx");
    let stats = index::build(ws(), &CORPUS, 2, &path).unwrap();
    let on_disk = std::fs::read(&path).unwrap();
    assert_eq!(on_disk, bytes(ws(), &CORPUS));
    assert_eq!(stats.bytes.total, on_disk.len() as u64);
    let header = index::read_header(&path).unwrap();
    assert_eq!(header.docs, 6);
    index::ensure_header(&header, Arm::Ws, &ws().fingerprint().unwrap()).unwrap();
    assert!(index::ensure_header(&header, Arm::M, &header.analysis).is_err());
    assert!(index::ensure_header(&header, Arm::Ws, &[0; 32]).is_err());
    // 임시 파일이 남지 않는다.
    let names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["x.idx"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "색인은 만든 사람만 읽는다");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// rename 이 실패하면(대상이 비어 있지 않은 폴더) 오류를 내고 임시 파일을 남기지 않는다.
#[test]
fn failed_rename_removes_the_temporary_file() {
    let dir = std::env::temp_dir().join(format!("hapax-core-rename-{}", std::process::id()));
    let path = dir.join("x.idx");
    std::fs::create_dir_all(path.join("sub")).unwrap();
    let error = index::build(ws(), &CORPUS, 2, &path).unwrap_err();
    assert!(format!("{error:#}").contains("rename"), "{error:#}");
    let names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["x.idx"], "임시 파일이 남았다");
    assert!(path.join("sub").is_dir(), "대상은 그대로다");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 빌더가 쓰기 전에 내주는 말뭉치 fingerprint 가 헤더에 들어간 값과 같다.
#[test]
fn corpus_fingerprint_is_known_before_writing() {
    let mut builder = index::Builder::new(ws(), 2).unwrap();
    builder.add(&CORPUS).unwrap();
    let before = builder.corpus_fingerprint();
    let (raw, _) = builder.to_bytes().unwrap();
    assert_eq!(Index::from_bytes(raw).unwrap().header().corpus, before);
}

/// 어느 바이트를 뒤집어도 열지 않는다. magic 밖이면 체크섬 오류다.
#[test]
fn any_flipped_byte_is_rejected() {
    let good = bytes(ws(), &CORPUS);
    assert!(Index::from_bytes(good.clone()).is_ok());
    for i in 0..good.len() {
        let mut bad = good.clone();
        bad[i] ^= 0x01;
        let err = Index::from_bytes(bad).err().map(|e| format!("{e:#}"));
        let err = err.unwrap_or_else(|| panic!("바이트 {i} 를 뒤집었는데 열렸다"));
        if i >= 8 {
            assert!(err.contains("체크섬"), "바이트 {i}: {err}");
        }
    }
    // 잘린 파일
    assert!(Index::from_bytes(good[..HEADER_LEN - 1].to_vec()).is_err());
    assert!(Index::from_bytes(good[..good.len() - 1].to_vec()).is_err());
    assert!(Index::from_bytes(Vec::new()).is_err());
}

/// 체크섬을 다시 맞춘 조작 파일: 문서 블록의 tf 를 0 으로 바꾸면 열리기는 하지만(열 때는 사전·포스팅을 보지
/// 않는다) 그 단어를 검색하면 오류가 난다. tf 0 을 받아들이면 같은 docid 가 결과에 두 번 나온다.
#[test]
fn tf_zero_in_a_rechecksummed_file_is_an_error() {
    use sha2::{Digest, Sha256};
    let mut raw = bytes(ws(), &CORPUS);
    // ws 의 "rust" 항목: df 1 · 문서 블록 2바이트 · (간격 3 << 1 | tf≠1) · tf 3 · 위치 0, +6, +1
    let entry = [1u8, 2, 6, 3, 0, 6, 1];
    let header = Index::from_bytes(raw.clone()).unwrap().header().clone();
    let (start, len) = header.sections[1];
    let postings = &raw[start as usize..(start + len) as usize];
    let found: Vec<usize> = postings
        .windows(entry.len())
        .enumerate()
        .filter(|(_, w)| *w == entry)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(found.len(), 1, "항목을 하나만 찾아야 한다");
    raw[start as usize + found[0] + 3] = 0; // tf 3 → 0
    let mut hasher = Sha256::new();
    hasher.update(&raw[..8]);
    hasher.update(&raw[40..]);
    let checksum: [u8; 32] = hasher.finalize().into();
    raw[8..40].copy_from_slice(&checksum);

    let index = Index::from_bytes(raw).expect("체크섬이 맞아 열린다");
    let error = index.check_invariants().unwrap_err();
    assert!(format!("{error:#}").contains("tf"), "{error:#}");
    let mut searcher = Searcher::new(&index, Bm25::new(1.2, 0.75).unwrap());
    // "rust" 와 "검색" 이 모두 d3 에 닿는다.
    let terms = ws().terms("rust 검색").unwrap();
    let error = searcher.search(&terms, 10).unwrap_err();
    assert!(format!("{error:#}").contains("tf"), "{error:#}");
    // 오류 뒤에도 누적기가 깨끗해 다른 질의는 정상이다.
    let ok = searcher.search(&ws().terms("검색").unwrap(), 10).unwrap();
    let mut docs: Vec<u32> = ok.iter().map(|h| h.doc).collect();
    docs.sort_unstable();
    docs.dedup();
    assert_eq!(docs.len(), ok.len(), "같은 docid 가 두 번 나왔다: {ok:?}");
}

#[test]
fn edge_queries() {
    let index = Index::from_bytes(bytes(ws(), &CORPUS)).unwrap();
    let mut searcher = Searcher::new(&index, Bm25::new(1.2, 0.75).unwrap());
    // 빈 질의, 사전에 없는 단어만 있는 질의.
    assert!(searcher.search(&[], 10).unwrap().is_empty());
    assert!(
        searcher
            .search(&ws().terms("!!! ???").unwrap(), 10)
            .unwrap()
            .is_empty()
    );
    assert!(
        searcher
            .search(&["없는단어".to_owned()], 10)
            .unwrap()
            .is_empty()
    );
    // k > N: 맞는 문서만 모두 낸다. k = 0: 없다.
    let terms = ws().terms("검색 엔진 rust").unwrap();
    let all = searcher.search(&terms, 1_000).unwrap();
    assert_eq!(
        all.iter().map(|h| h.doc).collect::<Vec<_>>().len(),
        3,
        "{all:?}"
    );
    assert!(searcher.search(&terms, 0).unwrap().is_empty());
    // 아주 큰 k 도 미리 잡지 않는다.
    assert_eq!(searcher.search(&terms, usize::MAX).unwrap(), all);
    // 같은 질의를 다시 돌려도 같다(누적기 초기화).
    assert_eq!(searcher.search(&terms, 1_000).unwrap(), all);
    // 없는 단어가 섞여도 점수가 같다.
    let mut mixed = terms.clone();
    mixed.insert(1, "없는단어".to_owned());
    assert_eq!(searcher.search(&mixed, 1_000).unwrap(), all);
    // 중복은 가중치에 곱해진다: "검색 검색" 은 "검색" 의 두 배.
    let one = searcher.search(&["검색".to_owned()], 10).unwrap();
    let two = searcher
        .search(&["검색".to_owned(), "검색".to_owned()], 10)
        .unwrap();
    for (a, b) in one.iter().zip(&two) {
        assert_eq!(a.doc, b.doc);
        assert_eq!(b.score, 2.0 * a.score);
    }
}

#[test]
fn empty_corpus() {
    let docs: [(&str, &str); 0] = [];
    let index = Index::from_bytes(bytes(ws(), &docs)).unwrap();
    assert_eq!(index.num_docs(), 0);
    assert_eq!(index.num_terms(), 0);
    index.check_invariants().unwrap();
    let mut searcher = Searcher::new(&index, Bm25::new(1.2, 0.75).unwrap());
    assert!(searcher.search(&["a".to_owned()], 10).unwrap().is_empty());
}

#[test]
fn engine_matches_oracle_on_fixed_corpus() {
    for analyzer in [ws(), m()] {
        let index = Index::from_bytes(bytes(analyzer, &CORPUS)).unwrap();
        let oracle = oracle(analyzer, &CORPUS);
        for (k1, b) in [(1.2, 0.75), (0.9, 0.4), (0.0, 0.0), (2.0, 1.0)] {
            let params = Bm25::new(k1, b).unwrap();
            let mut searcher = Searcher::new(&index, params);
            for query in [
                "검색",
                "검색 엔진 검색",
                "BM25 점수 문서 길이",
                "rust hapax",
                "형태소 분석기는 검색을 어떻게 돕나요?",
                "없는",
            ] {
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

/// 작은 낱말 집합으로 무작위 말뭉치를 만든다. 낱말이 적어 동점·긴 포스팅·한 문서 안 반복이 자주 생긴다.
fn corpus_strategy() -> impl Strategy<Value = Vec<String>> {
    let words = prop::sample::select(vec![
        "가", "나", "다", "검색", "엔진", "a", "B", "c1", "Rust", "rust", "😀", "x_y", "...",
    ]);
    let doc = prop::collection::vec(words, 0..30).prop_map(|w| w.join(" "));
    prop::collection::vec(doc, 0..40)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// 엔진 top-k = oracle top-k (docid, 점수 비트까지). 불변조건과 결정성도 같이 본다.
    #[test]
    fn engine_matches_oracle_on_random_corpus(
        texts in corpus_strategy(),
        queries in prop::collection::vec(
            prop::collection::vec(prop::sample::select(vec!["가", "나", "검색", "엔진", "a", "b", "rust", "없음", "😀", "x"]), 0..6),
            1..6,
        ),
        k in 1usize..12,
        k1 in 0.0f64..3.0,
        b in 0.0f64..=1.0,
    ) {
        let ids: Vec<String> = (0..texts.len()).map(|i| format!("doc-{i}")).collect();
        let docs: Vec<(&str, &str)> = ids.iter().map(String::as_str).zip(texts.iter().map(String::as_str)).collect();
        let raw = bytes(ws(), &docs);
        prop_assert_eq!(&raw, &index::build_bytes(ws(), &docs, 1).unwrap());
        let index = Index::from_bytes(raw).unwrap();
        index.check_invariants().unwrap();
        let oracle = oracle(ws(), &docs);
        prop_assert_eq!(index.total_tokens(), oracle.total_tokens());
        let params = Bm25::new(k1, b).unwrap();
        let mut searcher = Searcher::new(&index, params);
        for query in &queries {
            let terms = ws().terms(&query.join(" ")).unwrap();
            let engine = searcher.search(&terms, k).unwrap();
            let expected = oracle.search(&terms, params, k).unwrap();
            prop_assert!(same_hits(&engine, &expected), "{:?}: {:?} != {:?}", terms, engine, expected);
            for term in &terms {
                let df = index.term(term).unwrap().map_or(0, |p| p.df);
                prop_assert_eq!(df, oracle.df(term));
            }
        }
    }
}

/// 고정 말뭉치: 여러 바이트 VByte 를 덮는다. docid 간격 70(문서 블록 값 `간격 << 1` 이 2바이트), tf 1 과 여럿, 위치
/// 간격 200(2바이트)과 17,000(3바이트), 빈 문서, 한글·이모지·기호.
fn pinned_corpus() -> Vec<(String, String)> {
    let mut docs: Vec<(String, String)> = (0..90usize)
        .map(|i| {
            let mut text = format!("공통 낱말 w{} 검색 엔진", i % 7);
            if i.is_multiple_of(3) {
                text.push_str(" 검색 검색");
            }
            if [0, 70, 89].contains(&i) {
                text.push_str(" 드문낱말");
            }
            (format!("d{i:02}"), text)
        })
        .collect();
    docs[5].1.clear();
    docs[6].1 = "Rust 😀 x_y ... 형태소 RUST".to_owned();
    docs[40].1 = (0..17_100usize)
        .map(|p| match p {
            0 | 17_000 => "멀리".to_owned(),
            p if p.is_multiple_of(200) => "마디".to_owned(),
            p => format!("t{}", p % 50),
        })
        .collect::<Vec<_>>()
        .join(" ");
    docs
}

/// 작은 고정 말뭉치의 색인 바이트 sha256 을 묶는다(스레드 수와 무관하다). 문서 블록·위치·사전·헤더·블록 표의 부호화가
/// 바뀌면 이 값이 바뀐다. 그때는 `FORMAT_VERSION` 을 올리고 값을 고친다. 병합은 이전 색인의 바이트를 그대로 옮기므로,
/// 판을 그대로 두면 이전 판이 쓴 색인과의 병합이 두 부호화를 섞는다(`src/index/merge.rs` 머리 주석). 분석이 바뀌어도
/// 값이 바뀌지만, 그쪽은 `analysis_fingerprint_is_pinned` 가 먼저 알린다.
///
/// 판 3(W5 PR 1)에서 판 3 값을 새로 박았다. 헤더가 256 B 판 3 꼴이 되었고, df > B 인 단어 항목 머리에 블록 표가
/// 붙었다(이 말뭉치는 df ≤ 90 이라 기본 B 128 에서는 표가 없고, B 4 줄이 표를 덮는다). 문서 블록·위치·사전 부호화는
/// 그대로다: 같은 색인을 판 1 로 내린 바이트(`to_legacy_bytes`)의 sha256 은 판 3 전의 이 시험 값 그대로다.
#[test]
fn index_bytes_are_pinned() {
    let docs = pinned_corpus();
    // (분석기, log2 B, 판 3 sha256, 판 1 로 내린 바이트의 sha256 = 판 3 전 값)
    let cases = [
        (
            ws(),
            DEFAULT_BLOCK_LOG2,
            "95df2c118c2d0608cc1cc55e3a72e43e1fc233975cc157bf390d8d0d72bf3961",
            "9004d18b2063035f387f08c08700277455b8e17fdd80c2f39c8102ca6352e1e7",
        ),
        (
            m(),
            DEFAULT_BLOCK_LOG2,
            "42a2ece12bb0ffca2472d20a1a89cf751802013981127f7eeab61899c1d57218",
            "19020d994a838995a4d326a10febeb382aae0d6ba97a44e317073a14a6ffd45c",
        ),
        (
            ws(),
            2,
            "8879cbfe584c33a40fa99f17e36dd59bd0e7bfa4341b66f0e1be53431ef7c7f9",
            "9004d18b2063035f387f08c08700277455b8e17fdd80c2f39c8102ca6352e1e7",
        ),
    ];
    let mut got = Vec::new();
    let mut want = Vec::new();
    for (analyzer, log2, expected, legacy) in cases {
        for threads in [1, 3] {
            let mut builder = index::Builder::new(analyzer, threads)
                .unwrap()
                .with_block_log2(log2)
                .unwrap();
            builder.add(&docs).unwrap();
            let bytes = builder.to_bytes().unwrap().0;
            let index = Index::from_bytes(bytes.clone()).unwrap();
            let down = index.to_legacy_bytes().unwrap();
            let arm = analyzer.arm();
            got.push(format!(
                "{arm:?} log2 B {log2} 스레드 {threads}: {} {}",
                hex(&Sha256::digest(&bytes)),
                hex(&Sha256::digest(&down))
            ));
            want.push(format!(
                "{arm:?} log2 B {log2} 스레드 {threads}: {expected} {legacy}"
            ));
        }
    }
    assert_eq!(
        got, want,
        "부호화를 바꿨으면 FORMAT_VERSION 을 올리고 이 값을 고쳐라"
    );
}
