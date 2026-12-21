//! 가지치기 상한: 단어·블록의 꼭짓점 상한(BM25·BM25+), 짧은 목록의 실제 최댓값, 여유를 건 비교값 [`upper`],
//! 문턱 [`Threshold`].
//!
//! 아직 검색 경로([`super::Searcher::search`])는 이 모듈을 부르지 않는다. DAAT 가지치기(MaxScore·블록 MaxScore)가
//! 쓴다. 최종 점수는 가지치기를 해도 지금 TAAT 와 같은 함수·같은 입력·같은 순서(질의 단어가 처음 나온 순서,
//! 0.0 부터)로 낸다. 상한은 자를지 가를 때만 쓴다.
//!
//! # 왜 여유가 필요한가
//!
//! 상한이 f64 최종 점수보다 작으면 순위에 들 문서를 자른다. 어긋나는 곳은 둘이다.
//!
//! 1. **단어 몫**: 꼭짓점 (max tf, min dl)은 서로 다른 문서에서 올 수 있고, f64 몫은 tf 에 단조가 아니다(나눗셈의
//!    분자·분모가 함께 반올림된다). 예: k1 0.9, b 0.4, 같은 dl 에서 tf 10⁹ 의 몫이 tf 10⁹ + 1 의 몫보다 끝자리
//!    하나 크다(시험 `corner_alone_can_undercut_and_upper_covers`).
//! 2. **합**: 가지치기 비교는 "필수 부분합 + 비필수 상한 누적"처럼 질의 순서가 아닌 순서·모양으로 더한다. 순서가
//!    다른 두 f64 합 사이에는 단조성이 없다(시험 `order_changes_sum_and_upper_covers`).
//!
//! 그래서 아무 순서·아무 모양으로 더한 상한 합 B 에 여유 `1 + 2⁻⁴⁰` 을 곱한 [`upper`]`(B)` 만 문턱과 견준다.
//! 이 값이 최종 점수 이상이라는 것은 `proofs/Hapax/Float.lean` 의 정리가 반올림 모형 아래에서 보인다.
//!
//! | 정리 | 코드 |
//! |---|---|
//! | `Rnd.flTerm_le_corner`(ρ⁴)·`Rnd.flTermPlus_le_corner`(ρ⁵) | [`Bounds::corner`] 가 같은 함수 `term_score(w, T, norm(M_dl))` 로 낸다 |
//! | `flNorm_mono` | min dl 의 norm ≤ 블록 안 모든 문서의 norm. 반올림의 단조성만 써서 실제 f64 반올림(서브노멀 포함)에 선다 |
//! | `STree.fl_le`·`fl_ge`, `Rnd.flSum_le` | 상한 합은 아무 나무 꼴, 최종 점수는 0.0 부터의 왼쪽 접기 |
//! | `score_le_upper_f64`(`rho_pow_le_margin`), `margin_suffices` | 최종 점수 ≤ [`upper`]`(B)`. [`MARGIN`]·[`MAX_PRUNE_TERMS`] |
//!
//! 모형의 가정(`proofs/README.md` "실수와 f64"):
//! - (A1) 정상 범위의 음 아닌 결과에서 상대 오차 ≤ 2⁻⁵³, (A2) 반올림은 단조.
//! - (A3) 쓴 순서대로 계산하고 FMA 로 합치지 않는다. **`mul_add` 를 쓰지 않는다.** clippy 의 `suboptimal_flops`
//!   같은 제안이 `a * b + c` 를 `mul_add` 로 바꾸라고 해도 받지 않는다 — 비트가 바뀌고 모형이 깨진다. Rust 는
//!   `mul_add` 를 부르지 않으면 곱셈과 덧셈을 합치지 않는다(시험 `term_score_bits_follow_written_order`).
//! - (A4) 상한 사슬(단어 몫·합·[`upper`])의 값에 서브노멀·넘침이 없다. [`super::Bm25::MAX_K1`]·
//!   [`super::Bm25Plus::MAX_DELTA`]·N < 2³¹·tf ≥ 1 이 준다. 몫은 1.08e−19 이상 1.81e17 이하다. 아래 끝은 가장
//!   작은 idf(df = N = 2³¹ − 1 에서 ≈ 0.5/N ≈ 2.33e−10)와 가장 작은 괄호 안 q(tf 1, k1 = MAX_K1, b 1, dl/avgdl = N
//!   에서 (k1 + 1)/(1 + k1·N) ≈ 1/N ≈ 4.66e−10)의 곱이고, 위 끝은 가장 큰 가중치(질의에 u32::MAX 번, df 1)와
//!   k1 + 1 + δ 의 곱이다(시험 `a4_chain_is_normal_at_extremes`). 서브노멀이 생길 수 있는 곳은 norm 계산
//!   안뿐이다: b 가 서브노멀이면 `b * (dl / avgdl)`, k1 이 서브노멀이면 norm 자체. norm 에는 단조성만 쓴다
//!   (`flNorm_mono` 는 아무 단조 함수에 대해 선다).
//!
//! 정상 범위에서는 f64 반올림이고 그 밖에서는 항등인 함수는 단조이고 `Rnd 2⁻⁵³` 다. (A4) 아래에서 사슬의 값은
//! 모두 정상 범위라 그 값들에서 f64 반올림과 같다. 이것이 모형의 정리를 이 코드의 f64 값에 잇는다.
//!
//! # 문턱
//!
//! 순서 규칙은 점수 내림차순, 동점은 docid 오름차순이다([`super::rank_cmp`]). 자르는 비교는 θ 가 어디서 왔는지로
//! 정한다([`Threshold`]). 힙이 k 개 차기 전에는 자르지 않는다(θ 를 만들지 않는다). θ 가 유한하지 않으면(±∞·NaN)
//! 자르지 않는다.
//!
//! # 가지치기 검색이 지킬 것
//!
//! 아래는 `score_le_upper_f64`·`prune_daat`·`prune_strict` 의 가정이다. 가지치기 검색(MaxScore·블록 MaxScore)은
//! 이것을 모두 지키고, 지키는 자리에 정리 이름을 주석으로 단다.
//!
//! 1. **상한의 재료**: [`Bounds`] 는 [`super::Searcher::bounds`] 로만 얻는다. 채점·avgdl·norms 가 최종 점수를 내는
//!    검색기의 것이다. `None`(`with_lengths`, BM25F, 범위 밖 매개변수·avgdl)이면 전수로 답한다. 가중치는 최종
//!    점수와 같은 [`super::Bm25::weight`]`(count, N, df)` 값 하나를 쓴다.
//! 2. **블록 꼭짓점**: [`Bounds::corner`] 에 넣는 (max tf, min dl) 은 블록 안 **모든** 포스팅에서 T ≥ tf,
//!    M_dl ≤ dl 이어야 한다(색인 판 3 의 `check_invariants` 는 블록 표의 값이 블록의 max tf·min dl 과 **같은지** 본다).
//!    문서 d 의 상한에는 d 가 든 블록의 것을 쓴다. 커서가 이미 지난 블록이나 아직 닿지 않은 블록의 것은 쓰지 않는다.
//! 3. **덧셈만**: 상한 합은 음이 아닌 잎의 덧셈으로만 만든다. "전체 상한 − 처리한 단어 상한" 같은 뺄셈 꼴은
//!    정리 밖이다.
//! 4. **잎**: 문서에 있는 질의 단어는 모두 상한 나무에 자기 잎이 하나씩 있다(`sum_dom` 의 `Forall₂`). 잎은 단어마다
//!    하나 이하이고, 실제 몫·꼭짓점 상한·실제 최댓값([`Bounds::exact_max`]) 가운데 하나다.
//! 5. **셈**: 덧셈 수 + 지수 ≤ 1040(`score_le_upper_f64`, `rho_pow_le_margin`). n 은 최종 점수의 덧셈 수(문서에
//!    있는 단어 수, 0.0 + x 포함)와 상한 나무의 덧셈 수(잎 수 − 1) 가운데 큰 것, e 는 BM25 4·BM25+ 5 다. **0.0 에서
//!    시작하는 부분합은 그 0.0 도 잎 하나로 센다.** 질의 단어(묶은 뒤)가 [`MAX_PRUNE_TERMS`] 이면 0.0 시작은 BM25
//!    13 개, BM25+ 12 개까지다. 질의 단어가 [`within_margin`] 밖이면 전수로 답한다.
//! 6. **최종 점수**: 질의 순서로 0.0 부터 더한 값 하나만 쓴다(TAAT 와 같은 함수·입력·순서). 비교에 쓴 부분합을
//!    점수로 쓰지 않는다. 꼭짓점 값 자체는 f64 몫의 상한이 아니므로 단어 하나를 감시할 때도 [`upper`]`(c)` 와 견준다.
//! 7. **문턱**: 힙이 k 개 찬 뒤에만 [`Threshold`] 를 만든다. θ 는 유한하다. [`Threshold::Daat`] 는 힙의 문서가
//!    모두 후보(또는 건너뛸 범위의 첫 docid)보다 docid 가 작을 때만 쓴다(docid 오름차순 순회의 힙). 그 밖의 θ 는
//!    [`Threshold::External`] 이고 그 출처 조건을 지킨다.
//! 8. **FMA 없음**: `mul_add` 를 쓰지 않는다(A3).

use anyhow::{Context, Result};

use super::{Bm25, Bm25Plus, Scorer};

/// 상한 합에 곱하는 여유의 상대값 2⁻⁴⁰ ≈ 9.09e−13.
///
/// Lean 정리 둘이 이 값을 준다.
/// - `Hapax.rho_pow_le_margin`: 덧셈 수 + 지수 N ≤ 1040 이면 `((1 + 2⁻⁵³)/(1 − 2⁻⁵³))^N ≤ (1 + 2⁻⁴⁰)·(1 − 2⁻⁵³)`.
///   `Hapax.score_le_upper_f64` 가 이것을 바로 써서(가정 n + e ≤ 1040) 최종 점수 ≤ [`upper`]`(B)` 를 준다.
/// - `Hapax.margin_suffices`: 그 따름으로, 질의 단어 n ≤ 1024([`MAX_PRUNE_TERMS`])·단어 몫의 ρ 지수 e ≤ 16 이면 같은
///   부등식이다.
///
/// e 는 BM25 4, BM25+ 5 다(`Rnd.flTerm_le_corner`·`Rnd.flTermPlus_le_corner`).
pub const MARGIN: f64 = 1.0 / 1_099_511_627_776.0; // 2^40

/// 여유를 걸어 가지치기할 수 있는 질의 단어 수의 상한. 이보다 많으면 전수 TAAT 로 답한다([`within_margin`]).
///
/// Lean `Hapax.margin_suffices`(n ≤ 1024). 셈은 `Hapax.score_le_upper_f64` 의 n 이다: 최종 점수의 덧셈 수(문서에
/// 있는 단어 수, 0.0 + x 포함)와 상한 합의 덧셈 수(잎 수 − 1)가 모두 n 이하이고 n + e ≤ 1040 이어야 한다. 상한 합의
/// 잎은 단어마다 하나 이하로 둔다(0.0 에서 시작하는 부분합은 그 0.0 도 잎 하나로 센다).
pub const MAX_PRUNE_TERMS: usize = 1024;

/// `1 + 2⁻⁴⁰`. f64 로 정확히 나타난다.
const FACTOR: f64 = 1.0 + MARGIN;

/// 질의 단어(같은 단어를 묶은 뒤) `terms` 개를 여유 [`MARGIN`] 으로 가지치기할 수 있는가. 1,025 개 이상이면
/// `false` 다 — 그 질의는 전수로 답한다.
#[inline]
pub fn within_margin(terms: usize) -> bool {
    terms <= MAX_PRUNE_TERMS
}

/// 여유를 건 상한. [`upper`] 로만 만든다. [`Threshold::prunes`] 가 이 값만 받으므로, 여유를 걸지 않은 합을 문턱과
/// 견주는 코드는 쓸 수 없다.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct Upper(f64);

impl Upper {
    /// f64 값(상한 감시·셈 출력용).
    #[inline]
    pub fn get(self) -> f64 {
        self.0
    }
}

/// 상한 합 `sum`(아무 순서·아무 모양으로 더한 f64)에 `1 + 2⁻⁴⁰` 을 곱한다. 가지치기 비교는 모두 이 값으로 한다:
/// 단어 상한 누적, 필수 부분합 + 남은 상한, 블록 상한 합.
///
/// 곱셈 한 번이다(Lean `R.r (B * margin)`). `mul_add` 로 바꾸지 않는다.
#[inline]
pub fn upper(sum: f64) -> Upper {
    Upper(sum * FACTOR)
}

/// 자르는 문턱 θ. 어디서 온 θ 인지가 비교 연산을 정한다(Lean `Hapax.prune_daat`·`Hapax.prune_strict`).
///
/// 둘 다 θ 는 이미 본 k 개 문서의 실제 최종 점수의 최저값 이하여야 한다. 힙이 k 개 차기 전에는 만들지 않는다.
/// θ 가 유한하지 않으면(±∞·NaN) [`Threshold::prunes`] 는 자르지 않는다.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Threshold {
    /// 이 DAAT 순회(docid 오름차순)의 힙이 k 개 찬 뒤의 최저 점수. 자르는 문서는 힙의 모든 문서보다 docid 가
    /// 크다. 그래서 동점이어도 힙의 문서가 앞서고 `ub ≤ θ` 로 자른다(`prune_daat`).
    Daat(f64),
    /// 순회 밖에서 온 θ. `prune_strict` 의 가정 `hθ : ∀ a ∈ S, θ ≤ s a` 는 **같은 점수 함수 s** 의 값 k 개를
    /// 요구한다. 그래서 θ 는 같은 채점·같은 통계(N·df·avgdl)로 같은 문서 집합에서 낸 실제 최종 점수 k 개의 최저값
    /// 이하여야 한다.
    /// - 되는 것: 미리 채운 θ(위 조건으로 낸 점수에서), 같은 전역 통계로 돈 다른 세그먼트·오버레이.
    /// - 안 되는 것: RRF 의 다른 팔, 다른 말뭉치. 분석기·색인·통계가 달라 점수의 단위가 다르다 — 그 θ 와 견주면
    ///   이 팔의 상위 k 를 통째로 자를 수 있다.
    ///
    /// θ 를 만든 문서의 docid 가 더 작다는 보장이 없어 `ub < θ` 로만 자른다(`prune_strict`.
    /// `prune_nonstrict_unsafe` 가 `≤` 의 반례다).
    External(f64),
}

impl Threshold {
    /// θ 의 값.
    #[inline]
    pub fn theta(self) -> f64 {
        match self {
            Self::Daat(theta) | Self::External(theta) => theta,
        }
    }

    /// 상한이 `ub` 인 문서(또는 범위)를 잘라도 되는가. `Daat` 는 `ub ≤ θ`, `External` 은 `ub < θ` 다.
    ///
    /// θ 가 유한할 때만 자른다. +∞(예: "θ 없음" 표지로 쓴 값, 넘친 θ)로 자르면 결과가 조용히 비므로 자르지 않는
    /// 쪽으로 무너지게 한다. NaN 이 끼어도 자르지 않는다.
    #[inline]
    pub fn prunes(self, ub: Upper) -> bool {
        match self {
            Self::Daat(theta) => theta.is_finite() && ub.0 <= theta,
            Self::External(theta) => theta.is_finite() && ub.0 < theta,
        }
    }
}

/// BM25·BM25+ 의 단어·블록 상한. 엔진과 같은 [`Scorer`] 함수로 계산한다 — 새 식을 쓰지 않는다.
///
/// [`super::Searcher::bounds`] 로만 얻는다. 채점·avgdl·문서마다 norm 이 그 검색기의 것이다. 그래서 꼭짓점의 norm
/// (min dl 로 계산)과 최종 점수의 norm(검색기가 미리 계산)이 같은 함수·같은 avgdl·같은 길이에서 나온다(Lean
/// `flTerm_le_corner` 의 `M ≤ n` 을 `flNorm_mono` 가 주는 조건). BM25F 와 `with_lengths` 검색기에는 없다.
#[derive(Clone, Copy)]
pub struct Bounds<'s> {
    scorer: Scorer,
    avgdl: f64,
    /// 검색기가 미리 계산한 문서마다 norm(docid 순)
    norms: &'s [f64],
}

impl std::fmt::Debug for Bounds<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bounds")
            .field("scorer", &self.scorer)
            .field("avgdl", &self.avgdl)
            .field("docs", &self.norms.len())
            .finish()
    }
}

impl<'s> Bounds<'s> {
    /// crate 안에서만 만든다([`super::Searcher::bounds`]). `avgdl`·`norms` 는 그 검색기가 norm 을 계산한 값과 그
    /// 결과다.
    ///
    /// 정리의 가정(0 ≤ k1, 0 ≤ b, 0 ≤ δ, avgdl > 0, (A4))을 다시 확인한다. 다음이면 `None` 이다.
    /// - BM25F·BM25F+
    /// - (k1, b) 가 [`Bm25::new`] 가 받지 않는 값(`Bm25` 의 필드는 pub 이라 `new` 를 건너뛸 수 있다)
    /// - BM25+ 의 δ 가 [`Bm25Plus::new`] 가 받지 않는 값
    /// - avgdl 이 유한한 양수가 아니다. avgdl 0 이면 norm 이 ∞ 로 넘쳐 꼭짓점이 0 이 되고, 그러면 모든 θ 에서
    ///   자른다(NaN 처럼 "자르지 않음" 으로 무너지지 않는다).
    pub(crate) fn new(scorer: Scorer, avgdl: f64, norms: &'s [f64]) -> Option<Self> {
        let bm25 = scorer.bm25()?;
        Bm25::new(bm25.k1, bm25.b).ok()?;
        if let Some(delta) = scorer.delta() {
            Bm25Plus::new(bm25, delta).ok()?;
        }
        (avgdl.is_finite() && avgdl > 0.0).then_some(Self {
            scorer,
            avgdl,
            norms,
        })
    }

    pub fn scorer(&self) -> Scorer {
        self.scorer
    }

    pub fn avgdl(&self) -> f64 {
        self.avgdl
    }

    /// 꼭짓점 상한 `c = term_score(w, T, norm(M_dl, avgdl))`. `(max_tf, min_dl)` 은 단어 전체 또는 블록 하나의
    /// 값이다(모듈 문서 "가지치기 검색이 지킬 것" 2). `weight` 는 엔진과 같은 값([`Bm25::weight`], 질의당 한 번)이다.
    ///
    /// 이 값 자체는 f64 몫의 상한이 아니다(위 "왜 여유가 필요한가" 1). 블록 안 문서의 몫 s 는 실수로
    /// `s ≤ ρ⁴·c`(BM25+ 는 ρ⁵)이고, 여유는 [`upper`] 가 합 쪽과 함께 덮는다. 단어 하나만 볼 때(상한 감시)도
    /// `s ≤ upper(c)` 다(`score_le_upper_f64` 의 n = 1).
    #[inline]
    pub fn corner(&self, weight: f64, max_tf: u32, min_dl: u32) -> f64 {
        self.scorer
            .term_score(weight, max_tf, self.scorer.norm(min_dl, self.avgdl))
    }

    /// 짧은 목록(df ≤ B, 블록 표가 없는 단어)의 상한: 포스팅 `(doc, tf)` 마다 검색기가 미리 계산한 그 문서의 norm
    /// 으로 엔진과 같은 함수를 불러 낸 실제 f64 몫의 최댓값. 최종 점수의 몫과 비트가 같아 단어 쪽 여유가 필요 없다
    /// (합 쪽 여유는 [`upper`] 가 그대로 건다). 빈 목록이면 0.0. docid 가 문서 수를 넘으면 오류다(깨진 색인).
    pub fn exact_max(
        &self,
        weight: f64,
        postings: impl IntoIterator<Item = (u32, u32)>,
    ) -> Result<f64> {
        let mut max = 0.0f64;
        for (doc, tf) in postings {
            let norm = *self
                .norms
                .get(doc as usize)
                .context("포스팅의 docid 가 N 을 넘는다")?;
            max = max.max(self.scorer.term_score(weight, tf, norm));
        }
        Ok(max)
    }
}

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    use proptest::prelude::*;
    use proptest::sample::select;

    use super::*;
    use crate::analysis::{Analyzer, Arm};
    use crate::fields::Layout;
    use crate::index::{Builder, Index, build_bytes};
    use crate::search::{Bm25F, Hit, Searcher, top_k};

    /// 적대 매개변수(설계 2.5). b 의 서브노멀은 가장 작은 것과 정상 범위 바로 아래 것. k1·δ 도 가장 작은
    /// 서브노멀(5e−324)을 넣는다 — 둘 다 `Bm25::new`·`Bm25Plus::new` 가 받는 값이다.
    const K1S: [f64; 6] = [0.0, 5e-324, 1e-20, 1e-3, 0.9, 1e6];
    const BS: [f64; 5] = [0.0, 5e-324, f64::MIN_POSITIVE / 2.0, 0.4, 1.0];
    const DELTAS: [f64; 4] = [0.0, 5e-324, 1.0, 1e6];

    fn scorer(k1: f64, b: f64, delta: Option<f64>) -> Scorer {
        let bm25 = Bm25::new(k1, b).unwrap();
        match delta {
            None => bm25.into(),
            Some(delta) => Bm25Plus::new(bm25, delta).unwrap().into(),
        }
    }

    /// 모든 적대 채점: k1 6 × b 5 × (BM25 + BM25+ δ 4) = 150.
    fn all_scorers() -> Vec<Scorer> {
        let mut out = Vec::new();
        for k1 in K1S {
            for b in BS {
                out.push(scorer(k1, b, None));
                for delta in DELTAS {
                    out.push(scorer(k1, b, Some(delta)));
                }
            }
        }
        out
    }

    fn scorer_strategy() -> impl Strategy<Value = Scorer> {
        (
            select(K1S.to_vec()),
            select(BS.to_vec()),
            prop::option::of(select(DELTAS.to_vec())),
        )
            .prop_map(|(k1, b, delta)| scorer(k1, b, delta))
    }

    /// 작은 tf, 보통 tf, f64 몫이 tf 에 단조가 아닌 큰 tf(약 7×10⁷ 부터)를 섞는다.
    fn tf_strategy() -> impl Strategy<Value = u32> {
        prop_oneof![1u32..=8, 1u32..=100_000, 70_000_000u32..=u32::MAX]
    }

    fn avgdl_strategy() -> impl Strategy<Value = f64> {
        prop_oneof![0.25f64..4.0, 4.0f64..1e4, 1e4f64..1e9]
    }

    /// 엔진의 가중치 `c_t · idf`: 가장 작은 것(idf ≈ 2.3e−10)부터 질의에 u32::MAX 번 나온 드문 단어까지.
    fn weight_strategy() -> impl Strategy<Value = f64> {
        (prop_oneof![1u32..=4, 1u32..=u32::MAX], 1u32..(1u32 << 31))
            .prop_flat_map(|(count, n)| (Just(count), Just(n), 1..=n))
            .prop_map(|(count, n, df)| Bm25::weight(count, n, df))
    }

    /// 블록 하나의 (tf, dl). 절반쯤은 같은 dl(동점)이다.
    fn block_strategy() -> impl Strategy<Value = Vec<(u32, u32)>> {
        (
            1u32..=200_000,
            prop::collection::vec((tf_strategy(), prop::option::of(1u32..=u32::MAX)), 1..40),
        )
            .prop_map(|(common, postings)| {
                postings
                    .into_iter()
                    .map(|(tf, dl)| (tf, dl.unwrap_or(common)))
                    .collect()
            })
    }

    /// 블록의 문서(docid = 블록 안 자리)마다 검색기처럼 norm 을 미리 계산한다.
    fn block_norms(scorer: Scorer, avgdl: f64, block: &[(u32, u32)]) -> Vec<f64> {
        block
            .iter()
            .map(|&(_, dl)| scorer.norm(dl, avgdl))
            .collect()
    }

    /// 블록의 `(doc, tf)` 열(docid = 블록 안 자리).
    fn block_postings(block: &[(u32, u32)]) -> impl Iterator<Item = (u32, u32)> + '_ {
        block
            .iter()
            .enumerate()
            .map(|(doc, &(tf, _))| (doc as u32, tf))
    }

    /// 블록 안 모든 문서의 몫이 `upper(꼭짓점)` 이하이고, min dl 의 norm 이 모든 문서의 norm 이하이며
    /// (`flNorm_mono`), 실제 최댓값이 모든 몫 이상인지 본다.
    fn check_block(
        scorer: Scorer,
        avgdl: f64,
        weight: f64,
        block: &[(u32, u32)],
    ) -> Result<(), TestCaseError> {
        let norms = block_norms(scorer, avgdl, block);
        let bounds = Bounds::new(scorer, avgdl, &norms).unwrap();
        let max_tf = block.iter().map(|p| p.0).max().unwrap();
        let min_dl = block.iter().map(|p| p.1).min().unwrap();
        let corner = bounds.corner(weight, max_tf, min_dl);
        let min_norm = scorer.norm(min_dl, avgdl);
        let ub = upper(corner).get();
        prop_assert!(corner.is_finite() && corner > 0.0, "꼭짓점 {corner}");
        let exact = bounds.exact_max(weight, block_postings(block)).unwrap();
        let mut hit_exact = false;
        for (&(tf, _), &norm) in block.iter().zip(&norms) {
            prop_assert!(min_norm <= norm, "norm 단조: {min_norm} > {norm}");
            let s = scorer.term_score(weight, tf, norm);
            prop_assert!(s.is_finite() && s > 0.0, "몫 {s}");
            prop_assert!(
                s <= ub,
                "{scorer:?} w {weight} tf {tf} norm {norm}: 몫 {s} > upper(꼭짓점) {ub}"
            );
            prop_assert!(s <= exact, "몫 {s} > 실제 최댓값 {exact}");
            hit_exact |= s.to_bits() == exact.to_bits();
        }
        prop_assert!(hit_exact, "실제 최댓값 {exact} 이 블록의 몫이 아니다");
        Ok(())
    }

    /// 잎을 `keys` 순으로 섞고 `merges` 대로 이웃 둘을 더해 하나가 남을 때까지 줄인다. 이렇게 하면 아무 순서·아무
    /// 이진 나무 꼴의 f64 합이 나온다.
    fn tree_sum(leaves: &[f64], keys: &[u64], merges: &[usize]) -> f64 {
        let mut order: Vec<usize> = (0..leaves.len()).collect();
        order.sort_by_key(|&i| keys[i % keys.len()].wrapping_add(i as u64));
        let mut items: Vec<f64> = order.iter().map(|&i| leaves[i]).collect();
        let mut step = 0;
        while items.len() > 1 {
            let at = merges[step % merges.len()] % (items.len() - 1);
            items[at] += items[at + 1];
            items.remove(at + 1);
            step += 1;
        }
        items[0]
    }

    /// 질의 순서 왼쪽 접기(엔진의 최종 점수).
    fn query_order(scores: &[f64]) -> f64 {
        scores.iter().fold(0.0, |acc, &s| acc + s)
    }

    /// 단어 하나의 경우: 질의 단어 q 에 대해 블록(목표 문서 d 를 포함할 수도)과 상한 종류.
    #[derive(Debug, Clone)]
    struct TermCase {
        weight: f64,
        block: Vec<(u32, u32)>,
        /// d 에서의 tf. `None` 이면 d 에 없다.
        target_tf: Option<u32>,
        /// 상한 잎의 종류: 0 실제 몫, 1 꼭짓점, 2 실제 최댓값, 3 잎 없음(d 에 없을 때만)
        kind: u8,
    }

    fn term_case_strategy() -> impl Strategy<Value = TermCase> {
        (
            weight_strategy(),
            block_strategy(),
            prop::option::of(tf_strategy()),
            0u8..4,
        )
            .prop_map(|(weight, block, target_tf, kind)| TermCase {
                weight,
                block,
                target_tf,
                kind,
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]

        /// 설계 2.5 적대 매개변수: 블록 안 모든 실제 몫 ≤ upper(블록 꼭짓점 상한). 큰 tf·같은 dl 문서를 섞는다.
        #[test]
        fn bounds_corner_covers_adversarial_blocks(
            scorer in scorer_strategy(),
            avgdl in avgdl_strategy(),
            weight in weight_strategy(),
            block in block_strategy(),
        ) {
            check_block(scorer, avgdl, weight, &block)?;
        }

        /// 문서 d 의 최종 점수(질의 순서, 0.0 부터) ≤ upper(아무 순서·아무 나무 꼴의 상한 합). 잎은 단어마다 실제 몫·
        /// 꼭짓점 상한·실제 최댓값 가운데 하나이고, 0.0 잎(0.0 에서 시작한 부분합)을 0–2 개 섞는다.
        #[test]
        fn bounds_query_order_score_le_upper_of_any_tree(
            scorer in scorer_strategy(),
            avgdl in avgdl_strategy(),
            target_dl in prop_oneof![1u32..=64, 1u32..=u32::MAX],
            terms in prop::collection::vec(term_case_strategy(), 1..16),
            zeros in 0usize..=2,
            keys in prop::collection::vec(any::<u64>(), 1..24),
            merges in prop::collection::vec(any::<usize>(), 1..24),
        ) {
            let target_norm = scorer.norm(target_dl, avgdl);
            let mut present = Vec::new();
            let mut leaves = vec![0.0; zeros];
            for term in &terms {
                let mut block = term.block.clone();
                if let Some(tf) = term.target_tf {
                    block.push((tf, target_dl));
                }
                let norms = block_norms(scorer, avgdl, &block);
                let bounds = Bounds::new(scorer, avgdl, &norms).unwrap();
                let max_tf = block.iter().map(|p| p.0).max().unwrap();
                let min_dl = block.iter().map(|p| p.1).min().unwrap();
                let corner = bounds.corner(term.weight, max_tf, min_dl);
                let exact = bounds.exact_max(term.weight, block_postings(&block)).unwrap();
                match term.target_tf {
                    Some(tf) => {
                        let s = scorer.term_score(term.weight, tf, target_norm);
                        present.push(s);
                        leaves.push(match term.kind {
                            0 => s,
                            1 => corner,
                            _ => exact,
                        });
                    }
                    None => match term.kind {
                        3 => {}
                        1 => leaves.push(corner),
                        _ => leaves.push(exact),
                    },
                }
            }
            prop_assume!(!leaves.is_empty());
            let score = query_order(&present);
            let bound = tree_sum(&leaves, &keys, &merges);
            let ub = upper(bound);
            prop_assert!(
                score <= ub.get(),
                "{scorer:?}: 최종 점수 {score} > upper(상한 합 {bound}) {}",
                ub.get()
            );
            // DAAT 문턱이 그 점수와 같아도(동점) 자르지 않는다 — 상한이 점수 이상이라 `ub ≤ θ` 가 되려면 θ ≥ 점수다.
            if score > 0.0 {
                prop_assert!(!Threshold::External(score).prunes(ub));
            }
        }

        /// norm 은 dl 에 단조다(Lean `Rnd.flNorm_mono`). b 가 서브노멀이어도.
        #[test]
        fn bounds_norm_is_monotone_in_dl(
            k1 in select(K1S.to_vec()),
            b in select(BS.to_vec()),
            avgdl in avgdl_strategy(),
            a in any::<u32>(),
            c in any::<u32>(),
        ) {
            let params = Bm25::new(k1, b).unwrap();
            let (lo, hi) = (a.min(c), a.max(c));
            prop_assert!(params.norm(lo, avgdl) <= params.norm(hi, avgdl));
        }

        /// 문턱의 비교 연산을 상위 k 와 견준다(Lean `prune_strict`·`prune_daat`). 점수는 작은 집합에서 뽑아 동점을
        /// 일부러 만든다. S 는 이미 본 k 개 이상, θ 는 S 의 최저 점수, ub 는 d 의 점수 이상의 값이다.
        /// - `External` 로 자르면 d 는 상위 k 가 아니다(S 의 docid 가 무엇이든).
        /// - S 의 docid 가 모두 d 보다 작으면 `Daat` 로 잘라도 d 는 상위 k 가 아니다.
        #[test]
        fn bounds_threshold_matches_top_k(
            scores in prop::collection::vec(select(vec![1.0f64, 2.0, 3.0]), 2..10),
            seen_mask in any::<u16>(),
            k in 1usize..5,
            d in 0usize..10,
            slack in select(vec![0.0f64, 0.5, 1.0]),
        ) {
            let n = scores.len();
            let d = d % n;
            let seen: Vec<usize> = (0..n).filter(|&a| a != d && seen_mask & (1 << a) != 0).collect();
            prop_assume!(seen.len() >= k);
            let theta = seen.iter().map(|&a| scores[a]).fold(f64::INFINITY, f64::min);
            let ub = Upper(scores[d] + slack);
            let hits: Vec<Hit> = scores.iter().enumerate().map(|(doc, &score)| Hit { doc: doc as u32, score }).collect();
            let in_top = top_k(hits, k).iter().any(|h| h.doc as usize == d);
            if Threshold::External(theta).prunes(ub) {
                prop_assert!(!in_top, "External 로 잘랐는데 d 가 상위 {k} 다");
            }
            if seen.iter().all(|&a| a < d) && Threshold::Daat(theta).prunes(ub) {
                prop_assert!(!in_top, "Daat(본 문서가 모두 d 앞)로 잘랐는데 d 가 상위 {k} 다");
            }
        }
    }

    /// 적대 매개변수의 모든 조합(채점 100)을 고정 블록으로 돈다. 블록에는 tf 비단조 구간(10⁹ 근처)·같은 dl·tf
    /// u32::MAX·dl u32::MAX 를 넣는다.
    #[test]
    fn bounds_corner_covers_every_adversarial_combination() {
        let blocks: [&[(u32, u32)]; 5] = [
            &[(1_000_000_000, 3), (1_000_000_001, 3)],
            &[(1, 7), (2, 7), (3, 7), (u32::MAX, 7)],
            &[(5, 1), (5, 1), (5, 1)],
            &[
                (1, u32::MAX),
                (u32::MAX, 1),
                (70_640_911, 3),
                (70_640_912, 3),
            ],
            &[(3, 20), (1, 20), (2, 400), (9, 13)],
        ];
        let weights = [
            Bm25::weight(1, (1 << 31) - 1, (1 << 31) - 1),
            Bm25::weight(1, 1_000_000, 1234),
            Bm25::weight(u32::MAX, (1 << 31) - 1, 1),
        ];
        for scorer in all_scorers() {
            for avgdl in [0.25, 37.25, 1e9] {
                for weight in weights {
                    for block in blocks {
                        check_block(scorer, avgdl, weight, block).unwrap();
                    }
                }
            }
        }
    }

    /// 꼭짓점 하나로는 f64 몫을 덮지 못할 수 있다(tf 비단조): 같은 dl 에서 tf 10⁹ 의 몫이 tf 10⁹ + 1 로 계산한 꼭짓점
    /// 보다 크다. `upper(꼭짓점)` 은 덮는다. 가중치는 엔진이 N 10⁶, df 1234 에서 내는 값이다.
    #[test]
    fn corner_alone_can_undercut_and_upper_covers() {
        let bm25 = Bm25::new(0.9, 0.4).unwrap();
        let bounds = Bounds::new(bm25.into(), 37.25, &[]).unwrap();
        let weight = 6.69709024917854;
        let norm = bm25.norm(3, 37.25);
        let s = bm25.term_score(weight, 1_000_000_000, norm);
        let corner = bounds.corner(weight, 1_000_000_001, 3);
        assert_eq!(s, 12.724471466199088);
        assert_eq!(corner, 12.724471466199086);
        assert!(s > corner, "tf 비단조 예가 사라졌다");
        assert!(s <= upper(corner).get());
    }

    /// 순서 시험: (a + b) + c ≠ a + (b + c) 인 실제 몫 셋. 질의 순서로 더한 최종 점수가 다른 순서로 더한 상한 합보다
    /// 크다. 그 합을 그대로 문턱과 견주면(θ = 그 합, 동점 경쟁 문서) 순위에 들 문서를 자르고, [`upper`] 로 견주면
    /// 자르지 않는다. 가중치는 N 10⁶ 에서 df 1·4000·333 의 idf 다(`ln` 을 거치지 않게 값으로 적었다).
    #[test]
    fn order_changes_sum_and_upper_covers() {
        let bm25 = Bm25::new(0.9, 0.4).unwrap();
        let norm = bm25.norm(20, 37.25);
        let [a, b, c] = [13.41004644985561, 5.521336925673595, 8.005868692608095]
            .map(|weight| bm25.term_score(weight, 1, norm));
        assert_eq!(
            [a, b, c],
            [14.699853442089841, 6.052390938039939, 8.775890292253354]
        );
        let score = query_order(&[a, b, c]);
        let other = a + (b + c);
        assert_eq!(score, 29.528134672383135);
        assert_eq!(other, 29.528134672383132);
        assert!(
            score > other,
            "질의 순서 합이 다른 순서 합보다 커야 이 시험이 뜻이 있다"
        );
        // 여유 없이 견주면 자른다(틀림): 상한 29.528…132 ≤ θ 인데 실제 점수 29.528…135 > θ 다.
        let theta = Threshold::Daat(other);
        assert!(other <= theta.theta() && score > theta.theta());
        // 여유를 걸면 자르지 않는다.
        assert!(score <= upper(other).get());
        assert!(!theta.prunes(upper(other)));
        // 상한 쪽을 미리 더한 비필수 누적 + 필수 몫 꼴로 더해도 마찬가지다.
        assert!(score <= upper((c + b) + a).get());
        assert!(score <= upper(c + (a + b)).get());
    }

    /// `<` 시험: Lean `prune_nonstrict_unsafe` 의 반례를 옮긴다. 두 문서가 동점이고, 밖에서 온 θ 를 만든 문서(docid
    /// 1)가 자를지 보는 문서(docid 0)보다 docid 가 크다. `≤` 로 자르면 상위 1 에 들 docid 0 을 빠뜨린다. `External`
    /// 은 `<` 라 자르지 않는다. DAAT 순서(힙에 docid 0, 후보 docid 1)면 `≤` 로 잘라도 맞다.
    #[test]
    fn external_threshold_needs_strict_comparison() {
        let ub = upper(3.0);
        let theta = ub.get();
        // 두 문서의 점수가 θ 와 같다. d 의 상한 ub 는 d 의 점수 이상이다(같다).
        let docs = [
            Hit {
                doc: 0,
                score: theta,
            },
            Hit {
                doc: 1,
                score: theta,
            },
        ];
        let top = top_k(docs, 1);
        assert_eq!(top[0].doc, 0, "동점이면 docid 가 작은 문서가 앞선다");
        // 밖에서 온 θ(docid 1 의 점수)로 docid 0 을 볼 때
        assert!(ub.get() <= theta, "`≤` 였다면 잘랐다 — docid 0 을 빠뜨린다");
        assert!(!Threshold::External(theta).prunes(ub));
        // 같은 비교를 `Daat` 로 하면 자른다. 그래서 밖에서 온 θ 에 `Daat` 를 쓰면 틀린다.
        assert!(Threshold::Daat(theta).prunes(ub));
        // DAAT: 힙에 docid 0 이 있고 docid 1 을 볼 때는 `≤` 로 잘라도 맞다(docid 1 은 상위 1 이 아니다).
        assert!(Threshold::Daat(top[0].score).prunes(ub));
        assert!(top.iter().all(|h| h.doc != 1));
        // 엄격히 작은 상한은 둘 다 자른다.
        let below = upper(2.0);
        assert!(Threshold::External(theta).prunes(below) && Threshold::Daat(theta).prunes(below));
        // NaN 이 끼면 자르지 않는다.
        assert!(!Threshold::Daat(f64::NAN).prunes(ub));
        assert!(!Threshold::External(theta).prunes(Upper(f64::NAN)));
    }

    /// θ 가 유한하지 않으면 자르지 않는다. +∞ 로 자르면 모든 유한한 상한이 잘려 결과가 조용히 빈다.
    #[test]
    fn infinite_threshold_never_prunes() {
        let finite = [
            upper(0.0),
            upper(1e-19),
            upper(3.0),
            upper(1.9e20),
            Upper(f64::MAX),
        ];
        for theta in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            for threshold in [Threshold::Daat(theta), Threshold::External(theta)] {
                for ub in finite.into_iter().chain([
                    Upper(f64::INFINITY),
                    Upper(f64::NEG_INFINITY),
                    Upper(f64::NAN),
                ]) {
                    assert!(!threshold.prunes(ub), "{threshold:?} 가 {ub:?} 를 잘랐다");
                }
            }
        }
        // 유한한 θ 는 그대로 자른다(가장 큰 유한 값 포함).
        assert!(Threshold::Daat(f64::MAX).prunes(upper(3.0)));
        assert!(Threshold::External(f64::MAX).prunes(upper(3.0)));
        assert!(Threshold::Daat(3.0).prunes(Upper(f64::NEG_INFINITY)));
    }

    /// FMA 금지(A3): 엔진의 norm·몫이 손으로 쓴 연산 순서(연산마다 `black_box` 로 끊어 합칠 수 없게)의 비트와 같다.
    /// 고정값은 이 연산들이 libm 을 거치지 않아 플랫폼과 상관없다. `mul_add` 로 합친 norm 은 같은 격자에서 비트가
    /// 달라진다 — 엔진이 FMA 를 쓰면 이 시험이 잡는다.
    #[test]
    fn term_score_bits_follow_written_order() {
        let mut fused_differs = 0;
        for (k1, b) in [
            (0.9, 0.4),
            (1.2, 0.75),
            (0.6, 0.3),
            (1e-20, 5e-324),
            (1e6, 1.0),
        ] {
            let bm25 = Bm25::new(k1, b).unwrap();
            for avgdl in [37.25, 3.7, 211.7, 1000.0 / 3.0] {
                for dl in [1u32, 2, 5, 6, 20, 97, 4000, u32::MAX] {
                    let x = f64::from(dl);
                    let norm = {
                        let r = black_box(x / avgdl);
                        let t = black_box(b * r);
                        let c = black_box(1.0 - b);
                        let s = black_box(c + t);
                        black_box(k1 * s)
                    };
                    assert_eq!(bm25.norm(dl, avgdl).to_bits(), norm.to_bits());
                    let fused = k1 * b.mul_add(x / avgdl, 1.0 - b);
                    fused_differs += usize::from(fused.to_bits() != norm.to_bits());
                    for tf in [1u32, 3, 1_000_000_000] {
                        for weight in [6.69709024917854, 2.3e-10] {
                            let t = f64::from(tf);
                            let q = {
                                let a = black_box(k1 + 1.0);
                                let p = black_box(t * a);
                                let d = black_box(t + norm);
                                black_box(p / d)
                            };
                            let bm25_score = black_box(weight * q);
                            assert_eq!(
                                bm25.term_score(weight, tf, norm).to_bits(),
                                bm25_score.to_bits()
                            );
                            for delta in DELTAS {
                                let plus = Bm25Plus::new(bm25, delta).unwrap();
                                let v = black_box(q + delta);
                                let plus_score = black_box(weight * v);
                                assert_eq!(
                                    plus.term_score(weight, tf, norm).to_bits(),
                                    plus_score.to_bits()
                                );
                            }
                        }
                    }
                }
            }
        }
        assert!(
            fused_differs > 0,
            "mul_add 가 비트를 바꾸는 입력이 격자에 있어야 한다"
        );
        // 고정값(IEEE 연산만, libm 없음).
        let bm25 = Bm25::new(0.9, 0.4).unwrap();
        let norm = bm25.norm(20, 37.25);
        assert_eq!(norm, 0.7332885906040268);
        assert_eq!(
            bm25.term_score(6.69709024917854, 3, norm).to_bits(),
            0x4024_7346_1bea_b142
        );
        let plus = Bm25Plus::new(bm25, 1.0).unwrap();
        assert_eq!(
            plus.term_score(6.69709024917854, 3, norm).to_bits(),
            0x4030_ec17_8fa3_edb4
        );
        assert_eq!(
            Bm25::new(1.2, 0.75).unwrap().norm(7, 4.0).to_bits(),
            0x3ffe_0000_0000_0000
        );
    }

    /// (A4) 끝값 격자: 받는 매개변수의 끝에서도 상한 사슬(가중치, k1 + 1, tf·a, tf + norm, q, q + δ, 몫)의 값은 모두
    /// 정상 범위의 양수다. 몫은 1.08e−19 이상 1.81e17 이하이고, 1,025 개 최대 몫의 합에 여유를 건 값도 유한한 정상
    /// 값이다. norm 은 서브노멀·0 일 수 있다(b·k1 서브노멀, k1 0) — 그곳은 단조성만 쓴다.
    #[test]
    fn a4_chain_is_normal_at_extremes() {
        let n_max = (1u32 << 31) - 1;
        let positive_normal = |x: f64| x.is_normal() && x > 0.0;
        let (mut min_score, mut max_score) = (f64::INFINITY, 0.0f64);
        let mut cases = 0usize;
        let mut subnormal_norms = 0usize;
        for k1 in K1S {
            for b in BS {
                let bm25 = Bm25::new(k1, b).unwrap();
                for delta in [None, Some(0.0), Some(5e-324), Some(1.0), Some(1e6)] {
                    for n in [1, 2, 1000, n_max] {
                        // dl / avgdl 의 끝: 한 문서가 모든 토큰을 가질 때 N, 아주 짧은 문서일 때 1/u32::MAX.
                        let max_total = f64::from(u32::MAX);
                        let lengths = [
                            (u32::MAX, max_total / f64::from(n)),
                            (1, max_total),
                            (1, 1.0 / f64::from(n)),
                        ];
                        for (count, df) in [(1, n), (1, 1), (u32::MAX, 1), (u32::MAX, n)] {
                            let weight = Bm25::weight(count, n, df);
                            assert!(positive_normal(weight), "w {weight}");
                            for (dl, avgdl) in lengths {
                                let norm = bm25.norm(dl, avgdl);
                                assert!(norm.is_finite() && norm >= 0.0, "norm {norm}");
                                subnormal_norms += usize::from(norm.is_subnormal());
                                for tf in [1u32, 2, 1_000_000_000, u32::MAX] {
                                    let t = f64::from(tf);
                                    let a = k1 + 1.0;
                                    let p = t * a;
                                    let d = t + norm;
                                    let q = p / d;
                                    let mut chain = vec![a, p, d, q];
                                    let score = match delta {
                                        None => weight * q,
                                        Some(delta) => {
                                            let v = q + delta;
                                            chain.push(v);
                                            weight * v
                                        }
                                    };
                                    chain.push(score);
                                    assert!(
                                        chain.iter().all(|&x| positive_normal(x)),
                                        "k1 {k1} b {b} δ {delta:?} N {n} w {weight} dl {dl} avgdl {avgdl} tf {tf}: {chain:?}"
                                    );
                                    let scorer = match delta {
                                        None => Scorer::from(bm25),
                                        Some(delta) => Bm25Plus::new(bm25, delta).unwrap().into(),
                                    };
                                    assert_eq!(
                                        scorer.term_score(weight, tf, norm).to_bits(),
                                        score.to_bits()
                                    );
                                    min_score = min_score.min(score);
                                    max_score = max_score.max(score);
                                    cases += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 6 * 5 * 5 * 4 * 4 * 3 * 4);
        assert!(subnormal_norms > 0, "서브노멀 norm 이 격자에 있어야 한다");
        assert!(
            (1.08e-19..1.09e-19).contains(&min_score),
            "가장 작은 몫 {min_score}"
        );
        assert!(
            (1.81e17..1.82e17).contains(&max_score),
            "가장 큰 몫 {max_score}"
        );
        let sum = (0..=MAX_PRUNE_TERMS).fold(0.0, |acc, _| acc + max_score);
        let ub = upper(sum).get();
        assert!(
            positive_normal(ub) && ub < 1.87e20,
            "upper(1,025 × 최대) {ub}"
        );
    }

    /// 1,024 단어는 가지치기할 수 있고 1,025 단어는 전수다(Lean `margin_suffices` 의 n ≤ 1024).
    #[test]
    fn bounds_terms_beyond_margin_are_not_prunable() {
        assert!(within_margin(0));
        assert!(within_margin(1));
        assert!(within_margin(MAX_PRUNE_TERMS));
        assert_eq!(MAX_PRUNE_TERMS, 1024);
        assert!(!within_margin(1025));
        assert!(!within_margin(usize::MAX));
    }

    /// 1,024 단어(가지치기 범위의 끝)에서도 질의 순서 합 ≤ upper(다른 순서·모양의 상한 합). 몫은 크기가 크게 다른
    /// 실제 몫을 섞는다.
    #[test]
    fn bounds_upper_covers_max_prunable_terms() {
        let bm25 = Bm25::new(0.9, 0.4).unwrap();
        let bounds = Bounds::new(bm25.into(), 37.25, &[]).unwrap();
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for round in 0..64 {
            let mut scores = Vec::with_capacity(MAX_PRUNE_TERMS);
            let mut leaves = Vec::with_capacity(MAX_PRUNE_TERMS);
            let tfs = [1, 2, 7, 1_000_000_000, 1_000_000_001];
            for i in 0..MAX_PRUNE_TERMS {
                let weight = Bm25::weight(
                    1 + (next() % 3) as u32,
                    1_000_000,
                    1 + (next() % 999_999) as u32,
                );
                let tf = tfs[(next() % 5) as usize];
                let dl = 1 + (next() % 5000) as u32;
                // 같은 블록의 다른 문서 하나: 꼭짓점은 두 문서의 (max tf, min dl) 이다.
                let (other_tf, other_dl) = (tfs[(next() % 5) as usize], 1 + (next() % 5000) as u32);
                let s = bm25.term_score(weight, tf, bm25.norm(dl, 37.25));
                scores.push(s);
                // 짝수 바퀴는 실제 몫을 순서·모양만 바꿔 더한다(여유만이 덮는다). 홀수 바퀴는 꼭짓점을 섞는다.
                leaves.push(if round % 2 == 0 || i % 2 == 0 {
                    s
                } else {
                    bounds.corner(weight, tf.max(other_tf), dl.min(other_dl))
                });
            }
            let keys: Vec<u64> = (0..MAX_PRUNE_TERMS).map(|_| next()).collect();
            let merges: Vec<usize> = (0..MAX_PRUNE_TERMS).map(|_| next() as usize).collect();
            let score = query_order(&scores);
            let bound = tree_sum(&leaves, &keys, &merges);
            assert!(
                score <= upper(bound).get(),
                "round {round}: {score} > upper({bound})"
            );
            // 거꾸로 더한 순서도
            let reversed = leaves.iter().rev().fold(0.0, |acc, &v| acc + v);
            assert!(score <= upper(reversed).get());
        }
    }

    /// [`MARGIN`] 은 2⁻⁴⁰ 이고 `1 + MARGIN` 은 f64 로 정확하다. 양의 정상 값에서 `upper` 는 값을 늘린다.
    #[test]
    fn bounds_margin_is_exact_and_upper_grows() {
        assert_eq!(MARGIN, 2f64.powi(-40));
        assert_eq!(FACTOR - 1.0, MARGIN);
        assert_eq!(FACTOR.to_bits(), 0x3ff0_0000_0000_1000);
        assert_eq!(upper(0.0).get(), 0.0);
        for x in [f64::MIN_POSITIVE, 1e-25, 0.5, 1.0, 29.5, 1.9e17, 2e20] {
            let ub = upper(x).get();
            assert!(ub > x && ub == x * FACTOR, "{x}");
        }
    }

    /// 꼭짓점 상한은 엔진과 같은 함수(`Scorer::term_score(w, T, Scorer::norm(M, avgdl))`)의 비트다. BM25F 는
    /// 상한을 만들지 않는다.
    #[test]
    fn bounds_use_engine_functions() {
        let norms = [0.5, 3.0];
        for scorer in all_scorers() {
            let bounds = Bounds::new(scorer, 37.25, &norms).unwrap();
            assert_eq!((bounds.scorer(), bounds.avgdl()), (scorer, 37.25));
            let weight = Bm25::weight(2, 1000, 17);
            let expected = scorer.term_score(weight, 9, scorer.norm(4, 37.25));
            assert_eq!(bounds.corner(weight, 9, 4).to_bits(), expected.to_bits());
            assert_eq!(bounds.exact_max(weight, []).unwrap(), 0.0);
            // 실제 최댓값은 norms[doc] 로 계산한다.
            let exact = bounds.exact_max(weight, [(0, 1), (1, 5)]).unwrap();
            let want = scorer
                .term_score(weight, 1, 0.5)
                .max(scorer.term_score(weight, 5, 3.0));
            assert_eq!(exact.to_bits(), want.to_bits());
            // 문서 수 밖의 docid 는 오류다(깨진 색인).
            let error = bounds.exact_max(weight, [(2, 1)]).unwrap_err();
            assert!(error.to_string().contains("docid"), "{error}");
        }
        let fields = Bm25F::new(Layout::FirstLine, 0.9, &[0.75, 0.4], &[1.0, 1.0]).unwrap();
        assert!(Bounds::new(fields.into(), 37.25, &norms).is_none());
        assert!(Bounds::new(fields.with_delta(1.0).unwrap().into(), 37.25, &norms).is_none());
    }

    /// 만들 때 정리의 가정을 다시 확인한다: (k1, b) 는 `Bm25::new`, δ 는 `Bm25Plus::new` 가 받는 값이고 avgdl 은
    /// 유한한 양수다. 아니면 `None` 이다.
    #[test]
    fn bounds_reject_parameters_outside_the_theorems() {
        let ok = Bm25::new(0.9, 0.4).unwrap();
        assert!(Bounds::new(ok.into(), 37.25, &[]).is_some());
        // `Bm25` 의 필드는 pub 이라 `new` 를 건너뛰고 만들 수 있다.
        for (k1, b) in [
            (-1.0, 0.4),
            (-f64::MIN_POSITIVE, 0.4),
            (Bm25::MAX_K1 * 1.0001, 0.4),
            (f64::INFINITY, 0.4),
            (f64::NAN, 0.4),
            (0.9, -0.1),
            (0.9, 1.5),
            (0.9, f64::NAN),
        ] {
            let raw = Bm25 { k1, b };
            assert!(Bounds::new(raw.into(), 37.25, &[]).is_none(), "{k1} {b}");
            // BM25+ 의 `new` 는 안쪽 (k1, b) 를 보지 않는다. 상한은 본다.
            let plus = Bm25Plus::new(raw, 1.0).unwrap();
            assert!(
                Bounds::new(plus.into(), 37.25, &[]).is_none(),
                "{k1} {b} δ 1"
            );
        }
        // δ 는 비공개 필드라 바깥에서는 `new` 를 거친다. crate 안에서 범위 밖 δ 를 만들어도 상한은 받지 않는다.
        for delta in [-1.0, f64::NAN, f64::INFINITY, Bm25Plus::MAX_DELTA * 1.0001] {
            let plus = Bm25Plus { bm25: ok, delta };
            assert!(Bounds::new(plus.into(), 37.25, &[]).is_none(), "δ {delta}");
        }
        for avgdl in [0.0, -0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(
                Bounds::new(ok.into(), avgdl, &[]).is_none(),
                "avgdl {avgdl}"
            );
        }
        // 받는 끝값은 받는다.
        for (k1, b) in [(0.0, 0.0), (Bm25::MAX_K1, 1.0), (5e-324, 5e-324)] {
            let bm25 = Bm25::new(k1, b).unwrap();
            assert!(Bounds::new(bm25.into(), 0.25, &[]).is_some());
            let plus = Bm25Plus::new(bm25, Bm25Plus::MAX_DELTA).unwrap();
            assert!(Bounds::new(plus.into(), 1e9, &[]).is_some());
        }
    }

    /// 길이가 고르지 않은 작은 말뭉치(ws). 같은 단어가 여러 번 나오는 문서, 짧은 문서, 긴 문서를 섞는다.
    const CORPUS: [(&str, &str); 6] = [
        ("d0", "a b a c"),
        ("d1", "a"),
        ("d2", "b b b b b b c a"),
        ("d3", "c d e f g h i j k l m n o p q r s t u v w x y z"),
        ("d4", "a a a a a a a a a b"),
        ("d5", "Title line\nb c c d"),
    ];

    fn engine_index() -> Index {
        let analyzer = Analyzer::new(Arm::Ws).unwrap();
        Index::from_bytes(build_bytes(&analyzer, &CORPUS, 1).unwrap()).unwrap()
    }

    /// `Searcher::bounds()` 의 재료가 엔진의 것이다: 단어 하나짜리 질의의 최종 점수(0.0 + 몫 = 몫)가 그 문서의
    /// (tf, dl) 로 낸 꼭짓점과 비트로 같고, 실제 최댓값은 그 질의의 1위 점수와 비트로 같다. 채점이 다르거나 avgdl
    /// 이 다르거나 길이가 다르면 비트가 갈린다.
    #[test]
    fn searcher_bounds_use_engine_scorer_avgdl_and_norms() {
        let index = engine_index();
        let n = index.num_docs();
        assert!(index.avgdl() != 0.0 && index.avgdl().fract() != 0.0);
        for scorer in all_scorers() {
            let mut searcher = Searcher::new(&index, scorer);
            for term in ["a", "b", "c", "d", "z"] {
                let hits = searcher.search(&[term.to_string()], usize::MAX).unwrap();
                let postings = index.term(term).unwrap().unwrap();
                let weight = Bm25::weight(1, n, postings.df);
                let mut docs = postings.docs();
                let mut list = Vec::new();
                while let Some(entry) = docs.next_doc().unwrap() {
                    list.push(entry);
                }
                assert_eq!(hits.len(), list.len());
                let bounds = searcher.bounds().unwrap();
                assert_eq!(bounds.scorer(), scorer);
                assert_eq!(bounds.avgdl().to_bits(), index.avgdl().to_bits());
                for &(doc, tf) in &list {
                    let hit = hits.iter().find(|h| h.doc == doc).unwrap();
                    let corner = bounds.corner(weight, tf, index.dl(doc));
                    assert_eq!(
                        corner.to_bits(),
                        hit.score.to_bits(),
                        "{scorer:?} {term} doc {doc}: 꼭짓점 {corner} ≠ 엔진 {}",
                        hit.score
                    );
                }
                let exact = bounds.exact_max(weight, list.iter().copied()).unwrap();
                assert_eq!(
                    exact.to_bits(),
                    hits[0].score.to_bits(),
                    "{scorer:?} {term}"
                );
                // 꼭짓점 (단어 max tf, 단어 min dl) 은 upper 를 걸면 모든 몫을 덮는다.
                let max_tf = list.iter().map(|p| p.1).max().unwrap();
                let min_dl = list.iter().map(|p| index.dl(p.0)).min().unwrap();
                let ub = upper(bounds.corner(weight, max_tf, min_dl)).get();
                assert!(hits.iter().all(|h| h.score <= ub), "{scorer:?} {term}");
            }
        }
    }

    /// `with_lengths`·`try_with_lengths` 로 만든 검색기에는 상한이 없다(길이 함수가 항등이어도). BM25F 도 없다.
    /// 같은 판 2 색인에서 BM25·BM25+ 는 있다.
    #[test]
    fn searcher_bounds_are_absent_unless_lengths_are_exact() {
        let index = engine_index();
        for scorer in all_scorers() {
            assert!(Searcher::new(&index, scorer).bounds().is_some());
            assert!(
                Searcher::try_new(&index, scorer)
                    .unwrap()
                    .bounds()
                    .is_some()
            );
            assert!(
                Searcher::with_lengths(&index, scorer, |dl| dl)
                    .bounds()
                    .is_none()
            );
            assert!(
                Searcher::with_lengths(&index, scorer, |dl| dl / 2)
                    .bounds()
                    .is_none()
            );
            let tried = Searcher::try_with_lengths(&index, scorer, |dl| dl).unwrap();
            assert!(tried.bounds().is_none());
        }
        let analyzer = Analyzer::new(Arm::Ws).unwrap();
        let mut builder = Builder::new(&analyzer, 1)
            .unwrap()
            .with_layout(Layout::FirstLine)
            .unwrap();
        builder.add(&CORPUS).unwrap();
        let fields_index = Index::from_bytes(builder.to_bytes().unwrap().0).unwrap();
        let fields = Bm25F::new(Layout::FirstLine, 0.9, &[0.75, 0.4], &[2.0, 1.0]).unwrap();
        for scorer in [fields, fields.with_delta(1.0).unwrap()] {
            assert!(Searcher::new(&fields_index, scorer).bounds().is_none());
        }
        let bm25 = Bm25::new(0.9, 0.4).unwrap();
        assert!(Searcher::new(&fields_index, bm25).bounds().is_some());
    }

    /// 범위 밖 매개변수(필드를 직접 채운 `Bm25`)와 길이 0 문서뿐인 색인(avgdl 0)이면 검색기에도 상한이 없다.
    #[test]
    fn searcher_bounds_are_absent_outside_the_theorems() {
        let index = engine_index();
        let raw = Bm25 { k1: -1.0, b: 0.4 };
        assert!(Searcher::new(&index, raw).bounds().is_none());
        let analyzer = Analyzer::new(Arm::Ws).unwrap();
        let empty =
            Index::from_bytes(build_bytes(&analyzer, &[("d0", ""), ("d1", " ")], 1).unwrap())
                .unwrap();
        assert_eq!(empty.avgdl(), 0.0);
        let bm25 = Bm25::new(0.9, 0.4).unwrap();
        assert!(Searcher::new(&empty, bm25).bounds().is_none());
    }
}
