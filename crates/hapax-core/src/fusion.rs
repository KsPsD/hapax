//! RRF(Reciprocal Rank Fusion): 여러 팔의 순위 목록을 질의 때 합친다.
//!
//! ```text
//! score(d) = Σ_i 1 / (k + rank_i(d))        — rank 는 1부터, 팔 i 의 상위 depth 안에 d 가 있을 때만 더한다
//! ```
//!
//! - 색인을 새로 만드는 팔이 아니라 팔별 결과(상위 `depth`)를 받아 합치는 함수다. 기본값은 Cormack 등(2009)의
//!   k = 60 과 팔별 상위 100 이다([`RRF_K`]·[`RRF_DEPTH`]).
//! - **순서**: 점수 내림차순, 동점은 문서 id 오름차순(`D: Ord` — run 파일이면 docid 문자열의 바이트 순서).
//! - **동점은 유리수로 가린다.** 점수는 1/(k + r) 꼴 분수의 합이라, 순위 모음이 달라도 값이 같을 수 있다
//!   (k = 60 에서 6·39위와 12·28위: 1/66 + 1/99 = 1/72 + 1/88 = 5/198). f64 로 더하면 이런 동점이 반올림으로
//!   1 ulp 갈려(앞의 것이 1 ulp 크다) docid 규칙 대신 반올림이 순서를 정한다. 그래서 순서는 분수 Σ_i Π_{j≠i}(k + r_j) / Π_j (k + r_j) 를
//!   u128 로 교차 곱해 정확히 견주고, run 파일에 적는 점수만 f64 다.
//! - **f64 점수는 그 분수를 바르게 반올림한 값이다**(가장 가까운 f64, 한가운데면 짝수 쪽). 반올림은 단조라서 점수가
//!   순서와 어긋나지 않고(앞 문서의 점수 ≥ 뒤 문서의 점수), 정확히 같은 점수는 비트까지 같다. 다른 분수가 같은
//!   f64 로 반올림될 수는 있다 — 그때도 순서는 분수가 정한다. f64 로 차례로 더하면 이 성질이 없다(더하는 순서마다
//!   끝자리가 달라 1 ulp 뒤집힐 수 있다).

use std::cmp::Ordering;
use std::collections::BTreeMap;

use anyhow::{Result, bail, ensure};

/// RRF 의 k(Cormack, Clarke, Büttcher 2009).
pub const RRF_K: u32 = 60;
/// 팔마다 합치는 상위 문서 수.
pub const RRF_DEPTH: usize = 100;

/// 합친 결과 하나.
#[derive(Debug, Clone, PartialEq)]
pub struct Fused<D> {
    pub doc: D,
    /// Σ 1/(k + rank) 의 정확한 값을 f64 로 바르게 반올림한 것.
    pub score: f64,
    /// run 마다 이 문서의 순위(1부터). 상위 `depth` 밖이거나 없으면 `None`.
    pub ranks: Vec<Option<u32>>,
}

/// 정확한 점수: num / den.
#[derive(Clone, Copy)]
struct Exact {
    num: u128,
    den: u128,
}

impl Exact {
    /// 분모 (k + r) 들의 합 Σ 1/(k + r).
    fn of(denominators: &[u128]) -> Self {
        let den = denominators.iter().product();
        let num = (0..denominators.len())
            .map(|i| {
                denominators
                    .iter()
                    .enumerate()
                    .filter(|&(j, _)| j != i)
                    .map(|(_, &d)| d)
                    .product::<u128>()
            })
            .sum();
        Self { num, den }
    }

    /// 값의 크기 비교. [`fuse`] 가 넘침이 없는 범위인지 먼저 본다.
    fn cmp(&self, other: &Self) -> Ordering {
        (self.num * other.den).cmp(&(other.num * self.den))
    }

    /// num / den 을 가장 가까운 f64 로(한가운데면 가수가 짝수인 쪽) 반올림한다.
    fn to_f64(self) -> f64 {
        ratio_to_f64(self.num, self.den)
    }
}

/// num / den(둘 다 2¹²⁶ 미만, den > 0)을 바르게 반올림한 f64. 이진 긴 나눗셈으로 가수 53비트와 반올림 비트를
/// 내고 나머지로 sticky 를 본다. 결과가 정규 f64 범위 밖이면 panic 한다([`fuse`] 의 점수는 [1/(k + depth), m] 안이다).
fn ratio_to_f64(num: u128, den: u128) -> f64 {
    const LIMIT: u128 = 1 << 126;
    assert!(den > 0 && num < LIMIT && den < LIMIT, "범위 밖 분수");
    if num == 0 {
        return 0.0;
    }
    // 1 ≤ n/d < 2 로 맞춘다: num/den = (n/d)·2^e.
    let (mut n, mut d, mut e) = (num, den, 0i32);
    while n < d {
        n <<= 1;
        e -= 1;
    }
    while n >= d << 1 {
        d <<= 1;
        e += 1;
    }
    // 가수 53비트(맨 위 비트는 1).
    let mut mantissa: u64 = 0;
    for _ in 0..53 {
        mantissa <<= 1;
        if n >= d {
            mantissa |= 1;
            n -= d;
        }
        n <<= 1;
    }
    let round = n >= d;
    let sticky = if round { n > d } else { n > 0 };
    if round && (sticky || mantissa & 1 == 1) {
        mantissa += 1;
        if mantissa == 1 << 53 {
            mantissa >>= 1;
            e += 1;
        }
    }
    let biased = e + 1023;
    assert!((1..2047).contains(&biased), "정규 f64 범위 밖");
    f64::from_bits(((biased as u64) << 52) | (mantissa & ((1 << 52) - 1)))
}

/// 질의 하나의 run 들을 RRF 로 합친다. `runs[i]` 는 팔 i 의 순위 목록(1위부터)이고, 앞의 `depth` 개만 쓴다.
/// 결과는 어느 팔이든 상위 `depth` 에 든 문서 모두이고, 순서는 점수 내림차순·동점은 문서 id 오름차순이다.
/// 몇 개를 낼지는 부르는 쪽이 자른다.
///
/// 한 run 의 상위 `depth` 안에 같은 문서가 두 번 있으면 오류다. 정확한 비교가 u128 안에서 끝나야 하므로
/// run 수 m 에 대해 m · (k + depth)^(2m) 이 u128 을 넘으면 오류다(k 60·depth 100 이면 m ≤ 8).
pub fn fuse<D: Ord + Clone>(runs: &[&[D]], k: u32, depth: usize) -> Result<Vec<Fused<D>>> {
    let m = runs.len();
    let deepest = u32::try_from(depth)
        .ok()
        .and_then(|d| d.checked_add(k))
        .ok_or_else(|| anyhow::anyhow!("k {k} + depth {depth} 가 u32 를 넘는다"))?;
    ensure!(
        exact_fits(m, u128::from(deepest)),
        "run {m}개·k {k}·depth {depth} 는 정확한 비교가 u128 을 넘는다 — run 을 줄여라"
    );
    let mut ranks: BTreeMap<D, Vec<Option<u32>>> = BTreeMap::new();
    for (i, run) in runs.iter().enumerate() {
        for (rank, doc) in run.iter().take(depth).enumerate() {
            let slot = &mut ranks.entry(doc.clone()).or_insert_with(|| vec![None; m])[i];
            if slot.is_some() {
                bail!("run {i} 의 상위 {depth} 안에 같은 문서가 두 번 있다");
            }
            // depth ≤ u32::MAX − k 를 위에서 봤다.
            *slot = Some(rank as u32 + 1);
        }
    }
    let mut out: Vec<(Exact, Fused<D>)> = ranks
        .into_iter()
        .map(|(doc, ranks)| {
            let denominators: Vec<u128> =
                ranks.iter().flatten().map(|&r| u128::from(k + r)).collect();
            let exact = Exact::of(&denominators);
            let score = exact.to_f64();
            (exact, Fused { doc, score, ranks })
        })
        .collect();
    // 정렬은 안정적이고 입력이 문서 id 오름차순이지만, 동점 규칙을 비교에 적어 둔다.
    out.sort_by(|(a, x), (b, y)| b.cmp(a).then_with(|| x.doc.cmp(&y.doc)));
    Ok(out.into_iter().map(|(_, fused)| fused).collect())
}

/// m · deepest^(2m) 이 u128 안인가. 한 문서의 분모는 deepest^m 이하, 분자는 m · deepest^(m−1) 이하라서 교차 곱은
/// m · deepest^(2m−1) 이하다.
fn exact_fits(m: usize, deepest: u128) -> bool {
    let Ok(m) = u32::try_from(m) else {
        return false;
    };
    m.checked_mul(2)
        .and_then(|e| deepest.checked_pow(e))
        .and_then(|p| p.checked_mul(u128::from(m)))
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn docs(fused: &[Fused<&'static str>]) -> Vec<&'static str> {
        fused.iter().map(|f| f.doc).collect()
    }

    #[test]
    fn hand_computed_scores_and_order() {
        let a: &[&str] = &["a", "b", "c"];
        let b: &[&str] = &["c", "a", "d"];
        let fused = fuse(&[a, b], 60, 100).unwrap();
        assert_eq!(docs(&fused), ["a", "c", "b", "d"]);
        // 1/61 + 1/62 = 123/3782, 1/61 + 1/63 = 124/3843 — 분자·분모가 2⁵³ 미만이라 f64 나눗셈이 바른 반올림이다.
        let expected = [123.0 / 3782.0, 124.0 / 3843.0, 1.0 / 62.0, 1.0 / 63.0];
        for (f, e) in fused.iter().zip(expected) {
            assert_eq!(f.score.to_bits(), f64::to_bits(e), "{}", f.doc);
        }
        assert_eq!(fused[1].ranks, [Some(3), Some(1)]);
        assert_eq!(fused[3].ranks, [None, Some(3)]);
    }

    #[test]
    fn ties_break_by_doc_ascending() {
        let x: &[&str] = &["y", "x"];
        let y: &[&str] = &["x", "y"];
        let fused = fuse(&[x, y], 60, 100).unwrap();
        assert_eq!(docs(&fused), ["x", "y"]);
        assert_eq!(fused[0].score.to_bits(), fused[1].score.to_bits());
    }

    /// 순위 모음이 달라도 분수로 같으면 동점이다: 6·39위 = 12·28위 (1/66 + 1/99 = 1/72 + 1/88 = 5/198). f64 로
    /// 차례로 더하면 6·39위가 1 ulp 크다. 순서는 문서 id 가 정하고, 점수는 5/198 의 반올림으로 비트까지 같다.
    #[test]
    fn rational_ties_are_ties() {
        let mut a: Vec<String> = (0..100).map(|i| format!("fa{i:03}")).collect();
        let mut b: Vec<String> = (0..100).map(|i| format!("fb{i:03}")).collect();
        a[5] = "z-ranks-6-39".to_owned();
        b[38] = "z-ranks-6-39".to_owned();
        a[11] = "m-ranks-12-28".to_owned();
        b[27] = "m-ranks-12-28".to_owned();
        let fused = fuse(&[&a[..], &b[..]], 60, 100).unwrap();
        let at = |name: &str| fused.iter().position(|f| f.doc == name).unwrap();
        assert_eq!(at("m-ranks-12-28") + 1, at("z-ranks-6-39"));
        let (m, z) = (&fused[at("m-ranks-12-28")], &fused[at("z-ranks-6-39")]);
        assert_eq!(
            (1.0f64 / 72.0 + 1.0 / 88.0).to_bits() + 1,
            (1.0f64 / 66.0 + 1.0 / 99.0).to_bits(),
            "f64 로 더하면 1 ulp 다르다"
        );
        assert_eq!(m.score.to_bits(), z.score.to_bits());
        assert_eq!(m.score, 5.0 / 198.0);
    }

    #[test]
    fn ratio_rounds_correctly() {
        // 2⁵³ + 1 은 2⁵³ 과 2⁵³ + 2 의 한가운데 → 짝수 쪽.
        let big = (1u128 << 53) + 1;
        assert_eq!(ratio_to_f64(big, 1), 9_007_199_254_740_992.0);
        assert_eq!(ratio_to_f64((1 << 53) + 3, 1), 9_007_199_254_740_996.0);
        assert_eq!(ratio_to_f64(3 << 100, 1 << 100), 3.0);
        assert_eq!(ratio_to_f64(1, 3), 1.0 / 3.0);
        assert_eq!(ratio_to_f64(0, 7), 0.0);
        assert_eq!(ratio_to_f64(1, 1 << 125), 2f64.powi(-125));
    }

    #[test]
    fn depth_cuts_each_run() {
        let a: &[&str] = &["a", "b", "c"];
        let b: &[&str] = &["c"];
        let fused = fuse(&[a, b], 60, 2).unwrap();
        assert_eq!(docs(&fused), ["a", "c", "b"]);
        assert_eq!(fused[1].ranks, [None, Some(1)]);
        assert!(fuse::<&str>(&[a, b], 60, 0).unwrap().is_empty());
        assert!(fuse::<&str>(&[], 60, 100).unwrap().is_empty());
    }

    #[test]
    fn duplicates_and_overflow_are_errors() {
        let a: &[&str] = &["a", "b", "a"];
        assert!(fuse(&[a], 60, 100).is_err());
        assert!(fuse(&[a], 60, 2).is_ok(), "depth 밖의 중복은 보지 않는다");
        let one: &[&str] = &["a"];
        assert!(fuse(&[one; 8], 60, 100).is_ok());
        assert!(fuse(&[one; 9], 60, 100).is_err());
        assert!(fuse(&[one], u32::MAX, 100).is_err());
    }

    proptest! {
        /// RRF 는 팔의 순서와 상관없다: 문서 순서와 점수 비트가 같다.
        #[test]
        fn order_of_runs_does_not_matter(
            runs in prop::collection::vec(
                prop::sample::subsequence((0u32..40).collect::<Vec<_>>(), 0..40).prop_shuffle(),
                1..4,
            ),
            depth in 0usize..45,
            rotate in 0usize..3,
        ) {
            let slices: Vec<&[u32]> = runs.iter().map(Vec::as_slice).collect();
            let mut rotated = slices.clone();
            rotated.rotate_left(rotate % slices.len());
            let a = fuse(&slices, 60, depth).unwrap();
            let b = fuse(&rotated, 60, depth).unwrap();
            prop_assert_eq!(a.len(), b.len());
            for (x, y) in a.iter().zip(&b) {
                prop_assert_eq!(x.doc, y.doc);
                prop_assert_eq!(x.score.to_bits(), y.score.to_bits());
            }
            // 반올림은 단조라 점수가 순서와 어긋나지 않는다.
            for pair in a.windows(2) {
                prop_assert!(pair[0].score >= pair[1].score);
            }
        }

        /// 둘 다 2⁵³ 이하면 f64 나눗셈(IEEE 가 바르게 반올림한다)과 같다.
        #[test]
        fn ratio_matches_f64_division(num in 0u64..=(1 << 53), den in 1u64..=(1 << 53)) {
            let got = ratio_to_f64(u128::from(num), u128::from(den));
            prop_assert_eq!(got.to_bits(), (num as f64 / den as f64).to_bits());
        }

        /// 분모가 2의 거듭제곱이면 `u128 as f64`(바른 반올림)를 2^j 로 나눈 것과 같다.
        #[test]
        fn ratio_matches_wide_integers(num in 1u128..(1 << 126), j in 0u32..100) {
            let got = ratio_to_f64(num, 1 << j);
            prop_assert_eq!(got.to_bits(), (num as f64 / 2f64.powi(j as i32)).to_bits());
        }
    }
}
