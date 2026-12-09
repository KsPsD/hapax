//! 손으로 계산한 10가지 사례. 기대값 옆에 계산식을 적었다.
//! 이 사례들이 깨지면 이 평가기로 낸 모든 숫자를 믿을 수 없다.

use hapax_eval::stats::{self, SplitMix64};
use hapax_eval::{Evaluation, Metric, Qrels, Run};

const EPS: f64 = 1e-12;

fn qrels(text: &str) -> Qrels {
    Qrels::parse(text.as_bytes()).expect("qrels")
}

fn run(text: &str) -> Run {
    Run::parse(text.as_bytes()).expect("run")
}

fn evaluate(qrels_text: &str, run_text: &str, metrics: &[&str]) -> Evaluation {
    let metrics: Vec<Metric> = metrics.iter().map(|m| m.parse().unwrap()).collect();
    Evaluation::new(&qrels(qrels_text), &run(run_text), &metrics)
}

fn value(evaluation: &Evaluation, metric: &str, query: usize) -> f64 {
    evaluation.column(metric.parse().unwrap()).unwrap()[query]
}

fn assert_close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < EPS,
        "실제 {actual} ≠ 기대 {expected}"
    );
}

const ALL: [&str; 6] = [
    "ndcg@10",
    "recall@20",
    "mrr@10",
    "success@20",
    "judged@10",
    "recall@10",
];

/// 사례 1 — 유일한 정답이 1위: 모든 지표 1, judged@10 = 1/10.
#[test]
fn case01_single_relevant_at_rank_one() {
    let e = evaluate("q1 0 d1 1\n", "q1 Q0 d1 1 9.0 t\nq1 Q0 d2 2 8.0 t\n", &ALL);
    for metric in ["ndcg@10", "recall@20", "mrr@10", "success@20", "recall@10"] {
        assert_close(value(&e, metric, 0), 1.0);
    }
    assert_close(value(&e, "judged@10", 0), 0.1);
}

/// 사례 2 — 유일한 정답이 2위: nDCG@10 = (1/log2 3)/(1/log2 2) = 0.6309…, MRR@10 = 1/2.
#[test]
fn case02_single_relevant_at_rank_two() {
    let e = evaluate("q1 0 d1 1\n", "q1 Q0 d9 1 9.0 t\nq1 Q0 d1 2 8.0 t\n", &ALL);
    assert_close(value(&e, "ndcg@10", 0), 0.630_929_753_571_457_5);
    assert_close(value(&e, "ndcg@10", 0), 1.0 / 3f64.log2());
    assert_close(value(&e, "mrr@10", 0), 0.5);
    assert_close(value(&e, "recall@20", 0), 1.0);
}

/// 사례 3 — 등급 판정, 정답 하나는 못 찾음.
/// 판정 d1=2, d2=1, d3=1, d4=0 · 결과 [d4, d1, d2]
/// DCG = 0/log2 2 + 2/log2 3 + 1/log2 4 = 1.76186
/// IDCG = 2/log2 2 + 1/log2 3 + 1/log2 4 = 3.13093 → nDCG@10 = 0.56273
/// Recall@20 = 2/3, MRR@10 = 1/2, judged@10 = 3/10.
#[test]
fn case03_graded_partial() {
    let e = evaluate(
        "q1 0 d1 2\nq1 0 d2 1\nq1 0 d3 1\nq1 0 d4 0\n",
        "q1 Q0 d4 1 3.0 t\nq1 Q0 d1 2 2.0 t\nq1 Q0 d2 3 1.0 t\n",
        &ALL,
    );
    assert_close(value(&e, "ndcg@10", 0), 0.562_727_255_420_904_4);
    assert_close(
        value(&e, "ndcg@10", 0),
        (2.0 / 3f64.log2() + 0.5) / (2.0 + 1.0 / 3f64.log2() + 0.5),
    );
    assert_close(value(&e, "recall@20", 0), 2.0 / 3.0);
    assert_close(value(&e, "mrr@10", 0), 0.5);
    assert_close(value(&e, "judged@10", 0), 0.3);
}

/// 사례 4 — 정답이 11위: 컷오프 10 지표는 0, 컷오프 20 지표는 1.
#[test]
fn case04_cutoff_boundary() {
    let mut run_text = String::new();
    for rank in 1..=10 {
        run_text.push_str(&format!("q1 Q0 n{rank} {rank} {} t\n", 100 - rank));
    }
    run_text.push_str("q1 Q0 d1 11 50 t\n");
    let e = evaluate("q1 0 d1 1\n", &run_text, &ALL);
    assert_close(value(&e, "ndcg@10", 0), 0.0);
    assert_close(value(&e, "mrr@10", 0), 0.0);
    assert_close(value(&e, "recall@10", 0), 0.0);
    assert_close(value(&e, "recall@20", 0), 1.0);
    assert_close(value(&e, "success@20", 0), 1.0);
    assert_close(value(&e, "judged@10", 0), 0.0);
}

/// 사례 5 — run 에 없는 질의는 0점으로 평균에 들어간다: (1 + 0)/2 = 0.5.
#[test]
fn case05_missing_query_counts_as_zero() {
    let e = evaluate("q1 0 d1 1\nq2 0 d2 1\n", "q1 Q0 d1 1 1.0 t\n", &["ndcg@10"]);
    assert_eq!(e.qids, ["q1", "q2"]);
    assert_eq!(e.missing_from_run, ["q2"]);
    assert_close(e.mean(Metric::Ndcg(10)).unwrap(), 0.5);
    // 빠진 질의의 값은 +0 이다(-0 이면 질의별 출력에 `-0` 으로 찍힌다).
    let missing = e.column(Metric::Ndcg(10)).unwrap()[1];
    assert!(missing == 0.0 && missing.is_sign_positive(), "{missing:?}");
}

/// 사례 6 — 정답이 없는 질의(q4)는 빼고, qrels 에 없는 질의(q3)는 무시한다.
#[test]
fn case06_unjudgeable_and_unknown_queries() {
    let e = evaluate(
        "q1 0 d1 1\nq4 0 d9 0\n",
        "q1 Q0 d1 1 1.0 t\nq3 Q0 d5 1 1.0 t\n",
        &["ndcg@10"],
    );
    assert_eq!(e.qids, ["q1"]);
    assert_eq!(e.skipped_no_relevant, ["q4"]);
    assert_eq!(e.run_only, ["q3"]);
    assert_close(e.mean(Metric::Ndcg(10)).unwrap(), 1.0);
}

/// 사례 7 — 순서는 rank 열이 정한다. 파일에서 2위 줄이 먼저 나오고 점수도 더 높지만,
/// rank 1 인 정답 dA 가 1위다(trec_eval 처럼 점수로 다시 정렬하면 MRR 은 0.5 가 된다).
#[test]
fn case07_rank_column_defines_order() {
    let e = evaluate(
        "q1 0 dA 1\n",
        "q1 Q0 dB 2 9.0 t\nq1 Q0 dA 1 1.0 t\n",
        &["mrr@10"],
    );
    assert_close(value(&e, "mrr@10", 0), 1.0);
}

/// 사례 8 — 모호한 입력은 거부한다: run 안 docid 중복, qrels 등급 충돌, 형식 오류.
#[test]
fn case08_ambiguous_input_is_rejected() {
    assert!(Run::parse("q1 Q0 d1 1 2.0 t\nq1 Q0 d1 2 1.0 t\n".as_bytes()).is_err());
    assert!(Qrels::parse("q1 0 d1 1\nq1 0 d1 2\n".as_bytes()).is_err());
    assert!(Qrels::parse("q1 0 d1 1\nq1 0 d1 1\n".as_bytes()).is_ok());
    assert!(Run::parse("q1 Q0 d1 1\n".as_bytes()).is_err());
    assert!(Run::parse("q1 Q0 d1 1 NaN t\n".as_bytes()).is_err());
    assert!(Qrels::parse("q1 0 d1 high\n".as_bytes()).is_err());
}

/// 사례 9 — Holm: p = [0.01, 0.04, 0.03], m = 3.
/// 정렬 0.01, 0.03, 0.04 → 3×0.01 = 0.03, max(0.03, 2×0.03) = 0.06, max(0.06, 1×0.04) = 0.06.
#[test]
fn case09_holm_step_down() {
    let adjusted = stats::holm(&[0.01, 0.04, 0.03]);
    assert_close(adjusted[0], 0.03);
    assert_close(adjusted[1], 0.06);
    assert_close(adjusted[2], 0.06);
    assert_close(stats::holm(&[0.6, 0.9])[1], 1.0);
}

/// 사례 10 — 쌍대 통계, d = [0.1, 0.2, 0.3].
/// 평균 0.2, σ_d = √((0.01 + 0 + 0.01)/2) = 0.1,
/// 검출 한계 = (1.95996 + 0.84162)·0.1/√3 = 0.16175,
/// 부호 뒤집기 8가지 중 |합| ≥ 0.6 은 (+,+,+)·(−,−,−) 둘 → p = 2/8 = 0.25.
/// 모든 차이가 같으면 bootstrap 구간은 한 점이다.
#[test]
fn case10_paired_statistics() {
    let d = [0.1, 0.2, 0.3];
    assert_close(stats::mean(&d), 0.2);
    assert_close(stats::sample_sd(&d), 0.1);
    assert_close(
        stats::minimum_detectable_effect(stats::sample_sd(&d), d.len()),
        0.161_749_597_983_519_9,
    );
    let mut rng = SplitMix64::new(42);
    let error = Metric::Ndcg(10).rounding_error();
    assert_close(stats::randomization_p(&d, error, 0, &mut rng), 0.25);

    let constant = [0.05; 5];
    let (low, high) = stats::bootstrap_ci(&constant, 1_000, 0.95, &mut SplitMix64::new(1));
    assert_close(low, stats::mean(&constant));
    assert_close(high, stats::mean(&constant));

    let spread = [0.4, -0.1, 0.0, 0.25, 0.1, -0.05, 0.3, 0.0];
    let first = stats::bootstrap_ci(&spread, 2_000, 0.95, &mut SplitMix64::new(9));
    let again = stats::bootstrap_ci(&spread, 2_000, 0.95, &mut SplitMix64::new(9));
    assert_eq!(first, again, "같은 시드면 같은 구간");
    assert!(first.0 < stats::mean(&spread) && stats::mean(&spread) < first.1);
}

/// 사례 11 — 정답이 k 보다 많다(정답 12개, 결과는 그중 10개).
/// 이상 DCG 는 상위 10개만 세므로 nDCG@10 = 1, Recall 분모는 전체 정답 12 → Recall@10 = Recall@20 = 10/12.
#[test]
fn case11_more_relevant_than_cutoff() {
    let qrels_text: String = (1..=12).map(|i| format!("q1 0 d{i} 1\n")).collect();
    let run_text: String = (1..=10)
        .map(|i| format!("q1 Q0 d{i} {i} {} t\n", 100 - i))
        .collect();
    let e = evaluate(&qrels_text, &run_text, &ALL);
    assert_close(value(&e, "ndcg@10", 0), 1.0);
    assert_close(value(&e, "recall@10", 0), 10.0 / 12.0);
    assert_close(value(&e, "recall@20", 0), 10.0 / 12.0);
}

/// 사례 12 — 음수 등급은 정답이 아니고 이득 0 이다. 판정 d1=−1, d2=1 · 결과 [d1, d2]
/// DCG = 0 + 1/log2 3, IDCG = 1 → nDCG@10 = 0.6309, MRR@10 = 1/2, judged@10 = 2/10.
#[test]
fn case12_negative_grade_is_zero_gain() {
    let e = evaluate(
        "q1 0 d1 -1\nq1 0 d2 1\n",
        "q1 Q0 d1 1 2.0 t\nq1 Q0 d2 2 1.0 t\n",
        &ALL,
    );
    assert_close(value(&e, "ndcg@10", 0), 1.0 / 3f64.log2());
    assert_close(value(&e, "mrr@10", 0), 0.5);
    assert_close(value(&e, "judged@10", 0), 0.2);
    assert_close(value(&e, "recall@20", 0), 1.0);
}

/// 사례 13 — 첫 줄 BOM 은 벗기고, run 은 여섯 필드만 받고, rank 동점·score 역전은 센다.
#[test]
fn case13_input_hygiene() {
    let e = evaluate(
        "\u{FEFF}q1 0 d1 1\n",
        "\u{FEFF}q1 Q0 d1 1 1.0 t\n",
        &["ndcg@10"],
    );
    assert_eq!(e.qids, ["q1"]);
    assert_close(value(&e, "ndcg@10", 0), 1.0);
    // tag 를 뺀 다섯 필드 줄과, tag 있는 줄의 공백 섞인 docid(일곱 토큰)는 거부한다.
    assert!(Run::parse("q1 Q0 d1 1 1.0\n".as_bytes()).is_err());
    assert!(Run::parse("q1 Q0 d 1 1 1.0 t\n".as_bytes()).is_err());
    let r = run("q1 Q0 a 1 1.0 t\nq1 Q0 b 1 2.0 t\nq2 Q0 c 1 3.0 t\nq2 Q0 d 2 2.0 t\n");
    assert_eq!(r.warnings().queries_with_tied_ranks, 1);
    assert_eq!(r.warnings().queries_with_score_inversions, 1);
    assert_eq!(r.warnings().queries_with_score_ties, 0);
    assert_eq!(r.ranking("q1"), ["a", "b"]);
    // rank 는 다른데 score 가 같다: trec_eval 은 docid 로 다시 정렬하는 곳이라 따로 센다.
    let ties = run("q1 Q0 a 1 5 t\nq1 Q0 b 2 5 t\nq2 Q0 c 1 2 t\nq2 Q0 d 2 1 t\n");
    assert_eq!(ties.warnings().queries_with_score_ties, 1);
    assert_eq!(ties.warnings().queries_with_score_inversions, 0);
}

/// 사례 14 — qrels 지문은 줄 순서·같은 등급 중복과 무관하고, 등급 하나만 달라도 바뀐다.
#[test]
fn case14_qrels_fingerprint() {
    let a = qrels("q1 0 d1 1\nq1 0 d2 0\nq2 0 d3 2\n");
    let b = qrels("q2 0 d3 2\nq1 0 d2 0\nq1 0 d1 1\nq1 0 d1 1\n");
    let c = qrels("q1 0 d1 1\nq1 0 d2 1\nq2 0 d3 2\n");
    assert_eq!(a.fingerprint(), b.fingerprint());
    assert_ne!(a.fingerprint(), c.fingerprint());
    // ID 에 제어문자가 있어도 다른 판정 집합은 다른 지문이다. 구분자 직렬화에서는
    // {a=1, b=1} 과 {"a␟\u{1}\0\0\0␞b"=1} 이 같은 바이트열이 됐다(공백이 아니라 한 ID 로 읽힌다).
    let two = qrels("q 0 a 1\nq 0 b 1\n");
    let one = qrels("q 0 a\u{1f}\u{1}\u{0}\u{0}\u{0}\u{1e}b 1\n");
    assert_eq!(one.get("q").unwrap().len(), 1);
    assert_ne!(two.fingerprint(), one.fingerprint());
    // 판정 개수가 같아도: {a, "b␟\u{1}\0\0\0c"} 와 {"a␟\u{1}\0\0\0b", c} 는 ID 를 구분자로 끝내는
    // 직렬화에서 같은 바이트열이다. ID 마다 길이를 앞에 붙여야 갈린다.
    let left = qrels("q 0 a 1\nq 0 b\u{1f}\u{1}\u{0}\u{0}\u{0}c 1\n");
    let right = qrels("q 0 a\u{1f}\u{1}\u{0}\u{0}\u{0}b 1\nq 0 c 1\n");
    assert_eq!(
        (left.get("q").unwrap().len(), right.get("q").unwrap().len()),
        (2, 2)
    );
    assert_ne!(left.fingerprint(), right.fingerprint());
    // 구분자도 길이도 없이 이어 붙이면: 등급 1 의 바이트 01 00 00 00 이 ID 안에 들어가 같은 바이트열이 된다.
    let left = qrels("q 0 a 1\nq 0 b\u{1}\u{0}\u{0}\u{0}c 1\n");
    let right = qrels("q 0 a\u{1}\u{0}\u{0}\u{0}b 1\nq 0 c 1\n");
    assert_ne!(left.fingerprint(), right.fingerprint());
}
