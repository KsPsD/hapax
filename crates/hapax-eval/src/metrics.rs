//! 질의별 순위 지표와 run 전체 평가.

use std::fmt;
use std::str::FromStr;

use serde::{Serialize, Serializer};

use crate::trec::{Judgments, Qrels, Run, num_relevant};

/// 컷오프 k 가 붙은 순위 지표. 등급 > 0 인 문서가 정답이다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Metric {
    /// 정규화 할인 누적 이득. DCG@k = Σ_{i≤k} g_i / log2(i + 1) 를 이상적 순서의 DCG@k 로 나눈다.
    /// 이득 g 는 등급이다(판정 없음·음수 등급은 0).
    Ndcg(usize),
    /// 상위 k 에 든 정답 수 / 그 질의의 전체 정답 수.
    Recall(usize),
    /// 상위 k 안 첫 정답 순위의 역수. 없으면 0.
    Mrr(usize),
    /// 상위 k 에 정답이 하나라도 있으면 1.
    Success(usize),
    /// 상위 k 칸 가운데 판정(등급 무관)이 있는 문서의 비율. 분모는 k 다.
    Judged(usize),
}

impl Metric {
    /// `eval` 의 기본 지표. nDCG@10 과 Recall@20 이 주지표다.
    pub const DEFAULTS: [Metric; 6] = [
        Metric::Ndcg(10),
        Metric::Recall(20),
        Metric::Recall(100),
        Metric::Mrr(10),
        Metric::Success(20),
        Metric::Judged(10),
    ];

    pub fn cutoff(self) -> usize {
        match self {
            Self::Ndcg(k) | Self::Recall(k) | Self::Mrr(k) | Self::Success(k) | Self::Judged(k) => {
                k
            }
        }
    }

    /// 지표 값 하나의 반올림 오차 상한(절대값). 값은 모두 [0, 1] 이다. u = 2⁻⁵³, ε = 2u.
    ///
    /// - nDCG@k: 항마다 log2(1 ulp 이내)와 나눗셈이 상대 오차 3u 쯤을 내고, 음이 아닌 k 항의 차례 합이
    ///   γ_{k−1} 을 더해 DCG·IDCG 의 상대 오차가 각각 (k + 2)·u 이하다. 둘의 나눗셈까지 (2k + 5)·u 이고,
    ///   값이 1 이하라 절대 오차도 같다. (k + 4)·ε 가 이를 덮는다. Rust 는 `f64::log2` 의 정밀도를 보장하지 않으므로
    ///   1 ulp 는 플랫폼 libm 에 거는 전제다. aarch64 linux(glibc)에서 k = 10·20·100 의 실측 최대 오차는 이 상한의
    ///   0.3배 이하였다.
    /// - Recall·MRR·judged: 정확한 정수끼리 나눗셈 한 번이라 u 이하. Success: 0 또는 1 이라 정확하다.
    pub fn rounding_error(self) -> f64 {
        match self {
            Self::Ndcg(k) => (k as f64 + 4.0) * f64::EPSILON,
            Self::Recall(_) | Self::Mrr(_) | Self::Judged(_) => f64::EPSILON,
            Self::Success(_) => 0.0,
        }
    }

    /// 순위 목록 하나의 지표 값.
    pub fn compute(self, ranking: &[String], judgments: &Judgments) -> f64 {
        let k = self.cutoff();
        let top = top_k(ranking, k);
        let grade = |docid: &str| judgments.get(docid).copied();
        let relevant = |docid: &str| grade(docid).is_some_and(|g| g > 0);
        match self {
            Self::Ndcg(_) => {
                let actual = dcg(top.iter().map(|d| gain(grade(d))));
                let mut ideal: Vec<i32> = judgments.values().copied().filter(|&g| g > 0).collect();
                ideal.sort_unstable_by(|a, b| b.cmp(a));
                let best = dcg(ideal.into_iter().take(k).map(f64::from));
                if best > 0.0 { actual / best } else { 0.0 }
            }
            Self::Recall(_) => {
                let total = num_relevant(judgments);
                if total == 0 {
                    return 0.0;
                }
                let found = top.iter().filter(|d| relevant(d)).count();
                found as f64 / total as f64
            }
            Self::Mrr(_) => top
                .iter()
                .position(|d| relevant(d))
                .map_or(0.0, |i| 1.0 / (i + 1) as f64),
            Self::Success(_) => {
                if top.iter().any(|d| relevant(d)) {
                    1.0
                } else {
                    0.0
                }
            }
            Self::Judged(_) => top.iter().filter(|d| grade(d).is_some()).count() as f64 / k as f64,
        }
    }
}

/// 순위 목록의 상위 k 개. 지표가 `@k` 에서 보는 문서가 이것이다(rank 순서, 같은 rank 는 파일 순서 —
/// [`Run::parse`]). `unjudged` 도 이 함수로 상위를 고른다.
pub fn top_k(ranking: &[String], k: usize) -> &[String] {
    &ranking[..ranking.len().min(k)]
}

fn gain(grade: Option<i32>) -> f64 {
    f64::from(grade.unwrap_or(0).max(0))
}

/// DCG = Σ_i g_i / log2(i + 1), i 는 1부터.
pub fn dcg(gains: impl IntoIterator<Item = f64>) -> f64 {
    gains
        .into_iter()
        .enumerate()
        .map(|(i, g)| g / (i as f64 + 2.0).log2())
        // f64 의 `sum()` 은 -0.0 에서 시작해 빈 순위의 DCG 가 -0 이 된다(질의별 출력에 `-0` 으로 찍힌다).
        // 0.0 에서 접는다. 이득이 음이 아니므로 비어 있지 않은 순위의 값은 비트 단위로 같다.
        .fold(0.0, |sum, x| sum + x)
}

impl fmt::Display for Metric {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Ndcg(_) => "nDCG",
            Self::Recall(_) => "Recall",
            Self::Mrr(_) => "MRR",
            Self::Success(_) => "Success",
            Self::Judged(_) => "judged",
        };
        write!(f, "{name}@{}", self.cutoff())
    }
}

impl FromStr for Metric {
    type Err = String;

    /// `ndcg@10`, `recall@20`, `mrr@10`, `success@20`, `judged@10` (대소문자 무관).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (name, k) = s
            .split_once('@')
            .ok_or_else(|| format!("지표 {s:?} 에 @k 가 없다(예: ndcg@10)"))?;
        let k: usize = k
            .parse()
            .ok()
            .filter(|&k| k > 0)
            .ok_or_else(|| format!("지표 {s:?} 의 k 가 양의 정수가 아니다"))?;
        match name.to_ascii_lowercase().as_str() {
            "ndcg" => Ok(Self::Ndcg(k)),
            "recall" => Ok(Self::Recall(k)),
            "mrr" => Ok(Self::Mrr(k)),
            "success" => Ok(Self::Success(k)),
            "judged" => Ok(Self::Judged(k)),
            _ => Err(format!(
                "모르는 지표 {name:?} (ndcg·recall·mrr·success·judged 중 하나)"
            )),
        }
    }
}

impl Serialize for Metric {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// run 하나를 qrels 로 평가한 질의별 값.
///
/// 평가 질의는 qrels 에서 정답이 하나 이상인 질의다. run 에 결과가 없는 질의는
/// 모든 지표가 0 이다(trec_eval `-c` 와 같다). run 에만 있는 질의는 무시한다.
#[derive(Debug, Clone, Serialize)]
pub struct Evaluation {
    pub metrics: Vec<Metric>,
    /// 평가한 질의, qid 순.
    pub qids: Vec<String>,
    /// `values[m][q]` = 질의 `qids[q]` 의 지표 `metrics[m]` 값.
    pub values: Vec<Vec<f64>>,
    /// qrels 에 있지만 정답이 없어 뺀 질의.
    pub skipped_no_relevant: Vec<String>,
    /// 평가했지만 run 에 결과가 없는 질의.
    pub missing_from_run: Vec<String>,
    /// run 에만 있고 qrels 에 없는 질의.
    pub run_only: Vec<String>,
    /// 평가에 쓴 qrels 의 지문([`Qrels::fingerprint`]). 다른 qrels 로 만든 평가끼리의 비교를 막는다.
    pub qrels_fingerprint: u64,
}

impl Evaluation {
    pub fn new(qrels: &Qrels, run: &Run, metrics: &[Metric]) -> Self {
        let mut qids = Vec::new();
        let mut values = vec![Vec::new(); metrics.len()];
        let mut skipped_no_relevant = Vec::new();
        let mut missing_from_run = Vec::new();
        for (qid, judgments) in qrels.iter() {
            if num_relevant(judgments) == 0 {
                skipped_no_relevant.push(qid.to_owned());
                continue;
            }
            let ranking = run.ranking(qid);
            if ranking.is_empty() {
                missing_from_run.push(qid.to_owned());
            }
            for (column, metric) in values.iter_mut().zip(metrics) {
                column.push(metric.compute(ranking, judgments));
            }
            qids.push(qid.to_owned());
        }
        let run_only = run
            .qids()
            .filter(|qid| !qrels.contains(qid))
            .map(str::to_owned)
            .collect();
        Self {
            metrics: metrics.to_vec(),
            qids,
            values,
            skipped_no_relevant,
            missing_from_run,
            run_only,
            qrels_fingerprint: qrels.fingerprint(),
        }
    }

    /// 지표 하나의 질의별 값.
    pub fn column(&self, metric: Metric) -> Option<&[f64]> {
        self.metrics
            .iter()
            .position(|&m| m == metric)
            .map(|i| self.values[i].as_slice())
    }

    /// 지표 하나의 질의 평균. 평가 질의가 없으면 NaN.
    pub fn mean(&self, metric: Metric) -> Option<f64> {
        self.column(metric).map(crate::stats::mean)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metric_names_round_trip() {
        for metric in Metric::DEFAULTS {
            let parsed: Metric = metric.to_string().parse().unwrap();
            assert_eq!(parsed, metric);
        }
        assert_eq!("NDCG@5".parse::<Metric>(), Ok(Metric::Ndcg(5)));
        assert!("ndcg".parse::<Metric>().is_err());
        assert!("ndcg@0".parse::<Metric>().is_err());
        assert!("map@10".parse::<Metric>().is_err());
    }
}
