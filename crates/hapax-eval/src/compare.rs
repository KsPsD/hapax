//! 기준 run 대비 쌍대 비교와 승격 판정.
//!
//! 승격 규칙: 기준 대비 nDCG@10 개선의 신뢰구간 하한 > 0, 그 Holm 보정 p < α,
//! 그리고 Recall@20 이 비열등(개선 신뢰구간 하한 > −margin)이어야 한다.
//! Holm 보정은 지표마다, 기준과 비교한 run 들을 한 묶음으로 한다.

use anyhow::{Result, ensure};
use serde::Serialize;

use crate::metrics::{Evaluation, Metric};
use crate::stats::{self, SplitMix64};

/// 승격 규칙의 주지표.
pub const PRIMARY: Metric = Metric::Ndcg(10);
/// 승격 규칙의 비열등 지표.
pub const GUARD: Metric = Metric::Recall(20);

#[derive(Debug, Clone, Serialize)]
pub struct CompareConfig {
    /// bootstrap 재표집 횟수.
    pub bootstrap: usize,
    /// 질의가 많을 때 부호 뒤집기 표본 수.
    pub permutations: usize,
    /// 신뢰구간 수준.
    pub level: f64,
    pub seed: u64,
    /// Recall@20 비열등 한계(양수).
    pub margin: f64,
    /// 승격에 쓰는 Holm 보정 유의수준.
    pub alpha: f64,
}

impl Default for CompareConfig {
    fn default() -> Self {
        Self {
            bootstrap: 10_000,
            permutations: 10_000,
            level: 0.95,
            seed: 20_261_208,
            margin: 0.02,
            alpha: 0.05,
        }
    }
}

/// run 하나·지표 하나의 비교 결과. Δ 와 신뢰구간은 (run − 기준) 이다.
#[derive(Debug, Clone, Serialize)]
pub struct Comparison {
    pub run: String,
    pub metric: Metric,
    pub n: usize,
    pub base_mean: f64,
    pub run_mean: f64,
    pub delta: f64,
    pub ci_low: f64,
    pub ci_high: f64,
    pub p: f64,
    pub p_holm: f64,
    /// 질의별 차이의 표본 표준편차 σ_d.
    pub sd_diff: f64,
    /// 이 σ_d·n 으로 검출할 수 있는 최소 효과.
    pub mde: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Verdict {
    pub run: String,
    pub promote: bool,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub base: String,
    pub config: CompareConfig,
    pub comparisons: Vec<Comparison>,
    /// 지표에 nDCG@10 과 Recall@20 이 모두 있을 때만 채운다.
    pub verdicts: Vec<Verdict>,
}

/// 기준 평가와 run 평가들을 질의 단위로 짝지어 비교한다. 모든 평가는 같은 qrels 로 만들어야 한다.
/// 난수 시드는 (config.seed, run 순서, 지표 순서)로 정해지므로 같은 인자면 같은 숫자가 나온다.
pub fn compare(
    base_name: &str,
    base: &Evaluation,
    runs: &[(String, Evaluation)],
    metrics: &[Metric],
    config: &CompareConfig,
) -> Result<Report> {
    let mut seeds = SplitMix64::new(config.seed);
    let mut comparisons = Vec::with_capacity(runs.len() * metrics.len());
    for (name, evaluation) in runs {
        ensure!(
            evaluation.qids == base.qids,
            "{name} 과 기준 {base_name} 의 평가 질의가 다르다 — 같은 qrels 로 평가해야 한다"
        );
        for &metric in metrics {
            let (Some(base_values), Some(run_values)) =
                (base.column(metric), evaluation.column(metric))
            else {
                anyhow::bail!("지표 {metric} 가 평가 결과에 없다");
            };
            let diffs: Vec<f64> = run_values
                .iter()
                .zip(base_values)
                .map(|(r, b)| r - b)
                .collect();
            let mut rng = SplitMix64::new(seeds.next_u64());
            let (ci_low, ci_high) =
                stats::bootstrap_ci(&diffs, config.bootstrap, config.level, &mut rng);
            let p = stats::randomization_p(&diffs, config.permutations, &mut rng);
            let sd_diff = stats::sample_sd(&diffs);
            comparisons.push(Comparison {
                run: name.clone(),
                metric,
                n: diffs.len(),
                base_mean: stats::mean(base_values),
                run_mean: stats::mean(run_values),
                delta: stats::mean(&diffs),
                ci_low,
                ci_high,
                p,
                p_holm: f64::NAN,
                sd_diff,
                mde: stats::minimum_detectable_effect(sd_diff, diffs.len()),
            });
        }
    }
    for &metric in metrics {
        let family: Vec<usize> = (0..comparisons.len())
            .filter(|&i| comparisons[i].metric == metric)
            .collect();
        let p_values: Vec<f64> = family.iter().map(|&i| comparisons[i].p).collect();
        for (&i, adjusted) in family.iter().zip(stats::holm(&p_values)) {
            comparisons[i].p_holm = adjusted;
        }
    }
    let verdicts = if metrics.contains(&PRIMARY) && metrics.contains(&GUARD) {
        runs.iter()
            .map(|(name, _)| verdict(name, &comparisons, config))
            .collect()
    } else {
        Vec::new()
    };
    Ok(Report {
        base: base_name.to_owned(),
        config: config.clone(),
        comparisons,
        verdicts,
    })
}

fn verdict(run: &str, comparisons: &[Comparison], config: &CompareConfig) -> Verdict {
    let find = |metric: Metric| {
        comparisons
            .iter()
            .find(|c| c.run == run && c.metric == metric)
            .expect("compare 가 run·지표마다 비교를 만든다")
    };
    let primary = find(PRIMARY);
    let guard = find(GUARD);
    let checks = [
        (
            primary.ci_low > 0.0,
            format!("{PRIMARY} 개선 CI 하한 {:+.4} > 0", primary.ci_low),
        ),
        (
            primary.p_holm < config.alpha,
            format!("{PRIMARY} Holm p {:.4} < {}", primary.p_holm, config.alpha),
        ),
        (
            guard.ci_low > -config.margin,
            format!(
                "{GUARD} 개선 CI 하한 {:+.4} > −{}",
                guard.ci_low, config.margin
            ),
        ),
    ];
    Verdict {
        run: run.to_owned(),
        promote: checks.iter().all(|(ok, _)| *ok),
        reasons: checks
            .into_iter()
            .map(|(ok, text)| format!("{} {text}", if ok { "✓" } else { "✗" }))
            .collect(),
    }
}
