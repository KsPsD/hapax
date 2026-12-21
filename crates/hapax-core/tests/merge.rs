//! 병합 빌드의 불변조건 I1(설계안 I-5): 이전 색인 + 바뀐 문서만 분석해 병합한 바이트 = 같은 최종 문서 열을 전체 빌드한
//! 바이트. layout `single`·`first-line`·`note` 모두, 블록 표의 B 는 기본(128)과 작은 값(1·2·4)으로. 바탕이 옛 판(판 1·2,
//! `Index::to_legacy_bytes` 로 내린 것)이어도 결과는 같은 판 3 바이트다.

use std::sync::OnceLock;

use hapax_core::analysis::{Analyzer, Arm};
use hapax_core::fields::Layout;
use hapax_core::index::{self, BATCH_BYTES, Builder, DEFAULT_BLOCK_LOG2, Doc, Index};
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

/// 테스트가 정하는 말뭉치 fingerprint(병합과 전체 빌드에 같은 값을 준다).
fn fingerprint(step: usize) -> [u8; 32] {
    Sha256::digest(format!("step-{step}")).into()
}

/// 최종 문서 열 전체를 새로 분석한 바이트.
fn full(arm: Arm, docs: &[(String, String)], threads: usize, fp: [u8; 32]) -> Vec<u8> {
    full_with(arm, Layout::Single, docs, threads, fp)
}

fn full_with(
    arm: Arm,
    layout: Layout,
    docs: &[(String, String)],
    threads: usize,
    fp: [u8; 32],
) -> Vec<u8> {
    full_blocks(arm, layout, DEFAULT_BLOCK_LOG2, docs, threads, fp)
}

fn full_blocks(
    arm: Arm,
    layout: Layout,
    log2: u8,
    docs: &[(String, String)],
    threads: usize,
    fp: [u8; 32],
) -> Vec<u8> {
    let mut builder = Builder::new(analyzer(arm), threads)
        .unwrap()
        .with_layout(layout)
        .unwrap()
        .with_block_log2(log2)
        .unwrap()
        .with_corpus_fingerprint(fp);
    builder.add(docs).unwrap();
    builder.to_bytes().unwrap().0
}

/// 이전 색인 바이트 위에 최종 열 `plan` 을 병합한 바이트.
fn merged(
    arm: Arm,
    base: &[u8],
    plan: &[Doc<&str, &str>],
    threads: usize,
    batch: usize,
    fp: [u8; 32],
) -> anyhow::Result<Vec<u8>> {
    merged_with(arm, Layout::Single, base, plan, threads, batch, fp)
}

fn merged_with(
    arm: Arm,
    layout: Layout,
    base: &[u8],
    plan: &[Doc<&str, &str>],
    threads: usize,
    batch: usize,
    fp: [u8; 32],
) -> anyhow::Result<Vec<u8>> {
    merged_blocks(
        arm,
        layout,
        DEFAULT_BLOCK_LOG2,
        base,
        plan,
        threads,
        batch,
        fp,
    )
}

#[allow(clippy::too_many_arguments)]
fn merged_blocks(
    arm: Arm,
    layout: Layout,
    log2: u8,
    base: &[u8],
    plan: &[Doc<&str, &str>],
    threads: usize,
    batch: usize,
    fp: [u8; 32],
) -> anyhow::Result<Vec<u8>> {
    let base = Index::from_bytes(base.to_vec())?;
    let mut builder = Builder::new(analyzer(arm), threads)?
        .with_batch_bytes(batch)
        .with_layout(layout)?
        .with_block_log2(log2)?
        .with_base(&base, fp)?;
    builder.add_docs(plan)?;
    Ok(builder.to_bytes()?.0)
}

/// 문서 열과 각 문서의 이전 docid(바뀌지 않았으면).
struct State {
    docs: Vec<(String, String)>,
    origin: Vec<Option<u32>>,
    next_id: usize,
}

impl State {
    fn new(texts: Vec<String>) -> Self {
        let n = texts.len();
        Self {
            docs: texts
                .into_iter()
                .enumerate()
                .map(|(i, t)| (format!("d{i}"), t))
                .collect(),
            origin: vec![None; n],
            next_id: n,
        }
    }

    /// 지금 열을 색인했다고 보고, 모든 문서의 이전 docid 를 지금 자리로 둔다.
    fn commit(&mut self) {
        self.origin = (0..self.docs.len() as u32).map(Some).collect();
    }

    fn apply(&mut self, op: &Op) {
        let n = self.docs.len();
        match op {
            Op::Add(at, text) => {
                let at = at % (n + 1);
                self.docs
                    .insert(at, (format!("d{}", self.next_id), text.clone()));
                self.origin.insert(at, None);
                self.next_id += 1;
            }
            Op::Modify(at, text) if n > 0 => {
                let at = at % n;
                self.docs[at].1 = text.clone();
                self.origin[at] = None;
            }
            Op::Delete(at) if n > 0 => {
                let at = at % n;
                self.docs.remove(at);
                self.origin.remove(at);
            }
            Op::Modify(..) | Op::Delete(_) => {}
        }
    }

    fn plan(&self) -> Vec<Doc<&str, &str>> {
        self.docs
            .iter()
            .zip(&self.origin)
            .map(|((id, text), origin)| match origin {
                Some(old) => Doc::Base(*old),
                None => Doc::New(id.as_str(), text.as_str()),
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
enum Op {
    Add(usize, String),
    Modify(usize, String),
    Delete(usize),
}

/// 작은 낱말 집합 + 드문 낱말. 드문 낱말(`u0`–`u29`)은 수정·추가로 새로 생기고 삭제·수정으로 사라진다. 줄바꿈과
/// `#`(ATX 헤딩 표지)이 섞여 layout `first-line`·`note` 의 필드가 갈린다.
fn text_strategy() -> impl Strategy<Value = String> {
    let common = prop::sample::select(vec![
        "가",
        "나",
        "검색",
        "엔진",
        "a",
        "B",
        "c1",
        "Rust",
        "rust",
        "😀",
        "x_y",
        "...",
        "형태소",
        "\n",
        "\n#",
    ])
    .prop_map(str::to_owned);
    let rare = (0..30u32).prop_map(|n| format!("u{n}"));
    let word = prop_oneof![4 => common, 1 => rare];
    prop::collection::vec(word, 0..25).prop_map(|w| w.join(" "))
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        (any::<usize>(), text_strategy()).prop_map(|(at, t)| Op::Add(at, t)),
        (any::<usize>(), text_strategy()).prop_map(|(at, t)| Op::Modify(at, t)),
        any::<usize>().prop_map(Op::Delete),
    ]
}

/// 편집 열을 단계마다 적용하고, 단계마다 병합 바이트 == 전체 빌드 바이트를 본다(B = 2^`log2`). 다음 단계는 병합 결과
/// 위에 쌓는다. 단계마다 바탕을 옛 판(판 1·2)으로 내려 병합한 것도 같은 바이트인지 본다. 바탕의 B 는 첫 단계만
/// 기본값이라(그 뒤는 병합 결과) 바탕과 빌더의 B 가 다른 병합도 덮는다.
fn check_steps(
    arm: Arm,
    layout: Layout,
    log2: u8,
    texts: Vec<String>,
    steps: &[Vec<Op>],
    threads: usize,
    batch: usize,
) -> Result<(), TestCaseError> {
    let mut state = State::new(texts);
    let mut base = full_with(arm, layout, &state.docs, threads, fingerprint(0));
    state.commit();
    for (step, ops) in steps.iter().enumerate() {
        for op in ops {
            state.apply(op);
        }
        let fp = fingerprint(step + 1);
        let expected = full_blocks(arm, layout, log2, &state.docs, threads, fp);
        let plan = state.plan();
        let got = merged_blocks(arm, layout, log2, &base, &plan, threads, batch, fp).unwrap();
        prop_assert!(
            got == expected,
            "{arm:?} {layout:?} log2 B {log2} 스레드 {threads} 배치 {batch} 단계 {step}: 병합 {} B ≠ 전체 {} B",
            got.len(),
            expected.len()
        );
        let legacy = Index::from_bytes(base.clone())
            .unwrap()
            .to_legacy_bytes()
            .unwrap();
        let from_legacy =
            merged_blocks(arm, layout, log2, &legacy, &plan, threads, batch, fp).unwrap();
        prop_assert!(
            from_legacy == expected,
            "{arm:?} {layout:?} log2 B {log2} 단계 {step}: 옛 판 바탕의 병합 ≠ 전체"
        );
        Index::from_bytes(got.clone())
            .unwrap()
            .check_invariants()
            .unwrap();
        base = got;
        state.commit();
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn merge_equals_full_rebuild(
        texts in prop::collection::vec(text_strategy(), 0..14),
        steps in prop::collection::vec(prop::collection::vec(op_strategy(), 1..6), 1..5),
        batch in prop::sample::select(vec![1usize, 24, BATCH_BYTES]),
        log2 in prop::sample::select(vec![0u8, 1, 2, DEFAULT_BLOCK_LOG2]),
    ) {
        for arm in Arm::ALL {
            for layout in Layout::ALL {
                for threads in [1, 3] {
                    check_steps(arm, layout, log2, texts.clone(), &steps, threads, batch)?;
                }
            }
        }
    }
}

fn docs(texts: &[&str]) -> Vec<(String, String)> {
    texts
        .iter()
        .enumerate()
        .map(|(i, t)| (format!("d{i}"), (*t).to_owned()))
        .collect()
}

const TEXTS: [&str; 6] = [
    "형태소 분석기는 검색을 돕는다. 검색 검색 검색!",
    "BM25 는 단어 빈도와\n# 문서 길이로 점수를 낸다",
    "",
    "Rust 로 만든 검색\n엔진 hapax, rust RUST",
    "긴 문서: 검색 엔진\n# 색인 사전\n## 포스팅 위치 간격 VByte 체크섬 원자 교체 검색",
    "!!! ... ???",
];

/// 정해진 최종 열(`plan` 의 New 는 `docs` 에서 글을 가져온다)로 병합과 전체 빌드를 모든 arm·스레드 1·3 으로 견준다.
fn assert_merge(base_docs: &[(String, String)], docs: &[(String, String)], origin: &[Option<u32>]) {
    for (arm, layout) in Arm::ALL
        .into_iter()
        .flat_map(|arm| Layout::ALL.map(|layout| (arm, layout)))
    {
        for threads in [1, 3] {
            let base = full_with(arm, layout, base_docs, threads, fingerprint(0));
            let plan: Vec<Doc<&str, &str>> = docs
                .iter()
                .zip(origin)
                .map(|((id, text), o)| match o {
                    Some(old) => Doc::Base(*old),
                    None => Doc::New(id.as_str(), text.as_str()),
                })
                .collect();
            let fp = fingerprint(1);
            let got = merged_with(arm, layout, &base, &plan, threads, BATCH_BYTES, fp).unwrap();
            assert!(
                got == full_with(arm, layout, docs, threads, fp),
                "{arm:?} {layout:?} 스레드 {threads}"
            );
            Index::from_bytes(got).unwrap().check_invariants().unwrap();
        }
    }
}

#[test]
fn all_documents_deleted() {
    assert_merge(&docs(&TEXTS), &[], &[]);
}

#[test]
fn empty_base() {
    assert_merge(&[], &docs(&TEXTS), &[None; 6]);
}

#[test]
fn every_document_modified() {
    let after: Vec<(String, String)> = docs(&TEXTS)
        .into_iter()
        .map(|(id, text)| (id, format!("{text} 바뀜 new{}", text.len())))
        .collect();
    assert_merge(&docs(&TEXTS), &after, &[None; 6]);
}

#[test]
fn nothing_changed() {
    let all: Vec<Option<u32>> = (0..6).map(Some).collect();
    assert_merge(&docs(&TEXTS), &docs(&TEXTS), &all);
}

#[test]
fn first_and_last_documents_modified() {
    let mut after = docs(&TEXTS);
    after[0].1 = "첫 문서를 고쳤다 검색 first".to_owned();
    after[5].1 = "마지막 문서를 고쳤다 rust last".to_owned();
    let origin = [None, Some(1), Some(2), Some(3), Some(4), None];
    assert_merge(&docs(&TEXTS), &after, &origin);
    // 첫·마지막을 지우고 앞뒤에 새 문서를 넣는다.
    let mut after = docs(&TEXTS)[1..5].to_vec();
    after.insert(0, ("new-first".into(), "앞에 넣은 검색 문서".into()));
    after.push(("new-last".into(), "뒤에 넣은 엔진 문서".into()));
    let origin = [None, Some(1), Some(2), Some(3), Some(4), None];
    assert_merge(&docs(&TEXTS), &after, &origin);
}

/// 위치가 많은 긴 문서(위치·tf 가 여러 바이트 VByte). 긴 문서를 그대로 두고 옆 문서를 고치는 경우와 긴 문서를 고치는
/// 경우.
#[test]
fn long_document_with_many_positions() {
    let long: String = (0..40_000)
        .map(|i| match i % 7 {
            0 => "검색".to_owned(),
            3 => format!("w{}", i % 500),
            _ => "엔진".to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    let before = vec![
        ("a".to_owned(), "짧은 검색 문서".to_owned()),
        ("long".to_owned(), long.clone()),
        ("z".to_owned(), "끝 문서 엔진".to_owned()),
    ];
    let mut after = before.clone();
    after[0].1 = "짧은 문서를 고쳤다 w7 검색".to_owned();
    assert_merge(&before, &after, &[None, Some(1), Some(2)]);
    let mut after = before.clone();
    after[1].1 = format!("{long} 덧붙인 낱말 w999");
    assert_merge(&before, &after, &[Some(0), None, Some(2)]);
}

/// 기본 fingerprint(입력 열의 sha256)를 바깥 값으로 넘기면 병합 결과가 기본 전체 빌드와 같다.
#[test]
fn merge_can_reproduce_the_default_header() {
    let before = docs(&TEXTS);
    let mut after = before.clone();
    after[2].1 = "빈 문서에 글을 넣었다".to_owned();
    let expected = index::build_bytes(analyzer(Arm::Ws), &after, 2).unwrap();
    let fp = Index::from_bytes(expected.clone()).unwrap().header().corpus;
    let base = index::build_bytes(analyzer(Arm::Ws), &before, 2).unwrap();
    let plan = [
        Doc::Base(0),
        Doc::Base(1),
        Doc::New(after[2].0.as_str(), after[2].1.as_str()),
        Doc::Base(3),
        Doc::Base(4),
        Doc::Base(5),
    ];
    assert_eq!(
        merged(Arm::Ws, &base, &plan, 2, BATCH_BYTES, fp).unwrap(),
        expected
    );
}

/// 바깥 fingerprint 를 주면 헤더에 그 값이 들어가고, 나머지 바이트는 기본 빌드와 같다.
#[test]
fn given_fingerprint_only_changes_the_header_field() {
    let docs = docs(&TEXTS);
    let default = index::build_bytes(analyzer(Arm::Ws), &docs, 1).unwrap();
    let given = full(Arm::Ws, &docs, 1, [7; 32]);
    let index = Index::from_bytes(given.clone()).unwrap();
    assert_eq!(index.header().corpus, [7; 32]);
    assert_eq!(default.len(), given.len());
    // checksum(8..40)과 말뭉치 fingerprint(80..112)만 다르다.
    assert_eq!(default[..8], given[..8]);
    assert_eq!(default[40..80], given[40..80]);
    assert_eq!(default[112..], given[112..]);
}

#[test]
fn misuse_is_an_error() {
    let ws = analyzer(Arm::Ws);
    let base_bytes = full(Arm::Ws, &docs(&TEXTS), 1, fingerprint(0));
    let base = Index::from_bytes(base_bytes).unwrap();

    // 이전 색인 없이 Base.
    let mut builder = Builder::new(ws, 1).unwrap();
    let error = builder.add_docs(&[Doc::<&str, &str>::Base(0)]).unwrap_err();
    assert!(format!("{error:#}").contains("with_base"), "{error:#}");
    assert!(builder.to_bytes().is_err(), "실패한 빌더는 쓰지 않는다");

    let fresh = || {
        Builder::new(ws, 1)
            .unwrap()
            .with_base(&base, [0; 32])
            .unwrap()
    };
    // 순서가 거꾸로다.
    let mut builder = fresh();
    let error = builder
        .add_docs(&[Doc::<&str, &str>::Base(2), Doc::Base(1)])
        .unwrap_err();
    assert!(format!("{error:#}").contains("엄격히"), "{error:#}");
    // 여러 번 불러도 순서를 이어서 본다.
    let mut builder = fresh();
    builder.add_docs(&[Doc::<&str, &str>::Base(3)]).unwrap();
    assert!(builder.add_docs(&[Doc::<&str, &str>::Base(3)]).is_err());
    // 범위 밖.
    let mut builder = fresh();
    assert!(builder.add_docs(&[Doc::<&str, &str>::Base(6)]).is_err());
    // 다른 arm 의 색인.
    let error = Builder::new(analyzer(Arm::M), 1)
        .unwrap()
        .with_base(&base, [0; 32])
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("arm"), "{error:#}");
}

/// 체크섬을 다시 맞춘 조작 파일: 두 문서의 길이를 맞바꾸면(Σ dl 은 그대로라 열린다) 병합이 Σ tf ≠ dl 로 거부한다.
#[test]
fn inconsistent_base_is_rejected() {
    let mut raw = full(Arm::Ws, &docs(&TEXTS), 1, fingerprint(0));
    let header = Index::from_bytes(raw.clone()).unwrap().header().clone();
    let (start, _) = header.sections[2];
    let at = |doc: usize| start as usize + 4 * doc;
    let (a, b) = (at(0), at(1));
    let (x, y) = (raw[a..a + 4].to_vec(), raw[b..b + 4].to_vec());
    assert_ne!(x, y);
    raw[a..a + 4].copy_from_slice(&y);
    raw[b..b + 4].copy_from_slice(&x);
    let mut hasher = Sha256::new();
    hasher.update(&raw[..8]);
    hasher.update(&raw[40..]);
    let checksum: [u8; 32] = hasher.finalize().into();
    raw[8..40].copy_from_slice(&checksum);
    let plan: Vec<Doc<&str, &str>> = (0..6).map(Doc::Base).collect();
    let error = merged(Arm::Ws, &raw, &plan, 1, BATCH_BYTES, [0; 32]).unwrap_err();
    assert!(format!("{error:#}").contains("Σ tf"), "{error:#}");
}

/// 작은 LCG(시험 입력을 정한다).
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % n
    }
}

/// 띄엄띄엄 나오는 낱말: 문서 `i` 에 `p{P}` 가 `i % P == 0` 일 때 든다. 간격 63·64·65 는 문서 블록 값 `간격 << 1`
/// (126·128·130)이 1·2바이트 경계에 걸리고, 97·300 은 2바이트다.
const PERIODS: [usize; 5] = [63, 64, 65, 97, 300];

fn sparse_text(i: usize, r: &mut Lcg) -> String {
    // 첫 줄(layout `first-line`·`note` 의 title)에 띄엄띄엄 나오는 낱말이 들어 필드 블록 간격도 넓어진다.
    let mut words = Vec::new();
    for p in PERIODS {
        if i.is_multiple_of(p) {
            words.push(format!("p{p}"));
        }
    }
    words.push(format!("w{}\n공통", r.below(5)));
    words.join(" ")
}

/// 긴 문서: `멀리` 가 위치 0 과 `far` 에 있고(위치 간격이 3바이트), `마디` 가 150 마다 있다(2바이트).
fn long_text(far: usize, extra: &str) -> String {
    let mut words: Vec<String> = (0..=far)
        .map(|p| match p {
            p if p == 0 || p == far => "멀리".to_owned(),
            p if p.is_multiple_of(150) => "마디".to_owned(),
            p => format!("t{}", p % 40),
        })
        .collect();
    words.push(extra.to_owned());
    words.join(" ")
}

/// 여러 바이트 VByte 회귀(리뷰 r1 의 큰 입력 시험을 줄인 것). 문서 수백 개에 띄엄띄엄 나오는 낱말([`PERIODS`])과
/// 위치가 큰 긴 문서 하나를 두고, 라운드마다 무작위로 고치고·지우고·넣는다. 지우기는 간격을 줄여 2바이트 블록 값을
/// 1바이트로, 넣기는 늘려 1바이트를 2바이트로 만든다. 긴 문서는 앞 두 라운드는 옮기고(Base) 마지막 라운드에 고친다. 병합
/// 결과 위에 쌓고, 라운드마다 병합 바이트 == 전체 빌드 바이트를 본다(ws 스레드 1·3, M 스레드 3 — 부호화는 arm 과
/// 무관하고 M 은 분석이 느려서다).
#[test]
fn wide_gaps_and_large_positions() {
    for (arm, threads, layout, log2) in [
        (Arm::Ws, 1, Layout::Single, DEFAULT_BLOCK_LOG2),
        (Arm::Ws, 3, Layout::Single, 1),
        (Arm::M, 3, Layout::Single, DEFAULT_BLOCK_LOG2),
        (Arm::Ws, 1, Layout::FirstLine, 2),
        (Arm::Ws, 3, Layout::Note, DEFAULT_BLOCK_LOG2),
    ] {
        let mut r = Lcg(0x5EED ^ threads as u64);
        let mut texts: Vec<String> = (0..330).map(|i| sparse_text(i, &mut r)).collect();
        texts[7] = long_text(16_500, "긴글");
        let mut state = State::new(texts);
        let mut base = full_with(arm, layout, &state.docs, threads, fingerprint(0));
        state.commit();
        for round in 0..3 {
            for _ in 0..1 + r.below(12) {
                let at = r.below(state.docs.len() + 1);
                let op = match r.below(3) {
                    0 => Op::Add(at, sparse_text(at, &mut r)),
                    1 => Op::Modify(at, sparse_text(at, &mut r)),
                    _ => Op::Delete(at),
                };
                // 긴 문서는 정해 둔 라운드에만 고친다(그 밖에는 옮기는 길을 탄다).
                let n = state.docs.len();
                let target = match &op {
                    Op::Add(..) => None,
                    Op::Modify(at, _) | Op::Delete(at) => Some(at % n),
                };
                if target.is_some_and(|t| state.docs[t].1.len() > 10_000) {
                    continue;
                }
                state.apply(&op);
            }
            if round == 2 {
                let at = state
                    .docs
                    .iter()
                    .position(|(_, t)| t.ends_with("긴글"))
                    .unwrap();
                state.apply(&Op::Modify(at, long_text(17_000, "고친 긴글")));
            }
            let fp = fingerprint(round + 1);
            let expected = full_blocks(arm, layout, log2, &state.docs, threads, fp);
            let got = merged_blocks(
                arm,
                layout,
                log2,
                &base,
                &state.plan(),
                threads,
                BATCH_BYTES,
                fp,
            )
            .unwrap();
            assert!(
                got == expected,
                "{arm:?} {layout:?} log2 B {log2} 스레드 {threads} 라운드 {round}: 병합 {} B ≠ 전체 {} B",
                got.len(),
                expected.len()
            );
            Index::from_bytes(got.clone())
                .unwrap()
                .check_invariants()
                .unwrap();
            base = got;
            state.commit();
        }
    }
}
