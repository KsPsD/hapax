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
//! | `Rnd.flNorm_mono` | min dl 의 norm ≤ 블록 안 모든 문서의 norm(b 가 서브노멀이어도) |
//! | `STree.fl_le`·`fl_ge`, `Rnd.flSum_le` | 상한 합은 아무 나무 꼴, 최종 점수는 0.0 부터의 왼쪽 접기 |
//! | `score_le_upper_f64`, `margin_suffices` | 최종 점수 ≤ [`upper`]`(B)`. [`MARGIN`]·[`MAX_PRUNE_TERMS`] |
//!
//! 모형의 가정(`proofs/README.md` "실수와 f64"):
//! - (A1) 정상 범위의 음 아닌 결과에서 상대 오차 ≤ 2⁻⁵³, (A2) 반올림은 단조.
//! - (A3) 쓴 순서대로 계산하고 FMA 로 합치지 않는다. **`mul_add` 를 쓰지 않는다.** clippy 의 `suboptimal_flops`
//!   같은 제안이 `a * b + c` 를 `mul_add` 로 바꾸라고 해도 받지 않는다 — 비트가 바뀌고 모형이 깨진다. Rust 는
//!   `mul_add` 를 부르지 않으면 곱셈과 덧셈을 합치지 않는다(시험 `term_score_bits_follow_written_order`).
//! - (A4) 상한 사슬에 서브노멀·넘침이 없다. [`super::Bm25::MAX_K1`]·[`super::Bm25Plus::MAX_DELTA`]·idf ≥ 2.3e−10·
//!   tf ≥ 1 이 준다. 서브노멀이 생길 수 있는 곳은 b 가 서브노멀일 때 norm 계산 안뿐이고, 그곳에는 단조성만 쓴다.
//!
//! # 문턱
//!
//! 순서 규칙은 점수 내림차순, 동점은 docid 오름차순이다([`super::rank_cmp`]). 자르는 비교는 θ 가 어디서 왔는지로
//! 정한다([`Threshold`]). 힙이 k 개 차기 전에는 자르지 않는다(θ 를 만들지 않는다).

use super::Scorer;

/// 상한 합에 곱하는 여유의 상대값 2⁻⁴⁰ ≈ 9.09e−13.
///
/// Lean `Hapax.margin_suffices`: 질의 단어 n ≤ 1024([`MAX_PRUNE_TERMS`]), 단어 몫의 ρ 지수 e ≤ 16 이면
/// `((1 + 2⁻⁵³)/(1 − 2⁻⁵³))^(n + e) ≤ (1 + 2⁻⁴⁰)·(1 − 2⁻⁵³)`. 이것으로 `Hapax.score_le_upper_f64` 가 최종 점수 ≤
/// [`upper`]`(B)` 를 준다. e 는 BM25 4, BM25+ 5 다(`Rnd.flTerm_le_corner`·`Rnd.flTermPlus_le_corner`).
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
/// 둘 다 θ 는 이미 본 k 개 문서의 최저 점수 이하여야 한다. 힙이 k 개 차기 전에는 만들지 않는다.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Threshold {
    /// 이 DAAT 순회(docid 오름차순)의 힙이 k 개 찬 뒤의 최저 점수. 자르는 문서는 힙의 모든 문서보다 docid 가
    /// 크다. 그래서 동점이어도 힙의 문서가 앞서고 `ub ≤ θ` 로 자른다(`prune_daat`).
    Daat(f64),
    /// 순회 밖에서 온 θ: 미리 채운 θ, 다른 세그먼트·말뭉치의 결과, 따로 돈 오버레이, RRF 의 다른 팔. 그 θ 를 만든
    /// 문서의 docid 가 더 작다는 보장이 없어 `ub < θ` 로만 자른다(`prune_strict`. `prune_nonstrict_unsafe` 가 `≤` 의
    /// 반례다).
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

    /// 상한이 `ub` 인 문서(또는 범위)를 잘라도 되는가. `Daat` 는 `ub ≤ θ`, `External` 은 `ub < θ` 다. NaN 이 끼면
    /// 자르지 않는다.
    #[inline]
    pub fn prunes(self, ub: Upper) -> bool {
        match self {
            Self::Daat(theta) => ub.0 <= theta,
            Self::External(theta) => ub.0 < theta,
        }
    }
}

/// BM25·BM25+ 의 단어·블록 상한. 엔진과 같은 [`Scorer`] 함수로 계산한다 — 새 식을 쓰지 않는다.
///
/// BM25F 는 만들 수 없다(필드 블록을 찾아가는 형식이 아직 없어 전수 TAAT 로 답한다). `with_lengths` 실험 경로(dl 을
/// 바꾼 norm)에도 쓰지 않는다 — 꼭짓점의 min dl 이 바꾼 길이의 min 이라는 보장이 없다.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    scorer: Scorer,
    avgdl: f64,
}

impl Bounds {
    /// `avgdl` 은 엔진이 norm 을 미리 계산할 때 쓰는 값([`crate::index::Index::avgdl`])과 같아야 한다. BM25F 면
    /// `None`.
    pub fn new(scorer: Scorer, avgdl: f64) -> Option<Self> {
        scorer.bm25().map(|_| Self { scorer, avgdl })
    }

    pub fn scorer(&self) -> Scorer {
        self.scorer
    }

    pub fn avgdl(&self) -> f64 {
        self.avgdl
    }

    /// 꼭짓점 상한 `c = term_score(w, T, norm(M_dl, avgdl))`. `(max_tf, min_dl)` 은 단어 전체 또는 블록 하나의
    /// 값이다. `weight` 는 엔진과 같은 값([`super::Bm25::weight`], 질의당 한 번)이다.
    ///
    /// 이 값 자체는 f64 몫의 상한이 아니다(위 "왜 여유가 필요한가" 1). 블록 안 문서의 몫 s 는 실수로
    /// `s ≤ ρ⁴·c`(BM25+ 는 ρ⁵)이고, 여유는 [`upper`] 가 합 쪽과 함께 덮는다. 단어 하나만 볼 때(상한 감시)도
    /// `s ≤ upper(c)` 다(`score_le_upper_f64` 의 n = 1).
    #[inline]
    pub fn corner(&self, weight: f64, max_tf: u32, min_dl: u32) -> f64 {
        self.scorer
            .term_score(weight, max_tf, self.scorer.norm(min_dl, self.avgdl))
    }

    /// 짧은 목록(df ≤ B, 블록 표가 없는 단어)의 상한: 포스팅의 `(tf, norm)` 을 엔진과 같은 함수로 채점한 실제 f64
    /// 몫의 최댓값. `norm` 은 엔진이 미리 계산한 그 문서의 값이다. 실제 몫이라 단어 쪽 여유가 필요 없다(합 쪽 여유는
    /// [`upper`] 가 그대로 건다). 빈 목록이면 0.0.
    pub fn exact_max(&self, weight: f64, postings: impl IntoIterator<Item = (u32, f64)>) -> f64 {
        postings
            .into_iter()
            .map(|(tf, norm)| self.scorer.term_score(weight, tf, norm))
            .fold(0.0, f64::max)
    }
}

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    use proptest::prelude::*;
    use proptest::sample::select;

    use super::*;
    use crate::fields::Layout;
    use crate::search::{Bm25, Bm25F, Bm25Plus, Hit, top_k};

    /// 적대 매개변수(설계 2.5). b 의 서브노멀은 가장 작은 것과 정상 범위 바로 아래 것.
    const K1S: [f64; 5] = [0.0, 1e-20, 1e-3, 0.9, 1e6];
    const BS: [f64; 5] = [0.0, 5e-324, f64::MIN_POSITIVE / 2.0, 0.4, 1.0];
    const DELTAS: [f64; 3] = [0.0, 1.0, 1e6];

    fn scorer(k1: f64, b: f64, delta: Option<f64>) -> Scorer {
        let bm25 = Bm25::new(k1, b).unwrap();
        match delta {
            None => bm25.into(),
            Some(delta) => Bm25Plus::new(bm25, delta).unwrap().into(),
        }
    }

    /// 모든 적대 채점: k1 5 × b 5 × (BM25 + BM25+ δ 3) = 100.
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

    /// 블록 안 모든 문서의 몫이 `upper(꼭짓점)` 이하이고, min dl 의 norm 이 모든 문서의 norm 이하이며
    /// (`flNorm_mono`), 실제 최댓값이 모든 몫 이상인지 본다.
    fn check_block(
        bounds: &Bounds,
        weight: f64,
        block: &[(u32, u32)],
    ) -> Result<(), TestCaseError> {
        let scorer = bounds.scorer();
        let max_tf = block.iter().map(|p| p.0).max().unwrap();
        let min_dl = block.iter().map(|p| p.1).min().unwrap();
        let corner = bounds.corner(weight, max_tf, min_dl);
        let min_norm = scorer.norm(min_dl, bounds.avgdl());
        let ub = upper(corner).get();
        prop_assert!(corner.is_finite() && corner > 0.0, "꼭짓점 {corner}");
        let norms: Vec<(u32, f64)> = block
            .iter()
            .map(|&(tf, dl)| (tf, scorer.norm(dl, bounds.avgdl())))
            .collect();
        let exact = bounds.exact_max(weight, norms.iter().copied());
        let mut hit_exact = false;
        for &(tf, norm) in &norms {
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
            let bounds = Bounds::new(scorer, avgdl).unwrap();
            check_block(&bounds, weight, &block)?;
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
            let bounds = Bounds::new(scorer, avgdl).unwrap();
            let target_norm = scorer.norm(target_dl, avgdl);
            let mut present = Vec::new();
            let mut leaves = vec![0.0; zeros];
            for term in &terms {
                let mut block = term.block.clone();
                if let Some(tf) = term.target_tf {
                    block.push((tf, target_dl));
                }
                let max_tf = block.iter().map(|p| p.0).max().unwrap();
                let min_dl = block.iter().map(|p| p.1).min().unwrap();
                let corner = bounds.corner(term.weight, max_tf, min_dl);
                let exact = bounds.exact_max(
                    term.weight,
                    block.iter().map(|&(tf, dl)| (tf, scorer.norm(dl, avgdl))),
                );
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
                let bounds = Bounds::new(scorer, avgdl).unwrap();
                for weight in weights {
                    for block in blocks {
                        check_block(&bounds, weight, block).unwrap();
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
        let bounds = Bounds::new(bm25.into(), 37.25).unwrap();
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
        let bounds = Bounds::new(bm25.into(), 37.25).unwrap();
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
        for scorer in all_scorers() {
            let bounds = Bounds::new(scorer, 37.25).unwrap();
            assert_eq!((bounds.scorer(), bounds.avgdl()), (scorer, 37.25));
            let weight = Bm25::weight(2, 1000, 17);
            let expected = scorer.term_score(weight, 9, scorer.norm(4, 37.25));
            assert_eq!(bounds.corner(weight, 9, 4).to_bits(), expected.to_bits());
            assert_eq!(bounds.exact_max(weight, []), 0.0);
        }
        let fields = Bm25F::new(Layout::FirstLine, 0.9, &[0.75, 0.4], &[1.0, 1.0]).unwrap();
        assert!(Bounds::new(fields.into(), 37.25).is_none());
        assert!(Bounds::new(fields.with_delta(1.0).unwrap().into(), 37.25).is_none());
    }
}
