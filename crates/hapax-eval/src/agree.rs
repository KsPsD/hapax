//! 두 판정 집합(qrels)의 일치도 — 판정자 간·자기 일치.
//!
//! 두 쪽이 모두 판정한 (qid, docid) 쌍만 센다. 등급 값을 그대로 순서 척도의 위치로 쓴다.
//!
//! - 단순 κ = (p_o − p_e) / (1 − p_e). p_o 는 등급이 같은 쌍의 비율, p_e 는 두 쪽 주변 분포가 독립일 때의 기대 일치다.
//! - 가중 κ_w = 1 − Σ w·O / Σ w·E. O 는 관측 결합 비율, E 는 주변 분포의 곱이다.
//!   선형 가중 w = |g_a − g_b|, 이차 가중 w = (g_a − g_b)². 가중치의 배율은 비에서 지워진다.
//!
//! 기대 불일치가 0이면(두 쪽 모두 한 등급만 쓴 경우) κ 는 정의되지 않아 NaN 이다.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::trec::Qrels;

#[derive(Debug, Clone, Serialize)]
pub struct Agreement {
    /// 두 쪽 모두 판정한 쌍의 수.
    pub pairs: usize,
    /// 한쪽만 판정한 쌍의 수.
    pub only_a: usize,
    pub only_b: usize,
    /// 등급이 같은 쌍의 비율.
    pub exact: f64,
    pub kappa: f64,
    pub kappa_linear: f64,
    pub kappa_quadratic: f64,
    /// (a 등급, b 등급) → 쌍 수.
    pub confusion: Vec<(i32, i32, usize)>,
}

/// 두 판정 집합의 일치도.
pub fn agreement(a: &Qrels, b: &Qrels) -> Agreement {
    let mut joint: BTreeMap<(i32, i32), usize> = BTreeMap::new();
    let mut only_a = 0;
    let mut pairs = 0;
    for (qid, judgments) in a.iter() {
        let other = b.get(qid);
        for (docid, &grade_a) in judgments {
            match other.and_then(|o| o.get(docid)) {
                Some(&grade_b) => {
                    *joint.entry((grade_a, grade_b)).or_default() += 1;
                    pairs += 1;
                }
                None => only_a += 1,
            }
        }
    }
    let judged_b: usize = b.iter().map(|(_, judgments)| judgments.len()).sum();
    let only_b = judged_b - pairs;

    let total = pairs as f64;
    let mut margin_a: BTreeMap<i32, f64> = BTreeMap::new();
    let mut margin_b: BTreeMap<i32, f64> = BTreeMap::new();
    let mut same = 0usize;
    for (&(ga, gb), &count) in &joint {
        *margin_a.entry(ga).or_default() += count as f64 / total;
        *margin_b.entry(gb).or_default() += count as f64 / total;
        if ga == gb {
            same += count;
        }
    }
    let weighted = |weight: &dyn Fn(i32, i32) -> f64| {
        let observed: f64 = joint
            .iter()
            .map(|(&(ga, gb), &count)| weight(ga, gb) * count as f64 / total)
            .sum();
        let expected: f64 = margin_a
            .iter()
            .flat_map(|(&ga, &pa)| {
                margin_b
                    .iter()
                    .map(move |(&gb, &pb)| weight(ga, gb) * pa * pb)
            })
            .sum();
        if expected > 0.0 {
            1.0 - observed / expected
        } else {
            f64::NAN
        }
    };
    let nominal = |ga: i32, gb: i32| if ga == gb { 0.0 } else { 1.0 };
    let linear = |ga: i32, gb: i32| f64::from((ga - gb).abs());
    let quadratic = |ga: i32, gb: i32| f64::from(ga - gb).powi(2);
    Agreement {
        pairs,
        only_a,
        only_b,
        exact: if pairs == 0 {
            f64::NAN
        } else {
            same as f64 / total
        },
        kappa: if pairs == 0 {
            f64::NAN
        } else {
            weighted(&nominal)
        },
        kappa_linear: if pairs == 0 {
            f64::NAN
        } else {
            weighted(&linear)
        },
        kappa_quadratic: if pairs == 0 {
            f64::NAN
        } else {
            weighted(&quadratic)
        },
        confusion: joint.into_iter().map(|((ga, gb), n)| (ga, gb, n)).collect(),
    }
}
