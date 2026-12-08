//! 기준 run 대비 쌍대 비교와 승격 판정.
//!
//! 승격 규칙: 기준 대비 nDCG@10 개선의 신뢰구간 하한 > 0, 그 Holm 보정 p < α,
//! 그리고 Recall@20 이 비열등(개선 신뢰구간 하한 > −margin)이어야 한다.
//! Holm 보정은 지표마다, 기준과 비교한 run 들을 한 묶음으로 한다(묶음 크기는 결과에 적는다).
//!
//! 난수 시드는 (설정 시드, run 이름, 지표)에서 파생한다. 인자 순서를 바꿔도 같은 숫자가 나오고,
//! 신뢰구간과 p 는 서로 다른 하위 시드를 써서 bootstrap 횟수를 바꿔도 p 는 그대로다.

use std::collections::HashSet;

use anyhow::{Result, bail, ensure};
use serde::Serialize;

use crate::metrics::{Evaluation, Metric};
use crate::stats::{self, FNV_OFFSET, SplitMix64, fnv1a64};

/// 승격 규칙의 주지표.
pub const PRIMARY: Metric = Metric::Ndcg(10);
/// 승격 규칙의 비열등 지표.
pub const GUARD: Metric = Metric::Recall(20);

#[derive(Debug, Clone, Serialize)]
pub struct CompareConfig {
    /// bootstrap 재표집 횟수(1 이상).
    pub bootstrap: usize,
    /// 질의가 16개를 넘을 때 부호 뒤집기 표본 수(1 이상).
    pub permutations: usize,
    /// 신뢰구간 수준, (0, 1).
    pub level: f64,
    pub seed: u64,
    /// Recall@20 비열등 한계, [0, 1).
    pub margin: f64,
    /// 승격에 쓰는 Holm 보정 유의수준, (0, 1).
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

impl CompareConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.bootstrap >= 1, "bootstrap 횟수는 1 이상이어야 한다");
        ensure!(
            self.permutations >= 1,
            "부호 뒤집기 표본 수는 1 이상이어야 한다"
        );
        ensure!(
            self.level > 0.0 && self.level < 1.0,
            "신뢰수준 {} 이 (0, 1) 밖이다",
            self.level
        );
        ensure!(
            self.alpha > 0.0 && self.alpha < 1.0,
            "유의수준 {} 이 (0, 1) 밖이다",
            self.alpha
        );
        ensure!(
            self.margin >= 0.0 && self.margin < 1.0,
            "비열등 한계 {} 가 [0, 1) 밖이다",
            self.margin
        );
        Ok(())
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
    /// 이 지표의 Holm 묶음 크기(검정 가능한 비교 수).
    pub holm_family: usize,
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
    /// 판정을 못 낸 이유(판정이 있으면 None).
    pub verdict_note: Option<String>,
}

/// (설정 시드, run 이름, 지표)에서 비교 하나의 시드를 만든다.
fn comparison_seed(seed: u64, run: &str, metric: Metric) -> u64 {
    let mut hash = fnv1a64(FNV_OFFSET, &seed.to_le_bytes());
    hash = fnv1a64(hash, run.as_bytes());
    hash = fnv1a64(hash, &[0]);
    hash = fnv1a64(hash, metric.to_string().as_bytes());
    SplitMix64::new(hash).next_u64()
}

/// 기준 평가와 run 평가들을 질의 단위로 짝지어 비교한다.
///
/// 오류로 멈추는 경우: 설정 값이 범위 밖, run 이름 중복(기준 포함), 지표 중복,
/// 평가 질의 0개, qrels 지문이나 평가 질의 목록이 기준과 다름, 지표가 평가에 없음.
pub fn compare(
    base_name: &str,
    base: &Evaluation,
    runs: &[(String, Evaluation)],
    metrics: &[Metric],
    config: &CompareConfig,
) -> Result<Report> {
    config.validate()?;
    ensure!(
        !base.qids.is_empty(),
        "평가 질의가 0개다 — qrels 를 확인해라"
    );
    let mut names = HashSet::from([base_name]);
    for (name, _) in runs {
        ensure!(
            names.insert(name.as_str()),
            "run 이름 {name:?} 가 겹친다 — 이름이 같으면 결과를 구별할 수 없다"
        );
    }
    let mut seen = HashSet::new();
    for metric in metrics {
        ensure!(seen.insert(*metric), "지표 {metric} 가 두 번 나온다");
    }

    let mut comparisons = Vec::with_capacity(runs.len() * metrics.len());
    for (name, evaluation) in runs {
        ensure!(
            evaluation.qrels_fingerprint == base.qrels_fingerprint,
            "{name} 과 기준 {base_name} 이 다른 qrels 로 평가됐다"
        );
        ensure!(
            evaluation.qids == base.qids,
            "{name} 과 기준 {base_name} 의 평가 질의가 다르다"
        );
        for &metric in metrics {
            let (Some(base_values), Some(run_values)) =
                (base.column(metric), evaluation.column(metric))
            else {
                bail!("지표 {metric} 가 평가 결과에 없다");
            };
            let diffs: Vec<f64> = run_values
                .iter()
                .zip(base_values)
                .map(|(r, b)| r - b)
                .collect();
            let mut seeds = SplitMix64::new(comparison_seed(config.seed, name, metric));
            let mut ci_rng = SplitMix64::new(seeds.next_u64());
            let mut p_rng = SplitMix64::new(seeds.next_u64());
            let (ci_low, ci_high) =
                stats::bootstrap_ci(&diffs, config.bootstrap, config.level, &mut ci_rng);
            let p = stats::randomization_p(&diffs, config.permutations, &mut p_rng);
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
                holm_family: 0,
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
        let size = p_values.iter().filter(|p| !p.is_nan()).count();
        for (&i, adjusted) in family.iter().zip(stats::holm(&p_values)) {
            comparisons[i].p_holm = adjusted;
            comparisons[i].holm_family = size;
        }
    }

    let (verdicts, verdict_note) = if metrics.contains(&PRIMARY) && metrics.contains(&GUARD) {
        let per_run = metrics.len();
        let verdicts = runs
            .iter()
            .enumerate()
            .map(|(index, (name, _))| {
                let block = &comparisons[index * per_run..(index + 1) * per_run];
                verdict(name, block, config)
            })
            .collect();
        (verdicts, None)
    } else {
        (
            Vec::new(),
            Some(format!(
                "판정 없음: 승격 규칙에는 {PRIMARY} 와 {GUARD} 가 둘 다 필요하다"
            )),
        )
    };
    Ok(Report {
        base: base_name.to_owned(),
        config: config.clone(),
        comparisons,
        verdicts,
        verdict_note,
    })
}

/// `block` 은 한 run 의 비교들(지표 순서)이다.
fn verdict(run: &str, block: &[Comparison], config: &CompareConfig) -> Verdict {
    let find = |metric: Metric| {
        block
            .iter()
            .find(|c| c.metric == metric)
            .expect("승격 지표 두 개가 지표 목록에 있다")
    };
    let primary = find(PRIMARY);
    let guard = find(GUARD);
    debug_assert!(primary.run == run && guard.run == run);
    let checks = [
        (
            primary.ci_low > 0.0,
            format!("{PRIMARY} 개선 CI 하한 {:+.4} > 0", primary.ci_low),
        ),
        (
            primary.p_holm < config.alpha,
            format!(
                "{PRIMARY} Holm p {:.4} < {} (묶음 {})",
                primary.p_holm, config.alpha, primary.holm_family
            ),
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
