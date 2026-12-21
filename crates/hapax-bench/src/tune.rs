//! W4 단계 조정(결정 028 "매개변수 조정"): 좌표 상승 한 바퀴, 동점 폭 0.005.
//!
//! ```sh
//! hapax-bench core-stage-tune --arm m --tune bm25f          # MIRACL train, first-line: S1 → S2 → S3 → S4
//! hapax-bench core-stage-tune --arm m --tune bm25-plus      # S3 격자만, δ = 1
//! hapax-bench core-stage-tune --arm m --tune bm25           # S3 격자만(A0t)
//! # 노트 개발(출력은 집계만). 질의 파일에 나눔 dev 가 아닌 qid 가 있으면 아무것도 돌리기 전에 멈춘다
//! hapax-bench notes-core-tune --corpus corpus.json --arm m-mixed --tune bm25f \
//!   --topics topics.tsv --qrels all.qrels --split split.tsv
//! ```
//!
//! # 단계
//!
//! 출발점은 고정 θ(k1 0.9, 모든 b_f 0.4, 모든 w_f 1)다. `w_body` 는 1 로 고정한다. 단계마다 그 단계의 좌표만
//! 움직이고 나머지는 앞 단계의 선택을 쓴다.
//!
//! | 단계 | 좌표 | `note` | `first-line` |
//! |---|---|---|---|
//! | S1 | 가중치 | `w_title` {1,2,3,5,8} × `w_heading` {1,2,3,5} | `w_title` {1,2,3,5,8} |
//! | S2 | 필드 b | `b_title` {0,0.4,0.75} × `b_heading` {0,0.4,0.75} | `b_title` {0,0.4,0.75} |
//! | S3 | 본문 | `k1` {0.6,0.9,1.2,1.5} × `b_body` {0.3,0.4,0.5,0.6,0.75} | 같다 |
//! | S4 | 가중치 다시 | S1 선택의 이웃(각 축 ±1칸, 격자 밖은 뺀다) | 같다 |
//!
//! BM25(A0t)·BM25+(P, δ = 1)는 S3 만 돈다(좌표 `k1`·`b`).
//!
//! # 고르기
//!
//! - 목적은 nDCG@10 이다(판정 없는 문서는 0).
//! - 그 단계의 최댓값 M 에서 `M − x ≤ 0.005` 인 점은 모두 동점이다. 경계(정확히 0.005)는 동점에 든다. 평균을 f64 로
//!   빼면 끝자리가 갈리므로 비교에 1e-12 의 여유를 둔다(`M − x ≤ 0.005 + 1e-12`).
//! - 동점이면 (1) 그 단계 출발점에 가까운 점(축마다 격자 칸 수 차이의 제곱합, 곧 칸 수 유클리드 거리의 제곱),
//!   (2) 그래도 같으면 좌표를 위 표의 순서(S1·S4: `w_title`, `w_heading` / S2: `b_title`, `b_heading` / S3: `k1`,
//!   `b_body` 또는 `b`)로 사전식으로 견줘 작은 값이다. 격자 값은 오름차순이라 칸 번호를 견주는 것과 같다.
//! - 격자는 넓히지 않는다. 고른 점이 그 축의 첫 칸이나 끝 칸이면 `edge` 에 적는다(S4 는 S1 의 전체 격자 기준).
//!
//! 격자 점들은 서로 독립이라 스레드로 나눠 돌린다. 점 하나의 지표는 스레드 수와 상관없이 같다(같은 입력 → 같은 θ).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use hapax_core::analysis::Analyzer;
use hapax_core::fields::{Field, Layout};
use hapax_core::index::Index;
use hapax_core::search::{Scorer, Searcher};
use hapax_eval::trec::{Qrels, Run};
use hapax_eval::{Evaluation, Metric};
use serde_json::{Value, json};

use crate::arms::{GRID_B, GRID_K1};
use crate::engine;
use crate::miracl::{self, Split};

/// 동점 폭(결정 028 Q5).
pub const TIE_WIDTH: f64 = 0.005;
/// 동점 비교의 f64 여유. 평균끼리 뺀 값의 끝자리 오차만 덮는다.
pub const TIE_EPSILON: f64 = 1e-12;
/// 가중치 격자.
pub const GRID_W_TITLE: [f64; 5] = [1.0, 2.0, 3.0, 5.0, 8.0];
pub const GRID_W_HEADING: [f64; 4] = [1.0, 2.0, 3.0, 5.0];
/// 본문 밖 필드 b 격자.
pub const GRID_B_FIELD: [f64; 3] = [0.0, 0.4, 0.75];
/// 고정 θ.
pub const FIXED_K1: f64 = 0.9;
pub const FIXED_B: f64 = 0.4;
pub const FIXED_W: f64 = 1.0;
/// BM25+·BM25F+ 의 δ(조정하지 않는다).
pub const FIXED_DELTA: f64 = 1.0;

/// 무엇을 조정하나.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Family {
    /// BM25, S3 만(A0t)
    Bm25,
    /// BM25+ δ = 1, S3 만(P)
    Bm25Plus,
    /// BM25F, S1 → S4(F). FP 는 F 의 θ 에 δ = 1 을 얹는다(다시 조정하지 않는다)
    Bm25f,
}

impl Family {
    pub fn name(self) -> &'static str {
        match self {
            Self::Bm25 => "bm25",
            Self::Bm25Plus => "bm25+",
            Self::Bm25f => "bm25f",
        }
    }

    /// 결정 028 의 팔 이름.
    pub fn arm_label(self) -> &'static str {
        match self {
            Self::Bm25 => "A0t",
            Self::Bm25Plus => "P",
            Self::Bm25f => "F",
        }
    }
}

/// θ 의 좌표 하나.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coord {
    K1,
    /// 필드 번호의 b
    B(usize),
    /// 필드 번호의 w
    W(usize),
}

/// 조정하는 θ. BM25(+) 는 필드 하나(`single`)다.
#[derive(Debug, Clone, PartialEq)]
pub struct Theta {
    pub layout: Layout,
    pub k1: f64,
    pub b: Vec<f64>,
    pub w: Vec<f64>,
}

impl Theta {
    /// 고정 θ: k1 0.9, 모든 b_f 0.4, 모든 w_f 1.
    pub fn fixed(layout: Layout) -> Self {
        let fields = layout.fields().len();
        Self {
            layout,
            k1: FIXED_K1,
            b: vec![FIXED_B; fields],
            w: vec![FIXED_W; fields],
        }
    }

    pub fn get(&self, coord: Coord) -> f64 {
        match coord {
            Coord::K1 => self.k1,
            Coord::B(f) => self.b[f],
            Coord::W(f) => self.w[f],
        }
    }

    fn set(&mut self, coord: Coord, value: f64) {
        match coord {
            Coord::K1 => self.k1 = value,
            Coord::B(f) => self.b[f] = value,
            Coord::W(f) => self.w[f] = value,
        }
    }

    /// 좌표 이름: `k1`, `b`(필드 하나), `b_<필드>`, `w_<필드>`.
    pub fn coord_name(&self, coord: Coord) -> String {
        let field = |f: usize| self.layout.fields()[f].name();
        match coord {
            Coord::K1 => "k1".to_owned(),
            Coord::B(_) if self.layout == Layout::Single => "b".to_owned(),
            Coord::B(f) => format!("b_{}", field(f)),
            Coord::W(f) => format!("w_{}", field(f)),
        }
    }

    /// 채점. `family` 가 BM25F 가 아니면 BM25(+) 다(`b[0]`).
    pub fn scorer(&self, family: Family, delta: Option<f64>) -> Result<Scorer> {
        match family {
            Family::Bm25f => engine::fields_scorer(self.layout, self.k1, &self.b, &self.w, delta),
            Family::Bm25 | Family::Bm25Plus => engine::scorer(self.k1, self.b[0], delta),
        }
    }

    fn json(&self, family: Family) -> Value {
        match family {
            Family::Bm25f => json!({ "k1": self.k1, "field_b": self.b, "field_w": self.w }),
            Family::Bm25 | Family::Bm25Plus => json!({ "k1": self.k1, "b": self.b[0] }),
        }
    }

    /// 이 θ 로 run 을 만드는 `core-search`·`notes-core-search` 인자.
    fn search_args(&self, family: Family) -> String {
        let list = |v: &[f64]| {
            v.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        match family {
            Family::Bm25f => format!(
                "--layout {} --k1 {} --field-b {} --field-w {}",
                self.layout.name(),
                self.k1,
                list(&self.b),
                list(&self.w)
            ),
            Family::Bm25 => format!("--k1 {} --b {}", self.k1, self.b[0]),
            Family::Bm25Plus => format!("--k1 {} --b {} --delta {FIXED_DELTA}", self.k1, self.b[0]),
        }
    }
}

/// 단계의 축 하나: 좌표와 그 격자(오름차순).
#[derive(Debug, Clone)]
pub struct Axis {
    pub coord: Coord,
    pub values: Vec<f64>,
}

/// 단계 하나. `neighbors_of` 가 있으면 그 단계(번호)에서 고른 점의 이웃(축마다 ±1칸)만 돈다(S4).
#[derive(Debug, Clone)]
pub struct Stage {
    pub name: &'static str,
    pub axes: Vec<Axis>,
    pub neighbors_of: Option<usize>,
}

/// 결정 028 의 단계표.
pub fn plan(family: Family, layout: Layout) -> Result<Vec<Stage>> {
    let s3 = |b: Coord| Stage {
        name: "S3",
        axes: vec![
            Axis {
                coord: Coord::K1,
                values: GRID_K1.to_vec(),
            },
            Axis {
                coord: b,
                values: GRID_B.to_vec(),
            },
        ],
        neighbors_of: None,
    };
    match family {
        Family::Bm25 | Family::Bm25Plus => {
            ensure!(
                layout == Layout::Single,
                "{} 조정은 layout single 이다",
                family.name()
            );
            Ok(vec![s3(Coord::B(0))])
        }
        Family::Bm25f => {
            let num = |field| {
                layout.number(field).map(usize::from).with_context(|| {
                    format!("layout {} 에 {} 가 없다", layout.name(), field.name())
                })
            };
            let body = usize::from(layout.body());
            let title = num(Field::Title)?;
            let (weights, field_b) = match layout {
                Layout::FirstLine => (
                    vec![Axis {
                        coord: Coord::W(title),
                        values: GRID_W_TITLE.to_vec(),
                    }],
                    vec![Axis {
                        coord: Coord::B(title),
                        values: GRID_B_FIELD.to_vec(),
                    }],
                ),
                Layout::Note => {
                    let heading = num(Field::Heading)?;
                    (
                        vec![
                            Axis {
                                coord: Coord::W(title),
                                values: GRID_W_TITLE.to_vec(),
                            },
                            Axis {
                                coord: Coord::W(heading),
                                values: GRID_W_HEADING.to_vec(),
                            },
                        ],
                        vec![
                            Axis {
                                coord: Coord::B(title),
                                values: GRID_B_FIELD.to_vec(),
                            },
                            Axis {
                                coord: Coord::B(heading),
                                values: GRID_B_FIELD.to_vec(),
                            },
                        ],
                    )
                }
                Layout::Single => bail!("BM25F 조정은 layout first-line·note 다"),
            };
            Ok(vec![
                Stage {
                    name: "S1",
                    axes: weights.clone(),
                    neighbors_of: None,
                },
                Stage {
                    name: "S2",
                    axes: field_b,
                    neighbors_of: None,
                },
                s3(Coord::B(body)),
                Stage {
                    name: "S4",
                    axes: weights,
                    neighbors_of: Some(0),
                },
            ])
        }
    }
}

/// 격자 점의 칸 번호 목록(축 순서). `neighbors` 가 있으면 그 점의 축마다 ±1칸(격자 밖은 뺀다)만, 없으면 전체 곱이다.
/// 순서는 사전식(앞 축이 바깥 고리)이다.
pub fn points(axes: &[Axis], neighbors: Option<&[usize]>) -> Vec<Vec<usize>> {
    let ranges: Vec<Vec<usize>> = axes
        .iter()
        .enumerate()
        .map(|(a, axis)| match neighbors {
            None => (0..axis.values.len()).collect(),
            Some(center) => {
                let c = center[a];
                (c.saturating_sub(1)..=(c + 1).min(axis.values.len() - 1)).collect()
            }
        })
        .collect();
    let mut out = vec![Vec::new()];
    for range in &ranges {
        out = out
            .into_iter()
            .flat_map(|prefix| {
                range.iter().map(move |&i| {
                    let mut p = prefix.clone();
                    p.push(i);
                    p
                })
            })
            .collect();
    }
    out
}

/// 동점 폭 규칙으로 고른다. `objective[i]` 는 `points[i]` 의 nDCG@10, `start` 는 그 단계 출발점의 칸 번호다.
/// (고른 번호, 동점 집합의 번호들(points 순서))를 돌려준다. 목적값이 유한하지 않은 점이 있으면 오류다.
pub fn pick(
    points: &[Vec<usize>],
    objective: &[f64],
    start: &[usize],
) -> Result<(usize, Vec<usize>)> {
    ensure!(
        !points.is_empty() && points.len() == objective.len(),
        "격자가 비었거나 지표 수가 다르다"
    );
    ensure!(
        objective.iter().all(|x| x.is_finite()),
        "목적값이 유한하지 않은 점이 있다(질의가 없거나 정답이 없다)"
    );
    let best = objective.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let ties: Vec<usize> = (0..points.len())
        .filter(|&i| best - objective[i] <= TIE_WIDTH + TIE_EPSILON)
        .collect();
    let distance = |p: &[usize]| -> u64 {
        p.iter()
            .zip(start)
            .map(|(&a, &b)| (a as i64 - b as i64).unsigned_abs().pow(2))
            .sum()
    };
    let chosen = *ties
        .iter()
        .min_by(|&&x, &&y| {
            distance(&points[x])
                .cmp(&distance(&points[y]))
                .then_with(|| points[x].cmp(&points[y]))
        })
        .expect("동점 집합에는 최댓값 점이 늘 있다");
    Ok((chosen, ties))
}

/// 격자 점 하나의 지표.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Metrics {
    pub ndcg10: f64,
    pub recall20: f64,
    pub recall100: f64,
    pub mrr10: f64,
    pub judged10: f64,
}

const METRICS: [Metric; 5] = [
    Metric::Ndcg(10),
    Metric::Recall(20),
    Metric::Recall(100),
    Metric::Mrr(10),
    Metric::Judged(10),
];

/// 조정의 입력: 열린 색인, 분석한 질의, qrels.
pub struct Problem<'a> {
    pub index: &'a Index,
    pub queries: &'a [(String, Vec<String>)],
    pub qrels: &'a Qrels,
    pub k: usize,
    pub threads: usize,
}

impl Problem<'_> {
    /// 채점마다 모든 질의를 돌려 지표를 낸다. 채점을 스레드로 나누고 결과는 입력 순서다.
    pub fn evaluate(&self, scorers: &[Scorer]) -> Result<Vec<Metrics>> {
        if scorers.is_empty() {
            return Ok(Vec::new());
        }
        let chunk = scorers.len().div_ceil(self.threads.max(1));
        std::thread::scope(|scope| {
            let handles: Vec<_> = scorers
                .chunks(chunk)
                .map(|part| {
                    scope.spawn(move || {
                        part.iter()
                            .map(|&scorer| self.evaluate_one(scorer))
                            .collect::<Result<Vec<_>>>()
                    })
                })
                .collect();
            let mut out = Vec::with_capacity(scorers.len());
            for handle in handles {
                out.extend(
                    handle
                        .join()
                        .map_err(|_| anyhow::anyhow!("격자 스레드가 panic 했다"))??,
                );
            }
            Ok(out)
        })
    }

    fn evaluate_one(&self, scorer: Scorer) -> Result<Metrics> {
        let mut searcher = Searcher::try_new(self.index, scorer)?;
        let mut rankings = BTreeMap::new();
        for (qid, terms) in self.queries {
            let ids = searcher
                .search(terms, self.k)?
                .into_iter()
                .map(|hit| Ok(self.index.external_id(hit.doc)?.to_owned()))
                .collect::<Result<Vec<_>>>()?;
            rankings.insert(qid.clone(), ids);
        }
        let eval = Evaluation::new(self.qrels, &Run::from_rankings(rankings)?, &METRICS);
        let mean = |m| eval.mean(m).unwrap_or(f64::NAN);
        Ok(Metrics {
            ndcg10: mean(Metric::Ndcg(10)),
            recall20: mean(Metric::Recall(20)),
            recall100: mean(Metric::Recall(100)),
            mrr10: mean(Metric::Mrr(10)),
            judged10: mean(Metric::Judged(10)),
        })
    }
}

/// 단계 조정을 돈다. `evaluate` 는 채점 목록의 지표를 같은 순서로 낸다. 출력은 단계별 격자 전체·출발점·고른 점·
/// 동점 집합·모서리, 마지막 θ 다.
pub fn run_stages(
    family: Family,
    layout: Layout,
    evaluate: &dyn Fn(&[Scorer]) -> Result<Vec<Metrics>>,
) -> Result<Value> {
    let stages = plan(family, layout)?;
    let delta = (family == Family::Bm25Plus).then_some(FIXED_DELTA);
    let start_theta = Theta::fixed(layout);
    let mut theta = start_theta.clone();
    // 단계마다 고른 칸 번호(S4 가 S1 의 선택을 본다).
    let mut chosen_cells: Vec<Vec<usize>> = Vec::new();
    let mut reports = Vec::new();
    for stage in &stages {
        let start: Vec<usize> = stage
            .axes
            .iter()
            .map(|axis| {
                let value = theta.get(axis.coord);
                axis.values
                    .iter()
                    .position(|&v| v == value)
                    .with_context(|| {
                        format!(
                            "{} 의 출발점 {} = {value} 가 격자 {:?} 에 없다",
                            stage.name,
                            theta.coord_name(axis.coord),
                            axis.values
                        )
                    })
            })
            .collect::<Result<_>>()?;
        let center = stage.neighbors_of.map(|of| chosen_cells[of].clone());
        let cells = points(&stage.axes, center.as_deref());
        let thetas: Vec<Theta> = cells
            .iter()
            .map(|cell| {
                let mut t = theta.clone();
                for (axis, &i) in stage.axes.iter().zip(cell) {
                    t.set(axis.coord, axis.values[i]);
                }
                t
            })
            .collect();
        let scorers = thetas
            .iter()
            .map(|t| t.scorer(family, delta))
            .collect::<Result<Vec<_>>>()?;
        let metrics = evaluate(&scorers)?;
        ensure!(
            metrics.len() == cells.len(),
            "지표 수가 격자 점 수와 다르다"
        );
        let objective: Vec<f64> = metrics.iter().map(|m| m.ndcg10).collect();
        let (chosen, ties) = pick(&cells, &objective, &start)?;
        let coords = |cell: &[usize]| {
            let mut map = serde_json::Map::new();
            for (axis, &i) in stage.axes.iter().zip(cell) {
                map.insert(start_theta.coord_name(axis.coord), json!(axis.values[i]));
            }
            Value::Object(map)
        };
        let grid: Vec<Value> = cells
            .iter()
            .zip(&metrics)
            .map(|(cell, m)| {
                let mut point = coords(cell);
                if let (Some(map), Value::Object(extra)) = (
                    point.as_object_mut(),
                    serde_json::to_value(m).unwrap_or_default(),
                ) {
                    map.extend(extra);
                }
                point
            })
            .collect();
        let mut edge = serde_json::Map::new();
        for (axis, &i) in stage.axes.iter().zip(&cells[chosen]) {
            let side = if i == 0 {
                Some("low")
            } else if i + 1 == axis.values.len() {
                Some("high")
            } else {
                None
            };
            if let Some(side) = side {
                edge.insert(start_theta.coord_name(axis.coord), json!(side));
            }
        }
        let best = objective.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        theta = thetas[chosen].clone();
        chosen_cells.push(cells[chosen].clone());
        reports.push(json!({
            "stage": stage.name,
            "axes": stage.axes.iter().map(|a| json!({
                "coord": start_theta.coord_name(a.coord),
                "grid": a.values,
            })).collect::<Vec<_>>(),
            "neighbors_of": stage.neighbors_of.map(|of| stages[of].name),
            "start": coords(&start),
            "points": grid,
            "max_ndcg10": best,
            "ties": ties.iter().map(|&i| coords(&cells[i])).collect::<Vec<_>>(),
            "chosen": coords(&cells[chosen]),
            "chosen_metrics": metrics[chosen],
            "moved": cells[chosen] != start,
            "edge": edge,
            "theta": theta.json(family),
        }));
    }
    let mut out = json!({
        "tune": family.name(),
        "arm_label": family.arm_label(),
        "layout": layout.name(),
        "objective": "ndcg@10",
        "tie_width": TIE_WIDTH,
        "tie_epsilon": TIE_EPSILON,
        "tie_break": "최댓값에서 0.005 안(경계 포함)이 동점 → 그 단계 출발점에 가까운 점(격자 칸 수 유클리드) → \
                      좌표 순서대로 사전식으로 작은 값",
        "start": start_theta.json(family),
        "stages": reports,
        "chosen": theta.json(family),
        "search_args": theta.search_args(family),
    });
    if let Some(delta) = delta {
        out["delta"] = json!(delta);
    }
    if family == Family::Bm25f {
        out["fp_search_args"] = json!(format!(
            "{} --delta {FIXED_DELTA}",
            theta.search_args(family)
        ));
    }
    Ok(out)
}

/// 조정 단계의 layout: BM25(+) 는 `single`, BM25F 는 `fields`.
fn tune_layout(family: Family, fields: Layout) -> Layout {
    match family {
        Family::Bm25f => fields,
        Family::Bm25 | Family::Bm25Plus => Layout::Single,
    }
}

pub struct StageTuneArgs {
    pub arm: hapax_core::analysis::Arm,
    pub family: Family,
    pub split: Split,
    pub k: usize,
    pub threads: usize,
}

/// `core-stage-tune`: MIRACL 에서 단계 조정을 돈다(BM25F 는 `first-line` 색인, BM25(+) 는 single 색인).
/// MIRACL 조정은 train 에서만 한다(dev 는 비교용, 결정 028).
pub const MIRACL_TUNE_SPLIT: Split = Split::Train;

pub fn core_stage_tune(data: &Path, args: &StageTuneArgs) -> Result<Value> {
    ensure!(
        args.split == MIRACL_TUNE_SPLIT,
        "MIRACL 조정은 {} 에서만 한다 — --split {} 는 비교용이라 받지 않는다. 아무것도 돌리지 않았다",
        MIRACL_TUNE_SPLIT.name(),
        args.split.name()
    );
    ensure!(args.k >= 1, "k 는 1 이상이어야 한다");
    let layout = tune_layout(args.family, Layout::FirstLine);
    // 단계표·고정 θ 의 채점이 만들어지는지 색인을 열기 전에 본다.
    plan(args.family, layout)?;
    let analyzer = Analyzer::new(args.arm)?;
    let index_path = engine::index_path(data, args.arm, layout);
    let index = Index::open(&index_path)?;
    engine::check_index(&index, &analyzer, layout)?;
    let topics_path = miracl::topics_path(data, args.split);
    let qrels_path = miracl::qrels_path(data, args.split);
    let qrels = Qrels::from_path(&qrels_path)?;
    let queries: Vec<(String, Vec<String>)> = miracl::read_topics(data, args.split)?
        .into_iter()
        .map(|(qid, text)| Ok((qid, analyzer.terms(&text)?)))
        .collect::<Result<_>>()?;
    let problem = Problem {
        index: &index,
        queries: &queries,
        qrels: &qrels,
        k: args.k,
        threads: args.threads,
    };
    let start = Instant::now();
    let mut out = run_stages(args.family, layout, &|scorers| problem.evaluate(scorers))?;
    out["arm"] = json!(args.arm.name());
    out["split"] = json!(args.split.name());
    out["queries"] = json!(queries.len());
    out["judged_queries"] = json!(qrels.len());
    out["k"] = json!(args.k);
    add_inputs(
        &mut out,
        &Inputs {
            topics: &topics_path,
            qrels: &qrels_path,
            split: None,
            qrels_used: &qrels,
            index: &index,
            index_path: &index_path,
        },
    )?;
    out["secs"] = json!(start.elapsed().as_secs_f64());
    Ok(out)
}

/// 조정 입력의 지문(얼린 값에 그대로 옮긴다).
struct Inputs<'a> {
    topics: &'a Path,
    qrels: &'a Path,
    split: Option<&'a Path>,
    /// 조정에 쓴 판정(노트는 질의 파일의 qid 로 거른 것)
    qrels_used: &'a Qrels,
    index: &'a Index,
    index_path: &'a Path,
}

fn sha256_file(path: &Path) -> Result<String> {
    use sha2::Digest as _;
    let bytes = fs::read(path).with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
    Ok(format!("{:x}", sha2::Sha256::digest(&bytes)))
}

/// `inputs` 칸: 질의·qrels(·나눔) 파일의 sha256, 쓴 판정의 [`Qrels::fingerprint`], 색인 파일 이름·헤더 체크섬.
fn add_inputs(out: &mut Value, inputs: &Inputs<'_>) -> Result<()> {
    let mut map = serde_json::Map::new();
    map.insert("topics_sha256".into(), json!(sha256_file(inputs.topics)?));
    map.insert("qrels_sha256".into(), json!(sha256_file(inputs.qrels)?));
    if let Some(split) = inputs.split {
        map.insert("split_sha256".into(), json!(sha256_file(split)?));
    }
    map.insert(
        "qrels_fingerprint".into(),
        json!(format!("{:016x}", inputs.qrels_used.fingerprint())),
    );
    map.insert(
        "index".into(),
        json!(
            inputs
                .index_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        ),
    );
    map.insert(
        "index_checksum".into(),
        json!(hapax_core::analysis::hex(&inputs.index.header().checksum)),
    );
    out["inputs"] = Value::Object(map);
    Ok(())
}

/// 나눔 파일(`qid<탭>나눔[<탭>…]`)을 읽는다. 빈 줄은 건너뛴다. 같은 qid 가 두 번 나오면 오류다.
pub fn read_split(path: &Path) -> Result<BTreeMap<String, String>> {
    let text =
        fs::read_to_string(path).with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
    let mut out = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let mut cells = line.split('\t');
        let (Some(qid), Some(part)) = (cells.next(), cells.next()) else {
            bail!("{} {}행에 나눔 칸이 없다", path.display(), n + 1);
        };
        let (qid, part) = (qid.trim(), part.trim());
        ensure!(
            !qid.is_empty() && !part.is_empty(),
            "{} {}행의 qid·나눔이 비었다",
            path.display(),
            n + 1
        );
        ensure!(
            out.insert(qid.to_owned(), part.to_owned()).is_none(),
            "{} 에 qid {qid} 가 두 번 나온다",
            path.display()
        );
    }
    Ok(out)
}

/// 노트 조정의 나눔. 028 의 조정 입력은 개발 40 하나뿐이라 인자로 열지 않는다.
pub const NOTES_TUNE_PART: &str = "dev";

/// 조정 질의가 모두 나눔 [`NOTES_TUNE_PART`] 의 것인지 본다. 나눔 파일에 없는 qid, 다른 나눔(잠금 등)의 qid 가
/// 하나라도 있으면 오류다(앞의 몇 개만 보인다). 나눔 파일에 그 나눔이 아예 없어도 오류다.
pub fn ensure_dev(qids: &[&str], split: &BTreeMap<String, String>, split_name: &str) -> Result<()> {
    let part = NOTES_TUNE_PART;
    ensure!(
        split.values().any(|p| p == part),
        "{split_name} 에 나눔 {part:?} 가 없다"
    );
    let unknown: Vec<&str> = qids
        .iter()
        .copied()
        .filter(|q| !split.contains_key(*q))
        .collect();
    ensure!(
        unknown.is_empty(),
        "질의 {}개가 나눔 파일 {split_name} 에 없다(예: {:?}) — 조정하지 않는다",
        unknown.len(),
        &unknown[..unknown.len().min(3)]
    );
    let foreign: BTreeSet<(&str, &str)> = qids
        .iter()
        .filter_map(|q| {
            let p = split[*q].as_str();
            (p != part).then_some((p, *q))
        })
        .collect();
    if !foreign.is_empty() {
        let parts: BTreeSet<&str> = foreign.iter().map(|(p, _)| *p).collect();
        let examples: Vec<&str> = foreign.iter().map(|(_, q)| *q).take(3).collect();
        bail!(
            "질의 {}개가 나눔 {part:?} 가 아니다(나눔 {parts:?}, 예: {examples:?}) — 잠금 질의를 조정에 쓰지 않는다. \
             아무것도 돌리지 않았다",
            foreign.len()
        );
    }
    Ok(())
}

/// qrels 파일을 다 읽은 뒤([`Qrels::from_path`], `hapax-eval` 과 같은 읽기) `keep` 의 질의만 남긴다(조정 질의 밖의
/// 판정이 평균에 들어가지 않게).
fn qrels_for(path: &Path, keep: &BTreeSet<&str>) -> Result<Qrels> {
    let mut qrels = Qrels::from_path(path)?;
    qrels.retain(|qid| keep.contains(qid));
    Ok(qrels)
}

pub struct NotesTuneArgs<'a> {
    pub arm: hapax_core::analysis::Arm,
    pub family: Family,
    pub topics: &'a Path,
    pub qrels: &'a Path,
    pub split: &'a Path,
    pub k: usize,
    pub threads: usize,
}

/// `notes-core-tune`: 노트 사본의 hapax 엔진 색인(BM25F 는 `note`, BM25(+) 는 single)으로 단계 조정을 돈다. 질의는
/// 나눔 `dev` 의 것만 받는다([`ensure_dev`] — 사본·색인을 읽기 전에 본다). 출력은 집계(격자 점의 평균 지표)뿐이다.
pub fn notes_core_tune(base: &Path, args: &NotesTuneArgs<'_>) -> Result<Value> {
    ensure!(args.k >= 1, "k 는 1 이상이어야 한다");
    let layout = tune_layout(args.family, Layout::Note);
    plan(args.family, layout)?;
    // 잠금 qid 거부: 사본·색인·qrels 를 열기 전에 본다.
    let split = read_split(args.split)?;
    let topics = crate::pool::read_unique_pairs(args.topics)?;
    ensure!(
        !topics.is_empty(),
        "{} 에 질의가 없다",
        args.topics.display()
    );
    let qids: Vec<&str> = topics.iter().map(|(q, _)| q.as_str()).collect();
    ensure_dev(&qids, &split, &args.split.display().to_string())?;
    let in_part = split.values().filter(|p| *p == NOTES_TUNE_PART).count();

    let snapshot = crate::notes::fingerprint(&base.join(crate::notes::SNAPSHOT_FILE))?;
    let analyzer = Analyzer::new(args.arm)?;
    let path = crate::arms::notes_index_path(base, args.arm, layout);
    let index = Index::open(&path).with_context(|| {
        format!(
            "{} — notes-core-index --arm {} --layout {} 를 먼저 돌려라",
            path.display(),
            args.arm.name(),
            layout.name()
        )
    })?;
    crate::arms::check_notes_index(&index, &analyzer, layout, &snapshot)?;
    let keep: BTreeSet<&str> = qids.iter().copied().collect();
    let qrels = qrels_for(args.qrels, &keep)?;
    let queries: Vec<(String, Vec<String>)> = topics
        .iter()
        .map(|(qid, text)| Ok((qid.clone(), analyzer.terms(text)?)))
        .collect::<Result<_>>()?;
    let problem = Problem {
        index: &index,
        queries: &queries,
        qrels: &qrels,
        k: args.k,
        threads: args.threads,
    };
    let start = Instant::now();
    let mut out = run_stages(args.family, layout, &|scorers| problem.evaluate(scorers))?;
    out["arm"] = json!(args.arm.name());
    out["part"] = json!(NOTES_TUNE_PART);
    out["queries"] = json!(queries.len());
    out["part_queries"] = json!(in_part);
    out["judged_queries"] = json!(qrels.len());
    out["snapshot"] = json!(snapshot);
    out["k"] = json!(args.k);
    add_inputs(
        &mut out,
        &Inputs {
            topics: args.topics,
            qrels: args.qrels,
            split: Some(args.split),
            qrels_used: &qrels,
            index: &index,
            index_path: &path,
        },
    )?;
    out["secs"] = json!(start.elapsed().as_secs_f64());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hapax_core::analysis::Arm;
    use hapax_core::index;

    fn axis(coord: Coord, values: &[f64]) -> Axis {
        Axis {
            coord,
            values: values.to_vec(),
        }
    }

    /// 2축 격자(3 × 3)의 점과 목적값으로 고른다.
    fn pick_on(objective: &[f64], start: &[usize]) -> (Vec<usize>, Vec<Vec<usize>>) {
        let axes = [
            axis(Coord::K1, &[1.0, 2.0, 3.0]),
            axis(Coord::B(0), &[1.0, 2.0, 3.0]),
        ];
        let cells = points(&axes, None);
        let (chosen, ties) = pick(&cells, objective, start).unwrap();
        (
            cells[chosen].clone(),
            ties.iter().map(|&i| cells[i].clone()).collect(),
        )
    }

    #[test]
    fn tie_width_rule_is_pinned() {
        // 격자 순서: (0,0) (0,1) (0,2) (1,0) (1,1) (1,2) (2,0) (2,1) (2,2).
        // 고정값: 홀로 큰 점이 0.005 넘게 앞서면 그 점이다.
        let objective = [0.40, 0.41, 0.42, 0.40, 0.43, 0.40, 0.40, 0.40, 0.4400];
        let (chosen, ties) = pick_on(&objective, &[1, 1]);
        assert_eq!(chosen, [2, 2]);
        assert_eq!(ties, [vec![2, 2]]);
        // 0.005 안의 점은 동점이고 출발점(1,1)에 가까운 점이 이긴다.
        let objective = [0.40, 0.40, 0.40, 0.40, 0.4360, 0.40, 0.40, 0.40, 0.4400];
        let (chosen, ties) = pick_on(&objective, &[1, 1]);
        assert_eq!(chosen, [1, 1]);
        assert_eq!(ties, [vec![1, 1], vec![2, 2]]);
        // 경계: 정확히 0.005 차이(0.4450 − 0.4400)는 동점이다. 0.0051 이면 아니다.
        let objective = [0.40, 0.40, 0.40, 0.40, 0.4400, 0.40, 0.40, 0.40, 0.4450];
        let (top, below) = (
            std::hint::black_box(0.4450f64),
            std::hint::black_box(0.4400f64),
        );
        assert!(top - below > TIE_WIDTH, "f64 에서는 끝자리가 넘친다");
        assert_eq!(pick_on(&objective, &[1, 1]).0, [1, 1]);
        let objective = [0.40, 0.40, 0.40, 0.40, 0.4400, 0.40, 0.40, 0.40, 0.4451];
        assert_eq!(pick_on(&objective, &[1, 1]).0, [2, 2]);
        // 출발점 거리 동점: (0,1)·(1,0)·(1,2)·(2,1) 은 모두 (1,1) 에서 1칸 → 사전식으로 작은 (0,1).
        let objective = [0.40, 0.45, 0.40, 0.45, 0.30, 0.45, 0.40, 0.45, 0.40];
        let (chosen, ties) = pick_on(&objective, &[1, 1]);
        assert_eq!(chosen, [0, 1]);
        assert_eq!(ties.len(), 4);
        // 사전식: 거리가 같은 (0,2)·(2,0) — 출발점 (0,0) 에서 둘 다 2칸 → 첫 좌표가 작은 (0,2).
        let objective = [0.30, 0.30, 0.45, 0.30, 0.30, 0.30, 0.45, 0.30, 0.30];
        assert_eq!(pick_on(&objective, &[0, 0]).0, [0, 2]);
        // 거리가 다르면 사전식보다 거리가 먼저다: (2,2) 출발이면 (2,0)(2칸) 이 (0,2)(2칸)와 같고, 사전식으로 (0,2).
        assert_eq!(pick_on(&objective, &[2, 2]).0, [0, 2]);
        // 출발점이 (2,1) 이면 (2,0) 이 1칸, (0,2) 는 √5 → (2,0).
        assert_eq!(pick_on(&objective, &[2, 1]).0, [2, 0]);
        // 유한하지 않은 목적값은 오류다.
        let mut bad = [0.4; 9];
        bad[3] = f64::NAN;
        let cells = points(
            &[
                axis(Coord::K1, &[1.0, 2.0, 3.0]),
                axis(Coord::B(0), &[1.0, 2.0, 3.0]),
            ],
            None,
        );
        assert!(pick(&cells, &bad, &[0, 0]).is_err());
    }

    #[test]
    fn neighbors_shrink_at_the_edges() {
        let axes = [
            axis(Coord::W(0), &GRID_W_TITLE),
            axis(Coord::W(1), &GRID_W_HEADING),
        ];
        assert_eq!(points(&axes, None).len(), 20);
        // 가운데: 3 × 3.
        let inner = points(&axes, Some(&[2, 1]));
        assert_eq!(inner.len(), 9);
        assert_eq!(inner[0], [1, 0]);
        assert_eq!(inner[8], [3, 2]);
        // 모서리(w_title 1, w_heading 1): 2 × 2.
        assert_eq!(
            points(&axes, Some(&[0, 0])),
            [vec![0, 0], vec![0, 1], vec![1, 0], vec![1, 1]]
        );
        // 반대 모서리(w_title 8, w_heading 5): 2 × 2.
        assert_eq!(
            points(&axes, Some(&[4, 3])),
            [vec![3, 2], vec![3, 3], vec![4, 2], vec![4, 3]]
        );
        // 한 축만 모서리: 2 × 3.
        assert_eq!(points(&axes, Some(&[4, 1])).len(), 6);
        // first-line 은 축 하나: 3점, 모서리면 2점.
        let one = [axis(Coord::W(0), &GRID_W_TITLE)];
        assert_eq!(points(&one, Some(&[2])), [vec![1], vec![2], vec![3]]);
        assert_eq!(points(&one, Some(&[0])), [vec![0], vec![1]]);
        assert_eq!(points(&one, Some(&[4])), [vec![3], vec![4]]);
    }

    #[test]
    fn plans_follow_the_registration() {
        let names = |family, layout| {
            plan(family, layout)
                .unwrap()
                .iter()
                .map(|s| {
                    let t = Theta::fixed(layout);
                    let axes: Vec<String> = s.axes.iter().map(|a| t.coord_name(a.coord)).collect();
                    format!("{}:{}", s.name, axes.join(","))
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(Family::Bm25f, Layout::Note),
            [
                "S1:w_title,w_heading",
                "S2:b_title,b_heading",
                "S3:k1,b_body",
                "S4:w_title,w_heading"
            ]
        );
        assert_eq!(
            names(Family::Bm25f, Layout::FirstLine),
            ["S1:w_title", "S2:b_title", "S3:k1,b_body", "S4:w_title"]
        );
        assert_eq!(names(Family::Bm25, Layout::Single), ["S3:k1,b"]);
        assert_eq!(names(Family::Bm25Plus, Layout::Single), ["S3:k1,b"]);
        assert!(plan(Family::Bm25f, Layout::Single).is_err());
        assert!(plan(Family::Bm25, Layout::Note).is_err());
        let fixed = Theta::fixed(Layout::Note);
        assert_eq!(
            (fixed.k1, fixed.b.as_slice(), fixed.w.as_slice()),
            (0.9, &[0.4, 0.4, 0.4][..], &[1.0, 1.0, 1.0][..])
        );
    }

    /// 합성 목적 함수로 단계 순서를 본다: S1 이 고른 점이 S2·S3 의 θ 에 들어가고, S4 는 S1 선택의 이웃만 돈다.
    #[test]
    fn stages_carry_the_choice_forward() {
        // nDCG = −(w_title − 3)² − (b_title − 0.75)² − (k1 − 1.2)² − (b_body − 0.5)², w_heading 은 2 가 좋다.
        let objective = |s: &Scorer| -> f64 {
            let p = s.fields().unwrap();
            let (k1, b, w) = (p.k1(), p.b(), p.w());
            -(w[0] - 3.0).powi(2)
                - (w[1] - 2.0).powi(2)
                - (b[0] - 0.75).powi(2)
                - (b[1] - 0.0).powi(2)
                - (k1 - 1.2).powi(2)
                - (b[2] - 0.5).powi(2)
        };
        let calls = std::cell::RefCell::new(Vec::new());
        let evaluate = |scorers: &[Scorer]| -> Result<Vec<Metrics>> {
            calls.borrow_mut().push(scorers.len());
            Ok(scorers
                .iter()
                .map(|s| {
                    let x = objective(s);
                    Metrics {
                        ndcg10: x,
                        recall20: 0.0,
                        recall100: 0.0,
                        mrr10: 0.0,
                        judged10: 1.0,
                    }
                })
                .collect())
        };
        let out = run_stages(Family::Bm25f, Layout::Note, &evaluate).unwrap();
        assert_eq!(*calls.borrow(), [20, 9, 20, 9]);
        assert_eq!(
            out["chosen"],
            json!({ "k1": 1.2, "field_b": [0.75, 0.0, 0.5], "field_w": [3.0, 2.0, 1.0] })
        );
        assert_eq!(
            out["stages"][0]["chosen"],
            json!({ "w_title": 3.0, "w_heading": 2.0 })
        );
        assert_eq!(
            out["stages"][3]["start"],
            json!({ "w_title": 3.0, "w_heading": 2.0 })
        );
        assert_eq!(out["stages"][3]["moved"], false);
        // 모서리: b_title 0.75 는 high, b_heading 0 은 low.
        assert_eq!(
            out["stages"][1]["edge"],
            json!({ "b_title": "high", "b_heading": "low" })
        );
        assert_eq!(out["stages"][2]["edge"], json!({}));
        assert_eq!(
            out["search_args"],
            "--layout note --k1 1.2 --field-b 0.75,0,0.5 --field-w 3,2,1"
        );
        assert_eq!(
            out["fp_search_args"],
            "--layout note --k1 1.2 --field-b 0.75,0,0.5 --field-w 3,2,1 --delta 1"
        );
        // 출발점: 고정 θ.
        assert_eq!(
            out["start"],
            json!({ "k1": 0.9, "field_b": [0.4, 0.4, 0.4], "field_w": [1.0, 1.0, 1.0] })
        );
        // BM25+: S3 만, δ = 1 이 채점에 걸린다.
        let seen = std::cell::RefCell::new(Vec::new());
        let evaluate = |scorers: &[Scorer]| -> Result<Vec<Metrics>> {
            seen.borrow_mut().extend(scorers.iter().map(|s| s.delta()));
            Ok(scorers
                .iter()
                .map(|_| Metrics {
                    ndcg10: 0.5,
                    recall20: 0.0,
                    recall100: 0.0,
                    mrr10: 0.0,
                    judged10: 0.0,
                })
                .collect())
        };
        let out = run_stages(Family::Bm25Plus, Layout::Single, &evaluate).unwrap();
        assert!(seen.borrow().iter().all(|d| *d == Some(1.0)) && seen.borrow().len() == 20);
        // 모두 동점이면 출발점 (0.9, 0.4).
        assert_eq!(out["chosen"], json!({ "k1": 0.9, "b": 0.4 }));
        assert_eq!(out["stages"][0]["ties"].as_array().unwrap().len(), 20);
        assert_eq!(out["search_args"], "--k1 0.9 --b 0.4 --delta 1");
    }

    #[test]
    fn locked_and_unknown_qids_are_refused() {
        let split = |rows: &[(&str, &str)]| -> BTreeMap<String, String> {
            rows.iter()
                .map(|(q, p)| ((*q).to_owned(), (*p).to_owned()))
                .collect()
        };
        let main = split(&[("q1", "dev"), ("q2", "dev"), ("q3", "lock"), ("q4", "lock")]);
        ensure_dev(&["q1", "q2"], &main, "split.tsv").unwrap();
        // 잠금 질의가 하나라도 섞이면, 잠금 질의만이면.
        for qids in [&["q1", "q3"][..], &["q3", "q4"][..]] {
            let error = ensure_dev(qids, &main, "split.tsv")
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("잠금") && error.contains("\"lock\""),
                "{error}"
            );
        }
        // 나눔 파일에 없는 qid.
        let error = ensure_dev(&["q1", "q9"], &main, "split.tsv")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("나눔 파일") && error.contains("q9"),
            "{error}"
        );
        // dev 가 아닌 다른 나눔 이름은 모두 거부한다(조정 나눔은 dev 상수다).
        let other = split(&[("q1", "dev"), ("t1", "test"), ("t2", "Dev"), ("t3", "dev2")]);
        for qid in ["t1", "t2", "t3"] {
            let error = ensure_dev(&[qid], &other, "split.tsv")
                .unwrap_err()
                .to_string();
            assert!(error.contains("가 아니다"), "{qid}: {error}");
        }
        // 나눔 파일에 dev 가 아예 없다.
        let no_dev = split(&[("t1", "tune"), ("l1", "lock")]);
        let error = ensure_dev(&["t1"], &no_dev, "split.tsv")
            .unwrap_err()
            .to_string();
        assert!(error.contains("\"dev\" 가 없다"), "{error}");
        assert_eq!(NOTES_TUNE_PART, "dev");
    }

    /// MIRACL 조정은 train 만 받는다: `--split dev` 는 색인을 열기 전에 멈춘다.
    #[test]
    fn core_stage_tune_refuses_dev() {
        let nowhere =
            std::env::temp_dir().join(format!("hapax-tune-nowhere-{}", std::process::id()));
        assert!(!nowhere.exists());
        for family in [Family::Bm25, Family::Bm25Plus, Family::Bm25f] {
            let args = StageTuneArgs {
                arm: Arm::M,
                family,
                split: Split::Dev,
                k: 100,
                threads: 1,
            };
            let error = format!("{:#}", core_stage_tune(&nowhere, &args).unwrap_err());
            assert!(
                error.contains("train 에서만") && error.contains("아무것도"),
                "{error}"
            );
        }
        // train 이면 그다음에야 색인을 찾는다.
        let args = StageTuneArgs {
            arm: Arm::M,
            family: Family::Bm25,
            split: Split::Train,
            k: 100,
            threads: 1,
        };
        let error = format!("{:#}", core_stage_tune(&nowhere, &args).unwrap_err());
        assert!(error.contains("core-m.idx"), "{error}");
    }

    /// 합성 노트 말뭉치: 질의 파일에 잠금 qid·나눔 밖 qid 가 있으면 색인·사본을 읽기 전에 멈추고, dev 질의만이면 돈다.
    /// 같은 입력이면 스레드 1·3 에서 같은 θ·같은 격자 값이다.
    #[test]
    fn notes_core_tune_refuses_locked_queries_and_is_deterministic() {
        let tmp = std::env::temp_dir().join(format!("hapax-tune-notes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let root = tmp.join("notes");
        fs::create_dir_all(&root).unwrap();
        let long = format!("# 긴 글\n{}검색 엔진 이야기\n", "낱말 ".repeat(120));
        let notes = [
            (
                "검색 엔진.md",
                "# 검색 엔진\n색인과 채점을 다룬다.\n## 채점\nBM25 와 필드 가중치.\n",
            ),
            ("채점.md", "# 채점 메모\n검색 엔진에서 점수를 매기는 법.\n"),
            (
                "정원.md",
                "# 정원 일지\n장미와 무궁화를 심었다. 채점과는 상관없다.\n",
            ),
            ("요리.md", "# 국수\n## 육수\n멸치와 다시마.\n"),
            ("긴 글.md", long.as_str()),
        ];
        for (name, text) in notes {
            fs::write(root.join(name), text).unwrap();
        }
        let config = crate::notes::CorpusConfig::from_json(
            &json!({ "name": "synthetic", "root": root }).to_string(),
        )
        .unwrap();
        let base = crate::notes_dir(&tmp.join("cache"), &config);
        let docid = crate::notes::docid;
        let topics = tmp.join("topics.tsv");
        let qrels = tmp.join("all.qrels");
        let split = tmp.join("split.tsv");
        fs::write(&topics, "d1\t검색 엔진\nd2\t채점\nd3\t육수\n").unwrap();
        fs::write(
            &qrels,
            format!(
                "d1 0 {} 2\nd1 0 {} 1\nd2 0 {} 2\nd2 0 {} 1\nd3 0 {} 2\nl1 0 {} 2\n",
                docid("검색 엔진.md"),
                docid("긴 글.md"),
                docid("채점.md"),
                docid("검색 엔진.md"),
                docid("요리.md"),
                docid("정원.md"),
            ),
        )
        .unwrap();
        fs::write(&split, "d1\tdev\nd2\tdev\nd3\tdev\nl1\tlock\n").unwrap();
        let args = |topics, threads, family| NotesTuneArgs {
            arm: Arm::Ws,
            family,
            topics,
            qrels: &qrels,
            split: &split,
            k: 100,
            threads,
        };
        // 사본·색인이 없어도 잠금 qid 오류가 먼저 난다.
        let locked = tmp.join("topics-locked.tsv");
        fs::write(&locked, "d1\t검색 엔진\nl1\t정원\n").unwrap();
        let error = format!(
            "{:#}",
            notes_core_tune(&base, &args(&locked, 1, Family::Bm25f)).unwrap_err()
        );
        assert!(
            error.contains("잠금") && error.contains("아무것도"),
            "{error}"
        );
        let outside = tmp.join("topics-outside.tsv");
        fs::write(&outside, "d1\t검색 엔진\nx9\t국수\n").unwrap();
        let error = format!(
            "{:#}",
            notes_core_tune(&base, &args(&outside, 1, Family::Bm25)).unwrap_err()
        );
        assert!(error.contains("나눔 파일"), "{error}");
        // 잠금 질의만 담은 질의 파일도 거부한다(조정 나눔을 고를 인자가 없다).
        let lock_only = tmp.join("topics-lock-only.tsv");
        fs::write(&lock_only, "l1\t정원\n").unwrap();
        let error = format!(
            "{:#}",
            notes_core_tune(&base, &args(&lock_only, 1, Family::Bm25)).unwrap_err()
        );
        assert!(error.contains("\"lock\""), "{error}");

        crate::notes::write_snapshot(&base, &crate::notes::read(&config).unwrap()).unwrap();
        for layout in [Layout::Single, Layout::Note] {
            crate::arms::notes_core_index(&base, Arm::Ws, layout, engine::Text::Full, 1, false)
                .unwrap();
        }
        let strip = |mut v: Value| {
            v.as_object_mut().unwrap().remove("secs");
            v
        };
        for family in [Family::Bm25, Family::Bm25Plus, Family::Bm25f] {
            let one = strip(notes_core_tune(&base, &args(&topics, 1, family)).unwrap());
            let many = strip(notes_core_tune(&base, &args(&topics, 3, family)).unwrap());
            assert_eq!(one, many, "{}", family.name());
            assert_eq!(one["queries"], 3);
            assert_eq!(one["judged_queries"], 3, "잠금 질의의 판정은 뺀다");
            // 입력 지문.
            let inputs = &one["inputs"];
            assert_eq!(inputs["topics_sha256"], sha256_file(&topics).unwrap());
            assert_eq!(inputs["qrels_sha256"], sha256_file(&qrels).unwrap());
            assert_eq!(inputs["split_sha256"], sha256_file(&split).unwrap());
            let mut used = Qrels::from_path(&qrels).unwrap();
            used.retain(|q| q != "l1");
            assert_eq!(
                inputs["qrels_fingerprint"],
                format!("{:016x}", used.fingerprint())
            );
            let layout = if family == Family::Bm25f {
                Layout::Note
            } else {
                Layout::Single
            };
            let index =
                Index::open(&crate::arms::notes_index_path(&base, Arm::Ws, layout)).unwrap();
            assert_eq!(
                inputs["index_checksum"],
                hapax_core::analysis::hex(&index.header().checksum)
            );
            assert_eq!(
                inputs["index"],
                engine::index_file(Arm::Ws, layout).as_str()
            );
            let stages = one["stages"].as_array().unwrap();
            let expected = if family == Family::Bm25f { 4 } else { 1 };
            assert_eq!(stages.len(), expected);
            for stage in stages {
                for point in stage["points"].as_array().unwrap() {
                    let judged = point["judged10"].as_f64().unwrap();
                    assert!((0.0..=1.0).contains(&judged));
                }
            }
        }
        // BOM 이 붙은 qrels: hapax-eval 처럼 읽어 판정 수·지문이 BOM 없는 파일과 같다(LOW-2).
        let bom = tmp.join("all-bom.qrels");
        let mut bytes = "\u{feff}".as_bytes().to_vec();
        bytes.extend(fs::read(&qrels).unwrap());
        fs::write(&bom, bytes).unwrap();
        let with_bom = NotesTuneArgs {
            qrels: &bom,
            ..args(&topics, 1, Family::Bm25)
        };
        let a = notes_core_tune(&base, &with_bom).unwrap();
        let b = notes_core_tune(&base, &args(&topics, 1, Family::Bm25)).unwrap();
        assert_eq!(a["judged_queries"], 3);
        assert_eq!(
            a["inputs"]["qrels_fingerprint"],
            b["inputs"]["qrels_fingerprint"]
        );
        assert_ne!(a["inputs"]["qrels_sha256"], b["inputs"]["qrels_sha256"]);
        assert_eq!(a["stages"], b["stages"]);
        fs::remove_dir_all(&tmp).unwrap();
    }

    /// 작은 first-line 색인에서 단계 조정을 스레드 1·4 로 돌리면 출력(격자 값·θ)이 같다. S4 는 이웃 2–3점이다.
    #[test]
    fn stage_tune_on_an_index_is_thread_independent() {
        let analyzer = Analyzer::new(Arm::Ws).unwrap();
        let docs = [
            ("a", "alpha beta\nbeta gamma"),
            ("b", "beta\nalpha alpha delta"),
            ("c", "gamma delta\nalpha"),
        ];
        let mut builder = index::Builder::new(&analyzer, 1)
            .unwrap()
            .with_layout(Layout::FirstLine)
            .unwrap();
        builder.add(&docs).unwrap();
        let path = std::env::temp_dir().join(format!("hapax-tune-fl-{}.idx", std::process::id()));
        builder.write(&path).unwrap();
        let index = Index::open(&path).unwrap();
        let qrels = Qrels::parse("q1 0 b 1\nq2 0 c 1\n".as_bytes()).unwrap();
        let queries = vec![
            ("q1".to_owned(), analyzer.terms("alpha").unwrap()),
            ("q2".to_owned(), analyzer.terms("gamma delta").unwrap()),
        ];
        let problem = |threads| Problem {
            index: &index,
            queries: &queries,
            qrels: &qrels,
            k: 10,
            threads,
        };
        let a = run_stages(Family::Bm25f, Layout::FirstLine, &|s| {
            problem(1).evaluate(s)
        })
        .unwrap();
        let b = run_stages(Family::Bm25f, Layout::FirstLine, &|s| {
            problem(4).evaluate(s)
        })
        .unwrap();
        assert_eq!(a, b);
        let counts: Vec<usize> = a["stages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["points"].as_array().unwrap().len())
            .collect();
        assert_eq!(counts[..3], [5, 3, 20]);
        assert!((2..=3).contains(&counts[3]));
        fs::remove_file(&path).unwrap();
    }
}
