//! 단일 파일 역색인: 빌드와 읽기.
//!
//! 빌드는 분석 → 단어별 `HashMap` 누적(docid 간격·tf·위치 간격을 곧바로 VByte 로) → 단어 정렬 →
//! `fst::Map`(단어 → 포스팅 항목 오프셋) → 불변 파일 하나다. 입력은 순서가 정해진 `(외부 id, 글)` 열이고
//! docid 는 그 순번(0부터)이다. 파일은 임시 이름으로 쓰고 fsync 한 뒤 rename 한다(재색인 후 원자 교체).
//! 같은 입력이면 같은 바이트가 나온다(단어 순서는 바이트 사전순, 해시 순서는 출력에 새지 않는다).
//!
//! **병합 빌드**([`Builder::with_base`]): 이전 색인을 바탕으로 최종 문서 열에서 바뀌지 않은 문서는 이전 포스팅을
//! 옮기고([`Doc::Base`]) 바뀐 문서만 분석한다([`Doc::New`]). 결과 바이트는 같은 최종 열을 전체 빌드한 바이트와
//! 같다(말뭉치 fingerprint 를 같게 주면). 방법은 `merge` 모듈 문서에 있다.
//!
//! # 파일 배치 (판 1, 정수는 모두 little-endian)
//!
//! ```text
//! 헤더 208 바이트
//!   0   [8]  magic "HAPAXIDX"
//!   8   [32] checksum = sha256(파일[0..8] ‖ 파일[40..]) — 이 칸만 빼고 파일 전체를 덮는다
//!   40  u32  형식 판(1)
//!   44  u8   arm(0 ws, 1 m, 2 g, 3 m-mixed — 새 arm 은 번호만 더한다. 모르는 번호는 열지 않는다) · [3] 0
//!   48  [32] 분석 fingerprint(분석기 규칙·의존성 판·탐침 출력의 sha256)
//!   80  [32] 말뭉치 fingerprint. 기본은 입력 열의 sha256(문서마다 u64 id 길이 ‖ id ‖ u64 글 길이 ‖ 글)이고,
//!            [`Builder::with_corpus_fingerprint`] 로 바깥 값을 줄 수 있다(정의는 준 쪽이 진다)
//!   112 u32  N(문서 수) · u32 단어 수 · u64 총 토큰 수(Σ dl)
//!   128 구역 5개의 (u64 오프셋, u64 길이): 사전, 포스팅, 문서 길이, id 오프셋, id
//! 사전       fst::Map — 단어(UTF-8 바이트) → 포스팅 구역 안 항목 오프셋
//! 포스팅     단어마다 항목 하나(사전 순서):
//!              VByte df · VByte 문서 블록 바이트 수
//!              문서 블록: 문서마다 VByte(간격 << 1 | tf==1), tf ≠ 1 이면 VByte tf 를 잇는다
//!                         (간격은 첫 문서면 docid, 그 뒤로는 앞 docid 와의 차)
//!              위치 블록: 문서 블록과 같은 순서로 문서마다 tf 개 — 첫 위치는 그대로, 그 뒤는 앞 위치와의 차
//! 문서 길이  N × u32 — 정확한 dl(토큰 수, 양자화하지 않는다)
//! id 오프셋  (N + 1) × u32 — id 구역 안 바이트 오프셋
//! id         외부 id(UTF-8)를 이어 붙인 것
//! ```
//!
//! - BM25·BM25+ 는 문서 블록만 읽고, BM25F 는 문서 블록과 필드 블록(판 2)을 읽는다. 위치는 채점에 쓰지 않는다. 블록
//!   길이가 항목 머리에 있어서, 위치를 읽는 쪽은 문서 블록을 디코딩하지 않고도
//!   위치 블록의 시작을 안다. 위치 블록은 다음 항목 바로 앞에서 끝난다.
//!
//! # 판 2 — 필드 색인
//!
//! 필드가 둘 이상인 layout([`crate::fields::Layout`] 의 `first-line`·`note`)으로 만든 색인([`Builder::with_layout`])만
//! 판 2 로 쓴다. 필드가 하나(`single`)면 판 1 그대로다. 이 코드는 두 판을 모두 읽는다.
//!
//! ```text
//! 헤더 256 바이트
//!   0   [8]  magic · 8 [32] checksum(판 1 과 같다) · 40 u32 형식 판(2)
//!   44  u8   arm · 45 u8 필드 수 F(2..=4) · 46 u8 layout 코드(1 first-line, 2 note) · 47 u8 0
//!   48  [32] 분석 fingerprint · 80 [32] 말뭉치 fingerprint
//!   112 u32  N · u32 단어 수 · u64 총 토큰 수
//!   128 [32] layout fingerprint(`Layout::fingerprint`)
//!   160 구역 6개의 (u64 오프셋, u64 길이): 사전, 포스팅, 문서 길이, 필드 길이, id 오프셋, id
//! 포스팅     단어마다 항목 하나(사전 순서):
//!              VByte df · VByte 문서 블록 바이트 수 · VByte 필드 블록 바이트 수
//!              문서 블록(판 1 과 같은 바이트) · 필드 블록 · 위치 블록(판 1 과 같은 바이트)
//!            필드 블록: 본문 밖 필드(번호 0..F−1)에 이 단어가 있는 문서만, docid 오름차순.
//!              F = 2: 문서마다 VByte(간격 << 1 | tf_0==1), tf_0 ≠ 1 이면 VByte tf_0 을 잇는다
//!                     (본문 밖 필드가 하나라 있음 표지가 늘 1 이다. 그 비트를 문서 블록처럼 tf 1 표지로 쓴다)
//!              F ≥ 3: 문서마다 VByte(간격 << (F−1) | mask), mask 는 본문 밖 필드의 있음 비트(필드 f 가 비트 f,
//!                     0 이 아니다). 이어서 있는 필드마다(번호 오름차순) VByte tf_f(≥ 1)
//!              간격은 필드 블록 안 앞 문서와의 차(첫 문서는 docid)
//!            본문 tf = 문서 블록의 tf − Σ 본문 밖 tf_f
//! 필드 길이  (F−1) × N × u32 — 필드 번호 순(필드 0 의 N 개, 필드 1 의 N 개, …). 본문 길이 = dl − Σ
//! ```
//!
//! - 문서 블록·위치 블록은 필드 열을 위치로 합친 전체 토큰 열([`crate::fields::FieldTokens::merged`])로 만든다.
//!   I-9(줄마다 분석해 이은 열 = 글 전체 분석 열)가 성립하면 같은 입력의 판 1 색인과 바이트가 같다(I-3). 그래서
//!   BM25·BM25+ 는 필드 블록을 건너뛰고 판 1 과 같은 점수를 낸다(I-4).
//! - 한계: N < 2^(33−F)(F = 2 면 판 1 과 같은 2^31, F = 3 이면 2^30). 간격을 F−1 비트 밀어 넣기 때문이다.
//! - `간격 << 1 | tf==1` 은 Lucene 3 `.frq` 의 방식이다. 대부분의 포스팅이 tf 1 이라 tf 바이트를 아낀다.
//! - 체크섬은 열 때 확인한다. 한 바이트라도 바뀌면 열지 않는다.
//! - 한계: N < 2^31(간격을 한 비트 밀어 넣으므로), 문서 블록·id 구역 < 4 GiB, 문서 하나의 토큰 < 2^32.
//!
//! # 신뢰 범위
//!
//! 체크섬(sha256)은 **우발 손상**(잘린 쓰기, 디스크·전송 오류)을 잡는 용도다. 인증이 아니다. 누구나 바이트를 바꾸고
//! 체크섬을 다시 계산할 수 있으므로, 체크섬이 맞는다고 이 엔진이 쓴 파일이라는 뜻은 아니다. **남이 준 색인 파일은
//! 신뢰하지 않는다.** 그런 파일은 열리더라도 검색 중에 fst 안에서 panic 할 수 있다(fst 0.4 `Fst::new` 는 구조를
//! 다 검증하지 않고, 그 주석이 "the program will probably panic" 이라고 적는다). 포스팅이 깨졌으면 검색이 오류를
//! 내거나 틀린 결과를 낸다. 판 2 의 필드 길이를 바꾼 파일은 BM25F 몫이 유한하지 않을 수 있다(필드 길이 0 인데 그
//! 필드에 단어가 있고 b_f = 1 이면 NaN) — BM25F 검색은 그런 몫을 오류로 바꾼다(NaN 을 1위로 내지 않는다).
//!
//! 열 때([`Index::from_bytes`]) 확인하는 것은 magic·체크섬·헤더, 구역 경계(이어짐·파일 끝 일치), 문서 길이·id
//! 오프셋 구역의 크기, id 오프셋(단조·범위·UTF-8 경계), Σ dl = 헤더의 총 토큰 수다. **사전(fst)과 포스팅은 열 때 보지
//! 않는다.** 그것은 전체를 디코딩하는 [`Index::check_invariants`] 가 본다(MIRACL 에서 M 1.5 s, ws 2.7 s).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::analysis::{Analyzer, Arm, Token, hex};
use crate::fields::{Layout, MAX_FIELDS};
use crate::vbyte;

mod merge;

pub const MAGIC: [u8; 8] = *b"HAPAXIDX";
/// 판 1: 필드가 하나인 색인.
pub const FORMAT_VERSION: u32 = 1;
/// 판 2: 필드가 둘 이상인 색인(모듈 문서 "판 2").
pub const FORMAT_VERSION_FIELDS: u32 = 2;
/// 판 1 헤더 길이.
pub const HEADER_LEN: usize = 208;
/// 판 2 헤더 길이.
pub const HEADER_LEN_FIELDS: usize = 256;
const CHECKSUM: std::ops::Range<usize> = 8..40;
/// 간격을 한 비트 밀어 넣으므로 docid 는 2^31 미만이어야 한다.
pub const MAX_DOCS: u32 = 1 << 31;
const SECTIONS: usize = 5;

/// 판 2 헤더의 layout 코드. 필드가 하나인 `single` 은 판 1 이라 코드가 없다.
pub fn layout_code(layout: Layout) -> Option<u8> {
    match layout {
        Layout::Single => None,
        Layout::FirstLine => Some(1),
        Layout::Note => Some(2),
    }
}

/// [`layout_code`] 의 역. 0 과 모르는 값은 `None`.
pub fn layout_from_code(code: u8) -> Option<Layout> {
    Layout::ALL
        .into_iter()
        .find(|&layout| layout_code(layout) == Some(code))
}

/// 필드가 `fields` 개인 색인의 docid 상한(제외). 필드 블록이 간격을 F−1 비트 밀어 넣는다.
pub fn max_docs(fields: usize) -> u32 {
    if fields <= 2 {
        MAX_DOCS
    } else {
        1 << (33 - fields.min(MAX_FIELDS))
    }
}
/// 한 번에 분석하는 글 바이트 예산(분석과 누적이 이 단위로 겹친다). 배치는 문서를 이 예산이 찰 때까지 모으고
/// 적어도 한 문서를 담는다. 토큰 열은 배치마다 만들고 버리므로, 살아 있는 토큰은 배치 셋(분석 중·채널 한 칸·누적 중)
/// 몫으로 묶인다. 배치 경계는 문서 순서를 바꾸지 않으므로 색인 바이트와 무관하다.
pub const BATCH_BYTES: usize = 4 << 20;

/// 파일 구역.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Terms = 0,
    Postings = 1,
    DocLens = 2,
    IdOffsets = 3,
    Ids = 4,
}

/// 헤더.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub version: u32,
    pub arm: Arm,
    pub analysis: [u8; 32],
    pub corpus: [u8; 32],
    pub docs: u32,
    pub terms: u32,
    pub total_tokens: u64,
    /// 구역마다 (파일 안 오프셋, 길이). 순서는 [`Section`] 이다(판 2 의 필드 길이 구역은 [`FieldsHeader::lens`]).
    pub sections: [(u64, u64); SECTIONS],
    /// 판 2 의 필드 칸. 판 1 이면 `None`.
    pub fields: Option<FieldsHeader>,
    pub checksum: [u8; 32],
}

/// 판 2 헤더의 필드 칸.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldsHeader {
    pub layout: Layout,
    /// layout fingerprint([`Layout::fingerprint`])
    pub fingerprint: [u8; 32],
    /// 필드 길이 구역의 (파일 안 오프셋, 길이)
    pub lens: (u64, u64),
}

impl Header {
    /// 헤더 바이트 수(판마다 다르다).
    pub fn byte_len(&self) -> usize {
        if self.fields.is_some() {
            HEADER_LEN_FIELDS
        } else {
            HEADER_LEN
        }
    }

    /// 필드 수(판 1 은 1).
    pub fn num_fields(&self) -> usize {
        self.fields
            .as_ref()
            .map_or(1, |fields| fields.layout.fields().len())
    }

    /// 구역의 파일 순서: 판 1 은 [`Section`] 순서, 판 2 는 문서 길이 뒤에 필드 길이가 든다.
    fn file_order(&self) -> Vec<(u64, u64)> {
        let mut order = self.sections.to_vec();
        if let Some(fields) = &self.fields {
            order.insert(3, fields.lens);
        }
        order
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.byte_len()];
        out[0..8].copy_from_slice(&MAGIC);
        out[CHECKSUM].copy_from_slice(&self.checksum);
        out[40..44].copy_from_slice(&self.version.to_le_bytes());
        out[44] = self.arm.code();
        out[48..80].copy_from_slice(&self.analysis);
        out[80..112].copy_from_slice(&self.corpus);
        out[112..116].copy_from_slice(&self.docs.to_le_bytes());
        out[116..120].copy_from_slice(&self.terms.to_le_bytes());
        out[120..128].copy_from_slice(&self.total_tokens.to_le_bytes());
        let table = match &self.fields {
            None => 128,
            Some(fields) => {
                out[45] = fields.layout.fields().len() as u8;
                out[46] = layout_code(fields.layout).expect("판 2 는 필드가 둘 이상인 layout");
                out[128..160].copy_from_slice(&fields.fingerprint);
                160
            }
        };
        for (i, (offset, len)) in self.file_order().iter().enumerate() {
            let at = table + i * 16;
            out[at..at + 8].copy_from_slice(&offset.to_le_bytes());
            out[at + 8..at + 16].copy_from_slice(&len.to_le_bytes());
        }
        out
    }

    fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() >= HEADER_LEN && bytes[0..8] == MAGIC,
            "hapax 색인 파일이 아니다(magic 이 없다)"
        );
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let version = u32_at(40);
        ensure!(
            version == FORMAT_VERSION || version == FORMAT_VERSION_FIELDS,
            "색인 형식 판 {version} 은 읽을 수 없다(이 코드는 {FORMAT_VERSION}·{FORMAT_VERSION_FIELDS})"
        );
        let arm = Arm::from_code(bytes[44]).context("헤더의 arm 번호를 모른다")?;
        let (fields, table, count) = if version == FORMAT_VERSION {
            ensure!(
                bytes[45..48] == [0, 0, 0],
                "헤더의 예약 바이트가 0 이 아니다"
            );
            (None, 128, SECTIONS)
        } else {
            ensure!(
                bytes.len() >= HEADER_LEN_FIELDS,
                "판 2 헤더가 {HEADER_LEN_FIELDS} 바이트보다 짧다"
            );
            let count = bytes[45] as usize;
            ensure!(
                (2..=MAX_FIELDS).contains(&count),
                "헤더의 필드 수 {count} 가 2..={MAX_FIELDS} 밖이다"
            );
            let code = bytes[46];
            let layout = layout_from_code(code)
                .with_context(|| format!("헤더의 layout 코드 {code} 를 모른다"))?;
            ensure!(
                layout.fields().len() == count,
                "헤더의 필드 수 {count} 가 layout {} 의 필드 수 {} 와 다르다",
                layout.name(),
                layout.fields().len()
            );
            ensure!(bytes[47] == 0, "헤더의 예약 바이트가 0 이 아니다");
            let fields = FieldsHeader {
                layout,
                fingerprint: bytes[128..160].try_into().unwrap(),
                lens: (0, 0),
            };
            (Some(fields), 160, SECTIONS + 1)
        };
        let mut order = Vec::with_capacity(count);
        for i in 0..count {
            let at = table + i * 16;
            order.push((u64_at(at), u64_at(at + 8)));
        }
        let mut fields = fields;
        if let Some(fields) = &mut fields {
            fields.lens = order.remove(3);
        }
        let mut sections = [(0u64, 0u64); SECTIONS];
        sections.copy_from_slice(&order);
        Ok(Self {
            version,
            arm,
            analysis: bytes[48..80].try_into().unwrap(),
            corpus: bytes[80..112].try_into().unwrap(),
            docs: u32_at(112),
            terms: u32_at(116),
            total_tokens: u64_at(120),
            sections,
            fields,
            checksum: bytes[CHECKSUM].try_into().unwrap(),
        })
    }
}

/// 단어 하나의 누적 상태. 문서 블록·필드 블록·위치 블록을 곧바로 VByte 로 쌓는다.
#[derive(Default)]
struct TermAcc {
    df: u32,
    last_doc: u32,
    docs: Vec<u8>,
    /// 필드 블록(판 2). 판 1 이면 늘 비었다.
    fields: Vec<u8>,
    /// 필드 블록의 마지막 docid
    field_last: Option<u32>,
    positions: Vec<u8>,
}

/// 필드 블록 항목 하나를 쓴다. `outside` 는 본문 밖 필드(번호 0..F−1)의 tf 이고 하나 이상이 0 보다 크다.
/// 부호화는 모듈 문서 "판 2" 에 있다.
pub(crate) fn encode_field_entry(gap: u32, outside: &[u32], out: &mut Vec<u8>) {
    debug_assert!(outside.iter().any(|&tf| tf > 0));
    if let [tf] = outside {
        vbyte::encode((gap << 1) | u32::from(*tf == 1), out);
        if *tf != 1 {
            vbyte::encode(*tf, out);
        }
    } else {
        let shift = outside.len() as u32;
        let mask = outside
            .iter()
            .enumerate()
            .fold(0u32, |mask, (f, &tf)| mask | (u32::from(tf > 0) << f));
        vbyte::encode((gap << shift) | mask, out);
        for &tf in outside {
            if tf > 0 {
                vbyte::encode(tf, out);
            }
        }
    }
}

/// 빌드 시간.
#[derive(Debug, Clone, Default, Serialize)]
pub struct BuildTimes {
    /// 분석 벽시계 시간(`threads` 스레드, 누적과 겹친다. 누적을 기다린 시간은 뺀다)
    pub analyze_secs: f64,
    /// 단어별 누적(한 스레드)
    pub accumulate_secs: f64,
    /// 빌드 전체(분석·누적, 쓰기 제외)
    pub build_secs: f64,
    /// 정렬·fst·쓰기·fsync(병합이면 병합도 든다)
    pub write_secs: f64,
    /// 병합 빌더([`Builder::with_base`])에서 이전 포스팅과 새 포스팅을 단어마다 합쳐 다시 부호화하고 사전을 만든
    /// 시간. `write_secs` 의 일부다. 병합이 아니면 0.
    pub merge_secs: f64,
}

/// 구역별 바이트 수.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct SectionBytes {
    pub header: u64,
    pub terms_fst: u64,
    pub postings: u64,
    /// 포스팅 가운데 df·블록 길이 머리
    pub postings_heads: u64,
    /// 포스팅 가운데 문서 블록(docid 간격·tf)
    pub doc_blocks: u64,
    /// 포스팅 가운데 필드 블록(판 2). 판 1 이면 없다.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field_blocks: Option<u64>,
    /// 포스팅 가운데 위치 블록
    pub position_blocks: u64,
    pub doc_lens: u64,
    /// 필드 길이 구역(판 2). 판 1 이면 없다.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field_lens: Option<u64>,
    pub id_offsets: u64,
    pub ids: u64,
    pub total: u64,
}

/// 빌드 결과 요약.
#[derive(Debug, Clone, Serialize)]
pub struct BuildStats {
    pub arm: &'static str,
    /// layout(판 2). 판 1 이면 없다.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<&'static str>,
    pub docs: u32,
    pub terms: u32,
    pub postings: u64,
    pub total_tokens: u64,
    pub analysis_fingerprint: String,
    pub corpus_fingerprint: String,
    pub checksum: String,
    pub threads: usize,
    pub times: BuildTimes,
    pub bytes: SectionBytes,
}

/// 최종 문서 열의 한 칸([`Builder::add_docs`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Doc<I, T> {
    /// 이전 색인([`Builder::with_base`])의 문서를 그대로 쓴다: 그 색인 안 docid. 외부 id·길이·포스팅·위치를 이전
    /// 색인에서 가져오고 글은 다시 분석하지 않는다. 같은 글이었다고 부르는 쪽이 보증한다.
    Base(u32),
    /// 새로 분석할 문서: (외부 id, 글).
    New(I, T),
}

/// 헤더의 말뭉치 fingerprint 를 어떻게 정하나.
enum CorpusFingerprint {
    /// 기본: 더한 입력 열의 sha256(문서마다 u64 id 길이 ‖ id ‖ u64 글 길이 ‖ 글).
    Input(Sha256),
    /// 바깥에서 받은 값([`Builder::with_corpus_fingerprint`]).
    Given([u8; 32]),
}

/// 병합의 바탕이 되는 이전 색인.
struct Base<'a> {
    index: &'a Index,
    /// 이전 docid → 새 docid. 최종 열에 없는 문서는 [`DROPPED`].
    remap: Vec<u32>,
    /// 마지막으로 이은 이전 docid. 이전 문서는 docid 가 엄격히 늘어나는 순서로만 잇는다.
    last: Option<u32>,
}

/// [`Base::remap`] 에서 최종 열에 없는 이전 문서.
const DROPPED: u32 = u32::MAX;

/// 색인 빌더. 문서를 입력 순서대로 받고, 끝나면 파일 하나로 쓴다.
///
/// 이전 색인을 바탕으로 줄 수 있다([`Builder::with_base`]). 그러면 최종 문서 열에서 바뀌지 않은 문서는 이전 색인의
/// 포스팅을 그대로 옮기고([`Doc::Base`]) 바뀐 문서만 분석한다([`Doc::New`]). 쓴 바이트는 같은 최종 문서 열을 모두
/// 새로 분석해 만든 바이트와 같다(말뭉치 fingerprint 를 같게 주면).
pub struct Builder<'a> {
    analyzer: &'a Analyzer,
    analysis: [u8; 32],
    corpus: CorpusFingerprint,
    base: Option<Base<'a>>,
    /// 필드 규칙. `single` 이면 판 1, 아니면 판 2 로 쓴다([`Builder::with_layout`]).
    layout: Layout,
    /// 본문 밖 필드(번호 0..F−1)마다 문서 길이. 판 1 이면 비었다.
    field_lens: Vec<Vec<u32>>,
    /// 단어 → `accs` 번호(처음 나온 순서)
    term_ids: HashMap<String, u32>,
    accs: Vec<TermAcc>,
    postings: u64,
    doc_lens: Vec<u32>,
    id_offsets: Vec<u32>,
    ids: Vec<u8>,
    total_tokens: u64,
    times: BuildTimes,
    threads: usize,
    /// 문서 하나의 (단어, 위치) 정렬에 다시 쓰는 버퍼
    order: Vec<u32>,
    /// 더하기가 오류(또는 panic)로 끝나 상태가 반쯤 바뀌었다. 그러면 쓰지 않는다.
    poisoned: bool,
    /// 분석 배치의 글 바이트 예산([`BATCH_BYTES`]).
    batch_bytes: usize,
}

impl<'a> Builder<'a> {
    /// `threads` 는 분석 스레드 수다(누적은 한 스레드).
    pub fn new(analyzer: &'a Analyzer, threads: usize) -> Result<Self> {
        Ok(Self {
            analyzer,
            analysis: analyzer.fingerprint()?,
            corpus: CorpusFingerprint::Input(Sha256::new()),
            base: None,
            layout: Layout::Single,
            field_lens: Vec::new(),
            term_ids: HashMap::new(),
            accs: Vec::new(),
            postings: 0,
            doc_lens: Vec::new(),
            id_offsets: vec![0],
            ids: Vec::new(),
            total_tokens: 0,
            times: BuildTimes::default(),
            threads: threads.max(1),
            order: Vec::new(),
            poisoned: false,
            batch_bytes: BATCH_BYTES,
        })
    }

    /// 필드 규칙을 정한다(기본 `single`). 필드가 둘 이상인 layout 이면 판 2 로 쓴다: 문서마다 [`Layout::tokens`] 로
    /// 한 번 분석해 필드 열을 얻고, 그것을 위치로 합친 열([`crate::fields::FieldTokens::into_merged`])로 문서 블록·위치
    /// 블록을, 필드 열로 필드 블록·필드 길이를 만든다. `single` 이면 아무것도 바꾸지 않는다(판 1, 글 전체를 분석).
    ///
    /// 문서를 더하기 전, [`Builder::with_base`] 보다 먼저 불러야 한다.
    pub fn with_layout(mut self, layout: Layout) -> Result<Self> {
        ensure!(
            self.doc_lens.is_empty() && self.base.is_none(),
            "layout 은 문서를 더하기 전, with_base 보다 먼저 정한다"
        );
        ensure!(
            layout.fields().len() <= MAX_FIELDS,
            "layout {} 의 필드가 {MAX_FIELDS} 개를 넘는다",
            layout.name()
        );
        self.layout = layout;
        self.field_lens = vec![Vec::new(); layout.fields().len() - 1];
        Ok(self)
    }

    /// 분석 배치의 글 바이트 예산을 바꾼다(기본 [`BATCH_BYTES`], 0 이면 1). 색인 바이트에는 영향이 없고
    /// 최대 메모리와 겹침만 바뀐다.
    pub fn with_batch_bytes(mut self, bytes: usize) -> Self {
        self.batch_bytes = bytes.max(1);
        self
    }

    /// 헤더의 말뭉치 fingerprint 를 바깥에서 준다. 기본(주지 않으면)은 더한 입력 열 (id, 글)의 sha256 이다.
    /// 값을 주면 글을 해시하지 않는다. 무엇을 넣었는지는 부르는 쪽이 정의하고 책임진다.
    pub fn with_corpus_fingerprint(mut self, fingerprint: [u8; 32]) -> Self {
        self.corpus = CorpusFingerprint::Given(fingerprint);
        self
    }

    /// 이전 색인 `base` 를 바탕으로 쓴다. 그 뒤 [`Builder::add_docs`] 의 [`Doc::Base`] 로 이전 문서를 이을 수 있다.
    ///
    /// - `base` 는 이 분석기로 만든 색인이어야 한다(arm·분석 fingerprint 가 같다).
    /// - 이전 문서의 글은 다시 읽지 않으므로 기본 말뭉치 fingerprint 를 셀 수 없다. 그래서 `corpus_fingerprint` 를
    ///   함께 받는다([`Builder::with_corpus_fingerprint`] 와 같다).
    /// - 쓸 때 이전 사전을 단어 순서로 훑으며 단어마다 이전 포스팅(최종 열에 없는 문서를 빼고 docid 를 새 순번으로
    ///   바꾼 것)과 새 문서의 포스팅을 docid 순서로 합쳐 같은 형식으로 다시 부호화한다. 위치 바이트는 문서마다 그대로
    ///   옮긴다. 이전 색인 전체를 풀어 올리지 않는다.
    pub fn with_base(mut self, base: &'a Index, corpus_fingerprint: [u8; 32]) -> Result<Self> {
        ensure!(self.base.is_none(), "이전 색인은 하나만 줄 수 있다");
        ensure!(
            base.arm() == self.analyzer.arm(),
            "이전 색인의 arm 이 {} 다({} 를 기대했다)",
            base.arm().name(),
            self.analyzer.arm().name()
        );
        ensure!(
            base.header().analysis == self.analysis,
            "이전 색인의 분석 fingerprint {} 가 지금 분석기 {} 와 다르다 — 병합할 수 없다",
            hex(&base.header().analysis),
            hex(&self.analysis)
        );
        ensure!(
            base.layout() == self.layout,
            "이전 색인의 layout 이 {} 다(지금 빌더는 {}) — 병합할 수 없다",
            base.layout().name(),
            self.layout.name()
        );
        let expected = if self.layout == Layout::Single {
            FORMAT_VERSION
        } else {
            FORMAT_VERSION_FIELDS
        };
        ensure!(
            base.header().version == expected,
            "이전 색인의 형식 판 {} 이 layout {} 의 판 {expected} 와 다르다 — 병합할 수 없다",
            base.header().version,
            self.layout.name()
        );
        if let Some(fields) = &base.header().fields {
            let now = self.layout.fingerprint();
            ensure!(
                fields.fingerprint == now,
                "이전 색인의 layout fingerprint {} 가 지금 규칙 {} 와 다르다 — 병합할 수 없다",
                hex(&fields.fingerprint),
                hex(&now)
            );
        }
        self.base = Some(Base {
            index: base,
            remap: vec![DROPPED; base.num_docs() as usize],
            last: None,
        });
        Ok(self.with_corpus_fingerprint(corpus_fingerprint))
    }

    /// 헤더에 들어갈 말뭉치 fingerprint. 바깥에서 줬으면 그 값이고, 아니면 지금까지 더한 입력 열의 sha256 이다.
    /// 쓰기 전에 입력을 대조할 때 쓴다.
    pub fn corpus_fingerprint(&self) -> [u8; 32] {
        match &self.corpus {
            CorpusFingerprint::Input(hasher) => hasher.clone().finalize().into(),
            CorpusFingerprint::Given(fingerprint) => *fingerprint,
        }
    }

    fn ensure_clean(&self) -> Result<()> {
        ensure!(
            !self.poisoned,
            "앞선 문서 더하기가 실패해 빌더가 반쯤 바뀐 상태다 — 새 Builder 로 처음부터 다시 만들어라"
        );
        Ok(())
    }

    /// 문서를 순서대로 더한다. docid 는 지금까지 더한 문서 수부터 이어 매긴다.
    /// 분석(`threads` 스레드)과 누적(이 스레드)을 글 [`BATCH_BYTES`] 바이트 단위 배치로 겹쳐 돈다.
    ///
    /// 오류로 끝나면 일부 문서만 들어간 상태라 빌더를 오염으로 표시한다. 그 뒤 [`Builder::write`]·
    /// [`Builder::to_bytes`] 는 거부한다.
    pub fn add<I, T>(&mut self, docs: &[(I, T)]) -> Result<()>
    where
        I: AsRef<str> + Sync,
        T: AsRef<str> + Sync,
    {
        self.ensure_clean()?;
        self.guarded(|builder| {
            builder.add_items(docs.len(), |i| {
                let (id, text) = &docs[i];
                Item::New(id.as_ref(), text.as_ref())
            })
        })
    }

    /// 최종 문서 열을 순서대로 더한다. [`Doc::New`] 는 [`Builder::add`] 처럼 분석하고(배치·스레드도 같다),
    /// [`Doc::Base`] 는 이전 색인의 문서를 그대로 잇는다([`Builder::with_base`] 가 있어야 한다).
    ///
    /// 이전 문서는 이전 docid 가 엄격히 늘어나는 순서로 이어야 한다(여러 번 부르면 부른 것들을 이어서 본다).
    /// 그래야 단어마다 이전 포스팅의 순서를 그대로 두고 합칠 수 있다. 지키지 않거나 범위 밖이면 오류이고, 빌더는
    /// 오염으로 남는다.
    pub fn add_docs<I, T>(&mut self, docs: &[Doc<I, T>]) -> Result<()>
    where
        I: AsRef<str> + Sync,
        T: AsRef<str> + Sync,
    {
        self.ensure_clean()?;
        self.guarded(|builder| {
            builder.add_items(docs.len(), |i| match &docs[i] {
                Doc::Base(doc) => Item::Base(*doc),
                Doc::New(id, text) => Item::New(id.as_ref(), text.as_ref()),
            })
        })
    }

    /// `f` 가 끝까지 가야 오염 표지가 원래대로 돌아간다. 오류든 panic 이든 도중에 나가면 오염으로 남는다.
    fn guarded<R>(&mut self, f: impl FnOnce(&mut Self) -> Result<R>) -> Result<R> {
        let was = std::mem::replace(&mut self.poisoned, true);
        let result = f(self)?;
        self.poisoned = was;
        Ok(result)
    }

    /// 최종 문서 열 `0..count` 를 순서대로 더한다. 새 글만 모아 글 바이트 배치로 나눠 분석(`threads` 스레드)하고,
    /// 이 스레드는 열 순서대로 이전 문서를 잇거나 분석된 토큰을 누적한다. 배치 경계는 순서를 바꾸지 않는다.
    fn add_items<'d>(
        &mut self,
        count: usize,
        item: impl Fn(usize) -> Item<'d> + Sync,
    ) -> Result<()> {
        let start = Instant::now();
        let analyzer = self.analyzer;
        let layout = self.layout;
        let threads = self.threads;
        let item = &item;
        let text = |i: usize| match item(i) {
            Item::New(_, text) => text,
            Item::Base(_) => "",
        };
        let news: Vec<usize> = (0..count)
            .filter(|&i| matches!(item(i), Item::New(..)))
            .collect();
        let batches = batches(news.iter().map(|&i| text(i).len()), self.batch_bytes);
        let result = thread::scope(|scope| -> Result<f64> {
            let (sender, receiver) = mpsc::sync_channel::<Result<Vec<Analyzed>>>(1);
            let (ranges, news) = (&batches, &news);
            let producer = scope.spawn(move || {
                let mut busy = 0.0;
                for range in ranges {
                    let texts: Vec<&str> = news[range.clone()].iter().map(|&i| text(i)).collect();
                    let started = Instant::now();
                    let analyzed = analyze(analyzer, layout, &texts, threads);
                    busy += started.elapsed().as_secs_f64();
                    let failed = analyzed.is_err();
                    if sender.send(analyzed).is_err() || failed {
                        break;
                    }
                }
                busy
            });
            let started = Instant::now();
            let mut waited = 0.0;
            let mut pending = Vec::new().into_iter();
            for i in 0..count {
                match item(i) {
                    Item::Base(doc) => self.keep(doc)?,
                    Item::New(id, text) => {
                        let analyzed = match pending.next() {
                            Some(analyzed) => analyzed,
                            None => {
                                let wait = Instant::now();
                                let batch: Vec<Analyzed> = receiver
                                    .recv()
                                    .map_err(|_| anyhow!("분석 스레드가 일찍 끝났다"))??;
                                waited += wait.elapsed().as_secs_f64();
                                pending = batch.into_iter();
                                pending.next().context("분석 배치가 비었다")?
                            }
                        };
                        self.add_analyzed(id, text, &analyzed.tokens, &analyzed.fields)?;
                    }
                }
            }
            ensure!(pending.next().is_none(), "분석 배치에 토큰 열이 남았다");
            let accumulate = started.elapsed().as_secs_f64() - waited;
            drop(receiver);
            let analyze = producer
                .join()
                .map_err(|_| anyhow!("분석 스레드가 panic 했다"))?;
            self.times.analyze_secs += analyze;
            Ok(accumulate)
        })?;
        self.times.accumulate_secs += result;
        self.times.build_secs += start.elapsed().as_secs_f64();
        Ok(())
    }

    /// 이전 색인의 문서 `old` 를 다음 docid 로 잇는다: id·길이를 옮기고 이전 → 새 docid 를 적는다. 포스팅은 쓸 때
    /// 옮긴다.
    fn keep(&mut self, old: u32) -> Result<()> {
        let doc = self.next_doc()?;
        let base = self
            .base
            .as_mut()
            .context("이전 색인(with_base) 없이 Doc::Base 를 더할 수 없다")?;
        let index: &'a Index = base.index;
        ensure!(
            old < index.num_docs(),
            "이전 docid {old} 가 이전 색인의 N {} 을 넘는다",
            index.num_docs()
        );
        ensure!(
            base.last.is_none_or(|last| old > last),
            "이전 문서는 docid 가 엄격히 늘어나는 순서로 이어야 한다({:?} 뒤에 {old})",
            base.last
        );
        let id = index.external_id(old)?;
        let dl = index.dl(old);
        let offset =
            u32::try_from(self.ids.len() + id.len()).context("id 구역이 4 GiB 를 넘는다")?;
        base.remap[old as usize] = doc;
        base.last = Some(old);
        for (f, lens) in self.field_lens.iter_mut().enumerate() {
            lens.push(index.flen(old, f));
        }
        self.ids.extend_from_slice(id.as_bytes());
        self.id_offsets.push(offset);
        self.doc_lens.push(dl);
        self.total_tokens += u64::from(dl);
        Ok(())
    }

    /// 다음 문서의 docid(지금까지 더한 문서 수).
    fn next_doc(&self) -> Result<u32> {
        let limit = max_docs(self.layout.fields().len());
        u32::try_from(self.doc_lens.len())
            .ok()
            .filter(|&d| d < limit)
            .with_context(|| format!("문서가 {limit} 개를 넘는다"))
    }

    /// 문서 하나를 더한다. 도중에 실패하면(앞 단어의 포스팅은 이미 들어갔다) 빌더가 오염으로 남는다.
    #[cfg(test)]
    fn add_tokens(&mut self, id: &str, text: &str, tokens: &[Token]) -> Result<()> {
        self.add_analyzed(id, text, tokens, &[])
    }

    /// 분석한 문서 하나를 더한다. `fields` 는 판 2 에서 토큰마다 필드 번호다(판 1 이면 비었다).
    fn add_analyzed(
        &mut self,
        id: &str,
        text: &str,
        tokens: &[Token],
        fields: &[u8],
    ) -> Result<()> {
        self.guarded(|builder| builder.add_tokens_unguarded(id, text, tokens, fields))
    }

    fn add_tokens_unguarded(
        &mut self,
        id: &str,
        text: &str,
        tokens: &[Token],
        fields: &[u8],
    ) -> Result<()> {
        let doc = self.next_doc()?;
        let dl = u32::try_from(tokens.len()).context("문서 하나의 토큰이 2^32 개를 넘는다")?;
        let outside = self.field_lens.len();
        ensure!(
            fields.len() == if outside == 0 { 0 } else { tokens.len() },
            "토큰 {}개에 필드 번호가 {}개다",
            tokens.len(),
            fields.len()
        );
        let mut lens = [0u32; MAX_FIELDS];
        for &f in fields {
            ensure!((f as usize) <= outside, "필드 번호 {f} 가 layout 밖이다");
            lens[f as usize] += 1;
        }
        if let CorpusFingerprint::Input(corpus) = &mut self.corpus {
            corpus.update((id.len() as u64).to_le_bytes());
            corpus.update(id.as_bytes());
            corpus.update((text.len() as u64).to_le_bytes());
            corpus.update(text.as_bytes());
        }
        self.ids.extend_from_slice(id.as_bytes());
        self.id_offsets
            .push(u32::try_from(self.ids.len()).context("id 구역이 4 GiB 를 넘는다")?);
        self.doc_lens.push(dl);
        self.total_tokens += u64::from(dl);
        for (f, field_lens) in self.field_lens.iter_mut().enumerate() {
            field_lens.push(lens[f]);
        }

        // (단어, 위치) 순으로 정렬해 단어마다 묶는다.
        self.order.clear();
        self.order.extend(0..dl);
        self.order.sort_unstable_by(|&a, &b| {
            let (a, b) = (&tokens[a as usize], &tokens[b as usize]);
            a.text.cmp(&b.text).then(a.position.cmp(&b.position))
        });
        let mut i = 0;
        while i < self.order.len() {
            let term = tokens[self.order[i] as usize].text.as_str();
            let mut j = i + 1;
            while j < self.order.len() && tokens[self.order[j] as usize].text == term {
                j += 1;
            }
            let id = match self.term_ids.get(term) {
                Some(&id) => id,
                None => {
                    let id = u32::try_from(self.accs.len()).context("단어가 2^32 개를 넘는다")?;
                    self.term_ids.insert(term.to_owned(), id);
                    self.accs.push(TermAcc::default());
                    id
                }
            };
            let acc = &mut self.accs[id as usize];
            let tf = (j - i) as u32;
            let gap = if acc.df == 0 { doc } else { doc - acc.last_doc };
            vbyte::encode((gap << 1) | u32::from(tf == 1), &mut acc.docs);
            if tf != 1 {
                vbyte::encode(tf, &mut acc.docs);
            }
            let mut previous = 0u32;
            for (k, &index) in self.order[i..j].iter().enumerate() {
                let position = tokens[index as usize].position;
                ensure!(
                    k == 0 || position > previous,
                    "문서 {doc} 의 단어 {term:?} 에 같은 위치({position})가 두 번 있다"
                );
                vbyte::encode(
                    if k == 0 {
                        position
                    } else {
                        position - previous
                    },
                    &mut acc.positions,
                );
                previous = position;
            }
            if outside > 0 {
                let mut tfs = [0u32; MAX_FIELDS];
                for &index in &self.order[i..j] {
                    tfs[fields[index as usize] as usize] += 1;
                }
                let tfs = &tfs[..outside];
                if tfs.iter().any(|&tf| tf > 0) {
                    let gap = acc.field_last.map_or(doc, |last| doc - last);
                    encode_field_entry(gap, tfs, &mut acc.fields);
                    acc.field_last = Some(doc);
                    ensure!(
                        acc.fields.len() <= u32::MAX as usize,
                        "단어 {term:?} 의 필드 블록이 4 GiB 를 넘는다"
                    );
                }
            }
            ensure!(
                acc.docs.len() <= u32::MAX as usize,
                "단어 {term:?} 의 문서 블록이 4 GiB 를 넘는다"
            );
            acc.df += 1;
            acc.last_doc = doc;
            self.postings += 1;
            i = j;
        }
        Ok(())
    }

    /// 파일로 쓴다: 같은 폴더의 임시 파일(유닉스에서 0600)에 쓰고 fsync 한 뒤 `path` 로 rename 한다(폴더도 fsync).
    ///
    /// rename 이 실패하면 임시 파일을 지운다. rename 뒤 폴더 fsync 가 실패하면 오류를 내지만, 그때 `path` 는
    /// 이미 새 색인으로 바뀌어 있다(정전에도 교체가 남는다는 보장만 없다). 오류 문맥이 그 상태를 밝힌다.
    pub fn write(self, path: &Path) -> Result<BuildStats> {
        self.ensure_clean()?;
        let dir = match path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
            _ => std::path::PathBuf::from("."),
        };
        fs::create_dir_all(&dir)?;
        let name = path
            .file_name()
            .context("색인 경로에 파일 이름이 없다")?
            .to_string_lossy()
            .into_owned();
        let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
        let written = (|| -> Result<BuildStats> {
            // 색인에는 노트의 모든 낱말이 들어 있다. 유닉스에서는 만든 사람만 읽게 0600 으로 만든다.
            let mut options = fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let file = options.open(&tmp)?;
            let mut writer = BufWriter::with_capacity(1 << 20, file);
            let stats = self.write_to(&mut writer)?;
            let file = writer.into_inner().map_err(|e| e.into_error())?;
            file.sync_all()?;
            Ok(stats)
        })();
        let stats = match written {
            Ok(stats) => stats,
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
        };
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(anyhow::Error::new(e).context(format!(
                "{} → {} rename 이 실패했다(임시 파일은 지웠고 기존 파일은 그대로다)",
                tmp.display(),
                path.display()
            )));
        }
        #[cfg(unix)]
        File::open(&dir)
            .and_then(|d| d.sync_all())
            .with_context(|| {
                format!(
                    "{} 는 새 색인으로 교체됐지만 폴더 {} 의 fsync 가 실패했다 — 교체의 내구성은 보장되지 않는다",
                    path.display(),
                    dir.display()
                )
            })?;
        Ok(stats)
    }

    /// 메모리에 쓴다(테스트·작은 말뭉치용).
    pub fn to_bytes(self) -> Result<(Vec<u8>, BuildStats)> {
        self.ensure_clean()?;
        let mut cursor = std::io::Cursor::new(Vec::new());
        let stats = self.write_to(&mut cursor)?;
        Ok((cursor.into_inner(), stats))
    }

    fn write_to<W: Write + Seek>(mut self, out: &mut W) -> Result<BuildStats> {
        let start = Instant::now();
        let docs = self.doc_lens.len() as u32;
        let mut accs: Vec<Option<TermAcc>> = std::mem::take(&mut self.accs)
            .into_iter()
            .map(Some)
            .collect();
        let mut terms: Vec<(String, TermAcc)> = std::mem::take(&mut self.term_ids)
            .into_iter()
            .map(|(term, id)| (term, accs[id as usize].take().expect("번호는 하나씩")))
            .collect();
        drop(accs);
        terms.sort_unstable_by(|a, b| a.0.cmp(&b.0));

        let layout = self.layout;
        let split = layout != Layout::Single;
        let (dictionary, body) = match self.base.take() {
            None => (
                Dictionary::of_terms(&terms, self.postings, split)?,
                Body::Terms(terms),
            ),
            Some(base) => {
                let merge_start = Instant::now();
                let (dictionary, postings) =
                    merge::merge(&base, terms, &self.doc_lens, &self.field_lens)?;
                self.times.merge_secs = merge_start.elapsed().as_secs_f64();
                (dictionary, Body::Bytes(postings))
            }
        };

        let field_lens_len = 4 * u64::from(docs) * self.field_lens.len() as u64;
        let lens = [
            dictionary.fst.len() as u64,
            dictionary.bytes.postings,
            4 * u64::from(docs),
            4 * (u64::from(docs) + 1),
            self.ids.len() as u64,
        ];
        let header_len = if split { HEADER_LEN_FIELDS } else { HEADER_LEN };
        let mut sections = [(0u64, 0u64); SECTIONS];
        let mut field_section = (0u64, 0u64);
        let mut at = header_len as u64;
        for (i, (section, len)) in sections.iter_mut().zip(lens).enumerate() {
            if split && i == Section::IdOffsets as usize {
                field_section = (at, field_lens_len);
                at += field_lens_len;
            }
            *section = (at, len);
            at += len;
        }
        let mut header = Header {
            version: if split {
                FORMAT_VERSION_FIELDS
            } else {
                FORMAT_VERSION
            },
            arm: self.analyzer.arm(),
            analysis: self.analysis,
            corpus: self.corpus_fingerprint(),
            docs,
            terms: dictionary.terms,
            total_tokens: self.total_tokens,
            sections,
            fields: split.then(|| FieldsHeader {
                layout,
                fingerprint: layout.fingerprint(),
                lens: field_section,
            }),
            checksum: [0; 32],
        };

        let mut hashed = HashingWriter {
            inner: out,
            hasher: Sha256::new(),
        };
        let head = header.to_bytes();
        hashed.inner.write_all(&head[..40])?;
        hashed.hasher.update(&head[..8]);
        hashed.write_all(&head[40..])?;
        hashed.write_all(&dictionary.fst)?;
        match body {
            Body::Terms(terms) => {
                let mut scratch = Vec::with_capacity(15);
                for (_, acc) in terms {
                    scratch.clear();
                    vbyte::encode(acc.df, &mut scratch);
                    vbyte::encode(acc.docs.len() as u32, &mut scratch);
                    if split {
                        vbyte::encode(acc.fields.len() as u32, &mut scratch);
                    }
                    hashed.write_all(&scratch)?;
                    hashed.write_all(&acc.docs)?;
                    hashed.write_all(&acc.fields)?;
                    hashed.write_all(&acc.positions)?;
                }
            }
            Body::Bytes(postings) => hashed.write_all(&postings)?,
        }
        for dl in &self.doc_lens {
            hashed.write_all(&dl.to_le_bytes())?;
        }
        for lens in &self.field_lens {
            for len in lens {
                hashed.write_all(&len.to_le_bytes())?;
            }
        }
        for offset in &self.id_offsets {
            hashed.write_all(&offset.to_le_bytes())?;
        }
        hashed.write_all(&self.ids)?;
        header.checksum = hashed.hasher.finalize().into();
        let out = hashed.inner;
        out.seek(SeekFrom::Start(CHECKSUM.start as u64))?;
        out.write_all(&header.checksum)?;
        out.seek(SeekFrom::End(0))?;
        out.flush()?;

        let mut times = self.times;
        times.write_secs = start.elapsed().as_secs_f64();
        Ok(BuildStats {
            arm: header.arm.name(),
            layout: split.then(|| layout.name()),
            docs,
            terms: dictionary.terms,
            postings: dictionary.postings,
            total_tokens: self.total_tokens,
            analysis_fingerprint: hex(&header.analysis),
            corpus_fingerprint: hex(&header.corpus),
            checksum: hex(&header.checksum),
            threads: self.threads,
            times,
            bytes: SectionBytes {
                header: header_len as u64,
                terms_fst: lens[0],
                postings: lens[1],
                postings_heads: dictionary.bytes.heads,
                doc_blocks: dictionary.bytes.doc_blocks,
                field_blocks: split.then_some(dictionary.bytes.field_blocks),
                position_blocks: dictionary.bytes.position_blocks,
                doc_lens: lens[2],
                field_lens: split.then_some(field_lens_len),
                id_offsets: lens[3],
                ids: lens[4],
                total: at,
            },
        })
    }
}

/// [`Builder::add_items`] 가 보는 최종 열의 한 칸.
#[derive(Clone, Copy)]
enum Item<'d> {
    Base(u32),
    New(&'d str, &'d str),
}

/// 쓰기 직전의 사전과 포스팅 구역 요약.
struct Dictionary {
    /// fst::Map 바이트(단어 → 포스팅 항목 오프셋)
    fst: Vec<u8>,
    terms: u32,
    /// Σ df
    postings: u64,
    bytes: PostingBytes,
}

/// 포스팅 구역의 바이트 나눔.
#[derive(Default)]
struct PostingBytes {
    /// 구역 전체
    postings: u64,
    /// df·블록 길이 머리
    heads: u64,
    doc_blocks: u64,
    field_blocks: u64,
    position_blocks: u64,
}

impl PostingBytes {
    /// 항목 하나(df, 문서 블록 길이, 필드 블록 길이(판 2), 위치 블록 길이)를 센다. 항목 길이를 돌려준다.
    fn add(
        &mut self,
        df: u32,
        doc_block: usize,
        field_block: Option<usize>,
        position_block: usize,
    ) -> u64 {
        let field_head = field_block.map_or(0, |len| vbyte::encoded_len(len as u32));
        let head =
            (vbyte::encoded_len(df) + vbyte::encoded_len(doc_block as u32) + field_head) as u64;
        let field_block = field_block.unwrap_or(0) as u64;
        let entry = head + doc_block as u64 + field_block + position_block as u64;
        self.heads += head;
        self.doc_blocks += doc_block as u64;
        self.field_blocks += field_block;
        self.position_blocks += position_block as u64;
        self.postings += entry;
        entry
    }
}

impl Dictionary {
    /// 새로 누적한 단어들(사전 순서)로 사전을 만든다. `split` 이면 판 2(필드 블록 길이 머리가 든다).
    fn of_terms(terms: &[(String, TermAcc)], postings: u64, split: bool) -> Result<Self> {
        let mut fst_builder = fst::MapBuilder::memory();
        let mut bytes = PostingBytes::default();
        for (term, acc) in terms {
            fst_builder
                .insert(term.as_bytes(), bytes.postings)
                .map_err(|e| anyhow!("fst 사전: {e}"))?;
            bytes.add(
                acc.df,
                acc.docs.len(),
                split.then_some(acc.fields.len()),
                acc.positions.len(),
            );
        }
        Ok(Self {
            fst: fst_builder
                .into_inner()
                .map_err(|e| anyhow!("fst 사전: {e}"))?,
            terms: u32::try_from(terms.len()).context("단어가 2^32 개를 넘는다")?,
            postings,
            bytes,
        })
    }
}

/// 포스팅 구역의 내용: 누적한 단어들을 그대로 쓰거나(전체 빌드), 병합해 부호화한 바이트를 쓴다.
enum Body {
    Terms(Vec<(String, TermAcc)>),
    Bytes(Vec<u8>),
}

/// 쓰는 바이트를 sha256 에도 넣는다.
struct HashingWriter<'w, W> {
    inner: &'w mut W,
    hasher: Sha256,
}

impl<W: Write> Write for HashingWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// 한 번에 빌드해 파일로 쓴다.
pub fn build<I, T>(
    analyzer: &Analyzer,
    docs: &[(I, T)],
    threads: usize,
    path: &Path,
) -> Result<BuildStats>
where
    I: AsRef<str> + Sync,
    T: AsRef<str> + Sync,
{
    let mut builder = Builder::new(analyzer, threads)?;
    builder.add(docs)?;
    builder.write(path)
}

/// 한 번에 빌드해 바이트로 낸다.
pub fn build_bytes<I, T>(analyzer: &Analyzer, docs: &[(I, T)], threads: usize) -> Result<Vec<u8>>
where
    I: AsRef<str> + Sync,
    T: AsRef<str> + Sync,
{
    let mut builder = Builder::new(analyzer, threads)?;
    builder.add(docs)?;
    Ok(builder.to_bytes()?.0)
}

/// 분석한 문서 하나: 토큰 열과(판 2 면) 토큰마다 필드 번호.
struct Analyzed {
    tokens: Vec<Token>,
    fields: Vec<u8>,
}

/// 글들을 `threads` 스레드로 분석한다(결과는 입력 순서). `single` 이면 글 전체를 한 번에 분석하고(판 1 과 같은 길),
/// 아니면 [`Layout::tokens`] 로 필드 열을 만들어 위치로 합친다. 어느 쪽이든 문서마다 분석은 한 번이다.
fn analyze(
    analyzer: &Analyzer,
    layout: Layout,
    texts: &[&str],
    threads: usize,
) -> Result<Vec<Analyzed>> {
    if layout == Layout::Single {
        return Ok(analyzer
            .tokens_batch(texts, threads)?
            .into_iter()
            .map(|tokens| Analyzed {
                tokens,
                fields: Vec::new(),
            })
            .collect());
    }
    let one = |text: &str| -> Result<Analyzed> {
        let (tokens, fields) = layout.tokens(analyzer, text)?.into_merged();
        Ok(Analyzed { tokens, fields })
    };
    let threads = threads.clamp(1, texts.len().max(1));
    if threads == 1 {
        return texts.iter().map(|t| one(t)).collect();
    }
    let chunk = texts.len().div_ceil(threads);
    thread::scope(|scope| {
        let handles: Vec<_> = texts
            .chunks(chunk)
            .map(|part| {
                let one = &one;
                scope.spawn(move || part.iter().map(|t| one(t)).collect::<Result<Vec<_>>>())
            })
            .collect();
        let mut out = Vec::with_capacity(texts.len());
        for handle in handles {
            let part = handle
                .join()
                .map_err(|_| anyhow!("분석 스레드가 panic 했다"))??;
            out.extend(part);
        }
        Ok(out)
    })
}

/// 글 길이 열을 `budget` 바이트 배치로 나눈다. 배치는 예산이 찰 때까지 문서를 모으고, 적어도 한 문서를 담는다.
fn batches(lens: impl Iterator<Item = usize>, budget: usize) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let (mut start, mut bytes, mut n) = (0usize, 0usize, 0usize);
    for len in lens {
        if n > start && bytes + len > budget {
            out.push(start..n);
            (start, bytes) = (n, 0);
        }
        bytes += len;
        n += 1;
    }
    if n > start {
        out.push(start..n);
    }
    out
}

/// 색인 바이트 일부를 공유해 fst 가 읽게 한다.
#[derive(Clone)]
struct Shared {
    data: Arc<Vec<u8>>,
    start: usize,
    end: usize,
}

impl AsRef<[u8]> for Shared {
    fn as_ref(&self) -> &[u8] {
        &self.data[self.start..self.end]
    }
}

/// 읽기 전용 색인. 열 때 체크섬과 구조(구역 경계·id 오프셋·Σ dl, 판 2 면 필드 길이)를 확인한다.
pub struct Index {
    data: Arc<Vec<u8>>,
    header: Header,
    fst: fst::Map<Shared>,
    postings: std::ops::Range<usize>,
    doc_lens: std::ops::Range<usize>,
    /// 필드 길이 구역(판 1 이면 빈 범위)
    field_lens: std::ops::Range<usize>,
    id_offsets: std::ops::Range<usize>,
    ids: std::ops::Range<usize>,
    layout: Layout,
    /// 필드마다(번호 순, 본문이 마지막) Σ len_f. 판 1 은 [총 토큰 수].
    field_totals: Vec<u64>,
}

impl Index {
    /// 파일을 읽어 연다. 확인하는 범위는 [`Index::from_bytes`] 와 같다(모듈 문서의 "신뢰 범위").
    pub fn open(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
        Self::from_bytes(bytes).with_context(|| format!("{} 를 열지 못했다", path.display()))
    }

    /// 바이트에서 연다. 체크섬·헤더·구역 경계·id 오프셋·Σ dl 을 확인한다. 판 2 면 필드 길이 구역의 크기와 문서마다
    /// Σ 본문 밖 len_f ≤ dl 도 본다. 사전·포스팅은 보지 않는다([`Index::check_invariants`] 가 본다). 우발 손상은
    /// 거부하지만, 체크섬을 다시 맞춘 조작 파일은 막지 못한다.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        ensure!(
            bytes.len() >= HEADER_LEN && bytes[0..8] == MAGIC,
            "hapax 색인 파일이 아니다(magic 이 없다)"
        );
        // 헤더의 다른 칸을 믿기 전에 체크섬부터 본다.
        let mut hasher = Sha256::new();
        hasher.update(&bytes[..8]);
        hasher.update(&bytes[40..]);
        let actual: [u8; 32] = hasher.finalize().into();
        ensure!(
            bytes[CHECKSUM] == actual,
            "체크섬이 맞지 않는다(헤더 {}, 계산 {}) — 파일이 깨졌다. 색인을 다시 만들어라",
            hex(&bytes[CHECKSUM]),
            hex(&actual)
        );
        let header = Header::parse(&bytes)?;
        let fields = header.num_fields();
        let limit = max_docs(fields);
        ensure!(
            header.docs < limit,
            "문서 수 {} 가 한계({limit} 미만)를 넘는다",
            header.docs
        );
        let mut at = header.byte_len() as u64;
        let mut ranges = Vec::with_capacity(SECTIONS + 1);
        for (offset, len) in header.file_order() {
            ensure!(offset == at, "구역이 이어져 있지 않다");
            let end = offset.checked_add(len).context("구역 길이가 넘친다")?;
            ensure!(end <= bytes.len() as u64, "구역이 파일 밖으로 나간다");
            ranges.push(offset as usize..end as usize);
            at = end;
        }
        ensure!(at == bytes.len() as u64, "마지막 구역 뒤에 바이트가 남는다");
        let field_lens = if header.fields.is_some() {
            ranges.remove(3)
        } else {
            ranges[2].end..ranges[2].end
        };
        let n = header.docs as usize;
        ensure!(
            ranges[2].len() == 4 * n,
            "문서 길이 구역의 크기가 N 과 다르다"
        );
        ensure!(
            field_lens.len() == 4 * n * (fields - 1),
            "필드 길이 구역의 크기가 (F − 1) × N 과 다르다"
        );
        ensure!(
            ranges[3].len() == 4 * (n + 1),
            "id 오프셋 구역의 크기가 N 과 다르다"
        );
        let data = Arc::new(bytes);
        let fst = fst::Map::new(Shared {
            data: Arc::clone(&data),
            start: ranges[0].start,
            end: ranges[0].end,
        })
        .map_err(|e| anyhow!("fst 사전이 깨졌다: {e}"))?;
        ensure!(
            fst.len() == header.terms as usize,
            "사전의 단어 수 {} 가 헤더의 {} 와 다르다",
            fst.len(),
            header.terms
        );
        let layout = header
            .fields
            .as_ref()
            .map_or(Layout::Single, |fields| fields.layout);
        let mut index = Self {
            header,
            fst,
            postings: ranges[1].clone(),
            doc_lens: ranges[2].clone(),
            field_lens,
            id_offsets: ranges[3].clone(),
            ids: ranges[4].clone(),
            data,
            layout,
            field_totals: Vec::new(),
        };
        let mut total = 0u64;
        let mut totals = vec![0u64; fields];
        for doc in 0..index.header.docs {
            let dl = index.dl(doc);
            total += u64::from(dl);
            let mut outside = 0u64;
            for (f, sum) in totals.iter_mut().enumerate().take(fields - 1) {
                let len = u64::from(index.raw_field_len(doc, f));
                outside += len;
                *sum += len;
            }
            ensure!(
                outside <= u64::from(dl),
                "문서 {doc}: 본문 밖 필드 길이의 합 {outside} 가 dl {dl} 을 넘는다"
            );
        }
        ensure!(
            total == index.header.total_tokens,
            "Σ dl {total} 가 헤더의 총 토큰 수 {} 와 다르다",
            index.header.total_tokens
        );
        totals[fields - 1] = total - totals[..fields - 1].iter().sum::<u64>();
        index.field_totals = totals;
        let ids = &index.data[index.ids.clone()];
        let ids =
            std::str::from_utf8(ids).map_err(|e| anyhow!("id 구역이 UTF-8 이 아니다: {e}"))?;
        let mut previous = 0usize;
        for i in 0..=index.header.docs {
            let offset = index.id_offset(i) as usize;
            ensure!(
                offset >= previous && offset <= ids.len() && ids.is_char_boundary(offset),
                "id 오프셋 {i} 가 잘못됐다"
            );
            ensure!(i > 0 || offset == 0, "첫 id 오프셋이 0 이 아니다");
            previous = offset;
        }
        ensure!(
            previous == ids.len(),
            "마지막 id 오프셋이 id 구역 끝이 아니다"
        );
        Ok(index)
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    pub fn arm(&self) -> Arm {
        self.header.arm
    }

    /// 필드 규칙. 판 1 이면 `single`.
    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// 필드 수(판 1 은 1). 본문이 마지막 번호다.
    pub fn num_fields(&self) -> usize {
        self.field_totals.len()
    }

    pub fn num_docs(&self) -> u32 {
        self.header.docs
    }

    pub fn num_terms(&self) -> u32 {
        self.header.terms
    }

    pub fn total_tokens(&self) -> u64 {
        self.header.total_tokens
    }

    /// 평균 문서 길이(Σ dl / N). 문서가 없으면 0.
    pub fn avgdl(&self) -> f64 {
        if self.header.docs == 0 {
            0.0
        } else {
            self.header.total_tokens as f64 / f64::from(self.header.docs)
        }
    }

    /// 필드 `field` 의 Σ len_f(번호 순, 본문이 마지막). 판 1 의 필드 0 은 총 토큰 수다.
    pub fn field_total(&self, field: usize) -> Result<u64> {
        self.field_totals
            .get(field)
            .copied()
            .with_context(|| format!("필드 번호 {field} 가 필드 수 {} 밖이다", self.num_fields()))
    }

    /// 필드 `field` 의 평균 길이(Σ len_f / N). 문서가 없으면 0.
    pub fn avg_field_len(&self, field: usize) -> Result<f64> {
        let total = self.field_total(field)?;
        Ok(if self.header.docs == 0 {
            0.0
        } else {
            total as f64 / f64::from(self.header.docs)
        })
    }

    /// 파일 전체 바이트 수.
    pub fn size(&self) -> u64 {
        self.data.len() as u64
    }

    /// 문서 `doc` 의 정확한 길이(토큰 수). `doc` 이 N 이상이면 오류다.
    pub fn doc_len(&self, doc: u32) -> Result<u32> {
        ensure!(doc < self.header.docs, "docid {doc} 가 N 을 넘는다");
        Ok(self.dl(doc))
    }

    /// 문서 `doc` 의 필드 `field` 길이(토큰 수). 본문(마지막 번호)은 dl − Σ 본문 밖 길이다.
    pub fn field_len(&self, doc: u32, field: usize) -> Result<u32> {
        ensure!(doc < self.header.docs, "docid {doc} 가 N 을 넘는다");
        ensure!(
            field < self.num_fields(),
            "필드 번호 {field} 가 필드 수 {} 밖이다",
            self.num_fields()
        );
        Ok(self.flen(doc, field))
    }

    /// 범위를 확인하지 않는 [`Index::doc_len`]. 0..N 을 도는 crate 안 호출만 쓴다(`doc` ≥ N 이면 panic 할 수 있다).
    #[inline]
    pub(crate) fn dl(&self, doc: u32) -> u32 {
        debug_assert!(doc < self.header.docs);
        let at = self.doc_lens.start + 4 * doc as usize;
        u32::from_le_bytes(self.data[at..at + 4].try_into().unwrap())
    }

    /// 범위를 확인하지 않는 [`Index::field_len`](crate 안 호출만). 열 때 Σ 본문 밖 ≤ dl 을 봤으므로 빼기가 넘치지 않는다.
    #[inline]
    pub(crate) fn flen(&self, doc: u32, field: usize) -> u32 {
        let outside = self.num_fields() - 1;
        if field < outside {
            self.raw_field_len(doc, field)
        } else {
            let mut len = self.dl(doc);
            for f in 0..outside {
                len -= self.raw_field_len(doc, f);
            }
            len
        }
    }

    /// 필드 길이 구역의 값(본문 밖 필드 `field` < F − 1).
    #[inline]
    fn raw_field_len(&self, doc: u32, field: usize) -> u32 {
        let n = self.header.docs as usize;
        let at = self.field_lens.start + 4 * (field * n + doc as usize);
        u32::from_le_bytes(self.data[at..at + 4].try_into().unwrap())
    }

    fn id_offset(&self, i: u32) -> u32 {
        let at = self.id_offsets.start + 4 * i as usize;
        u32::from_le_bytes(self.data[at..at + 4].try_into().unwrap())
    }

    /// 문서 `doc` 의 외부 id.
    pub fn external_id(&self, doc: u32) -> Result<&str> {
        ensure!(doc < self.header.docs, "docid {doc} 가 N 을 넘는다");
        let from = self.ids.start + self.id_offset(doc) as usize;
        let to = self.ids.start + self.id_offset(doc + 1) as usize;
        std::str::from_utf8(&self.data[from..to]).map_err(|e| anyhow!("id 가 UTF-8 이 아니다: {e}"))
    }

    /// 단어의 포스팅. 사전에 없으면 `None`.
    pub fn term(&self, term: &str) -> Result<Option<TermPostings<'_>>> {
        match self.fst.get(term.as_bytes()) {
            Some(offset) => self.postings_at(offset).map(Some),
            None => Ok(None),
        }
    }

    fn postings_at(&self, offset: u64) -> Result<TermPostings<'_>> {
        let bytes = &self.data[self.postings.clone()];
        let mut pos = usize::try_from(offset).context("포스팅 오프셋이 넘친다")?;
        ensure!(pos < bytes.len(), "포스팅 오프셋 {offset} 이 구역 밖이다");
        let df = vbyte::decode(bytes, &mut pos)?;
        let block = vbyte::decode(bytes, &mut pos)? as usize;
        let field_block = if self.header.fields.is_some() {
            vbyte::decode(bytes, &mut pos)? as usize
        } else {
            0
        };
        let docs_end = pos.checked_add(block).context("문서 블록 길이가 넘친다")?;
        ensure!(docs_end <= bytes.len(), "문서 블록이 구역 밖으로 나간다");
        let fields_end = docs_end
            .checked_add(field_block)
            .context("필드 블록 길이가 넘친다")?;
        ensure!(fields_end <= bytes.len(), "필드 블록이 구역 밖으로 나간다");
        ensure!(df >= 1 && df <= self.header.docs, "df {df} 가 1..=N 밖이다");
        Ok(TermPostings {
            df,
            docs: &bytes[pos..docs_end],
            fields: &bytes[docs_end..fields_end],
            outside: (self.num_fields() - 1) as u8,
            tail: &bytes[fields_end..],
        })
    }

    /// 사전의 모든 단어를 바이트 순서로 돈다: (단어 바이트, 포스팅).
    pub fn for_each_term(
        &self,
        mut f: impl FnMut(&[u8], TermPostings<'_>) -> Result<()>,
    ) -> Result<()> {
        use fst::Streamer;
        let mut stream = self.fst.stream();
        while let Some((term, offset)) = stream.next() {
            f(term, self.postings_at(offset)?)?;
        }
        Ok(())
    }

    /// 파일의 구역별 크기. 포스팅을 모두 훑어 머리·문서 블록·필드 블록·위치 블록을 나눈다.
    pub fn section_bytes(&self) -> Result<SectionBytes> {
        Ok(self.check_invariants()?.bytes)
    }

    /// 색인 전체를 디코딩해 불변조건을 확인한다.
    /// - 사전: 단어가 UTF-8, 항목 오프셋이 사전 순서대로 늘고 항목들이 포스팅 구역을 빈틈없이 덮는다.
    /// - 포스팅: 1 ≤ df ≤ N, 문서 블록의 문서 수 = df, docid 엄격 증가·N 미만, tf ≥ 1.
    /// - 위치: 문서마다 tf 개, 엄격 증가. 위치 블록이 다음 항목 바로 앞에서 끝난다.
    /// - 길이: 문서마다 Σ tf = dl, Σ dl = 총 토큰 수.
    /// - 판 2 의 필드(I-1·I-2): 필드 블록의 docid 는 문서 블록의 docid 의 부분집합이고 엄격 증가, mask ≠ 0(본문 밖
    ///   필드 tf 가 하나 이상 ≥ 1), Σ 본문 밖 tf_f ≤ tf. 문서·필드마다 Σ_t tf_f = len_f(본문은 dl − Σ 라 Σ tf = dl 에서
    ///   따라 나온다). 열 때 Σ 본문 밖 len_f ≤ dl 을 봤으므로 Σ_f len_f = dl 이다.
    pub fn check_invariants(&self) -> Result<InvariantReport> {
        let n = self.header.docs;
        let outside = self.num_fields() - 1;
        let mut sum_tf = vec![0u64; n as usize];
        let mut sum_field = vec![vec![0u64; n as usize]; outside];
        let mut report = InvariantReport::default();
        let mut fields_report = FieldReport {
            layout: self.layout.name(),
            entries: 0,
            postings: vec![0; outside],
            tf_one: vec![0; outside],
            lens: self.field_totals.clone(),
        };
        let postings_len = self.postings.len() as u64;
        let mut expected_offset = 0u64;
        let mut heads = 0u64;
        let mut doc_blocks = 0u64;
        let mut field_blocks = 0u64;
        let mut position_blocks = 0u64;
        let mut docs_seen: Vec<(u32, u32)> = Vec::new();
        {
            use fst::Streamer;
            let bytes = &self.data[self.postings.clone()];
            let mut stream = self.fst.stream();
            while let Some((term, offset)) = stream.next() {
                let term_text = std::str::from_utf8(term)
                    .map_err(|_| anyhow!("사전의 단어가 UTF-8 이 아니다: {term:?}"))?;
                ensure!(
                    offset == expected_offset,
                    "단어 {term_text:?} 의 항목 오프셋 {offset} 이 앞 항목 끝 {expected_offset} 과 다르다"
                );
                let postings = self.postings_at(offset)?;
                let head_len =
                    postings.docs.as_ptr() as usize - bytes.as_ptr() as usize - offset as usize;
                let mut docs = postings.docs();
                let mut positions = postings.positions();
                let mut count = 0u32;
                let mut previous: Option<u32> = None;
                docs_seen.clear();
                while let Some((doc, tf)) = docs.next_doc()? {
                    ensure!(doc < n, "단어 {term_text:?}: docid {doc} ≥ N {n}");
                    ensure!(
                        previous.is_none_or(|p| doc > p),
                        "단어 {term_text:?}: docid 가 엄격 증가가 아니다({previous:?} → {doc})"
                    );
                    ensure!(tf >= 1, "단어 {term_text:?}: 문서 {doc} 의 tf 가 0");
                    let mut last: Option<u32> = None;
                    for _ in 0..tf {
                        let position = positions.next_position(last)?;
                        last = Some(position);
                    }
                    sum_tf[doc as usize] += u64::from(tf);
                    report.positions += u64::from(tf);
                    previous = Some(doc);
                    count += 1;
                    if outside > 0 {
                        docs_seen.push((doc, tf));
                    }
                }
                ensure!(
                    count == postings.df,
                    "단어 {term_text:?}: 문서 블록의 문서 수 {count} 가 df {} 와 다르다",
                    postings.df
                );
                // 필드 블록: docid 가 문서 블록에 있고(부분집합), Σ 본문 밖 tf_f ≤ tf.
                let mut reader = postings.fields();
                let mut at = 0usize;
                while let Some((doc, tfs)) = reader.next_entry()? {
                    while at < docs_seen.len() && docs_seen[at].0 < doc {
                        at += 1;
                    }
                    ensure!(
                        at < docs_seen.len() && docs_seen[at].0 == doc,
                        "단어 {term_text:?}: 필드 블록의 문서 {doc} 가 문서 블록에 없다"
                    );
                    let tf = docs_seen[at].1;
                    at += 1;
                    let tfs = &tfs[..outside];
                    let sum: u64 = tfs.iter().map(|&t| u64::from(t)).sum();
                    ensure!(
                        sum <= u64::from(tf),
                        "단어 {term_text:?}: 문서 {doc} 의 본문 밖 tf 합 {sum} 이 tf {tf} 를 넘는다"
                    );
                    for (f, &t) in tfs.iter().enumerate() {
                        sum_field[f][doc as usize] += u64::from(t);
                        fields_report.postings[f] += u64::from(t > 0);
                        fields_report.tf_one[f] += u64::from(t == 1);
                    }
                    fields_report.entries += 1;
                }
                let position_len = positions.consumed();
                let entry_len =
                    head_len + postings.docs.len() + postings.fields.len() + position_len;
                expected_offset = offset + entry_len as u64;
                ensure!(
                    expected_offset <= postings_len,
                    "단어 {term_text:?} 의 항목이 포스팅 구역 밖으로 나간다"
                );
                heads += head_len as u64;
                doc_blocks += postings.docs.len() as u64;
                field_blocks += postings.fields.len() as u64;
                position_blocks += position_len as u64;
                report.terms += 1;
                report.postings += u64::from(postings.df);
            }
        }
        ensure!(
            expected_offset == postings_len,
            "항목들이 포스팅 구역({postings_len} B)을 다 덮지 않는다({expected_offset} B)"
        );
        ensure!(
            report.terms == u64::from(self.header.terms),
            "단어 수가 헤더와 다르다"
        );
        let mut total = 0u64;
        for (doc, &tf) in sum_tf.iter().enumerate() {
            let dl = self.dl(doc as u32);
            ensure!(
                tf == u64::from(dl),
                "문서 {doc}: Σ tf {tf} 가 dl {dl} 와 다르다"
            );
            total += tf;
            for (f, sums) in sum_field.iter().enumerate() {
                let len = self.raw_field_len(doc as u32, f);
                ensure!(
                    sums[doc] == u64::from(len),
                    "문서 {doc}: 필드 {f} 의 Σ tf {} 가 필드 길이 {len} 와 다르다",
                    sums[doc]
                );
            }
        }
        ensure!(
            total == self.header.total_tokens,
            "Σ tf 가 총 토큰 수와 다르다"
        );
        report.total_tokens = total;
        let [terms, postings, doc_lens, id_offsets, ids] = self.header.sections.map(|(_, len)| len);
        let split = self.header.fields.is_some();
        report.bytes = SectionBytes {
            header: self.header.byte_len() as u64,
            terms_fst: terms,
            postings,
            postings_heads: heads,
            doc_blocks,
            field_blocks: split.then_some(field_blocks),
            position_blocks,
            doc_lens,
            field_lens: split.then_some(self.field_lens.len() as u64),
            id_offsets,
            ids,
            total: self.size(),
        };
        report.fields = split.then_some(fields_report);
        Ok(report)
    }
}

/// [`Index::check_invariants`] 의 결과.
#[derive(Debug, Clone, Default, Serialize)]
pub struct InvariantReport {
    pub terms: u64,
    pub postings: u64,
    pub positions: u64,
    pub total_tokens: u64,
    pub bytes: SectionBytes,
    /// 판 2 의 필드 블록 집계. 판 1 이면 없다.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<FieldReport>,
}

/// 판 2 색인의 필드 블록 집계([`InvariantReport::fields`]).
#[derive(Debug, Clone, Default, Serialize)]
pub struct FieldReport {
    pub layout: &'static str,
    /// 필드 블록 항목 수((단어, 문서) 쌍 가운데 본문 밖 필드에 단어가 있는 것)
    pub entries: u64,
    /// 본문 밖 필드마다 tf_f ≥ 1 인 (단어, 문서) 쌍 수
    pub postings: Vec<u64>,
    /// 본문 밖 필드마다 tf_f = 1 인 (단어, 문서) 쌍 수
    pub tf_one: Vec<u64>,
    /// 필드마다(번호 순, 본문이 마지막) Σ len_f
    pub lens: Vec<u64>,
}

/// 단어 하나의 포스팅.
#[derive(Debug, Clone, Copy)]
pub struct TermPostings<'a> {
    /// 문서 빈도
    pub df: u32,
    docs: &'a [u8],
    /// 필드 블록(판 1 이면 비었다)
    fields: &'a [u8],
    /// 본문 밖 필드 수(F − 1)
    outside: u8,
    /// 위치 블록부터 포스팅 구역 끝까지(위치 블록은 다음 항목 앞에서 끝난다)
    tail: &'a [u8],
}

impl<'a> TermPostings<'a> {
    /// (docid, tf) 를 docid 순서로 낸다. 위치는 읽지 않는다.
    pub fn docs(&self) -> DocReader<'a> {
        DocReader {
            bytes: self.docs,
            pos: 0,
            doc: 0,
            first: true,
        }
    }

    /// 필드 블록 읽개: 본문 밖 필드에 이 단어가 있는 문서마다 (docid, 본문 밖 필드별 tf). 판 1 이면 바로 끝난다.
    pub fn fields(&self) -> FieldReader<'a> {
        FieldReader::new(self.fields, self.outside as usize)
    }

    /// 위치 블록 읽개. [`DocReader`] 와 같은 순서로 문서마다 tf 개를 읽는다.
    pub fn positions(&self) -> PositionReader<'a> {
        PositionReader {
            bytes: self.tail,
            pos: 0,
        }
    }

    /// 문서 블록 바이트.
    pub fn doc_block(&self) -> &'a [u8] {
        self.docs
    }

    /// 필드 블록 바이트(판 1 이면 비었다).
    pub fn field_block(&self) -> &'a [u8] {
        self.fields
    }

    /// 위치 블록 바이트. 문서 블록을 디코딩해 Σ tf 개의 값을 센다.
    pub fn position_block(&self) -> Result<&'a [u8]> {
        let mut docs = self.docs();
        let mut sum = 0u32;
        while let Some((_, tf)) = docs.next_doc()? {
            sum = sum.checked_add(tf).context("tf 합이 넘친다")?;
        }
        let end = merge::skip_values(self.tail, 0, sum)?;
        Ok(&self.tail[..end])
    }

    /// (docid, 위치들)을 모두 디코딩한다(느리다 — 검사·디버깅용).
    pub fn decode_all(&self) -> Result<Vec<(u32, Vec<u32>)>> {
        let mut docs = self.docs();
        let mut positions = self.positions();
        let mut out = Vec::with_capacity(self.df as usize);
        while let Some((doc, tf)) = docs.next_doc()? {
            let mut list = Vec::with_capacity(tf as usize);
            let mut last = None;
            for _ in 0..tf {
                let p = positions.next_position(last)?;
                list.push(p);
                last = Some(p);
            }
            out.push((doc, list));
        }
        Ok(out)
    }
}

/// 문서 블록 읽개.
pub struct DocReader<'a> {
    bytes: &'a [u8],
    pos: usize,
    doc: u32,
    first: bool,
}

impl DocReader<'_> {
    /// 다음 (docid, tf). 블록이 끝나면 `None`. 채점 루프 안에 펴 넣도록 `inline(always)` 다([`crate::vbyte::decode`]).
    #[inline(always)]
    pub fn next_doc(&mut self) -> Result<Option<(u32, u32)>> {
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        let code = vbyte::decode(self.bytes, &mut self.pos)?;
        let gap = code >> 1;
        let tf = if code & 1 == 1 {
            1
        } else {
            // tf 1 은 표지 비트로만 쓴다. 따로 적힌 tf 가 2 미만이면(비정규 부호화·tf 0) 깨진 블록이다.
            // tf 0 을 받아들이면 몫이 0 인 문서가 누적기의 "처음 닿음" 판정을 빠져나가 결과에 두 번 나온다.
            let tf = vbyte::decode(self.bytes, &mut self.pos)?;
            ensure!(
                tf >= 2,
                "문서 블록에 따로 적힌 tf 가 {tf} 이다(2 이상이어야 한다)"
            );
            tf
        };
        if self.first {
            self.doc = gap;
            self.first = false;
        } else {
            ensure!(gap >= 1, "docid 간격이 0 이다");
            self.doc = self.doc.checked_add(gap).context("docid 가 넘친다")?;
        }
        Ok(Some((self.doc, tf)))
    }
}

/// 본문 밖 필드별 tf(번호 0..F−1, 남는 칸은 0).
pub type OutsideTfs = [u32; MAX_FIELDS - 1];

/// 필드 블록 읽개(판 2, 부호화는 모듈 문서 "판 2").
pub struct FieldReader<'a> {
    bytes: &'a [u8],
    pos: usize,
    doc: u32,
    first: bool,
    /// 본문 밖 필드 수(F − 1)
    outside: usize,
}

impl<'a> FieldReader<'a> {
    pub(crate) fn new(bytes: &'a [u8], outside: usize) -> Self {
        Self {
            bytes,
            pos: 0,
            doc: 0,
            first: true,
            outside,
        }
    }

    /// 다음 (docid, 본문 밖 필드별 tf). 블록이 끝나면 `None`. 본문 밖 필드 tf 가 모두 0 인 항목(mask 0)·따로 적힌
    /// tf 가 규칙보다 작은 항목·간격 0 은 깨진 블록이라 오류다.
    #[inline]
    pub fn next_entry(&mut self) -> Result<Option<(u32, OutsideTfs)>> {
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        ensure!(
            (1..MAX_FIELDS).contains(&self.outside),
            "필드가 하나인 색인에 필드 블록이 있다"
        );
        let code = vbyte::decode(self.bytes, &mut self.pos)?;
        let mut tfs = [0u32; MAX_FIELDS - 1];
        let gap = if self.outside == 1 {
            tfs[0] = if code & 1 == 1 {
                1
            } else {
                let tf = vbyte::decode(self.bytes, &mut self.pos)?;
                ensure!(
                    tf >= 2,
                    "필드 블록에 따로 적힌 tf 가 {tf} 이다(2 이상이어야 한다)"
                );
                tf
            };
            code >> 1
        } else {
            let shift = self.outside as u32;
            let mask = code & ((1 << shift) - 1);
            ensure!(mask != 0, "필드 블록 항목의 mask 가 0 이다");
            for (f, tf) in tfs.iter_mut().enumerate().take(self.outside) {
                if mask & (1 << f) != 0 {
                    *tf = vbyte::decode(self.bytes, &mut self.pos)?;
                    ensure!(*tf >= 1, "필드 블록에 있다고 적힌 필드 {f} 의 tf 가 0 이다");
                }
            }
            code >> shift
        };
        if self.first {
            self.doc = gap;
            self.first = false;
        } else {
            ensure!(gap >= 1, "필드 블록의 docid 간격이 0 이다");
            self.doc = self.doc.checked_add(gap).context("docid 가 넘친다")?;
        }
        Ok(Some((self.doc, tfs)))
    }
}

/// 위치 블록 읽개.
pub struct PositionReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl PositionReader<'_> {
    /// 다음 위치. `last` 는 같은 문서의 앞 위치(문서의 첫 위치면 `None`).
    #[inline]
    pub fn next_position(&mut self, last: Option<u32>) -> Result<u32> {
        let value = vbyte::decode(self.bytes, &mut self.pos)?;
        match last {
            None => Ok(value),
            Some(last) => {
                ensure!(value >= 1, "위치 간격이 0 이다");
                last.checked_add(value).context("위치가 넘친다")
            }
        }
    }

    /// 지금까지 읽은 바이트 수.
    pub fn consumed(&self) -> usize {
        self.pos
    }
}

/// 헤더만 읽는다(체크섬은 확인하지 않는다). 판 1·2 모두.
pub fn read_header(path: &Path) -> Result<Header> {
    use std::io::Read;
    let mut head = Vec::with_capacity(HEADER_LEN_FIELDS);
    File::open(path)
        .and_then(|f| f.take(HEADER_LEN_FIELDS as u64).read_to_end(&mut head))
        .with_context(|| format!("{} 의 헤더를 읽지 못했다", path.display()))?;
    ensure!(
        head.len() >= HEADER_LEN,
        "{} 의 헤더를 읽지 못했다(파일이 {} 바이트뿐이다)",
        path.display(),
        head.len()
    );
    Header::parse(&head)
}

/// 헤더의 fingerprint 를 기대값과 대조한다.
pub fn ensure_header(header: &Header, arm: Arm, analysis: &[u8; 32]) -> Result<()> {
    if header.arm != arm {
        bail!(
            "색인의 arm 이 {} 다({} 를 기대했다)",
            header.arm.name(),
            arm.name()
        );
    }
    ensure!(
        &header.analysis == analysis,
        "색인의 분석 fingerprint {} 가 지금 분석기 {} 와 다르다 — 색인을 다시 만들어라",
        hex(&header.analysis),
        hex(analysis)
    );
    Ok(())
}

/// 헤더의 layout 과 layout fingerprint 를 기대값과 대조한다. `single` 은 판 1 색인을 기대한다.
pub fn ensure_layout(header: &Header, layout: Layout) -> Result<()> {
    match &header.fields {
        None => ensure!(
            layout == Layout::Single,
            "색인이 판 {}(layout single)이다({} 를 기대했다)",
            header.version,
            layout.name()
        ),
        Some(fields) => {
            ensure!(
                fields.layout == layout,
                "색인의 layout 이 {} 다({} 를 기대했다)",
                fields.layout.name(),
                layout.name()
            );
            let now = layout.fingerprint();
            ensure!(
                fields.fingerprint == now,
                "색인의 layout fingerprint {} 가 지금 규칙 {} 와 다르다 — 색인을 다시 만들어라",
                hex(&fields.fingerprint),
                hex(&now)
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::Arm;

    fn token(text: &str, position: u32) -> Token {
        Token {
            text: text.to_owned(),
            position,
        }
    }

    #[test]
    fn batches_follow_the_byte_budget() {
        let cut = |lens: &[usize], budget| batches(lens.iter().copied(), budget);
        assert_eq!(cut(&[], 10), Vec::<std::ops::Range<usize>>::new());
        assert_eq!(cut(&[3, 3, 3, 3], 6), [0..2, 2..4]);
        assert_eq!(cut(&[3, 3, 3, 3], 7), [0..2, 2..4]);
        assert_eq!(
            cut(&[20, 1, 1], 6),
            [0..1, 1..3],
            "예산보다 큰 문서는 혼자 배치"
        );
        assert_eq!(cut(&[1, 1, 1], 1), [0..1, 1..2, 2..3]);
        assert_eq!(cut(&[0, 0, 5], 1), [0..2, 2..3]);
    }

    /// 배치 예산을 아주 작게 주든 크게 주든 색인 바이트가 같다(두 arm, 스레드 1·3).
    #[test]
    fn batch_budget_does_not_change_the_bytes() {
        let docs: Vec<(String, String)> = (0..40)
            .map(|i| {
                (
                    format!("d{i:02}"),
                    format!(
                        "문서 {i} 검색 엔진 rust {} 형태소 분석",
                        "낱말 ".repeat(i % 7)
                    ),
                )
            })
            .collect();
        for arm in [Arm::Ws, Arm::M] {
            let analyzer = Analyzer::new(arm).unwrap();
            let build = |budget: usize, threads: usize| {
                let mut builder = Builder::new(&analyzer, threads)
                    .unwrap()
                    .with_batch_bytes(budget);
                builder.add(&docs).unwrap();
                builder.to_bytes().unwrap().0
            };
            let reference = build(usize::MAX, 1);
            for (budget, threads) in [(1, 1), (1, 3), (50, 3), (BATCH_BYTES, 3)] {
                assert!(
                    build(budget, threads) == reference,
                    "{arm:?} {budget} {threads}"
                );
            }
        }
    }

    /// 문서 더하기가 도중에 실패하면(같은 단어에 같은 위치) 빌더는 쓰기·더하기를 거부한다.
    #[test]
    fn failed_add_poisons_the_builder() {
        let analyzer = Analyzer::new(Arm::Ws).unwrap();
        let mut builder = Builder::new(&analyzer, 1).unwrap();
        builder.add(&[("d0", "a b")]).unwrap();
        assert!(!builder.poisoned);
        let broken = [token("a", 0), token("z", 1), token("z", 1)];
        let error = builder.add_tokens("d1", "a z z", &broken).unwrap_err();
        assert!(error.to_string().contains("같은 위치"), "{error}");
        assert!(builder.poisoned);
        let error = builder.add(&[("d2", "c")]).unwrap_err();
        assert!(error.to_string().contains("반쯤"), "{error}");
        let error = builder.to_bytes().unwrap_err();
        assert!(error.to_string().contains("반쯤"), "{error}");

        let mut builder = Builder::new(&analyzer, 1).unwrap();
        builder.add_tokens("d1", "a z z", &broken).unwrap_err();
        let dir = std::env::temp_dir().join(format!("hapax-core-poison-{}", std::process::id()));
        let path = dir.join("x.idx");
        let error = builder.write(&path).unwrap_err();
        assert!(error.to_string().contains("반쯤"), "{error}");
        assert!(!dir.exists(), "거부하면 아무것도 만들지 않는다");
    }
}
