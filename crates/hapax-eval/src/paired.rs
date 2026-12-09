//! 단위(과제·질의)마다 값 하나씩인 두 표의 쌍대 비교 — Δ, bootstrap CI, 부호 뒤집기 p, σ_d, 검출 한계.
//!
//! qrels·run 에서 나오지 않는 지표(에이전트 과제의 도달률·토큰처럼 실행 기록에서 센 값)를 비교할 때 쓴다.
//! 통계와 난수열은 [`crate::compare`] 와 같다(같은 시드면 같은 재표집).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;

use crate::compare::CompareConfig;
use crate::stats::{self, SplitMix64};

/// 비교 결과. Δ 와 신뢰구간은 (B − A) 이다.
#[derive(Debug, Clone, Serialize)]
pub struct Paired {
    pub n: usize,
    pub a_mean: f64,
    pub b_mean: f64,
    pub delta: f64,
    /// Δ / A 평균(A 평균이 0 이면 NaN).
    pub relative: f64,
    pub ci_low: f64,
    pub ci_high: f64,
    pub p: f64,
    pub sd_diff: f64,
    pub mde: f64,
}

/// `단위\t값` 줄을 읽는다. 빈 줄과 `#` 로 시작하는 줄은 건너뛴다. 같은 단위가 두 번 나오거나
/// 값이 유한한 수가 아니면 오류다.
pub fn read_values(path: &Path) -> Result<BTreeMap<String, f64>> {
    let text =
        fs::read_to_string(path).with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
    parse_values(&text).with_context(|| format!("{}", path.display()))
}

pub fn parse_values(text: &str) -> Result<BTreeMap<String, f64>> {
    let mut values = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        let line_no = index + 1;
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((unit, value)) = line.split_once('\t') else {
            bail!("{line_no}행: `단위<탭>값` 이 아니다: {line:?}");
        };
        ensure!(
            !unit.is_empty() && !value.contains('\t'),
            "{line_no}행: `단위<탭>값` 이 아니다: {line:?}"
        );
        let value: f64 = value
            .trim()
            .parse()
            .with_context(|| format!("{line_no}행: 값 {value:?} 가 수가 아니다"))?;
        ensure!(
            value.is_finite(),
            "{line_no}행: 값 {value} 가 유한하지 않다"
        );
        if values.insert(unit.to_owned(), value).is_some() {
            bail!("{line_no}행: 단위 {unit:?} 가 두 번 나온다");
        }
    }
    Ok(values)
}

/// 두 표를 단위로 짝지어 비교한다. 단위 집합이 다르면 오류다(조용히 버리지 않는다).
/// `value_error` 는 값 하나의 반올림 오차 상한이다(부호 뒤집기의 동점 판정 폭).
pub fn paired(
    a: &BTreeMap<String, f64>,
    b: &BTreeMap<String, f64>,
    value_error: f64,
    config: &CompareConfig,
) -> Result<Paired> {
    config.validate()?;
    ensure!(!a.is_empty(), "비교할 단위가 없다");
    let only_a: Vec<&String> = a.keys().filter(|k| !b.contains_key(*k)).collect();
    let only_b: Vec<&String> = b.keys().filter(|k| !a.contains_key(*k)).collect();
    ensure!(
        only_a.is_empty() && only_b.is_empty(),
        "두 표의 단위가 다르다 — A 에만 {only_a:?}, B 에만 {only_b:?}"
    );
    let a_values: Vec<f64> = a.values().copied().collect();
    let b_values: Vec<f64> = b.values().copied().collect();
    let diffs: Vec<f64> = b_values.iter().zip(&a_values).map(|(b, a)| b - a).collect();
    let mut seeds = SplitMix64::new(config.seed);
    let mut ci_rng = SplitMix64::new(seeds.next_u64());
    let mut p_rng = SplitMix64::new(seeds.next_u64());
    let (ci_low, ci_high) =
        stats::bootstrap_ci(&diffs, config.bootstrap, config.level, &mut ci_rng);
    let p = stats::randomization_p(&diffs, value_error, config.permutations, &mut p_rng);
    let sd_diff = stats::sample_sd(&diffs);
    let a_mean = stats::mean(&a_values);
    let delta = stats::mean(&diffs);
    Ok(Paired {
        n: diffs.len(),
        a_mean,
        b_mean: stats::mean(&b_values),
        delta,
        relative: if a_mean == 0.0 {
            f64::NAN
        } else {
            delta / a_mean
        },
        ci_low,
        ci_high,
        p,
        sd_diff,
        mde: stats::minimum_detectable_effect(sd_diff, diffs.len()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
    }

    #[test]
    fn reads_units_and_rejects_bad_lines() {
        let values = parse_values("# 주석\nq1\t0.5\n\nq2\t1\n").unwrap();
        assert_eq!(values, table(&[("q1", 0.5), ("q2", 1.0)]));
        assert!(parse_values("q1\t0.5\nq1\t1\n").is_err());
        assert!(parse_values("q1 0.5\n").is_err());
        assert!(parse_values("q1\tNaN\n").is_err());
        assert!(parse_values("q1\t1\t2\n").is_err());
    }

    #[test]
    fn compares_b_minus_a_by_unit() {
        let a = table(&[("q1", 0.0), ("q2", 1.0), ("q3", 0.0), ("q4", 1.0)]);
        let b = table(&[("q1", 1.0), ("q2", 1.0), ("q3", 1.0), ("q4", 1.0)]);
        let result = paired(&a, &b, 0.0, &CompareConfig::default()).unwrap();
        assert_eq!(result.n, 4);
        assert!((result.delta - 0.5).abs() < 1e-12);
        assert!((result.relative - 1.0).abs() < 1e-12);
        assert!(result.ci_low >= 0.0 && result.ci_high <= 1.0);
        // 차이 1,0,1,0: 부호 조합 16개 중 |합| ≥ 2 인 것은 두 1 의 부호가 같은 8개.
        assert!((result.p - 0.5).abs() < 1e-12);
        let same = paired(&a, &a, 0.0, &CompareConfig::default()).unwrap();
        assert_eq!((same.delta, same.ci_low, same.ci_high), (0.0, 0.0, 0.0));
        assert!(same.relative == 0.0);
    }

    #[test]
    fn refuses_different_units() {
        let a = table(&[("q1", 0.0), ("q2", 1.0)]);
        let b = table(&[("q1", 1.0), ("q3", 1.0)]);
        let error = paired(&a, &b, 0.0, &CompareConfig::default()).unwrap_err();
        assert!(error.to_string().contains("q2") && error.to_string().contains("q3"));
    }
}
