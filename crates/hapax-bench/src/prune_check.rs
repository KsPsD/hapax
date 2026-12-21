//! `core-prune-check`: 같은 색인에서 전수 run 과 가지치기 전략 run 을 질의마다 (docid, 순위, 점수 비트)로 견준다.
//!
//! 조합(채점 × k)마다 질의 수·불일치 수(첫 불일치 예)·길(MaxScore·전수 까닭)·상한 감시 위반(`bound-audit` 빌드)·셈
//! 요약(`counters` 빌드)을 JSON 으로 낸다. 셈 요약은 디코드/Σdf·지난 포스팅/Σdf(설계 모의 도구와 같은 정의)·몫/Σdf
//! 의 질의 합의 비와 질의별 비 p50·p95, 끝까지 채점한 문서 등의 질의 평균이다. 지연은 재지 않는다(셈은 장비와 무관한
//! 지표다).
//!
//! 셈·감시는 hapax-core 의 기능이라 그 기능을 켠 빌드에서만 나온다:
//!
//! ```sh
//! cargo build --release -p hapax-bench --features hapax-core/counters                      # 셈
//! cargo build --release -p hapax-bench --features hapax-core/counters,hapax-core/bound-audit  # 셈 + 감시
//! ```

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use anyhow::{Result, ensure};
use hapax_core::analysis::{Analyzer, Arm};
use hapax_core::fields::Layout;
use hapax_core::index::Index;
use hapax_core::search::{
    Audit, BOUND_AUDIT, COUNTERS, Counts, Hit, Route, Scorer, SearchStats, Searcher, Strategy,
};
use hapax_eval::stats::quantile_sorted;
use serde_json::{Value, json};

use crate::engine::{add_layout, add_scorer, check_index, index_path, scorer};
use crate::miracl::{self, Split};

/// 명령행의 `--strategy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum StrategyArg {
    /// 전수 TAAT(기본)
    #[default]
    Exhaustive,
    /// 가지칠 수 있으면 늘 MaxScore
    Maxscore,
    /// 자동 규칙(Σdf < `--auto-min-postings` 면 전수)
    Auto,
}

impl StrategyArg {
    /// `min_postings` 는 `auto` 의 문턱 T.
    pub fn strategy(self, min_postings: u64) -> Strategy {
        match self {
            Self::Exhaustive => Strategy::Exhaustive,
            Self::Maxscore => Strategy::MaxScore,
            Self::Auto => Strategy::Auto { min_postings },
        }
    }
}

/// 전략을 JSON 객체에 더한다(`exhaustive` 면 그대로 둔다 — 그 전 출력과 같다). `auto` 면 문턱도 적는다.
pub(crate) fn add_strategy(object: &mut Value, strategy: Strategy) {
    if strategy == Strategy::Exhaustive {
        return;
    }
    if let Some(map) = object.as_object_mut() {
        map.insert("strategy".to_owned(), json!(strategy.name()));
        if let Strategy::Auto { min_postings } = strategy {
            map.insert("auto_min_postings".to_owned(), json!(min_postings));
        }
    }
}

/// 질의마다 길 이름을 센 표(`maxscore`, `exhaustive-<까닭>`).
pub(crate) fn route_counts(
    routes: impl IntoIterator<Item = Route>,
) -> BTreeMap<&'static str, usize> {
    let mut out = BTreeMap::new();
    for route in routes {
        *out.entry(route.name()).or_insert(0) += 1;
    }
    out
}

/// `--scorers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ScorerSet {
    /// 등록한 다섯(설계 5.1): BM25 (0.9, 0.4)·(1.2, 0.75)·(0.6, 0.3), BM25+ (0.9, 0.4, δ 1)·(1.2, 0.4, δ 1)
    Registered,
    /// BM25 (0.9, 0.4) 하나
    Default,
}

impl ScorerSet {
    pub fn scorers(self) -> Result<Vec<Scorer>> {
        let list: &[(f64, f64, Option<f64>)] = match self {
            Self::Registered => &[
                (0.9, 0.4, None),
                (1.2, 0.75, None),
                (0.6, 0.3, None),
                (0.9, 0.4, Some(1.0)),
                (1.2, 0.4, Some(1.0)),
            ],
            Self::Default => &[(0.9, 0.4, None)],
        };
        list.iter()
            .map(|&(k1, b, delta)| scorer(k1, b, delta))
            .collect()
    }
}

pub struct PruneArgs {
    pub arm: Arm,
    pub layout: Layout,
    pub splits: Vec<Split>,
    pub ks: Vec<usize>,
    pub scorers: ScorerSet,
    pub strategy: Strategy,
    /// 앞에서부터 이만큼의 질의(0 이면 전부)
    pub queries: usize,
}

/// 결과와, 불일치·위반이 하나도 없었는가.
pub fn core_prune_check(data: &Path, args: &PruneArgs) -> Result<(Value, bool)> {
    ensure!(!args.ks.is_empty(), "--k 를 하나 이상 준다");
    ensure!(args.ks.iter().all(|&k| k >= 1), "k 는 1 이상이어야 한다");
    let scorers = args.scorers.scorers()?;
    let analyzer = Analyzer::new(args.arm)?;
    let index = Index::open(&index_path(data, args.arm, args.layout))?;
    check_index(&index, &analyzer, args.layout)?;

    let mut topics = Vec::new();
    let mut by_split = serde_json::Map::new();
    for &split in &args.splits {
        let mut list = miracl::read_topics(data, split)?;
        if args.queries > 0 {
            list.truncate(args.queries - topics.len().min(args.queries));
        }
        by_split.insert(split.name().to_owned(), json!(list.len()));
        topics.extend(list);
    }
    let queries: Vec<(String, Vec<String>)> = topics
        .iter()
        .map(|(qid, text)| Ok((qid.clone(), analyzer.terms(text)?)))
        .collect::<Result<_>>()?;

    let mut combos = Vec::new();
    let (mut comparisons, mut mismatches, mut violations) = (0usize, 0usize, 0u64);
    for &scorer in &scorers {
        let mut full = Searcher::try_new(&index, scorer)?;
        let mut pruned = Searcher::try_new(&index, scorer)?.with_strategy(args.strategy);
        for &k in &args.ks {
            let start = Instant::now();
            let mut combo = Combo::default();
            for (qid, terms) in &queries {
                let expected = full.search(terms, k)?;
                let full_stats = full.last_stats();
                let got = pruned.search(terms, k)?;
                combo.add(qid, &expected, &got, full_stats, pruned.last_stats());
            }
            comparisons += queries.len();
            mismatches += combo.mismatches;
            violations += combo.audit.violations();
            let mut value = json!({ "k": k });
            add_scorer_params(&mut value, scorer);
            if let (Some(map), Value::Object(extra)) =
                (value.as_object_mut(), combo.summary(queries.len()))
            {
                map.extend(extra);
            }
            eprintln!(
                "({}) k {k}: 질의 {}, 불일치 {}, 위반 {}{} — {:.1} s",
                scorer.describe(),
                queries.len(),
                combo.mismatches,
                combo.audit.violations(),
                if COUNTERS {
                    format!(
                        ", 디코드 비 {:.4}",
                        ratio(combo.counts.decoded, combo.counts.postings)
                    )
                } else {
                    String::new()
                },
                start.elapsed().as_secs_f64()
            );
            combos.push(value);
        }
    }
    let ok = mismatches == 0 && violations == 0;
    let mut report = json!({
        "arm": args.arm.name(),
        "index_format": index.format_version(),
        "block_size": index.block_size(),
        "docs": index.num_docs(),
        "queries": by_split,
        "counters": COUNTERS,
        "bound_audit": BOUND_AUDIT,
        "combos": combos,
        "total": {
            "comparisons": comparisons,
            "mismatches": mismatches,
            "violations": if BOUND_AUDIT { json!(violations) } else { Value::Null },
        },
    });
    add_layout(&mut report, args.layout);
    if let Some(map) = report.as_object_mut() {
        map.insert("strategy".to_owned(), json!(args.strategy.name()));
        if let Strategy::Auto { min_postings } = args.strategy {
            map.insert("auto_min_postings".to_owned(), json!(min_postings));
        }
    }
    Ok((report, ok))
}

/// 채점 매개변수(`k1`·`b`, BM25+ 면 `scorer`·`delta`).
fn add_scorer_params(object: &mut Value, scorer: Scorer) {
    if let (Some(bm25), Some(map)) = (scorer.bm25(), object.as_object_mut()) {
        map.insert("k1".to_owned(), json!(bm25.k1));
        map.insert("b".to_owned(), json!(bm25.b));
    }
    add_scorer(object, scorer);
}

fn ratio(a: u64, b: u64) -> f64 {
    if b == 0 {
        f64::NAN
    } else {
        a as f64 / b as f64
    }
}

/// 조합 하나(채점 × k)의 누적.
#[derive(Default)]
struct Combo {
    mismatches: usize,
    first_mismatch: Option<Value>,
    routes: Vec<Route>,
    audit: Audit,
    /// 질의 합
    counts: Counts,
    /// 전수 길에서 끝까지 채점한 문서(= 맞은 문서)의 합
    full_evaluated: u64,
    /// 질의별 비(Σdf > 0 인 질의만): 디코드/Σdf, 지난 포스팅/Σdf, 몫/Σdf
    decoded_ratio: Vec<f64>,
    scanned_ratio: Vec<f64>,
    scored_ratio: Vec<f64>,
}

impl Combo {
    fn add(
        &mut self,
        qid: &str,
        expected: &[Hit],
        got: &[Hit],
        full: SearchStats,
        stats: SearchStats,
    ) {
        if let Some(rank) = first_difference(expected, got) {
            self.mismatches += 1;
            if self.first_mismatch.is_none() {
                let hit = |h: Option<&Hit>| {
                    h.map(|h| json!({ "doc": h.doc, "score": h.score, "bits": format!("{:#018x}", h.score.to_bits()) }))
                };
                self.first_mismatch = Some(json!({
                    "qid": qid,
                    "rank": rank + 1,
                    "exhaustive": hit(expected.get(rank)),
                    "strategy": hit(got.get(rank)),
                    "exhaustive_len": expected.len(),
                    "strategy_len": got.len(),
                }));
            }
        }
        self.routes.push(stats.route);
        let a = stats.audit;
        self.audit.docs += a.docs;
        self.audit.postings += a.postings;
        self.audit.doc_violations += a.doc_violations;
        self.audit.term_violations += a.term_violations;
        self.audit.score_mismatches += a.score_mismatches;
        let c = stats.counts;
        let sum = &mut self.counts;
        sum.terms += c.terms;
        sum.postings += c.postings;
        sum.decoded += c.decoded;
        sum.scanned += c.scanned;
        sum.scored += c.scored;
        sum.bound_scored += c.bound_scored;
        sum.candidates += c.candidates;
        sum.evaluated += c.evaluated;
        sum.seeks += c.seeks;
        sum.table_entries += c.table_entries;
        sum.blocks += c.blocks;
        self.full_evaluated += full.counts.evaluated;
        if c.postings > 0 {
            self.decoded_ratio.push(ratio(c.decoded, c.postings));
            self.scanned_ratio.push(ratio(c.scanned, c.postings));
            self.scored_ratio.push(ratio(c.scored, c.postings));
        }
    }

    fn summary(&mut self, queries: usize) -> Value {
        let mut out = json!({
            "queries": queries,
            "mismatches": self.mismatches,
            "first_mismatch": self.first_mismatch,
            "routes": route_counts(self.routes.iter().copied()),
        });
        if BOUND_AUDIT {
            out["audit"] = json!(self.audit);
            out["violations"] = json!(self.audit.violations());
        }
        if COUNTERS {
            let q = queries.max(1) as f64;
            let c = self.counts;
            let per_query = |list: &mut Vec<f64>| {
                list.sort_unstable_by(f64::total_cmp);
                json!({ "p50": quantile_sorted(list, 0.50), "p95": quantile_sorted(list, 0.95) })
            };
            out["counts"] = json!({
                "sum": c,
                "decoded_ratio": ratio(c.decoded, c.postings),
                "decoded_ratio_per_query": per_query(&mut self.decoded_ratio),
                "scanned_ratio": ratio(c.scanned, c.postings),
                "scanned_ratio_per_query": per_query(&mut self.scanned_ratio),
                "scored_ratio": ratio(c.scored, c.postings),
                "scored_ratio_per_query": per_query(&mut self.scored_ratio),
                "bound_scored_ratio": ratio(c.bound_scored, c.postings),
                "mean": {
                    "postings": c.postings as f64 / q,
                    "decoded": c.decoded as f64 / q,
                    "candidates": c.candidates as f64 / q,
                    "evaluated": c.evaluated as f64 / q,
                    "exhaustive_evaluated": self.full_evaluated as f64 / q,
                    "seeks": c.seeks as f64 / q,
                    "table_entries": c.table_entries as f64 / q,
                    "blocks": c.blocks as f64 / q,
                },
            });
        }
        out
    }
}

/// 처음 다른 순위(0부터). (docid, 점수 비트)와 길이를 견준다.
fn first_difference(expected: &[Hit], got: &[Hit]) -> Option<usize> {
    (0..expected.len().max(got.len())).find(|&rank| match (expected.get(rank), got.get(rank)) {
        (Some(a), Some(b)) => a.doc != b.doc || a.score.to_bits() != b.score.to_bits(),
        _ => true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_difference_sees_doc_bits_and_length() {
        let hits = |list: &[(u32, f64)]| -> Vec<Hit> {
            list.iter()
                .map(|&(doc, score)| Hit { doc, score })
                .collect()
        };
        let a = hits(&[(3, 2.0), (1, 1.0)]);
        assert_eq!(first_difference(&a, &a), None);
        assert_eq!(first_difference(&a, &hits(&[(3, 2.0), (2, 1.0)])), Some(1));
        let ulp = f64::from_bits(2.0f64.to_bits() + 1);
        assert_eq!(first_difference(&a, &hits(&[(3, ulp), (1, 1.0)])), Some(0));
        assert_eq!(first_difference(&a, &hits(&[(3, 2.0)])), Some(1));
        assert_eq!(first_difference(&[], &[]), None);
    }

    #[test]
    fn registered_scorers_are_the_five() {
        let list = ScorerSet::Registered.scorers().unwrap();
        let labels: Vec<String> = list.iter().map(|s| s.label()).collect();
        assert_eq!(
            labels,
            [
                "k1_0.9-b_0.4",
                "k1_1.2-b_0.75",
                "k1_0.6-b_0.3",
                "k1_0.9-b_0.4-delta_1",
                "k1_1.2-b_0.4-delta_1"
            ]
        );
        assert_eq!(ScorerSet::Default.scorers().unwrap().len(), 1);
        assert_eq!(
            StrategyArg::Auto.strategy(7),
            Strategy::Auto { min_postings: 7 }
        );
        let mut v = json!({});
        add_strategy(&mut v, Strategy::Exhaustive);
        assert_eq!(v, json!({}));
        add_strategy(&mut v, Strategy::Auto { min_postings: 3 });
        assert_eq!(v, json!({ "strategy": "auto", "auto_min_postings": 3 }));
    }
}
