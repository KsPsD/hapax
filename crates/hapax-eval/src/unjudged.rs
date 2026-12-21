//! run 들의 상위 N 합집합에서 아직 판정이 없는 (질의, 문서) 쌍을 고른다(`unjudged`).
//!
//! 새 팔의 run 을 평가하기 전에, 그 상위 N 가운데 이미 판정한 쌍은 다시 판정하지 않고 판정 없는 쌍만 판정한다.
//! 고른 쌍은 `qid<TAB>docid` 로 써서 `hapax-bench pool --depth 0 --extra` 로 판정 묶음을 만든다.
//!
//! - 상위 N 은 `eval` 이 지표 `@N` 에서 보는 문서와 같다([`top_k`]: rank 순서, 같은 rank 는 파일 순서).
//! - 판정은 여러 qrels 의 합집합이다. 등급(0 포함)이 있으면 판정한 쌍이다. 같은 쌍이 여러 파일에 같은 등급으로
//!   있으면 하나로 보고, 등급이 다르면 오류다(한 파일 안의 중복과 같은 규칙, [`Qrels::parse`]).
//! - 질의 목록(`--topics`, 꼭 준다)의 질의만 보고, run 에 목록 밖 질의가 있으면 오류다(잠금 질의가 섞인 run 을 막는다).
//! - run 옆 조건 파일(`<run>.cond.json`)이 있으면 `hapax-bench pool` 과 같은 뜻으로 출처를 견준다([`check_conditions`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::Value;

use crate::metrics::top_k;
use crate::trec::{Qrels, Run};

/// (qid, docid).
pub type Pair = (String, String);

/// 여러 판정의 합집합: (qid, docid) → 등급. `inputs` 는 (이름, 판정) 이고 이름은 오류 글에만 쓴다.
///
/// 같은 쌍이 여러 판정에 같은 등급으로 있으면 하나로 본다. 등급이 다르면 오류다 — 어느 판정을 따를지는
/// `median` 이 정할 일이고, 여기서 한쪽을 고르면 판정한 쌍인지는 같아도 그 뒤 평가에 쓸 qrels 가 모호해진다.
pub fn judged_union(inputs: &[(String, &Qrels)]) -> Result<HashMap<Pair, i32>> {
    let mut union: HashMap<Pair, (i32, usize)> = HashMap::new();
    for (index, (_, qrels)) in inputs.iter().enumerate() {
        for (qid, judgments) in qrels.iter() {
            for (docid, &grade) in judgments {
                let key = (qid.to_owned(), docid.clone());
                match union.get(&key) {
                    Some(&(previous, from)) if previous != grade => bail!(
                        "({qid}, {docid}) 의 등급이 {} 에서 {previous}, {} 에서 {grade} 로 충돌한다 — 갈린 판정은 `median` 으로 먼저 합쳐라",
                        inputs[from].0,
                        inputs[index].0
                    ),
                    Some(_) => {}
                    None => {
                        union.insert(key, (grade, index));
                    }
                }
            }
        }
    }
    Ok(union
        .into_iter()
        .map(|(key, (grade, _))| (key, grade))
        .collect())
}

/// 질의 파일(`qid<TAB>질의`)의 qid 를 파일 순서로 읽는다. `hapax-bench pool --topics` 와 같은 꼴이다: 빈 줄과 `#` 로
/// 시작하는 줄은 건너뛰고, 탭이 없거나 qid 가 비었거나 공백을 담거나 두 번 나오면 오류다.
///
/// 첫 줄의 UTF-8 BOM 은 오류다. `pool --topics` 는 BOM 을 벗기지 않아 첫 qid 가 `\u{FEFF}q1` 이 되므로, 여기서 벗기면
/// 두 도구의 질의가 갈린다.
pub fn read_topics(text: &str) -> Result<Vec<String>> {
    ensure!(
        !text.starts_with('\u{FEFF}'),
        "질의 파일이 UTF-8 BOM 으로 시작한다 — `hapax-bench pool --topics` 는 BOM 을 벗기지 않아 첫 qid 가 달라진다. BOM 을 지워라"
    );
    let mut qids = Vec::new();
    let mut seen = BTreeSet::new();
    for (index, line) in text.lines().enumerate() {
        let line_no = index + 1;
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((qid, _)) = line.split_once('\t') else {
            bail!("질의 파일 {line_no}행: 탭으로 나뉜 두 칸이 아니다");
        };
        let qid = qid.trim();
        ensure!(
            !qid.is_empty() && !qid.chars().any(char::is_whitespace),
            "질의 파일 {line_no}행: 첫 칸이 비었거나 공백을 담고 있다"
        );
        ensure!(
            seen.insert(qid.to_owned()),
            "질의 파일에 qid {qid} 가 두 번 있다"
        );
        qids.push(qid.to_owned());
    }
    ensure!(!qids.is_empty(), "질의 파일에 질의가 없다");
    Ok(qids)
}

/// run 하나의 기여.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunCount {
    pub run: String,
    /// 상위 N 에 든 쌍(판정 유무 무관).
    pub top_pairs: usize,
    /// 상위 N 에 든 판정 없는 쌍.
    pub unjudged: usize,
    /// 그 가운데 이 run 만 상위 N 에 올린 쌍.
    pub unjudged_only: usize,
    /// 본 질의 가운데 이 run 에 결과가 없는 질의 수.
    pub missing_queries: usize,
}

/// 고른 결과.
#[derive(Debug, Clone, Serialize)]
pub struct Unjudged {
    pub depth: usize,
    /// 본 질의 수(`--topics` 의 질의).
    pub queries: usize,
    /// 상위 N 합집합의 쌍 수.
    pub pairs: usize,
    /// 그 가운데 판정한 쌍 수.
    pub judged: usize,
    /// 판정 없는 쌍 수(= `list` 의 길이).
    pub unjudged: usize,
    /// 판정 없는 쌍이 하나라도 있는 질의 수.
    pub queries_with_unjudged: usize,
    pub runs: Vec<RunCount>,
    /// 판정 없는 쌍(qid, docid 순).
    #[serde(skip)]
    pub list: Vec<Pair>,
}

/// `runs` 의 상위 `depth` 합집합에서 `judged` 에 없는 쌍을 고른다. `runs` 는 (이름, run) 이다.
///
/// 오류: `depth` 가 0, run 이 없음, 줄이 없는 run(경로를 잘못 줬거나 검색이 돌지 않았다 — 그 팔의 쌍이 조용히
/// 빠진다), `#` 으로 시작하는 qid(`pool --extra` 가 그 줄을 주석으로 버린다), run 에 `topics` 밖의 질의가 있음.
pub fn unjudged(
    judged: &HashMap<Pair, i32>,
    runs: &[(String, &Run)],
    topics: &[String],
    depth: usize,
) -> Result<Unjudged> {
    ensure!(depth > 0, "--depth 는 1 이상이다");
    ensure!(!runs.is_empty(), "run 이 없다");
    for (name, run) in runs {
        ensure!(
            run.qids().next().is_some(),
            "[{name}] run 에 줄이 없다 — 경로가 틀렸거나 검색이 돌지 않았다"
        );
    }
    for (name, run) in runs {
        if let Some(qid) = run.qids().find(|q| q.starts_with('#')) {
            bail!(
                "[{name}] run 의 qid {qid} 가 `#` 으로 시작한다 — `pool --extra` 가 그 줄을 주석으로 버린다"
            );
        }
    }
    let allowed: BTreeSet<&str> = topics.iter().map(String::as_str).collect();
    for (name, run) in runs {
        let outside: Vec<&str> = run.qids().filter(|q| !allowed.contains(q)).collect();
        if let Some(first) = outside.first() {
            bail!(
                "[{name}] run 에 질의 파일 밖 질의가 {}개 있다(예: {first}) — 다른 질의 파일(잠금 질의 등)로 만든 run 이다",
                outside.len()
            );
        }
    }
    let qids: BTreeSet<String> = topics.iter().cloned().collect();
    let mut counts: Vec<RunCount> = runs
        .iter()
        .map(|(name, _)| RunCount {
            run: name.clone(),
            top_pairs: 0,
            unjudged: 0,
            unjudged_only: 0,
            missing_queries: 0,
        })
        .collect();
    let (mut pairs, mut judged_pairs, mut queries_with_unjudged) = (0, 0, 0);
    let mut list = Vec::new();
    for qid in &qids {
        // docid → 상위 N 에 올린 run 번호들. run 은 질의 안 docid 중복을 거부하므로 run 마다 한 번이다.
        let mut union: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (index, (_, run)) in runs.iter().enumerate() {
            let ranking = run.ranking(qid);
            if ranking.is_empty() {
                counts[index].missing_queries += 1;
            }
            let top = top_k(ranking, depth);
            counts[index].top_pairs += top.len();
            for docid in top {
                union.entry(docid.as_str()).or_default().push(index);
            }
        }
        pairs += union.len();
        let before = list.len();
        for (docid, from) in union {
            let key = (qid.clone(), docid.to_owned());
            if judged.contains_key(&key) {
                judged_pairs += 1;
                continue;
            }
            for &index in &from {
                counts[index].unjudged += 1;
                if from.len() == 1 {
                    counts[index].unjudged_only += 1;
                }
            }
            list.push(key);
        }
        if list.len() > before {
            queries_with_unjudged += 1;
        }
    }
    Ok(Unjudged {
        depth,
        queries: qids.len(),
        pairs,
        judged: judged_pairs,
        unjudged: list.len(),
        queries_with_unjudged,
        runs: counts,
        list,
    })
}

/// run 이름이 겹치는지 본다(`eval` 과 같이 파일 이름에서 확장자를 뗀 것).
pub fn check_unique_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let mut seen = BTreeSet::new();
    for name in names {
        ensure!(
            seen.insert(name),
            "run 이름 {name:?} 가 겹친다 — 파일 이름을 다르게 해라"
        );
    }
    Ok(())
}

/// `bytes` 를 UTF-8 로 읽는다.
pub fn utf8<'a>(bytes: &'a [u8], what: &str) -> Result<&'a str> {
    std::str::from_utf8(bytes).with_context(|| format!("{what} 가 UTF-8 이 아니다"))
}

/// run 하나의 출처 대조 입력: 이름, 파일 이름(RRF 조건 파일의 `components[].file` 과 견준다), run 바이트의 sha256,
/// 조건 파일(`<run>.cond.json`, 없으면 `None`).
pub struct RunSource<'a> {
    pub name: &'a str,
    pub file: Option<&'a str>,
    pub sha256: &'a str,
    pub condition: Option<&'a Value>,
}

fn short(sha: &str) -> &str {
    sha.get(..16).unwrap_or(sha)
}

/// run 들의 조건 파일을 `hapax-bench pool`(`arms::pool_run_records`)과 같은 뜻으로 견주고, 조건 파일이 있는 run 들의
/// 사본(`condition.corpus`)을 돌려준다(조건 파일이 하나도 없으면 `None`). 조건 파일이 없는 run 은 견주지 않는다.
///
/// - `topics_sha256` 이 문자열이면 `--topics` 바이트의 sha256 과 같아야 한다. RRF run 은 `components[].topics_sha256`
///   (문자열인 것)마다도 견준다. 질의 글만 고친 질의 파일은 qid 가 같아서 qid 검사로는 잡지 못한다.
/// - `run_sha256` 이 있으면 run 바이트의 sha256 과 같아야 한다(조건 파일을 쓴 뒤 run 이 바뀌지 않았다).
/// - `condition.corpus` 는 문자열이어야 하고 모든 run 에서 같아야 한다. `pool` 은 지금 사본과 견주지만 여기서는 사본을
///   모르므로 run 끼리 견주고 그 값을 낸다.
/// - RRF run 의 구성 run(`components[]`)과 같은 이름(`file`)이나 같은 조건(`condition`)의 run 을 같이 줬으면, 그 가운데
///   하나는 구성 run 의 `sha256` 과 같아야 한다(구성 run 을 다시 만들고 RRF run 은 옛것인 경우).
pub fn check_conditions(sources: &[RunSource<'_>], topics_sha256: &str) -> Result<Option<String>> {
    let mut corpus: Option<(&str, &str)> = None;
    for source in sources {
        let Some(cond) = source.condition else {
            continue;
        };
        let name = source.name;
        if let Some(run_topics) = cond["topics_sha256"].as_str() {
            ensure!(
                run_topics == topics_sha256,
                "[{name}] 다른 질의 파일(topics sha256 {})로 만든 run 이다. --topics 는 {} — 이 질의 파일로 run 을 다시 만들어라",
                short(run_topics),
                short(topics_sha256)
            );
        }
        for component in cond["components"].as_array().into_iter().flatten() {
            let Some(component_topics) = component["topics_sha256"].as_str() else {
                continue;
            };
            ensure!(
                component_topics == topics_sha256,
                "[{name}] 구성 run {} 은 다른 질의 파일(topics sha256 {})로 만들었다. --topics 는 {} — 구성 run 과 RRF run 을 다시 만들어라",
                component["file"].as_str().unwrap_or("?"),
                short(component_topics),
                short(topics_sha256)
            );
        }
        if let Some(expected) = cond.get("run_sha256") {
            ensure!(
                expected.as_str() == Some(source.sha256),
                "[{name}] run 바이트(sha256 {})가 조건 파일이 적은 run({expected})과 다르다 — 조건 파일을 쓴 뒤 run 이 바뀌었다",
                source.sha256
            );
        }
        let Some(this) = cond["condition"]["corpus"].as_str() else {
            bail!(
                "[{name}] 조건 파일에 condition.corpus 가 없다 — 어느 사본에서 나온 run 인지 모른다"
            );
        };
        match corpus {
            None => corpus = Some((this, name)),
            Some((first, first_name)) => ensure!(
                first == this,
                "run 들의 사본이 다르다: [{first_name}] {first} · [{name}] {this} — 같은 사본에서 만든 run 을 줘라"
            ),
        }
    }
    for source in sources {
        let Some(components) = source.condition.and_then(|c| c["components"].as_array()) else {
            continue;
        };
        for component in components {
            let same: Vec<&RunSource<'_>> = sources
                .iter()
                .filter(|other| {
                    let by_file = other.file.is_some() && component["file"].as_str() == other.file;
                    let by_condition = other
                        .condition
                        .is_some_and(|c| c["condition"] == component["condition"]);
                    by_file || by_condition
                })
                .collect();
            if !same.is_empty()
                && !same
                    .iter()
                    .any(|other| component["sha256"].as_str() == Some(other.sha256))
            {
                bail!(
                    "[{}] 구성 run {}(sha256 {})로 합친 run 인데, 같이 준 같은 이름·조건의 run 은 sha256 이 다르다({}) — 구성 run 을 다시 만들었으면 RRF run 도 다시 만들어라",
                    source.name,
                    component["file"],
                    component["sha256"],
                    same.iter().map(|o| o.sha256).collect::<Vec<_>>().join(", ")
                );
            }
        }
    }
    Ok(corpus.map(|(c, _)| c.to_owned()))
}

/// `--corpus`(판정 묶음 `pool.json` 의 `snapshot`, 노트 사본 지문)를 조건 파일의 `condition.corpus` 꼴로 바꾼다.
/// `hapax-bench` 는 `pool.json` 에 지문만 쓰고(`snapshot`), 조건 파일에는 `notes:<지문>` 을 쓴다. `notes:` 를 붙여
/// 주면 두 번 붙어 맞을 수 없으므로 멈춘다.
pub fn notes_corpus(snapshot: &str) -> Result<String> {
    ensure!(
        !snapshot.is_empty() && !snapshot.chars().any(char::is_whitespace),
        "--corpus 가 비었거나 공백을 담고 있다"
    );
    ensure!(
        !snapshot.starts_with("notes:"),
        "--corpus 에는 `pool.json` 의 snapshot 값(지문)만 준다 — `notes:` 는 붙이지 않는다"
    );
    Ok(format!("notes:{snapshot}"))
}

/// 조건 파일이 있는 모든 run 의 `condition.corpus` 가 `expected` 와 같은지 본다. 조건 파일이 없는 run 은 견주지
/// 못한다(`--allow-missing-conditions`).
pub fn check_corpus(sources: &[RunSource<'_>], expected: &str) -> Result<()> {
    for source in sources {
        let Some(cond) = source.condition else {
            continue;
        };
        let actual = cond["condition"]["corpus"].as_str().unwrap_or("");
        ensure!(
            actual == expected,
            "[{}] 다른 사본({actual})에서 나온 run 이다. --corpus 는 {expected} — 지금 사본으로 run 을 다시 만들어라",
            source.name
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::Metric;

    fn qrels(text: &str) -> Qrels {
        Qrels::parse(text.as_bytes()).unwrap()
    }

    fn run(text: &str) -> Run {
        Run::parse(text.as_bytes()).unwrap()
    }

    fn topics(qids: &[&str]) -> Vec<String> {
        qids.iter().map(|q| (*q).to_owned()).collect()
    }

    fn pairs(list: &[Pair]) -> Vec<(&str, &str)> {
        list.iter().map(|(q, d)| (q.as_str(), d.as_str())).collect()
    }

    #[test]
    fn union_of_tops_minus_judged_with_depth_boundary() {
        // q1: a 는 상위 2 의 a·b, b 는 b·c. d 는 3위라 depth 2 밖이다.
        let a = run("q1 Q0 a 1 3 x\nq1 Q0 b 2 2 x\nq1 Q0 d 3 1 x\nq2 Q0 e 1 1 x\n");
        let b = run("q1 Q0 b 1 3 y\nq1 Q0 c 2 2 y\nq2 Q0 f 1 1 y\nq2 Q0 e 2 0 y\n");
        // 판정: (q1, b) 등급 0 도 판정이다. (q2, f) 는 다른 파일에.
        let j1 = qrels("q1 0 b 0\nq1 0 d 2\n");
        let j2 = qrels("q2 0 f 1\n");
        let judged = judged_union(&[("j1".into(), &j1), ("j2".into(), &j2)]).unwrap();
        let runs = [("a".to_owned(), &a), ("b".to_owned(), &b)];
        let found = unjudged(&judged, &runs, &topics(&["q1", "q2"]), 2).unwrap();
        assert_eq!(pairs(&found.list), [("q1", "a"), ("q1", "c"), ("q2", "e")]);
        assert_eq!(
            (found.queries, found.pairs, found.judged, found.unjudged),
            (2, 5, 2, 3)
        );
        assert_eq!(found.queries_with_unjudged, 2);
        let summary: Vec<(usize, usize, usize, usize)> = found
            .runs
            .iter()
            .map(|r| (r.top_pairs, r.unjudged, r.unjudged_only, r.missing_queries))
            .collect();
        // a: 상위 a·b·e, 판정 없음 a·e, 혼자 a. b: 상위 b·c·f·e, 판정 없음 c·e, 혼자 c.
        assert_eq!(summary, [(3, 2, 1, 0), (4, 2, 1, 0)]);
        // depth 3 이면 (q1, d) 가 들어오지만 판정이 있어 목록은 같다.
        let deeper = unjudged(&judged, &runs, &topics(&["q1", "q2"]), 3).unwrap();
        assert_eq!(pairs(&deeper.list), pairs(&found.list));
        assert_eq!((deeper.pairs, deeper.judged), (6, 3));
        // depth 1 이면 a·b·e·f 만 본다.
        let shallow = unjudged(&judged, &runs, &topics(&["q1", "q2"]), 1).unwrap();
        assert_eq!(pairs(&shallow.list), [("q1", "a"), ("q2", "e")]);
    }

    #[test]
    fn top_matches_what_ndcg_sees_under_ties() {
        // 같은 rank(2)는 파일 순서, score 동점·역전은 rank 순서 그대로다(eval 과 같다). 순서는 c·a·b 라
        // 상위 2 는 c·a 다(score 로 다시 정렬하면 a·b).
        let r = run("q1 Q0 a 2 5 x\nq1 Q0 c 1 1 x\nq1 Q0 b 2 5 x\n");
        let none = HashMap::new();
        let found = unjudged(&none, &[("r".to_owned(), &r)], &topics(&["q1", "q2"]), 2).unwrap();
        assert_eq!(pairs(&found.list), [("q1", "a"), ("q1", "c")]);
        // 그 두 문서에만 등급을 주면 nDCG@2 가 1 이고(eval 이 본 상위 2 와 같다), 다른 하나에 주면 0 이다.
        let ranking = r.ranking("q1");
        let ndcg = |text: &str| Metric::Ndcg(2).compute(ranking, qrels(text).get("q1").unwrap());
        assert_eq!(ndcg("q1 0 c 1\nq1 0 a 1\n"), 1.0);
        assert_eq!(ndcg("q1 0 b 1\n"), 0.0);
        let listed: BTreeSet<&str> = found.list.iter().map(|(_, d)| d.as_str()).collect();
        let seen: BTreeSet<&str> = top_k(ranking, 2).iter().map(String::as_str).collect();
        assert_eq!(listed, seen);
    }

    #[test]
    fn same_grade_duplicates_merge_and_conflicts_stop() {
        let a = qrels("q1 0 x 1\n");
        let same = qrels("q1 0 x 1\nq1 0 y 0\n");
        let union = judged_union(&[("a".into(), &a), ("s".into(), &same)]).unwrap();
        assert_eq!(union.len(), 2);
        let other = qrels("q1 0 x 2\n");
        let error = judged_union(&[("a".into(), &a), ("o".into(), &other)])
            .unwrap_err()
            .to_string();
        assert!(error.contains("(q1, x)"), "{error}");
        assert!(error.contains("a 에서 1, o 에서 2"), "{error}");
    }

    #[test]
    fn topics_limit_queries_and_reject_outside_qids() {
        let r = run("q1 Q0 a 1 1 x\nq2 Q0 b 1 1 x\n");
        let none = HashMap::new();
        let runs = [("r".to_owned(), &r)];
        let topics = read_topics("# 주석\nq1\t첫 질의\n\nq2\t둘\nq3\t셋\n").unwrap();
        assert_eq!(topics, ["q1", "q2", "q3"]);
        let found = unjudged(&none, &runs, &topics, 10).unwrap();
        // q3 은 run 에 없다: 질의로는 세고, 쌍은 없고, run 의 빠진 질의로 센다.
        assert_eq!((found.queries, found.unjudged), (3, 2));
        assert_eq!(found.runs[0].missing_queries, 1);
        let only_q1 = read_topics("q1\tx\n").unwrap();
        let error = unjudged(&none, &runs, &only_q1, 10)
            .unwrap_err()
            .to_string();
        assert!(error.contains("질의 파일 밖 질의가 1개"), "{error}");
        assert!(error.contains("q2"), "{error}");
        assert!(read_topics("q1\tx\nq1\ty\n").is_err());
        assert!(read_topics("q1 x\n").is_err());
        assert!(read_topics("# 없음\n").is_err());
    }

    #[test]
    fn empty_run_and_zero_depth_are_errors_and_missing_queries_are_counted() {
        let empty = run("");
        let none = HashMap::new();
        let error = unjudged(
            &none,
            &[("e".to_owned(), &empty)],
            &topics(&["q1", "q2"]),
            10,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("[e] run 에 줄이 없다"), "{error}");
        let a = run("q1 Q0 a 1 1 x\n");
        let b = run("q2 Q0 b 1 1 x\n");
        assert!(unjudged(&none, &[("a".to_owned(), &a)], &topics(&["q1", "q2"]), 0).is_err());
        // 한쪽 run 에 없는 질의는 그 run 의 빠진 질의다.
        let found = unjudged(
            &none,
            &[("a".to_owned(), &a), ("b".to_owned(), &b)],
            &topics(&["q1", "q2"]),
            10,
        )
        .unwrap();
        assert_eq!(found.queries, 2);
        assert_eq!(
            found
                .runs
                .iter()
                .map(|r| r.missing_queries)
                .collect::<Vec<_>>(),
            [1, 1]
        );
        // 판정 없는 쌍이 없는 것은 오류가 아니다.
        let all = judged_union(&[("j".into(), &qrels("q1 0 a 0\nq2 0 b 3\n"))]).unwrap();
        let none_left = unjudged(
            &all,
            &[("a".to_owned(), &a), ("b".to_owned(), &b)],
            &topics(&["q1", "q2"]),
            10,
        )
        .unwrap();
        assert_eq!(
            (none_left.unjudged, none_left.queries_with_unjudged),
            (0, 0)
        );
        assert_eq!(none_left.judged, 2);
    }

    #[test]
    fn duplicate_run_names_are_errors() {
        assert!(check_unique_names(["a", "b"]).is_ok());
        assert!(check_unique_names(["a", "a"]).is_err());
    }

    #[test]
    fn bom_topics_and_hash_qids_are_errors() {
        let error = read_topics("\u{FEFF}q1\tx\n").unwrap_err().to_string();
        assert!(error.contains("BOM"), "{error}");
        let r = run("#q1 Q0 a 1 1 x\n");
        let error = unjudged(
            &HashMap::new(),
            &[("h".to_owned(), &r)],
            &topics(&["#q1"]),
            10,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("`#` 으로 시작한다"), "{error}");
    }

    fn source<'a>(name: &'a str, sha: &'a str, cond: Option<&'a Value>) -> RunSource<'a> {
        RunSource {
            name,
            file: Some(name),
            sha256: sha,
            condition: cond,
        }
    }

    #[test]
    fn conditions_are_checked_like_pool() {
        let t = "t".repeat(64);
        let cond = |corpus: &str, topics: &str, run: &str| {
            serde_json::json!({
                "condition": {"corpus": corpus, "variant": corpus.len()},
                "topics_sha256": topics,
                "run_sha256": run,
            })
        };
        let a = cond("notes:s1", &t, "aa");
        let b = cond("notes:s1", &t, "bb");
        let ok = check_conditions(
            &[
                source("a.run", "aa", Some(&a)),
                source("b.run", "bb", Some(&b)),
                source("c.run", "cc", None),
            ],
            &t,
        )
        .unwrap();
        assert_eq!(ok.as_deref(), Some("notes:s1"));
        // 색인 헤더 checksum(`index_checksum`, W5): 팔마다 달라도, 칸이 없는 옛 조건 파일과 섞여도 받는다 — run 끼리
        // 견주지 않는다(팔마다 색인이 다른 것이 정상이다).
        let with_checksum = |cond: &Value, checksum: &str| {
            let mut cond = cond.clone();
            cond["index_checksum"] = serde_json::json!(checksum.repeat(64));
            cond
        };
        let (a_new, b_new) = (with_checksum(&a, "1"), with_checksum(&b, "2"));
        for (first, second) in [(&a_new, &b_new), (&a_new, &b)] {
            let ok = check_conditions(
                &[
                    source("a.run", "aa", Some(first)),
                    source("b.run", "bb", Some(second)),
                ],
                &t,
            )
            .unwrap();
            assert_eq!(ok.as_deref(), Some("notes:s1"));
        }
        // 조건 파일이 하나도 없으면 사본을 모른다.
        assert_eq!(
            check_conditions(&[source("c.run", "cc", None)], &t).unwrap(),
            None
        );
        // 질의 파일이 다르다.
        let other = "u".repeat(64);
        let error = check_conditions(&[source("a.run", "aa", Some(&a))], &other)
            .unwrap_err()
            .to_string();
        assert!(error.contains("다른 질의 파일"), "{error}");
        // run 바이트가 조건 파일과 다르다.
        let error = check_conditions(&[source("a.run", "zz", Some(&a))], &t)
            .unwrap_err()
            .to_string();
        assert!(error.contains("조건 파일이 적은 run"), "{error}");
        // 사본이 다르다.
        let c = cond("notes:s2", &t, "cc");
        let error = check_conditions(
            &[
                source("a.run", "aa", Some(&a)),
                source("c.run", "cc", Some(&c)),
            ],
            &t,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("사본이 다르다"), "{error}");
        // 사본 칸이 없다.
        let bare = serde_json::json!({"condition": {}});
        assert!(check_conditions(&[source("a.run", "aa", Some(&bare))], &t).is_err());
        // RRF: 구성 run 의 질의 파일, 같이 준 구성 run 의 sha256.
        let rrf = |component_topics: &str, component_sha: &str| {
            serde_json::json!({
                "condition": {"corpus": "notes:s1"},
                "topics_sha256": t,
                "components": [{"file": "a.run", "sha256": component_sha, "topics_sha256": component_topics,
                                "condition": a["condition"]}],
            })
        };
        let good = rrf(&t, "aa");
        assert!(
            check_conditions(
                &[
                    source("a.run", "aa", Some(&a)),
                    source("f.run", "ff", Some(&good))
                ],
                &t
            )
            .is_ok()
        );
        let stale = rrf(&t, "old");
        let error = check_conditions(
            &[
                source("a.run", "aa", Some(&a)),
                source("f.run", "ff", Some(&stale)),
            ],
            &t,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("sha256 이 다르다"), "{error}");
        let ragged = rrf(&other, "aa");
        let error = check_conditions(&[source("f.run", "ff", Some(&ragged))], &t)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("구성 run a.run 은 다른 질의 파일"),
            "{error}"
        );
    }

    #[test]
    fn corpus_matches_the_pool_snapshot() {
        assert_eq!(notes_corpus("abc").unwrap(), "notes:abc");
        assert!(notes_corpus("notes:abc").is_err());
        assert!(notes_corpus("").is_err());
        let a = serde_json::json!({"condition": {"corpus": "notes:abc"}});
        let sources = [source("a.run", "aa", Some(&a)), source("c.run", "cc", None)];
        assert!(check_corpus(&sources, "notes:abc").is_ok());
        let error = check_corpus(&sources, "notes:new").unwrap_err().to_string();
        assert!(error.contains("[a.run] 다른 사본(notes:abc)"), "{error}");
    }
}
