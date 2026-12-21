//! 색인 형식 판 3(블록 표)과 판 1·2 호환의 시험.
//!
//! - 고정 픽스처: 판 1·2 바이트(바뀌기 전 코드가 쓴 것)를 열고, 같은 입력의 판 3 과 단어별 문서·필드·위치 블록
//!   바이트·검색 결과(docid, 점수 비트)가 같은지 본다. `Index::to_legacy_bytes` 가 그 바이트를 그대로 다시 만드는지도
//!   본다(그래야 무작위 말뭉치에서 판 1·2 바탕을 만들어 쓸 수 있다).
//! - 블록 표: 손으로 센 바이트, 불변조건(작은 B 의 proptest), 조작한 표의 거부.
//! - 병합: 판 1·2 바탕 → 판 3 = 전체 빌드(작은 B 포함).
//! - 헤더: 판 3 칸(F = 1, layout 코드 0, log2 B)과 잘못된 값의 거부.

use std::sync::OnceLock;

use hapax_core::analysis::{Analyzer, Arm, hex};
use hapax_core::fields::Layout;
use hapax_core::index::{
    self, Block, Builder, DEFAULT_BLOCK_LOG2, Doc, FORMAT_VERSION, FORMAT_VERSION_FIELDS,
    FORMAT_VERSION_SINGLE, HEADER_LEN_FIELDS, Index, MAX_BLOCK_LOG2,
};
use hapax_core::search::{Bm25, Bm25F, Bm25Plus, Hit, Scorer, Searcher};
use proptest::prelude::*;
use sha2::{Digest, Sha256};

fn ws() -> &'static Analyzer {
    static WS: OnceLock<Analyzer> = OnceLock::new();
    WS.get_or_init(|| Analyzer::new(Arm::Ws).unwrap())
}

/// 판 1·2 고정 픽스처의 합성 말뭉치(문서 160개). 아래 픽스처를 만든 생성기의 함수와 글자까지 같다.
///
/// - `공통` 은 모든 문서에 있다. df 160 > B 128 이라 기본 B 에서도 블록 표가 생긴다(블록 128 + 32).
/// - `p70`(첫 줄)·`p33`(본문)은 띄엄띄엄 나온다. 간격 70 은 문서 블록 값 `간격 << 1` 이 2바이트다.
/// - `반복` 은 tf 0..=3 이고 문서 99 에는 tf 200(tf 가 2바이트).
/// - 문서 길이는 채움 낱말 `f0`.. 의 수(i % 11)로 달라진다. 문서 13 은 빈 글이다.
/// - 첫 줄(first-line 의 title)과 본문이 갈리고, `검색` 은 문서에 따라 첫 줄 또는 본문에 있다.
fn fixture_corpus() -> Vec<(String, String)> {
    (0..160usize)
        .map(|i| {
            if i == 13 {
                return (format!("d{i:03}"), String::new());
            }
            let mut title = vec![format!("제목{}", i % 4)];
            if i.is_multiple_of(3) {
                title.push("검색".to_owned());
            }
            if i.is_multiple_of(70) {
                title.push("p70".to_owned());
            }
            let mut body = vec!["공통".to_owned()];
            if i.is_multiple_of(33) {
                body.push("p33".to_owned());
            }
            let reps = if i == 99 { 200 } else { i % 4 };
            body.extend(std::iter::repeat_n("반복".to_owned(), reps));
            if i % 3 == 1 {
                body.push("검색".to_owned());
            }
            body.extend((0..i % 11).map(|k| format!("f{k}")));
            if i.is_multiple_of(17) {
                body.push("😀 x_y".to_owned());
            }
            (
                format!("d{i:03}"),
                format!("{}\n{}", title.join(" "), body.join(" ")),
            )
        })
        .collect()
}

/// 판 1 고정 픽스처(ws, single). **바뀌기 전 코드**(origin/main 3ae4fcc, 판 1·2 만 쓰던 hapax-core)로 만들었다:
/// 그 판의 `crates/hapax-core/examples/` 에 [`fixture_corpus`] 와 글자까지 같은 함수를 둔 예제를 더해
/// `index::build_bytes(&Analyzer::new(Arm::Ws)?, &fixture_corpus(), 1)` 의 바이트를 그대로 파일에 썼다. 말뭉치는
/// 합성뿐이다. 다시 만들 일이 생기면(분석기 ws 가 바뀌어 fingerprint 가 달라지는 등) 같은 방법으로 그 판의 코드에서
/// 만든다. 이 코드로는 만들지 않는다(그러면 옛 코드와의 호환을 보지 못한다).
const V1_WS: &[u8] = include_bytes!("fixtures/v1-ws.idx");
/// 판 2 고정 픽스처(ws, first-line). 만든 방법은 [`V1_WS`] 와 같다: 같은 예제에서
/// `Builder::new(&ws, 1)?.with_layout(Layout::FirstLine)?` 에 [`fixture_corpus`] 를 더해 `to_bytes` 한 바이트다.
const V2_WS_FIRST_LINE: &[u8] = include_bytes!("fixtures/v2-ws-first-line.idx");

/// 픽스처 파일이 만든 그대로인지(실수로 고치거나 다시 만들지 않았는지) 묶는다.
#[test]
fn fixtures_are_pinned() {
    assert_eq!(
        hex(&Sha256::digest(V1_WS)),
        "ebb0594255d05ae9d006ac879790627362ab774aa44d8de2b3151e03f8f22da2"
    );
    assert_eq!(
        hex(&Sha256::digest(V2_WS_FIRST_LINE)),
        "9a1b75a71427054ac821061c32ca3448dbe707b556e78faa726565c8b5ac2b3f"
    );
}

fn build(layout: Layout, log2: u8, docs: &[(String, String)]) -> Vec<u8> {
    let mut builder = Builder::new(ws(), 2)
        .unwrap()
        .with_layout(layout)
        .unwrap()
        .with_block_log2(log2)
        .unwrap();
    builder.add(docs).unwrap();
    builder.to_bytes().unwrap().0
}

fn open(bytes: Vec<u8>) -> Index {
    Index::from_bytes(bytes).unwrap()
}

fn bits(hits: &[Hit]) -> Vec<(u32, u64)> {
    hits.iter().map(|h| (h.doc, h.score.to_bits())).collect()
}

/// 두 색인이 블록 표 말고 같다: 단어 집합·df·문서 블록·필드 블록·위치 블록 바이트, N·Σ dl·문서 길이·필드 길이·
/// id·fingerprint.
fn assert_same_but_tables(a: &Index, b: &Index) {
    assert_eq!(a.num_terms(), b.num_terms());
    assert_eq!(a.num_docs(), b.num_docs());
    assert_eq!(a.total_tokens(), b.total_tokens());
    assert_eq!(a.layout(), b.layout());
    assert_eq!(a.header().analysis, b.header().analysis);
    assert_eq!(a.header().corpus, b.header().corpus);
    let mut terms = 0;
    a.for_each_term(|term, postings| {
        let text = std::str::from_utf8(term).unwrap();
        let other = b.term(text)?.expect("두 색인에 같은 단어가 있다");
        assert_eq!(postings.df, other.df, "{text}");
        assert_eq!(postings.doc_block(), other.doc_block(), "{text}");
        assert_eq!(postings.field_block(), other.field_block(), "{text}");
        assert_eq!(
            postings.position_block()?,
            other.position_block()?,
            "{text}"
        );
        terms += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(terms, a.num_terms());
    for doc in 0..a.num_docs() {
        assert_eq!(a.doc_len(doc).unwrap(), b.doc_len(doc).unwrap());
        assert_eq!(a.external_id(doc).unwrap(), b.external_id(doc).unwrap());
        for f in 0..a.num_fields() {
            assert_eq!(a.field_len(doc, f).unwrap(), b.field_len(doc, f).unwrap());
        }
    }
}

/// 판 1·2 픽스처를 열고, 같은 입력을 지금 코드로 빌드한 판 3 과 견준다.
/// - 픽스처: 판 번호, 블록 표 없음, 불변조건.
/// - 판 3(B 1·2·4·128): 단어마다 문서·필드·위치 블록 바이트가 픽스처와 같고, 블록 표만 더해졌다.
/// - `to_legacy_bytes`(판 3 → 옛 판)가 픽스처 바이트를 그대로 만든다.
#[test]
fn legacy_fixtures_match_v3_blocks() {
    let docs = fixture_corpus();
    for (fixture, layout, version) in [
        (V1_WS, Layout::Single, FORMAT_VERSION_SINGLE),
        (V2_WS_FIRST_LINE, Layout::FirstLine, FORMAT_VERSION_FIELDS),
    ] {
        let legacy = open(fixture.to_vec());
        assert_eq!(legacy.format_version(), version);
        assert_eq!(legacy.block_size(), None);
        assert_eq!(legacy.layout(), layout);
        let report = legacy.check_invariants().unwrap();
        assert!(report.blocks.is_none());
        assert_eq!(report.bytes.block_tables, None);
        legacy
            .for_each_term(|_, postings| {
                assert!(postings.blocks()?.is_none());
                assert!(postings.block_table().is_empty());
                Ok(())
            })
            .unwrap();
        assert_eq!(legacy.to_legacy_bytes().unwrap(), fixture, "옛 판은 그대로");
        for log2 in [0, 1, 2, DEFAULT_BLOCK_LOG2] {
            let raw = build(layout, log2, &docs);
            let v3 = open(raw.clone());
            assert_eq!(v3.format_version(), FORMAT_VERSION);
            assert_eq!(v3.block_size(), Some(1 << log2));
            let report = v3.check_invariants().unwrap();
            let blocks = report.blocks.unwrap();
            assert!(blocks.terms > 0, "{layout:?} B {}", 1 << log2);
            assert_eq!(report.bytes.block_tables, Some(blocks.bytes));
            assert_same_but_tables(&legacy, &v3);
            assert_eq!(
                v3.to_legacy_bytes().unwrap(),
                fixture,
                "{layout:?} B {}: 판 3 에서 블록 표를 뺀 옛 판 바이트가 바뀌기 전 코드의 바이트와 같다",
                1 << log2
            );
            // 판 3 파일이 판 1·2 보다 큰 만큼은 블록 표와 그 길이 VByte, 헤더 차이뿐이다.
            let legacy_report = legacy.check_invariants().unwrap();
            assert_eq!(
                report.bytes.doc_blocks + report.bytes.position_blocks,
                legacy_report.bytes.doc_blocks + legacy_report.bytes.position_blocks
            );
            assert_eq!(report.bytes.field_blocks, legacy_report.bytes.field_blocks);
        }
    }
}

/// 같은 입력의 판 3 과 판 1·2 색인에서 검색 결과가 (docid, 점수 비트)까지 같다. 검색(TAAT)은 블록 표를 읽지 않는다.
#[test]
fn v3_search_equals_legacy_search() {
    let docs = fixture_corpus();
    let queries = [
        "공통",
        "검색 공통",
        "반복 반복 검색",
        "p70 p33 f3",
        "제목1 😀 x_y 반복",
        "없는낱말 f9",
    ];
    for (fixture, layout) in [
        (V1_WS, Layout::Single),
        (V2_WS_FIRST_LINE, Layout::FirstLine),
    ] {
        let legacy = open(fixture.to_vec());
        let mut scorers: Vec<Scorer> = vec![
            Bm25::new(0.9, 0.4).unwrap().into(),
            Bm25::new(1.2, 0.75).unwrap().into(),
            Bm25Plus::new(Bm25::new(0.9, 0.4).unwrap(), 1.0)
                .unwrap()
                .into(),
        ];
        if layout == Layout::FirstLine {
            scorers.push(
                Bm25F::new(layout, 0.9, &[0.75, 0.4], &[1.0, 1.0])
                    .unwrap()
                    .into(),
            );
        }
        for log2 in [1, DEFAULT_BLOCK_LOG2] {
            let v3 = open(build(layout, log2, &docs));
            for &scorer in &scorers {
                let mut a = Searcher::new(&legacy, scorer);
                let mut b = Searcher::new(&v3, scorer);
                for query in queries {
                    let terms = ws().terms(query).unwrap();
                    for k in [1, 3, 10, 100, 1000] {
                        assert_eq!(
                            bits(&a.search(&terms, k).unwrap()),
                            bits(&b.search(&terms, k).unwrap()),
                            "{layout:?} B {} {query:?} k {k}",
                            1 << log2
                        );
                    }
                }
            }
        }
    }
}

/// 판 1·2 픽스처를 바탕으로 병합한 판 3 = 같은 최종 열의 판 3 전체 빌드(바이트). 지우기·고치기(tf 200 문서 포함)·
/// 넣기를 섞고, B 1·2·4·128 모두. 블록 표는 바탕에서 읽지 않고 최종 포스팅에서 계산한다.
#[test]
fn merge_from_legacy_fixtures_equals_full_v3() {
    let before = fixture_corpus();
    let mut after = Vec::new();
    let mut plan_of: Vec<Option<u32>> = Vec::new();
    for (i, (id, text)) in before.iter().enumerate() {
        match i {
            5 | 70 | 131 => continue,
            10 => after.push((id.clone(), "제목2 검색\n공통 반복 고친글 f1".to_owned())),
            99 => after.push((id.clone(), "제목3\n공통 반복 반복 p33".to_owned())),
            _ => {
                after.push((id.clone(), text.clone()));
                plan_of.push(Some(i as u32));
                continue;
            }
        }
        plan_of.push(None);
    }
    after.push(("new".to_owned(), "새 글\n공통 검색 검색 p70".to_owned()));
    plan_of.push(None);
    assert_eq!(after.len(), plan_of.len());
    let plan: Vec<Doc<&str, &str>> = after
        .iter()
        .zip(&plan_of)
        .map(|((id, text), origin)| match origin {
            Some(old) => Doc::Base(*old),
            None => Doc::New(id.as_str(), text.as_str()),
        })
        .collect();
    let fp = [9u8; 32];
    for (fixture, layout) in [
        (V1_WS, Layout::Single),
        (V2_WS_FIRST_LINE, Layout::FirstLine),
    ] {
        let base = open(fixture.to_vec());
        for log2 in [0, 1, 2, DEFAULT_BLOCK_LOG2] {
            let mut full = Builder::new(ws(), 2)
                .unwrap()
                .with_layout(layout)
                .unwrap()
                .with_block_log2(log2)
                .unwrap()
                .with_corpus_fingerprint(fp);
            full.add(&after).unwrap();
            let expected = full.to_bytes().unwrap().0;
            let mut merged = Builder::new(ws(), 2)
                .unwrap()
                .with_layout(layout)
                .unwrap()
                .with_block_log2(log2)
                .unwrap()
                .with_base(&base, fp)
                .unwrap();
            merged.add_docs(&plan).unwrap();
            let got = merged.to_bytes().unwrap().0;
            assert!(got == expected, "{layout:?} B {}", 1 << log2);
            let index = open(got);
            assert_eq!(index.format_version(), FORMAT_VERSION);
            index.check_invariants().unwrap();
        }
    }
}

/// 블록 표의 바이트를 손으로 박는다(B 2). 꼴은 `index` 모듈 문서 "블록 표".
#[test]
fn block_table_bytes_by_hand() {
    let docs: Vec<(String, String)> = [
        ("d0", "a a"),
        ("d1", "b"),
        ("d2", "a b c"),
        ("d3", "a"),
        ("d4", "a a a b"),
    ]
    .iter()
    .map(|(id, text)| ((*id).to_owned(), (*text).to_owned()))
    .collect();
    let index = open(build(Layout::Single, 1, &docs));
    assert_eq!(index.block_size(), Some(2));
    index.check_invariants().unwrap();

    // "a": d0 tf 2(dl 2), d2 tf 1(dl 3), d3 tf 1(dl 1), d4 tf 3(dl 4).
    // 문서 블록: [0 << 1 | 0, 2] [2 << 1 | 1] [1 << 1 | 1] [1 << 1 | 0, 3]
    let a = index.term("a").unwrap().unwrap();
    assert_eq!(a.doc_block(), [0, 2, 5, 3, 2, 3]);
    // 단어 max tf 3 · min dl 1 · 블록 0 (last 2 − 0, 3 B, max tf 2, min dl 2) · 블록 1 (last 4 − 2, 3 B, 3, 1)
    assert_eq!(a.block_table(), [3, 1, 2, 3, 2, 2, 2, 3, 3, 1]);
    let table = a.blocks().unwrap().unwrap();
    assert_eq!((table.max_tf(), table.min_dl()), (3, 1));
    assert_eq!((table.block_size(), table.num_blocks()), (2, 2));
    let mut reader = table.blocks();
    let first = reader.next_block().unwrap().unwrap();
    let second = reader.next_block().unwrap().unwrap();
    assert_eq!(reader.next_block().unwrap(), None);
    assert_eq!(
        first,
        Block {
            index: 0,
            prev_last: None,
            last: 2,
            start: 0,
            bytes: 3,
            docs: 2,
            max_tf: 2,
            min_dl: 2,
        }
    );
    assert_eq!(
        second,
        Block {
            index: 1,
            prev_last: Some(2),
            last: 4,
            start: 3,
            bytes: 3,
            docs: 2,
            max_tf: 3,
            min_dl: 1,
        }
    );
    // 블록 1 만 디코드: 앞 블록의 last 2 에서 시작한다.
    let mut docs1 = a.block_docs(&second).unwrap();
    assert_eq!(docs1.next_doc().unwrap(), Some((3, 1)));
    assert_eq!(docs1.next_doc().unwrap(), Some((4, 3)));
    assert_eq!(docs1.next_doc().unwrap(), None);
    // 항목: df 4 · 표 길이 10 · 표 · 문서 블록 길이 6 · 문서 블록 · 위치 블록(d0 0,+1 · d2 0 · d3 0 · d4 0,+1,+1)
    let mut entry = vec![4u8, 10];
    entry.extend_from_slice(a.block_table());
    entry.push(6);
    entry.extend_from_slice(a.doc_block());
    entry.extend_from_slice(&[0, 1, 0, 0, 0, 1, 1]);
    let raw = build(Layout::Single, 1, &docs);
    assert_eq!(
        raw.windows(entry.len()).filter(|w| *w == entry).count(),
        1,
        "항목 바이트"
    );

    // "b": d1(dl 1)·d2(dl 3) | d4(dl 4). 마지막 블록은 하나뿐이다.
    let b = index.term("b").unwrap().unwrap();
    assert_eq!(b.doc_block(), [3, 3, 5]);
    assert_eq!(b.block_table(), [1, 1, 2, 2, 1, 1, 2, 1, 1, 4]);
    // "c": df 1 ≤ B 라 표가 없다.
    let c = index.term("c").unwrap().unwrap();
    assert!(c.blocks().unwrap().is_none());
    assert!(c.block_table().is_empty());

    // 기본 B(128)면 표가 하나도 없고, 판 1 과 항목 바이트가 같다.
    let index = open(build(Layout::Single, DEFAULT_BLOCK_LOG2, &docs));
    assert_eq!(index.check_invariants().unwrap().blocks.unwrap().terms, 0);
}

/// 판 3 헤더 칸: F = 1 이면 layout 코드 0·layout fingerprint 0·필드 길이 구역 길이 0, 47 은 log2 B.
#[test]
fn v3_header_fields() {
    let docs = fixture_corpus();
    let raw = build(Layout::Single, 5, &docs);
    assert_eq!(u32::from_le_bytes(raw[40..44].try_into().unwrap()), 3);
    assert_eq!(raw[44], Arm::Ws.code());
    assert_eq!(raw[45..48], [1, 0, 5]);
    assert_eq!(raw[128..160], [0; 32]);
    let index = open(raw.clone());
    let header = index.header();
    assert_eq!(header.byte_len(), HEADER_LEN_FIELDS);
    assert_eq!(header.block_log2, Some(5));
    assert_eq!(header.block_size(), Some(32));
    assert!(header.fields.is_none());
    // 필드 길이 구역(4번째 칸)은 문서 길이 구역 바로 뒤, 길이 0.
    let (offset, len) = header.sections[2];
    let at = 160 + 3 * 16;
    assert_eq!(
        u64::from_le_bytes(raw[at..at + 8].try_into().unwrap()),
        offset + len
    );
    assert_eq!(
        u64::from_le_bytes(raw[at + 8..at + 16].try_into().unwrap()),
        0
    );
    // 필드 색인: F 2 · 코드 1 · log2 B.
    let raw = build(Layout::FirstLine, DEFAULT_BLOCK_LOG2, &docs);
    assert_eq!(raw[45..48], [2, 1, DEFAULT_BLOCK_LOG2]);
    assert_eq!(raw[128..160], Layout::FirstLine.fingerprint());
    // 읽기 헤더도 판 3 을 안다.
    let dir = std::env::temp_dir().join(format!("hapax-v3-header-{}", std::process::id()));
    let path = dir.join("x.idx");
    let mut builder = Builder::new(ws(), 1).unwrap();
    builder.add(&docs).unwrap();
    let stats = builder.write(&path).unwrap();
    assert_eq!(stats.bytes.header, HEADER_LEN_FIELDS as u64);
    let header = index::read_header(&path).unwrap();
    assert_eq!(header.version, FORMAT_VERSION);
    assert_eq!(header.block_log2, Some(DEFAULT_BLOCK_LOG2));
    index::ensure_layout(&header, Layout::Single).unwrap();
    assert!(index::ensure_layout(&header, Layout::Note).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 체크섬을 다시 맞춘다(조작 파일을 만드는 시험용).
fn rechecksum(raw: &mut [u8]) {
    let mut hasher = Sha256::new();
    hasher.update(&raw[..8]);
    hasher.update(&raw[40..]);
    let checksum: [u8; 32] = hasher.finalize().into();
    raw[8..40].copy_from_slice(&checksum);
}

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
fn malformed_v3_headers_are_rejected() {
    let single = build(Layout::Single, DEFAULT_BLOCK_LOG2, &fixture_corpus());
    // log2 B 범위 밖.
    for log2 in [MAX_BLOCK_LOG2 + 1, 255] {
        let error = open_error(forged(&single, 47, &[log2]));
        assert!(error.contains(&format!("log2 B {log2}")), "{error}");
    }
    // F = 1 인데 layout 코드가 0 이 아니다.
    let error = open_error(forged(&single, 46, &[1]));
    assert!(error.contains("layout 코드가 1"), "{error}");
    // F = 1 인데 layout fingerprint 칸이 0 이 아니다.
    let error = open_error(forged(&single, 140, &[7]));
    assert!(error.contains("layout fingerprint"), "{error}");
    // F = 1 인데 필드 길이 구역의 길이가 0 이 아니다.
    let error = open_error(forged(&single, 160 + 3 * 16 + 8, &4u64.to_le_bytes()));
    assert!(error.contains("필드 길이 구역"), "{error}");
    // 필드 수 0.
    let error = open_error(forged(&single, 45, &[0]));
    assert!(error.contains("필드 수 0"), "{error}");
    // 판 3 을 판 2 로: F = 1 은 판 2 에 없다.
    let error = open_error(forged(&single, 40, &2u32.to_le_bytes()));
    assert!(error.contains("필드 수 1 가 2..=4 밖"), "{error}");
    // 판 3 을 판 1 로: 45..48 이 예약 바이트라 거부한다.
    let error = open_error(forged(&single, 40, &1u32.to_le_bytes()));
    assert!(error.contains("예약 바이트"), "{error}");
    // 판 2 의 47 은 예약 바이트다(B 는 판 3 에만 있다).
    let error = open_error(forged(V2_WS_FIRST_LINE, 47, &[7]));
    assert!(error.contains("예약 바이트"), "{error}");
    // 모르는 판.
    let error = open_error(forged(&single, 40, &4u32.to_le_bytes()));
    assert!(error.contains("형식 판 4"), "{error}");
    // 빌더도 범위 밖 B 를 받지 않는다.
    let error = Builder::new(ws(), 1)
        .unwrap()
        .with_block_log2(MAX_BLOCK_LOG2 + 1)
        .err()
        .unwrap();
    assert!(error.to_string().contains("log2 B"), "{error}");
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

/// 포스팅 구역에서 `from` 을 하나만 찾아 길이가 같은 `to` 로 바꾸고 체크섬을 다시 맞춘다.
fn replace_entry(raw: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut raw = raw.to_vec();
    for (at, &value) in to.iter().enumerate() {
        if from[at] != value {
            raw = patch_postings(&raw, &from_with(from, to, at), at, value);
        }
    }
    raw
}

/// `from` 에서 `at` 앞까지를 `to` 로 바꾼 열(앞 바이트를 이미 바꾼 항목을 다시 찾기 위한 것).
fn from_with(from: &[u8], to: &[u8], at: usize) -> Vec<u8> {
    let mut pattern = to[..at].to_vec();
    pattern.extend_from_slice(&from[at..]);
    pattern
}

/// 체크섬을 다시 맞춘 조작 블록 표는 열리지만(열 때는 포스팅을 보지 않는다) `check_invariants` 가 거부한다. 검색은
/// 블록 표를 읽지 않으므로 그대로 돈다.
#[test]
fn forged_block_tables_are_rejected() {
    let docs: Vec<(String, String)> = [
        ("d0", "a a"),
        ("d1", "b"),
        ("d2", "a b c"),
        ("d3", "a"),
        ("d4", "a a a b"),
    ]
    .iter()
    .map(|(id, text)| ((*id).to_owned(), (*text).to_owned()))
    .collect();
    let raw = build(Layout::Single, 1, &docs);
    // "a" 의 항목: df 4 · 표 길이 10 · 표 [3, 1, 2, 3, 2, 2, 2, 3, 3, 1] · 문서 블록 길이 6 · …
    let entry = [4u8, 10, 3, 1, 2, 3, 2, 2, 2, 3, 3, 1, 6];
    let cases: [(usize, u8, &str); 8] = [
        // 블록 0 의 max tf 2 → 3(이하지만 같지 않다)
        (6, 3, "블록에서 센 (max tf, min dl) (2, 2) 가 표의 (3, 2)"),
        // 블록 1 의 min dl 1 → 0
        (11, 0, "max tf 3·min dl 0"),
        // 단어 max tf 3 → 4
        (2, 4, "단어 (max tf, min dl)"),
        // 블록 0 의 last 2 → 1
        (4, 1, "마지막 docid Some(2) 가 표의 last 1"),
        // 블록 1 의 last 간격 2 → 0
        (8, 0, "last 간격이 0"),
        // 블록 0 의 바이트 수 3 → 2(블록 0 이 덜 읽혀 포스팅 수가 모자란다)
        (5, 2, "블록 0: 포스팅이 1 개"),
        // 블록 1 의 바이트 수 3 → 4(합이 문서 블록 길이를 넘는다)
        (9, 4, "바이트 수 합"),
        // 블록 0 의 바이트 수 3 → 0
        (5, 0, "바이트 수가 0"),
    ];
    for (at, value, needle) in cases {
        let bad = patch_postings(&raw, &entry, at, value);
        let index = Index::from_bytes(bad).expect("체크섬이 맞아 열린다");
        let error = format!("{:#}", index.check_invariants().unwrap_err());
        assert!(error.contains(needle), "바이트 {at} → {value}: {error}");
        let hits = Searcher::new(&index, Bm25::new(0.9, 0.4).unwrap())
            .search(&["a".to_owned()], 10)
            .unwrap();
        assert_eq!(hits.len(), 4);
    }
    // 상한을 낮추는 쪽(가지치기를 틀리게 만드는 쪽)의 위조. 길이가 같은 항목으로 통째로 바꾼다.
    let dangerous: [(&[u8; 13], &str); 4] = [
        // 경계를 한 포스팅 앞으로: 블록 0 = {d0}, 블록 1 = {d2, d3, d4}
        (
            &[4, 10, 3, 1, 0, 2, 2, 2, 4, 4, 3, 1, 6],
            "블록 0: 포스팅이 1 개",
        ),
        // 경계를 한 포스팅 뒤로: 블록 0 = {d0, d2, d3}, 블록 1 = {d4}
        (
            &[4, 10, 3, 1, 3, 4, 2, 1, 1, 2, 3, 4, 6],
            "블록 0: 포스팅이 3 개",
        ),
        // max tf 과소: 블록 1 과 단어의 max tf 3 → 2(단어 검사로는 맞물려 보인다)
        (
            &[4, 10, 2, 1, 2, 3, 2, 2, 2, 3, 2, 1, 6],
            "(3, 1) 가 표의 (2, 1)",
        ),
        // min dl 과대: 블록 0 의 min dl 2 → 3(단어 min dl 1 은 그대로라 단어 검사로는 맞는다)
        (
            &[4, 10, 3, 1, 2, 3, 2, 3, 2, 3, 3, 1, 6],
            "(2, 2) 가 표의 (2, 3)",
        ),
    ];
    for (forged_entry, needle) in dangerous {
        let bad = replace_entry(&raw, &entry, forged_entry);
        let index = Index::from_bytes(bad).expect("체크섬이 맞아 열린다");
        let error = format!("{:#}", index.check_invariants().unwrap_err());
        assert!(error.contains(needle), "{forged_entry:?}: {error}");
        let hits = Searcher::new(&index, Bm25::new(0.9, 0.4).unwrap())
            .search(&["a".to_owned()], 10)
            .unwrap();
        assert_eq!(hits.len(), 4);
    }
    // 표 길이를 하나 줄이면(블록 칸이 끊긴다) 그 뒤 머리를 잘못 읽으므로 어디선가 오류다.
    let bad = patch_postings(&raw, &entry, 1, 9);
    let index = Index::from_bytes(bad).unwrap();
    assert!(index.check_invariants().is_err());
}

// ── proptest ─────────────────────────────────────────────────────────────────────────────────────────

/// 작은 낱말 집합: 목록이 길고(블록 표가 생긴다) tf·dl 이 고르지 않다. 줄바꿈이 섞여 first-line 의 필드가 갈린다.
fn corpus_strategy() -> impl Strategy<Value = Vec<String>> {
    let word = prop::sample::select(vec![
        "가", "나", "다", "검색", "엔진", "a", "B", "rust", "😀", "x_y", "\n", "\n#",
    ]);
    let doc = prop::collection::vec(word, 0..24).prop_map(|w| w.join(" "));
    prop::collection::vec(doc, 0..48)
}

fn docs_of(texts: &[String]) -> Vec<(String, String)> {
    texts
        .iter()
        .enumerate()
        .map(|(i, t)| (format!("d{i}"), t.clone()))
        .collect()
}

/// 블록 표를 문서 블록과 문서 길이에서 다시 세어 견준다(`check_invariants` 와 따로 짠 대조). df ≤ B 면 표가 없다.
fn assert_tables_match_postings(index: &Index) -> Result<(), TestCaseError> {
    let b = index.block_size().unwrap();
    let mut failure = None;
    index
        .for_each_term(|term, postings| {
            let mut all = Vec::new();
            let mut reader = postings.docs();
            while let Some(posting) = reader.next_doc()? {
                all.push(posting);
            }
            let table = postings.blocks()?;
            if postings.df <= b {
                if table.is_some() || !postings.block_table().is_empty() {
                    failure = Some(format!(
                        "{term:?}: df {} ≤ B {b} 인데 표가 있다",
                        postings.df
                    ));
                }
                return Ok(());
            }
            let table = table.expect("df > B 면 표가 있다");
            let chunks: Vec<&[(u32, u32)]> = all.chunks(b as usize).collect();
            let mut reader = table.blocks();
            let mut prev_last = None;
            let mut start = 0u32;
            for (j, chunk) in chunks.iter().enumerate() {
                let block = reader.next_block()?.expect("블록 수 = ⌈df/B⌉");
                let max_tf = chunk.iter().map(|p| p.1).max().unwrap();
                let min_dl = chunk
                    .iter()
                    .map(|p| index.doc_len(p.0).unwrap())
                    .min()
                    .unwrap();
                let last = chunk.last().unwrap().0;
                let mut decoded = Vec::new();
                let mut part = postings.block_docs(&block)?;
                while let Some(posting) = part.next_doc()? {
                    decoded.push(posting);
                }
                let expected = Block {
                    index: j as u32,
                    prev_last,
                    last,
                    start,
                    bytes: block.bytes,
                    docs: chunk.len() as u32,
                    max_tf,
                    min_dl,
                };
                if block != expected || decoded != *chunk {
                    failure = Some(format!("{term:?} 블록 {j}: {block:?} ≠ {expected:?}"));
                }
                prev_last = Some(last);
                start += block.bytes;
            }
            assert!(reader.next_block()?.is_none());
            assert_eq!(start as usize, postings.doc_block().len());
            let max_tf = all.iter().map(|p| p.1).max().unwrap();
            let min_dl = all
                .iter()
                .map(|p| index.doc_len(p.0).unwrap())
                .min()
                .unwrap();
            if (table.max_tf(), table.min_dl()) != (max_tf, min_dl) {
                failure = Some(format!("{term:?}: 단어 max tf·min dl"));
            }
            Ok(())
        })
        .unwrap();
    prop_assert!(failure.is_none(), "{}", failure.unwrap());
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// 작은 B(1·2·4)의 블록 표 불변조건, 그리고 판 3 ↔ 옛 판(같은 내용)의 블록 바이트·검색 결과·병합.
    #[test]
    fn block_tables_hold_and_legacy_round_trips(
        texts in corpus_strategy(),
        log2 in 0u8..=2,
        layout in prop::sample::select(vec![Layout::Single, Layout::FirstLine, Layout::Note]),
        queries in prop::collection::vec(
            prop::collection::vec(prop::sample::select(vec!["가", "나", "검색", "a", "b", "rust", "😀", "없음"]), 1..5),
            1..4,
        ),
        k in 1usize..20,
    ) {
        let docs = docs_of(&texts);
        let raw = build(layout, log2, &docs);
        let v3 = open(raw.clone());
        v3.check_invariants().unwrap();
        assert_tables_match_postings(&v3)?;
        // B 는 블록 표만 바꾼다.
        let default = open(build(layout, DEFAULT_BLOCK_LOG2, &docs));
        assert_same_but_tables(&v3, &default);
        // 옛 판으로 내린 바이트는 열리고, 블록 표 말고 같고, 검색이 비트까지 같다.
        let legacy_raw = v3.to_legacy_bytes().unwrap();
        prop_assert_eq!(&default.to_legacy_bytes().unwrap(), &legacy_raw);
        let legacy = open(legacy_raw);
        prop_assert_eq!(
            legacy.format_version(),
            if layout == Layout::Single { FORMAT_VERSION_SINGLE } else { FORMAT_VERSION_FIELDS }
        );
        legacy.check_invariants().unwrap();
        assert_same_but_tables(&v3, &legacy);
        for scorer in [
            Scorer::from(Bm25::new(0.9, 0.4).unwrap()),
            Bm25Plus::new(Bm25::new(1.2, 0.75).unwrap(), 1.0).unwrap().into(),
        ] {
            let mut a = Searcher::new(&v3, scorer);
            let mut b = Searcher::new(&legacy, scorer);
            for query in &queries {
                let terms = ws().terms(&query.join(" ")).unwrap();
                prop_assert_eq!(
                    bits(&a.search(&terms, k).unwrap()),
                    bits(&b.search(&terms, k).unwrap())
                );
            }
        }
        // 옛 판 바탕에서 아무것도 바꾸지 않고 병합하면 판 3 전체 빌드와 바이트가 같다(fingerprint 를 같게 주면).
        let fp = v3.header().corpus;
        let plan: Vec<Doc<&str, &str>> = (0..docs.len() as u32).map(Doc::Base).collect();
        let mut merged = Builder::new(ws(), 1)
            .unwrap()
            .with_layout(layout)
            .unwrap()
            .with_block_log2(log2)
            .unwrap()
            .with_base(&legacy, fp)
            .unwrap();
        merged.add_docs(&plan).unwrap();
        prop_assert!(merged.to_bytes().unwrap().0 == raw);
    }
}
