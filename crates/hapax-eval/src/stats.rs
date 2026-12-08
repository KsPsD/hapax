//! 쌍대 비교 통계. 입력은 질의별 차이 d_i = (비교 run 값) − (기준 run 값) 이다.
//!
//! 난수는 시드를 받는 SplitMix64 하나만 쓴다. 난수열은 플랫폼과 무관하다. 지표 값은 `f64::log2` 를 거치므로
//! 비트 단위 재현은 같은 플랫폼·툴체인에서만 보장한다(소수 4자리 출력은 플랫폼과 무관한 크기다).

/// 표준정규 분위수 z_{0.975} (양측 5%).
pub const Z_975: f64 = 1.959_963_984_540_054;
/// 표준정규 분위수 z_{0.80} (검정력 80%).
pub const Z_80: f64 = 0.841_621_233_572_914_3;

/// 부호 뒤집기 검정에서 2^n 가지를 모두 세는 최대 질의 수.
pub const EXACT_MAX: usize = 16;

/// 부호 조합의 합이 관측 합과 수학적으로 같은데(동점) 반올림 때문에 조금 작게 계산돼 빠지는 것을 막는 허용 오차.
///
/// 관측 합과 각 조합의 합은 같은 순서로 차례로 더한다. 차례 합의 반올림 오차는
/// |fl(Σx_i) − Σx_i| ≤ γ_{n−1}·Σ|x_i|, γ_k = k·u/(1 − k·u), u = 2⁻⁵³ 이다(Higham, *Accuracy and Stability
/// of Numerical Algorithms* 2판 §4.2). 두 합의 오차를 더해도 2·γ_{n−1}·Σ|d_i| 를 넘지 않으므로
/// 2·(n+1)·ε·Σ|d_i|(ε = 2u)면 n ≤ 10⁷ 에서 넉넉히 덮는다. 이 폭보다 가까운 서로 다른 합은 f64 로 가를 수 없다.
/// 허용 오차가 Σ|d_i| 에 비례하므로 차이 전체를 양의 상수로 늘리거나 줄여도 p 는 그대로다.
fn tie_tolerance(diffs: &[f64]) -> f64 {
    let scale: f64 = diffs.iter().map(|d| d.abs()).sum();
    2.0 * (diffs.len() + 1) as f64 * f64::EPSILON * scale
}

/// 산술 평균. 비어 있으면 NaN.
pub fn mean(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        return f64::NAN;
    }
    xs.iter().sum::<f64>() / xs.len() as f64
}

/// 표본 표준편차(분모 n − 1). 표본이 2개 미만이면 NaN.
pub fn sample_sd(xs: &[f64]) -> f64 {
    let n = xs.len();
    if n < 2 {
        return f64::NAN;
    }
    let m = mean(xs);
    let squares: f64 = xs.iter().map(|x| (x - m) * (x - m)).sum();
    (squares / (n - 1) as f64).sqrt()
}

/// 양측 5%·검정력 80% 에서 질의 n 개의 쌍대 차이로 검출할 수 있는 최소 효과.
/// δ = (z_{0.975} + z_{0.80})·σ_d / √n ≈ 2.80·σ_d / √n (정규 근사).
pub fn minimum_detectable_effect(sd_diff: f64, n: usize) -> f64 {
    (Z_975 + Z_80) * sd_diff / (n as f64).sqrt()
}

/// SplitMix64 (Steele·Lea·Flood 2014). 외부 crate 의 난수열 변경에 휘둘리지 않으려고 직접 둔다.
#[derive(Debug, Clone)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// [0, n) 의 균등 정수. n 의 배수 구간 밖은 버려서 나머지 치우침을 없앤다.
    pub fn below(&mut self, n: u64) -> u64 {
        assert!(n > 0, "below(0)");
        let zone = u64::MAX - u64::MAX % n;
        loop {
            let x = self.next_u64();
            if x < zone {
                return x % n;
            }
        }
    }
}

/// FNV-1a 64비트. 시드 파생과 qrels 지문에 쓴다(암호용이 아니다).
pub fn fnv1a64(mut state: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        state ^= u64::from(byte);
        state = state.wrapping_mul(0x0100_0000_01B3);
    }
    state
}

/// FNV-1a 의 초기값.
pub const FNV_OFFSET: u64 = 0xCBF2_9CE4_8422_2325;

/// 정렬된 표본의 q 분위수. 선형 보간(Hyndman–Fan 7형, numpy 기본값).
pub fn quantile_sorted(sorted: &[f64], q: f64) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return f64::NAN;
    }
    let h = (n - 1) as f64 * q.clamp(0.0, 1.0);
    let lo = h.floor() as usize;
    let hi = (lo + 1).min(n - 1);
    sorted[lo] + (h - lo as f64) * (sorted[hi] - sorted[lo])
}

/// 쌍대 bootstrap 백분위 신뢰구간. 질의를 복원 추출해 평균 차이를 `resamples` 번 다시 잰다.
pub fn bootstrap_ci(
    diffs: &[f64],
    resamples: usize,
    level: f64,
    rng: &mut SplitMix64,
) -> (f64, f64) {
    let n = diffs.len();
    if n == 0 || resamples == 0 {
        return (f64::NAN, f64::NAN);
    }
    let mut means: Vec<f64> = (0..resamples)
        .map(|_| {
            let sum: f64 = (0..n).map(|_| diffs[rng.below(n as u64) as usize]).sum();
            sum / n as f64
        })
        .collect();
    means.sort_unstable_by(f64::total_cmp);
    let tail = (1.0 - level) / 2.0;
    (
        quantile_sorted(&means, tail),
        quantile_sorted(&means, 1.0 - tail),
    )
}

/// 부호 뒤집기 무작위화 검정의 양측 p. 귀무가설: 질의별 차이의 분포가 0 에 대해 대칭이다.
///
/// 질의가 [`EXACT_MAX`] 개 이하면 2^n 가지 부호 조합을 모두 센다. 넘으면 조합을 `resamples` 번
/// 뽑아 (1 + 극단 수) / (1 + resamples) 를 낸다(0 이 나오지 않는 보수적 추정).
pub fn randomization_p(diffs: &[f64], resamples: usize, rng: &mut SplitMix64) -> f64 {
    let n = diffs.len();
    if n == 0 {
        return f64::NAN;
    }
    let observed = diffs.iter().sum::<f64>().abs();
    let tolerance = tie_tolerance(diffs);
    let extreme = |sum: f64| sum.abs() >= observed - tolerance;
    if n <= EXACT_MAX {
        let total = 1u64 << n;
        let count = (0..total)
            .filter(|&mask| {
                let sum: f64 = diffs
                    .iter()
                    .enumerate()
                    .map(|(i, &d)| if (mask >> i) & 1 == 1 { -d } else { d })
                    .sum();
                extreme(sum)
            })
            .count();
        return count as f64 / total as f64;
    }
    let mut count = 0usize;
    for _ in 0..resamples {
        let mut sum = 0.0;
        let mut bits = 0u64;
        for (i, &d) in diffs.iter().enumerate() {
            if i % 64 == 0 {
                bits = rng.next_u64();
            }
            sum += if bits & 1 == 1 { -d } else { d };
            bits >>= 1;
        }
        if extreme(sum) {
            count += 1;
        }
    }
    (count + 1) as f64 / (resamples + 1) as f64
}

/// Holm 단계 하향 보정. 입력 순서대로 보정 p 를 돌려준다(최대 1).
/// NaN(검정 불가)은 NaN 으로 두고 묶음 크기 m 에 세지 않는다.
pub fn holm(p_values: &[f64]) -> Vec<f64> {
    let mut valid: Vec<usize> = (0..p_values.len())
        .filter(|&i| !p_values[i].is_nan())
        .collect();
    valid.sort_by(|&a, &b| p_values[a].total_cmp(&p_values[b]));
    let m = valid.len();
    let mut adjusted = vec![f64::NAN; p_values.len()];
    let mut running = 0.0f64;
    for (rank, &index) in valid.iter().enumerate() {
        let scaled = ((m - rank) as f64 * p_values[index]).min(1.0);
        running = running.max(scaled);
        adjusted[index] = running;
    }
    adjusted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitmix64_known_answer() {
        // 기준값: 참조 구현(Vigna, splitmix64.c)에 시드 0 을 넣은 첫 두 출력.
        let mut rng = SplitMix64::new(0);
        assert_eq!(rng.next_u64(), 0xE220_A839_7B1D_CDAF);
        assert_eq!(rng.next_u64(), 0x6E78_9E6A_A1B9_65F4);
    }

    #[test]
    fn below_stays_in_range_and_covers_it() {
        let mut rng = SplitMix64::new(7);
        let mut seen = [false; 5];
        for _ in 0..1_000 {
            seen[rng.below(5) as usize] = true;
        }
        assert!(seen.iter().all(|&s| s));
    }

    #[test]
    fn quantile_interpolates_like_numpy() {
        let xs = [1.0, 2.0, 3.0, 4.0];
        assert_eq!(quantile_sorted(&xs, 0.0), 1.0);
        assert_eq!(quantile_sorted(&xs, 1.0), 4.0);
        // numpy.quantile([1,2,3,4], 0.25) == 1.75
        assert!((quantile_sorted(&xs, 0.25) - 1.75).abs() < 1e-15);
    }

    #[test]
    fn monte_carlo_p_is_never_zero_and_large_shift_is_small() {
        let diffs = vec![0.3; 40];
        let p = randomization_p(&diffs, 2_000, &mut SplitMix64::new(1));
        assert!(p > 0.0);
        assert!(p < 0.01, "p = {p}");
    }

    #[test]
    fn exact_p_is_scale_invariant() {
        // 리뷰 r1c: 차이가 1e-10 크기여도 같은 부호 8개면 정확한 양측 p = 2/256.
        for scale in [1.0, 1e-3, 2.937_995_402_518_822_6e-10, 1e6] {
            let diffs = [scale; 8];
            let p = randomization_p(&diffs, 0, &mut SplitMix64::new(0));
            assert_eq!(p, 2.0 / 256.0, "scale {scale}");
        }
    }

    /// 크기가 크게 다른 차이가 섞여도 작은 차이를 뒤집은 조합을 동점으로 세지 않는다.
    /// [1×5, s×3] 은 모두 양수라 전수 p = 2/256 이다(상대 허용 오차 1e-12 일 때는 0.0547 로 부풀었다).
    #[test]
    fn exact_p_separates_mixed_magnitudes() {
        let s = 1.226_463_375_303_410_4e-12;
        let diffs = [1.0, 1.0, 1.0, 1.0, 1.0, s, s, s];
        let p = randomization_p(&diffs, 1, &mut SplitMix64::new(0));
        assert_eq!(p, 2.0 / 256.0);
    }

    #[test]
    fn holm_keeps_nan_out_of_the_family() {
        let adjusted = holm(&[0.01, f64::NAN, 0.04]);
        assert!((adjusted[0] - 0.02).abs() < 1e-15);
        assert!(adjusted[1].is_nan());
        assert!((adjusted[2] - 0.04).abs() < 1e-15);
    }

    #[test]
    fn fnv1a64_known_answer() {
        // FNV-1a 64 공식 시험값: "" → 초기값, "a" → 0xaf63dc4c8601ec8c.
        assert_eq!(fnv1a64(FNV_OFFSET, b""), FNV_OFFSET);
        assert_eq!(fnv1a64(FNV_OFFSET, b"a"), 0xAF63_DC4C_8601_EC8C);
    }
}
