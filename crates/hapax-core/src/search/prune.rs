//! 가지치기 검색: 전략([`Strategy`])과 DAAT MaxScore(Turtle & Flood 1995).
//!
//! 결과는 전수 TAAT 와 (docid, 순위, 점수 비트)까지 같다. 최종 점수는 TAAT 와 같은 함수·같은 입력·같은 순서로
//! 내고([`final_score`]), 상한은 자를지 가를 때만 쓴다([`super::bounds`]).
//!
//! # 알고리즘
//!
//! 1. **단어 상한**: 질의 단어(사전에 있는 것, 질의 순서)마다 상한 c 를 낸다.
//!    - df > B(블록 표가 있다): [`super::bounds::Bounds::corner`]`(w, 단어 max tf, 단어 min dl)`.
//!    - df ≤ B(블록 표가 없다): 목록을 한 번 다 풀어 [`super::bounds::Bounds::exact_max`] 로 실제 최댓값을 낸다. 푼
//!      목록은 그대로 커서 버퍼로 쓴다(두 번 디코드하지 않는다).
//! 2. **경계**: 단어를 c 오름차순으로 놓고 앞에서부터 누적 P_i = ((0.0 + c_σ0) + c_σ1) + … + c_σi 를 둔다.
//!    `upper(P_i) ≤ θ` 인 가장 긴 앞쪽 σ0..σi 가 비필수, 나머지가 필수다. θ 가 오를 때마다 경계를 다시 잡는다
//!    (뒤로만 간다). 모두 비필수가 되면 끝낸다.
//! 3. **후보**: 필수 커서의 최소 docid d. 비필수 목록에만 있는 문서는 후보가 되지 않는다(잘린다).
//! 4. **후보 채점**: 필수 커서가 d 에 있으면 몫을 질의 순서 칸 `slot[q]` 에 넣고 알려진 합 `known` 에 더한 뒤 다음
//!    포스팅으로 간다. 비필수를 상한 큰 것부터(σ_{e−1}, …, σ0) 돈다. σ_j 를 찾아가기 **전에**
//!    `upper(known + P_j) ≤ θ` 면 d 를 버린다. 아니면 σ_j 커서를 d 로 찾아가고, 있으면 몫을 칸에 넣고 `known` 에
//!    더한다.
//! 5. **최종 점수**: 버리지 않은 d 는 모든 단어가 판정된 상태다. 칸을 질의 순서로 0.0 부터 더한 값([`final_score`])
//!    하나만 점수로 쓴다. 힙은 [`super::top_k`] 와 같은 규칙이다: 새 문서는 힙이 차기 전이면 넣고, 찬 뒤에는
//!    `rank_cmp(new, worst) == Less` 일 때만 넣는다.
//! 6. **문턱**: 힙이 k 개 찬 뒤에만 θ = [`Threshold::Daat`]`(힙의 최저 점수)` 를 만든다.
//!
//! 커서는 블록 표로 찾아간다: 표를 앞으로 훑어 last ≥ target 인 첫 블록만 디코드한다(블록 버퍼). 블록 최댓값으로
//! 자르는 것은 하지 않는다(블록 MaxScore, PR 4 — 꽂을 자리는 [`Cursor::advance_block`] 와 비필수 루프다).
//!
//! # 정리의 가정을 지키는 자리
//!
//! `proofs/Hapax/Float.lean` 의 `score_le_upper_f64` 가 "최종 점수 ≤ upper(상한 합)" 을, `proofs/Hapax/Ranking.lean`
//! 의 `prune_daat` 가 "`ub ≤ θ` 면 잘라도 top-k 가 같다" 를 준다. 가정과 그것을 지키는 코드:
//!
//! | 가정 | 지키는 자리 |
//! |---|---|
//! | 상한 재료가 최종 점수의 재료와 같다 | [`super::Searcher::bounds`] 로만 얻는다. 가중치는 [`super::Bm25::weight`] 하나, norm 은 검색기의 `norms` |
//! | 음이 아닌 잎의 덧셈만(뺄셈 없음) | `P_i` 는 0.0 부터 c 를 더하기만 한다. 비교값은 `known + P_j` 이고 `known` 도 0.0 부터 몫을 더하기만 한다 |
//! | 문서에 있는 단어마다 잎 하나(`sum_dom` 의 `Forall₂`), 단어마다 잎 하나 이하 | 비교 `upper(known + P_j)` 에서 d 에 있는 단어는 셋 중 하나다: 필수(d 의 실제 몫이 `known` 의 잎), 이미 찾아간 비필수(있으면 실제 몫이 `known` 의 잎), 남은 비필수 σ0..σj(c 가 `P_j` 의 잎). 이 셋은 서로 겹치지 않는다. 경계 비교 `upper(P_i)` 로 잘리는 문서는 단어가 모두 σ0..σi 라 c 잎이 모두 있다 |
//! | 덧셈 수 + 지수 ≤ 1040 (`rho_pow_le_margin`) | 질의 단어 n ≤ [`super::bounds::MAX_PRUNE_TERMS`](넘으면 전수, [`Fallback::Terms`]). 최종 점수의 덧셈 ≤ n, `upper(known + P_j)` 의 잎은 0.0 두 개 + 단어 잎 ≤ n 이라 덧셈 ≤ n + 1. e ≤ 5(BM25+). 1024 + 1 + 5 = 1030 ≤ 1040 |
//! | 최종 점수는 질의 순서로 0.0 부터 | [`final_score`] 하나. 비교에 쓴 `known` 은 점수로 쓰지 않는다 |
//! | `hS`·`hθ`: 힙이 k 개, θ ≤ 힙의 최저 점수 | 힙이 k 개 찬 뒤에만 θ = 힙의 최저 점수(실제 최종 점수)로 [`Threshold::Daat`] 를 만든다. θ 는 오르기만 하므로 예전 θ 로 잡은 경계도 지금 힙에서 성립한다 |
//! | `hbefore`(`prune_daat` 의 `≤`): 힙의 문서가 모두 잘리는 문서보다 docid 가 작다 | 후보는 docid 오름차순이다. 후보 d 를 버릴 때 힙의 문서는 모두 d 앞에서 나왔다. 경계로 잘리는 문서는 지금 후보 뒤의 docid 다 |
//! | θ 는 유한 | 실제 최종 점수(유한한 양수). [`Threshold::prunes`] 는 유한하지 않은 θ 로 자르지 않는다 |
//! | FMA 없음(A3) | `mul_add` 를 쓰지 않는다 |
//!
//! 밖에서 온 θ([`Threshold::External`])는 쓰지 않는다.
//!
//! # 셈과 감시
//!
//! - `counters` 기능: [`Counts`] 를 센다(디코드한 포스팅, 계산한 몫, 끝까지 채점한 문서, 찾아가기, 읽은 블록 표 항목
//!   등). 끄면 셈 코드가 컴파일되지 않는다.
//! - `bound-audit` 기능: [`Audit`] 를 센다. 순회와 따로 전수 TAAT 점수를 내어, 맞은 문서 모두(끝까지 채점한 문서·
//!   버린 후보·후보가 되지 못한 문서)에서 실제 최종 점수 ≤ 그 문서를 판정한 `Upper` 인지, 질의 단어의 모든 포스팅에서
//!   몫 ≤ `upper(c)` 인지, 끝까지 채점한 문서의 [`final_score`] 비트가 TAAT 점수 비트와 같은지 본다. 셈에는 들어가지
//!   않는다.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use anyhow::{Context, Result};
use serde::Serialize;

use super::bounds::{Threshold, upper};
use super::{Bm25, Hit, Ranked, Searcher, TOP_K_RESERVE, rank_cmp};
use crate::index::{BlockReader, TermPostings};

/// `counters` 기능을 켜고 빌드했는가([`SearchStats::counts`] 를 채우는가).
pub const COUNTERS: bool = cfg!(feature = "counters");

/// `bound-audit` 기능을 켜고 빌드했는가([`SearchStats::audit`] 를 채우는가).
pub const BOUND_AUDIT: bool = cfg!(feature = "bound-audit");

/// 검색 전략. 어느 전략이든 결과는 (docid, 순위, 점수 비트)까지 같다. 전략은 속도만 바꾼다.
///
/// 가지칠 수 없으면 전략과 상관없이 전수로 답한다([`Fallback`]): 판 1·2 색인(블록 표 없음), `with_lengths` 검색기,
/// BM25F·BM25F+, 묶은 질의 단어가 [`super::bounds::MAX_PRUNE_TERMS`] 를 넘는 질의.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Strategy {
    /// 전수 TAAT(기본).
    #[default]
    Exhaustive,
    /// 가지칠 수 있으면 늘 MaxScore.
    MaxScore,
    /// 설계 1.5 의 자동 규칙: 가지칠 수 있고 질의의 Σdf(사전에 있는 질의 단어의 df 합)가 `min_postings` 이상이면
    /// MaxScore, 아니면 전수. `min_postings`(T)는 지연 측정으로 고른다. 0 이면 [`Strategy::MaxScore`] 와 같다.
    Auto { min_postings: u64 },
}

impl Strategy {
    /// T = 0 의 [`Strategy::Auto`].
    pub const AUTO: Self = Self::Auto { min_postings: 0 };

    /// `exhaustive`·`maxscore`·`auto`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Exhaustive => "exhaustive",
            Self::MaxScore => "maxscore",
            Self::Auto { .. } => "auto",
        }
    }
}

/// 한 질의를 실제로 답한 길.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Route {
    /// DAAT MaxScore.
    MaxScore,
    /// 전수 TAAT 와 그 까닭.
    Exhaustive(Fallback),
}

impl Route {
    /// `maxscore` 또는 `exhaustive-<까닭>`.
    pub fn name(self) -> &'static str {
        match self {
            Self::MaxScore => "maxscore",
            Self::Exhaustive(fallback) => fallback.name(),
        }
    }
}

/// 전수로 답한 까닭.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Fallback {
    /// 전략이 [`Strategy::Exhaustive`] 다.
    Requested,
    /// 판 1·2 색인이다(블록 표가 없다).
    Format,
    /// `with_lengths` 로 만든 검색기다: norm 이 바꾼 길이의 것이라 블록 표의 min dl 로 낸 꼭짓점이 상한이 아니다.
    Lengths,
    /// 상한이 없는 채점이다: BM25F·BM25F+, 또는 정리 밖의 매개변수·avgdl([`super::Searcher::bounds`] 가 `None`).
    Scorer,
    /// 묶은 질의 단어가 [`super::bounds::MAX_PRUNE_TERMS`] 를 넘는다(여유 2⁻⁴⁰ 이 덮지 못한다).
    Terms,
    /// [`Strategy::Auto`] 에서 Σdf 가 문턱 T 보다 작다.
    Postings,
}

impl Fallback {
    pub fn name(self) -> &'static str {
        match self {
            Self::Requested => "exhaustive-requested",
            Self::Format => "exhaustive-format",
            Self::Lengths => "exhaustive-lengths",
            Self::Scorer => "exhaustive-scorer",
            Self::Terms => "exhaustive-terms",
            Self::Postings => "exhaustive-postings",
        }
    }
}

/// 장비와 무관한 셈(`counters` 기능). 전수 길이면 디코드·몫 = Σdf, 후보·끝까지 채점 = 맞은 문서 수다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct Counts {
    /// 사전에 있는 질의 단어 수(묶은 뒤)
    pub terms: u64,
    /// 질의의 Σdf(사전에 있는 질의 단어의 df 합) — 전수가 디코드·채점하는 포스팅 수
    pub postings: u64,
    /// 디코드한 포스팅. 찾아가기는 목표 블록을 통째로 디코드한다(블록 버퍼)
    pub decoded: u64,
    /// 커서가 지난 포스팅: 커서가 머문 자리마다 하나. 블록을 목표 자리까지만 풀었다면 디코드했을 수이고, 설계 모의
    /// 도구의 `decoded` 와 같은 정의다. `decoded − scanned` 가 블록을 통째로 풀어 더 디코드한 몫이다
    pub scanned: u64,
    /// 후보를 채점하며 계산한 몫
    pub scored: u64,
    /// 짧은 목록(df ≤ B)의 실제 최댓값 상한을 내며 계산한 몫
    pub bound_scored: u64,
    /// 후보로 고른 문서
    pub candidates: u64,
    /// 끝까지 채점한 문서(힙과 견준 문서)
    pub evaluated: u64,
    /// 비필수 커서를 앞으로 옮긴 찾아가기
    pub seeks: u64,
    /// 읽은 블록 표 항목
    pub table_entries: u64,
    /// 디코드한 블록
    pub blocks: u64,
}

/// 상한 감시(`bound-audit` 기능). 위반은 모두 0 이어야 한다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct Audit {
    /// 감시한 문서(맞은 문서 모두: 끝까지 채점한 문서, 버린 후보, 후보가 되지 못한 문서)
    pub docs: u64,
    /// 감시한 포스팅(질의 단어 목록 전부)
    pub postings: u64,
    /// 실제 최종 점수 > 그 문서를 판정한 `Upper`(끝까지 채점한 문서는 마지막으로 견준 `Upper`, 버린 후보는 버린
    /// `Upper`, 후보가 되지 못한 문서는 그때 경계의 `upper(P_{e−1})`)
    pub doc_violations: u64,
    /// 몫 > `upper(단어 상한)`
    pub term_violations: u64,
    /// 끝까지 채점한 문서의 [`final_score`] 비트 ≠ 전수 TAAT 점수 비트
    pub score_mismatches: u64,
}

impl Audit {
    /// 위반의 합.
    pub fn violations(&self) -> u64 {
        self.doc_violations + self.term_violations + self.score_mismatches
    }
}

/// 마지막 검색의 길과 셈([`super::Searcher::last_stats`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SearchStats {
    pub route: Route,
    /// `counters` 기능을 켰을 때만 채운다([`COUNTERS`]).
    pub counts: Counts,
    /// `bound-audit` 기능을 켰을 때만 채운다([`BOUND_AUDIT`]).
    pub audit: Audit,
}

impl SearchStats {
    pub(super) fn new(route: Route) -> Self {
        Self {
            route,
            counts: Counts::default(),
            audit: Audit::default(),
        }
    }
}

impl Default for SearchStats {
    fn default() -> Self {
        Self::new(Route::Exhaustive(Fallback::Requested))
    }
}

/// 질의 순서 칸을 0.0 부터 차례로 더한 최종 점수. 칸이 0.0 이면 그 단어가 문서에 없다(몫은 늘 양수다)는 뜻이라
/// 건너뛴다. TAAT 누적(`*acc += score`, 질의 순서)과 같은 함수([`super::Scorer::term_score`])·같은 입력·같은 순서라
/// 점수 비트가 같다. 가지치기 비교에 쓴 부분합은 점수로 쓰지 않는다 — 점수를 만드는 곳은 여기 하나다.
#[inline]
fn final_score(slots: &[f64]) -> f64 {
    let mut score = 0.0f64;
    for &s in slots {
        if s != 0.0 {
            score += s;
        }
    }
    score
}

/// 커서가 끝났다는 표지. docid 는 N ≤ 2³¹ 보다 작다.
const END: u32 = u32::MAX;

/// 질의 단어 하나의 커서. 블록 표가 있으면(df > B) 블록 하나를 버퍼에 풀고, 없으면 목록 전부를 버퍼에 푼다.
struct Cursor<'i> {
    /// 질의 순서 칸 번호
    slot: usize,
    /// 최종 점수와 같은 가중치([`Bm25::weight`])
    weight: f64,
    /// 단어 상한 c(꼭짓점 또는 실제 최댓값)
    bound: f64,
    postings: TermPostings<'i>,
    /// 블록 표 읽개(df > B). `None` 이면 버퍼가 목록 전부다.
    table: Option<BlockReader<'i>>,
    /// 버퍼의 docid(오름차순)·tf
    docs: Vec<u32>,
    tfs: Vec<u32>,
    /// 버퍼 안 지금 자리
    pos: usize,
    /// 지금 docid(`docs[pos]`). 끝나면 [`END`].
    doc: u32,
}

impl Cursor<'_> {
    #[inline]
    fn tf(&self) -> u32 {
        self.tfs[self.pos]
    }

    /// 짧은 목록(블록 표 없음)을 다 풀어 버퍼에 둔다.
    fn load_all(&mut self, counts: &mut Counts) -> Result<()> {
        self.docs.clear();
        self.tfs.clear();
        let mut reader = self.postings.docs();
        while let Some((doc, tf)) = reader.next_doc()? {
            self.docs.push(doc);
            self.tfs.push(tf);
        }
        count!(counts, decoded, self.docs.len());
        count!(counts, scanned, usize::from(!self.docs.is_empty()));
        self.pos = 0;
        self.doc = self.docs.first().copied().unwrap_or(END);
        Ok(())
    }

    /// 다음 포스팅으로 간다(필수 커서).
    #[inline]
    fn next(&mut self, counts: &mut Counts) -> Result<()> {
        self.pos += 1;
        match self.docs.get(self.pos) {
            Some(&doc) => {
                count!(counts, scanned, 1);
                self.doc = doc;
                Ok(())
            }
            None => self.advance_block(self.doc.saturating_add(1), counts),
        }
    }

    /// docid ≥ `target` 인 첫 포스팅으로 간다(비필수 커서). 이미 거기 있으면 그대로다.
    #[inline]
    fn seek(&mut self, target: u32, counts: &mut Counts) -> Result<()> {
        if self.doc >= target {
            return Ok(());
        }
        count!(counts, seeks, 1);
        if self.docs.last().is_some_and(|&last| target <= last) {
            // 버퍼 안에 있다(doc < target ≤ 버퍼의 마지막 docid 라 자리가 있다).
            let step = self.docs[self.pos..].partition_point(|&d| d < target);
            count!(counts, scanned, step);
            self.pos += step;
            self.doc = self.docs[self.pos];
            return Ok(());
        }
        self.advance_block(target, counts)
    }

    /// 버퍼를 다 썼거나 `target` 이 버퍼 뒤다. 블록 표를 앞으로 훑어 last ≥ `target` 인 첫 블록**만** 디코드하고 그
    /// 안의 docid ≥ `target` 인 첫 자리로 간다. 표가 없거나(짧은 목록) 다 읽었으면 끝이다.
    ///
    /// 블록 MaxScore(PR 4)는 여기서 블록 상한(`Block` 의 max tf·min dl 꼭짓점)을 읽어 블록을 통째로 건너뛴다.
    fn advance_block(&mut self, target: u32, counts: &mut Counts) -> Result<()> {
        if let Some(table) = self.table.as_mut() {
            while let Some(block) = table.next_block()? {
                count!(counts, table_entries, 1);
                if block.last < target {
                    continue;
                }
                let mut reader = self.postings.block_docs(&block)?;
                self.docs.clear();
                self.tfs.clear();
                while let Some((doc, tf)) = reader.next_doc()? {
                    self.docs.push(doc);
                    self.tfs.push(tf);
                }
                count!(counts, blocks, 1);
                count!(counts, decoded, self.docs.len());
                self.pos = self.docs.partition_point(|&d| d < target);
                if let Some(&doc) = self.docs.get(self.pos) {
                    count!(counts, scanned, self.pos + 1);
                    self.doc = doc;
                    return Ok(());
                }
                // 표의 last 가 블록의 실제 마지막 docid 보다 크다(체크섬을 다시 맞춘 위조 표). 다음 블록으로 간다.
                // 결과는 틀릴 수 있지만 커서는 앞으로만 간다(같은 문서를 두 번 내지 않는다).
            }
        }
        self.pos = self.docs.len();
        self.doc = END;
        Ok(())
    }
}

/// 가지치기 순회의 버퍼. 질의 사이에 다시 쓴다.
#[derive(Default)]
pub(super) struct Scratch<'i> {
    /// 질의 순서의 커서(칸 번호 = 자리)
    cursors: Vec<Cursor<'i>>,
    /// 다시 쓸 커서 버퍼(docid, tf)
    pool: Vec<(Vec<u32>, Vec<u32>)>,
    /// 커서 번호를 상한 오름차순으로
    order: Vec<usize>,
    /// `order` 순 상한의 앞쪽 누적 P_i
    prefix: Vec<f64>,
    /// 질의 순서 칸(후보 하나의 몫)
    slots: Vec<f64>,
    heap: BinaryHeap<Ranked>,
    #[cfg(feature = "bound-audit")]
    audit: AuditScratch,
}

impl Scratch<'_> {
    /// 커서 버퍼를 돌려놓고 힙을 비운다.
    fn recycle(&mut self) {
        for cursor in self.cursors.drain(..) {
            let (mut docs, mut tfs) = (cursor.docs, cursor.tfs);
            docs.clear();
            tfs.clear();
            self.pool.push((docs, tfs));
        }
        self.heap.clear();
    }
}

/// 상한 감시의 버퍼(`bound-audit`).
#[cfg(feature = "bound-audit")]
#[derive(Default)]
struct AuditScratch {
    /// 문서마다 전수 TAAT 점수(N 칸)
    acc: Vec<f64>,
    touched: Vec<u32>,
    /// (후보 docid, 그 후보를 고를 때의 경계 e = 비필수 단어 수)
    seen: Vec<(u32, usize)>,
}

impl<'i> Searcher<'i> {
    /// MaxScore 로 상위 `k` 개를 낸다. 디스패치([`super::Searcher::search`])가 가지칠 수 있는 경우만 부른다.
    pub(super) fn maxscore(
        &mut self,
        lists: &[(u32, TermPostings<'i>)],
        k: usize,
    ) -> Result<Vec<Hit>> {
        let mut scratch = std::mem::take(&mut self.scratch);
        let mut stats = self.stats;
        let result = self.run_maxscore(&mut scratch, &mut stats, lists, k);
        scratch.recycle();
        self.scratch = scratch;
        self.stats = stats;
        result
    }

    fn run_maxscore(
        &self,
        s: &mut Scratch<'i>,
        stats: &mut SearchStats,
        lists: &[(u32, TermPostings<'i>)],
        k: usize,
    ) -> Result<Vec<Hit>> {
        if k == 0 || lists.is_empty() {
            return Ok(Vec::new());
        }
        // 상한의 재료는 이 검색기의 채점·avgdl·norms 다(디스패치가 `Some` 을 확인했다).
        let bounds = self
            .bounds()
            .context("가지치기 상한이 없다(디스패치가 전수로 보냈어야 한다)")?;
        let counts = &mut stats.counts;
        let n_docs = self.index.num_docs();
        let cursors = &mut s.cursors;

        // 1. 커서와 단어 상한(질의 순서). 가중치는 TAAT 와 같은 `Bm25::weight(c_t, N, df)` 하나다.
        for (slot, &(count, postings)) in lists.iter().enumerate() {
            let weight = Bm25::weight(count, n_docs, postings.df);
            let (docs, tfs) = s.pool.pop().unwrap_or_default();
            let mut cursor = Cursor {
                slot,
                weight,
                bound: 0.0,
                postings,
                table: None,
                docs,
                tfs,
                pos: 0,
                doc: END,
            };
            match postings.blocks()? {
                Some(table) => {
                    // 단어 전체의 (max tf, min dl) 꼭짓점: 목록의 모든 포스팅에서 T ≥ tf, M_dl ≤ dl 이다(블록 표는
                    // 믿는다 — `check_invariants` 가 같음으로 본다). 꼭짓점 값 자체는 몫의 상한이 아니고
                    // `upper(c)` 가 덮는다(`flTerm_le_corner`·`flTermPlus_le_corner`, e = 4·5).
                    cursor.bound = bounds.corner(weight, table.max_tf(), table.min_dl());
                    cursor.table = Some(table.blocks());
                    cursor.advance_block(0, counts)?;
                }
                None => {
                    // 짧은 목록: 다 풀고 실제 최댓값(최종 점수의 몫과 같은 비트)을 상한으로 쓴다. 푼 목록이 커서
                    // 버퍼다.
                    cursor.load_all(counts)?;
                    count!(counts, bound_scored, cursor.docs.len());
                    cursor.bound = bounds.exact_max(
                        weight,
                        cursor.docs.iter().copied().zip(cursor.tfs.iter().copied()),
                    )?;
                }
            }
            cursors.push(cursor);
        }
        let n = cursors.len();

        // 2. 상한 오름차순 순서와 앞쪽 누적 P_i = ((0.0 + c_σ0) + …) + c_σi. 음이 아닌 잎의 덧셈만 쓴다(정리 밖의
        //    뺄셈 꼴 "전체 − 처리한 것" 은 쓰지 않는다). 잎: 0.0 하나 + 단어마다 c 하나.
        let order = &mut s.order;
        order.clear();
        order.extend(0..n);
        order.sort_unstable_by(|&a, &b| {
            cursors[a]
                .bound
                .total_cmp(&cursors[b].bound)
                .then(a.cmp(&b))
        });
        let prefix = &mut s.prefix;
        prefix.clear();
        let mut sum = 0.0f64;
        for &i in order.iter() {
            sum += cursors[i].bound;
            prefix.push(sum);
        }
        let slots = &mut s.slots;
        slots.clear();
        slots.resize(n, 0.0);
        let heap = &mut s.heap;
        heap.clear();
        heap.reserve(k.min(TOP_K_RESERVE).saturating_add(1));

        #[cfg(feature = "bound-audit")]
        let audit = &mut s.audit;
        #[cfg(feature = "bound-audit")]
        self.audit_lists(cursors, audit, &mut stats.audit)?;

        // 3. DAAT. θ 는 힙이 k 개 찬 뒤에만 있다. `first_essential` = 비필수 단어 수(order[..e] 가 비필수).
        let mut theta: Option<Threshold> = None;
        let mut first_essential = 0usize;
        loop {
            // 후보: 필수 커서의 최소 docid. 지난 후보보다 크다(필수 커서는 후보를 지나면 다음으로 간다).
            let mut d = END;
            for &i in &order[first_essential..] {
                d = d.min(cursors[i].doc);
            }
            if d == END {
                break;
            }
            count!(counts, candidates, 1);
            #[cfg(feature = "bound-audit")]
            audit.seen.push((d, first_essential));
            // 최종 점수와 같은 norm(검색기가 미리 계산한 값).
            let norm = *self
                .norms
                .get(d as usize)
                .context("포스팅의 docid 가 N 을 넘는다")?;

            // 필수 몫: 칸에 넣고 `known`(0.0 부터 몫만 더한 합, 비교에만 쓴다)에 더한다.
            let mut known = 0.0f64;
            for &i in &order[first_essential..] {
                let cursor = &mut cursors[i];
                if cursor.doc == d {
                    let score = self.scorer.term_score(cursor.weight, cursor.tf(), norm);
                    count!(counts, scored, 1);
                    slots[cursor.slot] = score;
                    known += score;
                    cursor.next(counts)?;
                }
            }

            // 비필수: 상한 큰 것부터. 찾아가기 전마다 `upper(known + P_j) ≤ θ` 면 d 를 버린다
            // (`score_le_upper_f64` → `prune_daat`, 힙의 문서는 모두 d 보다 docid 가 작다).
            // 상한 감시: 이 후보를 마지막으로 판정한 `Upper`.
            #[cfg(feature = "bound-audit")]
            let mut compared: Option<super::bounds::Upper> = None;
            let mut pruned = false;
            for j in (0..first_essential).rev() {
                let ub = upper(known + prefix[j]);
                #[cfg(feature = "bound-audit")]
                {
                    compared = Some(ub);
                }
                if theta.is_some_and(|theta| theta.prunes(ub)) {
                    pruned = true;
                    break;
                }
                let cursor = &mut cursors[order[j]];
                cursor.seek(d, counts)?;
                if cursor.doc == d {
                    let score = self.scorer.term_score(cursor.weight, cursor.tf(), norm);
                    count!(counts, scored, 1);
                    slots[cursor.slot] = score;
                    known += score;
                }
            }

            if pruned {
                #[cfg(feature = "bound-audit")]
                if let Some(ub) = compared {
                    // 버린 후보의 실제 점수 ≤ 버린 `Upper`.
                    let exact = audit.acc[d as usize];
                    stats.audit.docs += 1;
                    stats.audit.doc_violations += u64::from(exact > ub.get());
                }
            } else {
                // 모든 단어가 판정됐다: 필수는 커서가 d 를 지났고, 비필수는 모두 d 로 찾아갔다.
                let score = final_score(slots);
                count!(counts, evaluated, 1);
                #[cfg(feature = "bound-audit")]
                {
                    let exact = audit.acc[d as usize];
                    stats.audit.docs += 1;
                    stats.audit.score_mismatches += u64::from(score.to_bits() != exact.to_bits());
                    if let Some(ub) = compared {
                        stats.audit.doc_violations += u64::from(score > ub.get());
                    }
                }
                let hit = Hit { doc: d, score };
                // 힙은 `top_k` 와 같은 규칙이다.
                let changed = if heap.len() < k {
                    heap.push(Ranked(hit));
                    true
                } else if let Some(mut worst) = heap.peek_mut()
                    && rank_cmp(&hit, &worst.0) == Ordering::Less
                {
                    *worst = Ranked(hit);
                    true
                } else {
                    false
                };
                if changed
                    && heap.len() == k
                    && let Some(worst) = heap.peek()
                {
                    // 힙이 k 개 찬 뒤에만 θ 를 만든다. θ = 힙의 최저 점수(실제 최종 점수, 유한). 힙의 문서는 모두
                    // 지금 후보 이하의 docid 이고 앞으로의 후보는 더 크다 → `Daat`(`prune_daat`, `≤`).
                    let t = Threshold::Daat(worst.0.score);
                    theta = Some(t);
                    // θ 가 올랐다: 경계를 다시 잡는다. `upper(P_e) ≤ θ` 면 σ0..σe 만 가진 문서는 top-k 에 들 수
                    // 없다(잎: 0.0 + c 들, 그 문서의 단어마다 c 하나).
                    while first_essential < n && t.prunes(upper(prefix[first_essential])) {
                        first_essential += 1;
                    }
                }
            }
            slots.fill(0.0);
            if first_essential == n {
                // 모두 비필수: 남은 문서는 모두 `upper(P_{n−1}) ≤ θ` 로 잘린다.
                break;
            }
        }

        #[cfg(feature = "bound-audit")]
        self.audit_skipped(audit, prefix, first_essential, &mut stats.audit);

        let mut hits: Vec<Hit> = heap.drain().map(|ranked| ranked.0).collect();
        hits.sort_unstable_by(rank_cmp);
        Ok(hits)
    }

    /// 상한 감시 1: 질의 단어 목록을 모두 풀어 (a) 모든 포스팅의 몫 ≤ `upper(c)` 를 보고 (b) 전수 TAAT 점수(질의 순서
    /// 누적)를 `audit.acc` 에 채운다. 셈에는 넣지 않는다.
    #[cfg(feature = "bound-audit")]
    fn audit_lists(
        &self,
        cursors: &[Cursor<'i>],
        audit: &mut AuditScratch,
        out: &mut Audit,
    ) -> Result<()> {
        let n = self.index.num_docs() as usize;
        if audit.acc.len() != n {
            audit.acc = vec![0.0; n];
        }
        for &doc in &audit.touched {
            audit.acc[doc as usize] = 0.0;
        }
        audit.touched.clear();
        audit.seen.clear();
        // `cursors` 는 질의 순서다(칸 번호 = 자리).
        for cursor in cursors {
            let ub = upper(cursor.bound).get();
            let mut reader = cursor.postings.docs();
            while let Some((doc, tf)) = reader.next_doc()? {
                let norm = *self
                    .norms
                    .get(doc as usize)
                    .context("포스팅의 docid 가 N 을 넘는다")?;
                let score = self.scorer.term_score(cursor.weight, tf, norm);
                out.postings += 1;
                out.term_violations += u64::from(score > ub);
                let acc = &mut audit.acc[doc as usize];
                if *acc == 0.0 {
                    audit.touched.push(doc);
                }
                *acc += score;
            }
        }
        Ok(())
    }

    /// 상한 감시 2: 후보가 되지 못한 문서. 그 docid 를 지난 뒤 처음 고른 후보 때(없으면 끝났을 때)의 경계 e 로
    /// 잘렸으므로 실제 점수 ≤ `upper(P_{e−1})` 여야 한다(e = 0 이면 모든 단어가 필수라 그런 문서가 없어야 한다).
    #[cfg(feature = "bound-audit")]
    fn audit_skipped(
        &self,
        audit: &mut AuditScratch,
        prefix: &[f64],
        last_essential: usize,
        out: &mut Audit,
    ) {
        audit.touched.sort_unstable();
        let mut next = 0;
        for &doc in &audit.touched {
            while next < audit.seen.len() && audit.seen[next].0 < doc {
                next += 1;
            }
            if audit.seen.get(next).is_some_and(|&(d, _)| d == doc) {
                continue;
            }
            let e = audit.seen.get(next).map_or(last_essential, |&(_, e)| e);
            let exact = audit.acc[doc as usize];
            out.docs += 1;
            out.doc_violations += u64::from(e == 0 || exact > upper(prefix[e - 1]).get());
        }
    }
}
