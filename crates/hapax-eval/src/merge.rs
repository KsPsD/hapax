//! 두 판정자의 판정(qrels)을 하나로 합친다 — 등급이 갈린 쌍을 고르고(`disagree`), 셋째 판정으로 쌍마다 세 등급의
//! 중앙값을 낸다(`median`).
//!
//! 잠금셋 판정 순서(결정 017): 판정자 A·B 가 같은 묶음을 한 번씩 판정한다 → 등급이 갈린 쌍만 셋째 판정자 C 가
//! 판정한다 → 쌍마다 A·B 가 같으면 그 등급, 갈리면 세 등급의 중앙값을 쓴다.
//!
//! A·B 는 같은 (qid, docid) 쌍 집합이어야 한다. 한쪽에만 있는 쌍은 판정이 빠졌거나 다른 풀의 판정이라는 뜻이라
//! 오류로 멈춘다. 등급은 정수 그대로 순서 척도로 다룬다.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};

use anyhow::{Result, bail, ensure};
use serde::Serialize;

use crate::trec::Qrels;

/// 쌍이 하나도 없으면 멈춘다. 경로를 잘못 줬거나 판정이 쓰이기 전의 `all.qrels` 를 준 것이라, 그대로 두면
/// "갈린 쌍 없음 → 셋째 판정 생략"으로 이어진다(PR #10 리뷰).
fn not_empty(pairs: &Graded) -> Result<()> {
    ensure!(
        !pairs.is_empty(),
        "판정 쌍이 0개다 — 빈 qrels 다(경로가 틀렸거나 판정이 아직 쓰이지 않았다)"
    );
    Ok(())
}

/// (qid, docid) → 등급. qid·docid 순으로 돈다.
pub type Graded = BTreeMap<(String, String), i32>;

fn graded(qrels: &Qrels) -> Graded {
    qrels
        .iter()
        .flat_map(|(qid, judgments)| {
            judgments
                .iter()
                .map(move |(docid, &grade)| ((qid.to_owned(), docid.clone()), grade))
        })
        .collect()
}

/// 두 판정의 쌍 집합이 같은지 본다. 다르면 한쪽에만 있는 쌍의 수와 예 하나를 말한다.
fn same_pairs(a: &Graded, b: &Graded) -> Result<()> {
    let only = |x: &Graded, y: &Graded| -> Vec<(String, String)> {
        x.keys()
            .filter(|key| !y.contains_key(*key))
            .cloned()
            .collect()
    };
    let (only_a, only_b) = (only(a, b), only(b, a));
    if only_a.is_empty() && only_b.is_empty() {
        return Ok(());
    }
    let example = only_a
        .first()
        .map(|(q, d)| format!("A 에만 ({q}, {d})"))
        .or_else(|| only_b.first().map(|(q, d)| format!("B 에만 ({q}, {d})")))
        .unwrap_or_default();
    bail!(
        "두 판정의 쌍이 다르다: A 에만 {} · B 에만 {} (예: {example}) — 같은 묶음을 판정한 qrels 를 줘라",
        only_a.len(),
        only_b.len()
    )
}

/// 등급이 갈린 쌍.
#[derive(Debug, Clone, Serialize)]
pub struct Disagreement {
    /// 두 판정에 모두 있는 쌍의 수(= 각 판정의 쌍 수).
    pub pairs: usize,
    /// 등급이 다른 쌍(qid·docid 순).
    pub split: Vec<(String, String)>,
}

impl Disagreement {
    /// 갈린 쌍의 비율. 쌍이 없으면 NaN.
    pub fn rate(&self) -> f64 {
        if self.pairs == 0 {
            f64::NAN
        } else {
            self.split.len() as f64 / self.pairs as f64
        }
    }
}

/// 두 판정에서 등급이 갈린 쌍을 고른다. 한쪽에만 있는 쌍이 있거나 쌍이 하나도 없으면 오류다.
pub fn disagreements(a: &Qrels, b: &Qrels) -> Result<Disagreement> {
    let (a, b) = (graded(a), graded(b));
    same_pairs(&a, &b)?;
    not_empty(&a)?;
    let split = a
        .iter()
        .filter(|(key, grade)| b[*key] != **grade)
        .map(|(key, _)| key.clone())
        .collect();
    Ok(Disagreement {
        pairs: a.len(),
        split,
    })
}

/// 갈린 쌍을 `qid<TAB>docid` 줄로 쓴다(`hapax-bench pool --extra` 의 입력 꼴).
pub fn write_pairs(out: &mut impl Write, pairs: &[(String, String)]) -> io::Result<()> {
    for (qid, docid) in pairs {
        writeln!(out, "{qid}\t{docid}")?;
    }
    Ok(())
}

/// 합친 판정과 그 내역.
#[derive(Debug, Clone, Serialize)]
pub struct Merged {
    #[serde(skip)]
    pub grades: Graded,
    /// 전체 쌍 수.
    pub pairs: usize,
    /// A·B 등급이 같아 그대로 쓴 쌍.
    pub agreed: usize,
    /// A·B 가 갈려 세 등급의 중앙값을 쓴 쌍.
    pub resolved: usize,
    /// 그 가운데 중앙값이 C 의 등급인 쌍(C 가 A·B 사이에 있거나 한쪽과 같다).
    pub resolved_to_third: usize,
    /// C 에 있었지만 A·B 가 같아 쓰지 않은 쌍.
    pub third_unused: usize,
}

fn median3(a: i32, b: i32, c: i32) -> i32 {
    a.max(b).min(a.min(b).max(c))
}

/// A·B 가 같은 쌍은 그 등급, 갈린 쌍은 A·B·C 의 중앙값.
///
/// - A·B 의 쌍 집합이 다르거나 쌍이 하나도 없으면 오류다.
/// - 갈린 쌍이 있는데 C 가 없거나 C 에 그 쌍이 없으면 오류다.
/// - C 에 A·B 에 없는 쌍이 있으면 오류다(다른 풀의 판정).
/// - C 에 A·B 가 같은 쌍이 있어도 쓰지 않는다(`third_unused` 로 센다). 셋째 판정자가 갈린 쌍만 판정한다는 계획을
///   어긴 입력일 수 있어 수를 알린다.
pub fn median(a: &Qrels, b: &Qrels, c: Option<&Qrels>) -> Result<Merged> {
    let (a, b) = (graded(a), graded(b));
    same_pairs(&a, &b)?;
    not_empty(&a)?;
    let c = c.map(graded).unwrap_or_default();
    let outside: Vec<&(String, String)> = c.keys().filter(|key| !a.contains_key(*key)).collect();
    if let Some((qid, docid)) = outside.first() {
        bail!(
            "셋째 판정에 A·B 에 없는 쌍이 {}개 있다(예: ({qid}, {docid})) — 같은 풀의 판정인지 확인하라",
            outside.len()
        );
    }
    let mut merged = Merged {
        grades: Graded::new(),
        pairs: a.len(),
        agreed: 0,
        resolved: 0,
        resolved_to_third: 0,
        third_unused: 0,
    };
    let mut lacking: BTreeSet<&(String, String)> = BTreeSet::new();
    for (key, &ga) in &a {
        let gb = b[key];
        let grade = if ga == gb {
            merged.agreed += 1;
            if c.contains_key(key) {
                merged.third_unused += 1;
            }
            ga
        } else if let Some(&gc) = c.get(key) {
            merged.resolved += 1;
            let m = median3(ga, gb, gc);
            if m == gc {
                merged.resolved_to_third += 1;
            }
            m
        } else {
            lacking.insert(key);
            continue;
        };
        merged.grades.insert(key.clone(), grade);
    }
    if let Some((qid, docid)) = lacking.first() {
        bail!(
            "A·B 가 갈린 쌍 {}개에 셋째 판정이 없다(예: ({qid}, {docid})) — `disagree` 로 고른 쌍을 셋째 판정자로 판정해 --qrels 로 셋째에 줘라",
            lacking.len()
        );
    }
    Ok(merged)
}

/// 합친 판정을 TREC qrels(`qid 0 docid grade`, qid·docid 순)로 쓴다.
pub fn write_qrels(out: &mut impl Write, grades: &Graded) -> io::Result<()> {
    for ((qid, docid), grade) in grades {
        writeln!(out, "{qid} 0 {docid} {grade}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qrels(text: &str) -> Qrels {
        Qrels::parse(text.as_bytes()).unwrap()
    }

    #[test]
    fn median_of_three_is_the_middle_grade() {
        for (a, b, c, m) in [
            (0, 2, 1, 1),
            (0, 2, 0, 0),
            (0, 2, 2, 2),
            (2, 0, 1, 1),
            (1, 2, 0, 1),
            (2, 1, 0, 1),
        ] {
            assert_eq!(median3(a, b, c), m, "{a} {b} {c}");
        }
    }

    #[test]
    fn disagree_lists_split_pairs_in_order() {
        let a = qrels("q2 0 x 1\nq1 0 b 2\nq1 0 a 0\nq1 0 c 1\n");
        let b = qrels("q1 0 a 0\nq1 0 b 1\nq1 0 c 0\nq2 0 x 1\n");
        let found = disagreements(&a, &b).unwrap();
        assert_eq!(found.pairs, 4);
        assert_eq!(
            found.split,
            [("q1".into(), "b".into()), ("q1".into(), "c".into())]
        );
        assert_eq!(found.rate(), 0.5);
        let mut text = Vec::new();
        write_pairs(&mut text, &found.split).unwrap();
        assert_eq!(String::from_utf8(text).unwrap(), "q1\tb\nq1\tc\n");
    }

    #[test]
    fn empty_judgments_are_errors() {
        let empty = qrels("");
        let error = disagreements(&empty, &empty).unwrap_err().to_string();
        assert!(error.contains("판정 쌍이 0개다"), "{error}");
        assert!(median(&empty, &empty, None).is_err());
        // 갈린 쌍이 없는 것은 오류가 아니다(쌍이 있으면).
        let one = qrels("q1 0 a 1\n");
        assert!(disagreements(&one, &one).unwrap().split.is_empty());
    }

    #[test]
    fn one_sided_pairs_are_errors() {
        let a = qrels("q1 0 a 0\nq1 0 b 1\n");
        let b = qrels("q1 0 a 0\n");
        let error = disagreements(&a, &b).unwrap_err().to_string();
        assert!(error.contains("A 에만 1 · B 에만 0"), "{error}");
        assert!(error.contains("(q1, b)"), "{error}");
        assert!(median(&b, &a, None).is_err());
    }

    #[test]
    fn median_keeps_agreed_grades_and_resolves_split_pairs_with_the_third() {
        let a = qrels("q1 0 a 0\nq1 0 b 2\nq1 0 c 1\nq1 0 d 0\n");
        let b = qrels("q1 0 a 0\nq1 0 b 0\nq1 0 c 2\nq1 0 d 0\n");
        // a 는 A·B 가 같아 C 의 2 를 쓰지 않는다. b 는 (2, 0, 1) → 1, c 는 (1, 2, 1) → 1.
        let c = qrels("q1 0 a 2\nq1 0 b 1\nq1 0 c 1\n");
        let merged = median(&a, &b, Some(&c)).unwrap();
        assert_eq!(
            (
                merged.pairs,
                merged.agreed,
                merged.resolved,
                merged.resolved_to_third,
                merged.third_unused
            ),
            (4, 2, 2, 2, 1)
        );
        let mut text = Vec::new();
        write_qrels(&mut text, &merged.grades).unwrap();
        assert_eq!(
            String::from_utf8(text).unwrap(),
            "q1 0 a 0\nq1 0 b 1\nq1 0 c 1\nq1 0 d 0\n"
        );
    }

    #[test]
    fn median_needs_the_third_for_every_split_pair() {
        let a = qrels("q1 0 a 0\nq1 0 b 2\n");
        let b = qrels("q1 0 a 1\nq1 0 b 2\n");
        let error = median(&a, &b, None).unwrap_err().to_string();
        assert!(error.contains("갈린 쌍 1개에 셋째 판정이 없다"), "{error}");
        let c = qrels("q1 0 b 0\n");
        assert!(median(&a, &b, Some(&c)).is_err(), "갈린 a 가 C 에 없다");
        // 갈린 쌍이 없으면 C 없이도 된다.
        let same = median(&b, &b, None).unwrap();
        assert_eq!((same.agreed, same.resolved), (2, 0));
        // C 에 A·B 에 없는 쌍이 있으면 멈춘다.
        let stray = qrels("q1 0 a 1\nq9 0 z 1\n");
        let error = median(&a, &b, Some(&stray)).unwrap_err().to_string();
        assert!(error.contains("A·B 에 없는 쌍이 1개"), "{error}");
    }
}
