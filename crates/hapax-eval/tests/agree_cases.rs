//! 판정자 일치도 손계산 사례.

use hapax_eval::{Qrels, agreement};

fn qrels(text: &str) -> Qrels {
    Qrels::parse(text.as_bytes()).unwrap()
}

fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-12, "{a} vs {b}");
}

/// 등급 0/1/2, 쌍 넷: a = [0,1,2,2], b = [0,2,2,1].
/// p_o = 2/4, 주변 분포는 둘 다 (1/4, 1/4, 2/4) → p_e = 6/16 → κ = (0.5 − 0.375)/0.625 = 0.2.
/// 선형: ΣwO = (1+1)/4 = 0.5, ΣwE = 14/16 → κ_w = 1 − 0.5/0.875 = 3/7.
/// 이차: ΣwO = 0.5, ΣwE = 22/16 → κ_w = 1 − 0.5/1.375 = 7/11.
#[test]
fn three_grades_by_hand() {
    let a = qrels("q 0 d1 0\nq 0 d2 1\nq 0 d3 2\nq 0 d4 2\n");
    let b = qrels("q 0 d1 0\nq 0 d2 2\nq 0 d3 2\nq 0 d4 1\n");
    let r = agreement(&a, &b);
    assert_eq!((r.pairs, r.only_a, r.only_b), (4, 0, 0));
    close(r.exact, 0.5);
    close(r.kappa, 0.2);
    close(r.kappa_linear, 3.0 / 7.0);
    close(r.kappa_quadratic, 7.0 / 11.0);
    assert_eq!(r.confusion, [(0, 0, 1), (1, 2, 1), (2, 1, 1), (2, 2, 1)]);
}

/// 두 등급이면 세 κ 가 같다: a = [1,1,0,0], b = [1,0,0,0] → p_o 3/4, p_e 1/2, κ = 0.5.
/// 한쪽만 판정한 쌍은 세지 않고 개수만 낸다.
#[test]
fn binary_grades_and_unshared_pairs() {
    let a = qrels("q 0 d1 1\nq 0 d2 1\nq 0 d3 0\nq 0 d4 0\nq 0 only_a 1\n");
    let b = qrels("q 0 d1 1\nq 0 d2 0\nq 0 d3 0\nq 0 d4 0\nr 0 only_b 0\n");
    let r = agreement(&a, &b);
    assert_eq!((r.pairs, r.only_a, r.only_b), (4, 1, 1));
    close(r.kappa, 0.5);
    close(r.kappa_linear, 0.5);
    close(r.kappa_quadratic, 0.5);
}

/// 완전 일치면 κ = 1, 두 쪽 모두 한 등급만 쓰면 기대 불일치가 0이라 κ 는 NaN.
#[test]
fn perfect_and_degenerate() {
    let a = qrels("q 0 d1 2\nq 0 d2 0\nq 0 d3 1\n");
    let r = agreement(&a, &a);
    close(r.kappa, 1.0);
    close(r.kappa_linear, 1.0);
    let flat = qrels("q 0 d1 1\nq 0 d2 1\n");
    let r = agreement(&flat, &flat);
    close(r.exact, 1.0);
    assert!(r.kappa.is_nan() && r.kappa_linear.is_nan());
}
