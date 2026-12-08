//! `compare` 의 판정·부호·Holm·재현성·거부 조건. 기대값은 계산식으로 적거나
//! 독립 구현(파이썬, 같은 SplitMix64·bootstrap·부호 뒤집기)으로 낸 값이다.

use std::collections::BTreeMap;

use hapax_eval::compare::{GUARD, PRIMARY};
use hapax_eval::stats::{self, SplitMix64};
use hapax_eval::{CompareConfig, Comparison, Evaluation, Metric, Qrels, Report, Run, compare};

const N: usize = 20;
const METRICS: [Metric; 2] = [PRIMARY, GUARD];

/// 질의 q000..: 정답은 질의마다 `per_query` 개(r{q}_0 ..).
fn qrels(per_query: usize) -> Qrels {
    let mut text = String::new();
    for q in 0..N {
        for j in 0..per_query {
            text.push_str(&format!("q{q:03} 0 r{q}_{j} 1\n"));
        }
    }
    Qrels::parse(text.as_bytes()).unwrap()
}

/// 질의마다 `layout(q)` 가 준 순위 목록. "r0" 은 첫 정답, "r1" 은 둘째, 나머지는 오답.
fn run(layout: impl Fn(usize) -> Vec<&'static str>) -> Run {
    let mut rankings = BTreeMap::new();
    for q in 0..N {
        let docs = layout(q)
            .iter()
            .enumerate()
            .map(|(i, slot)| match *slot {
                "r0" => format!("r{q}_0"),
                "r1" => format!("r{q}_1"),
                _ => format!("f{q}_{i}"),
            })
            .collect();
        rankings.insert(format!("q{q:03}"), docs);
    }
    Run::from_rankings(rankings).unwrap()
}

fn eval(qrels: &Qrels, run: &Run) -> Evaluation {
    Evaluation::new(qrels, run, &METRICS)
}

fn find<'a>(report: &'a Report, run: &str, metric: Metric) -> &'a Comparison {
    report
        .comparisons
        .iter()
        .find(|c| c.run == run && c.metric == metric)
        .unwrap()
}

fn second() -> Vec<&'static str> {
    vec!["x", "r0"]
}

#[test]
fn better_run_is_promoted_with_positive_delta() {
    let q = qrels(1);
    let base = eval(&q, &run(|_| second()));
    let better = eval(&q, &run(|_| vec!["r0"]));
    let report = compare(
        "base",
        &base,
        &[("better".into(), better)],
        &METRICS,
        &CompareConfig::default(),
    )
    .unwrap();
    let ndcg = find(&report, "better", PRIMARY);
    let gain = 1.0 - 1.0 / 3f64.log2(); // 2위 → 1위, 질의마다 같다
    assert!((ndcg.delta - gain).abs() < 1e-12);
    assert!((ndcg.ci_low - gain).abs() < 1e-12 && (ndcg.ci_high - gain).abs() < 1e-12);
    assert!(ndcg.p < 1e-3, "p = {}", ndcg.p);
    assert_eq!(ndcg.holm_family, 1);
    assert!(report.verdicts[0].promote, "{:?}", report.verdicts[0]);
}

#[test]
fn worse_run_is_held_with_negative_delta() {
    let q = qrels(1);
    let base = eval(&q, &run(|_| second()));
    let worse = eval(&q, &run(|_| vec!["x", "y", "r0"]));
    let report = compare(
        "base",
        &base,
        &[("worse".into(), worse)],
        &METRICS,
        &CompareConfig::default(),
    )
    .unwrap();
    let ndcg = find(&report, "worse", PRIMARY);
    assert!(ndcg.delta < 0.0 && ndcg.ci_high < 0.0);
    assert!(!report.verdicts[0].promote);
}

/// nDCG 는 확실히 오르지만 Recall@20 이 1 → 0.5 로 떨어지면 비열등 조건에서 막힌다.
#[test]
fn recall_guard_blocks_promotion() {
    let q = qrels(2);
    let base = eval(
        &q,
        &run(|_| vec!["a", "b", "c", "d", "e", "f", "g", "h", "r0", "r1"]),
    );
    let sharp = eval(&q, &run(|_| vec!["r0"]));
    let report = compare(
        "base",
        &base,
        &[("sharp".into(), sharp)],
        &METRICS,
        &CompareConfig::default(),
    )
    .unwrap();
    assert!(find(&report, "sharp", PRIMARY).ci_low > 0.0);
    let recall = find(&report, "sharp", GUARD);
    assert!((recall.delta + 0.5).abs() < 1e-12);
    let verdict = &report.verdicts[0];
    assert!(!verdict.promote);
    assert!(verdict.reasons[2].starts_with('✗'), "{:?}", verdict.reasons);
    assert!(verdict.reasons[0].starts_with('✓') && verdict.reasons[1].starts_with('✓'));
}

/// run 두 개면 지표마다 Holm 묶음 2, 기준과 같은 run 은 p = p_holm = 1.
#[test]
fn holm_family_is_the_runs_per_metric() {
    let q = qrels(1);
    let base = eval(&q, &run(|_| second()));
    let report = compare(
        "base",
        &base,
        &[
            ("better".into(), eval(&q, &run(|_| vec!["r0"]))),
            ("same".into(), eval(&q, &run(|_| second()))),
        ],
        &METRICS,
        &CompareConfig::default(),
    )
    .unwrap();
    for c in &report.comparisons {
        assert_eq!(c.holm_family, 2);
        assert!(c.p_holm >= c.p);
    }
    let same = find(&report, "same", PRIMARY);
    assert_eq!((same.p, same.p_holm), (1.0, 1.0));
    let better = find(&report, "better", PRIMARY);
    assert!((better.p_holm - (2.0 * better.p).min(1.0)).abs() < 1e-15);
}

/// 같은 (run 이름, 지표)의 숫자는 인자 순서와 무관하고, bootstrap 횟수를 바꿔도 p 는 그대로다.
#[test]
fn numbers_do_not_depend_on_argument_order_or_bootstrap_count() {
    let q = qrels(1);
    let base = eval(&q, &run(|_| second()));
    let mixed = |q: usize| {
        if q.is_multiple_of(3) {
            vec!["r0"]
        } else {
            vec!["x", "y", "r0"]
        }
    };
    let a = || ("a".to_owned(), eval(&q, &run(mixed)));
    let b = || {
        (
            "b".to_owned(),
            eval(
                &q,
                &run(|q| {
                    if q.is_multiple_of(2) {
                        vec!["r0"]
                    } else {
                        second()
                    }
                }),
            ),
        )
    };
    let config = CompareConfig::default();
    let ab = compare("base", &base, &[a(), b()], &METRICS, &config).unwrap();
    let ba = compare("base", &base, &[b(), a()], &METRICS, &config).unwrap();
    for metric in METRICS {
        let (x, y) = (find(&ab, "a", metric), find(&ba, "a", metric));
        assert_eq!(
            (x.ci_low, x.ci_high, x.p, x.p_holm),
            (y.ci_low, y.ci_high, y.p, y.p_holm)
        );
    }
    let fewer = CompareConfig {
        bootstrap: 2_000,
        ..CompareConfig::default()
    };
    let ab_fewer = compare("base", &base, &[a(), b()], &METRICS, &fewer).unwrap();
    for (x, y) in ab.comparisons.iter().zip(&ab_fewer.comparisons) {
        assert_eq!(x.p, y.p);
    }
}

#[test]
fn ambiguous_comparisons_are_rejected() {
    let q = qrels(1);
    let base = eval(&q, &run(|_| second()));
    let good = || eval(&q, &run(|_| vec!["r0"]));
    let config = CompareConfig::default();
    // 이름 겹침: 기준과, 서로.
    assert!(compare("base", &base, &[("base".into(), good())], &METRICS, &config).is_err());
    assert!(
        compare(
            "base",
            &base,
            &[("x".into(), good()), ("x".into(), good())],
            &METRICS,
            &config
        )
        .is_err()
    );
    // 지표 중복.
    assert!(
        compare(
            "base",
            &base,
            &[("x".into(), good())],
            &[PRIMARY, PRIMARY, GUARD],
            &config
        )
        .is_err()
    );
    // 질의 목록은 같지만 다른 qrels(정답 문서가 다르다)로 만든 평가.
    let mut other = String::new();
    for q in 0..N {
        other.push_str(&format!("q{q:03} 0 f{q}_0 1\n"));
    }
    let other = Qrels::parse(other.as_bytes()).unwrap();
    let foreign = Evaluation::new(&other, &run(|_| vec!["x"]), &METRICS);
    assert_eq!(foreign.qids, base.qids);
    assert!(compare("base", &base, &[("x".into(), foreign)], &METRICS, &config).is_err());
    // 설정 범위.
    for bad in [
        CompareConfig {
            margin: f64::INFINITY,
            ..CompareConfig::default()
        },
        CompareConfig {
            margin: -0.1,
            ..CompareConfig::default()
        },
        CompareConfig {
            level: 1.0,
            ..CompareConfig::default()
        },
        CompareConfig {
            alpha: 0.0,
            ..CompareConfig::default()
        },
        CompareConfig {
            bootstrap: 0,
            ..CompareConfig::default()
        },
    ] {
        assert!(compare("base", &base, &[("x".into(), good())], &METRICS, &bad).is_err());
    }
    // 평가 질의 0개(정답이 하나도 없는 qrels).
    let empty = Qrels::parse("q000 0 d 0\n".as_bytes()).unwrap();
    let none = Evaluation::new(&empty, &run(|_| vec!["x"]), &METRICS);
    assert!(
        compare(
            "base",
            &none,
            &[("x".into(), none.clone())],
            &METRICS,
            &config
        )
        .is_err()
    );
}

#[test]
fn verdict_note_when_rule_metrics_are_missing() {
    let q = qrels(1);
    let base = Evaluation::new(&q, &run(|_| second()), &[PRIMARY]);
    let better = Evaluation::new(&q, &run(|_| vec!["r0"]), &[PRIMARY]);
    let report = compare(
        "base",
        &base,
        &[("better".into(), better)],
        &[PRIMARY],
        &CompareConfig::default(),
    )
    .unwrap();
    assert!(report.verdicts.is_empty());
    assert!(report.verdict_note.is_some());
}

/// 독립 구현(파이썬)으로 낸 고정 시드 bootstrap 구간. 꼬리 계산·분위수 보간이 바뀌면 깨진다.
#[test]
fn fixed_seed_bootstrap_matches_independent_implementation() {
    let spread = [0.4, -0.1, 0.0, 0.25, 0.1, -0.05, 0.3, 0.0];
    let ci95 = stats::bootstrap_ci(&spread, 2_000, 0.95, &mut SplitMix64::new(9));
    let ci90 = stats::bootstrap_ci(&spread, 2_000, 0.90, &mut SplitMix64::new(9));
    assert!(
        (ci95.0 - -0.000_156_249_999_999_729_52).abs() < 1e-15,
        "{ci95:?}"
    );
    assert!((ci95.1 - 0.2375).abs() < 1e-15, "{ci95:?}");
    assert!(
        (ci90.0 - 0.012_499_999_999_999_995).abs() < 1e-15,
        "{ci90:?}"
    );
    assert!(
        (ci90.1 - 0.206_250_000_000_000_02).abs() < 1e-15,
        "{ci90:?}"
    );
}

/// 질의 70개(> 64, 난수 한 개의 비트를 다 쓰고 다음 난수로 넘어간다)의 몬테카를로 p.
/// 독립 구현(파이썬)의 값 (830 + 1)/(1000 + 1).
#[test]
fn monte_carlo_p_beyond_64_queries_matches_independent_implementation() {
    let diffs: Vec<f64> = (0..70)
        .map(|i| (((i * 37) % 11) as f64 - 5.0) / 20.0)
        .collect();
    let p = stats::randomization_p(&diffs, 1_000, &mut SplitMix64::new(5));
    assert_eq!(p, 831.0 / 1001.0);
}
