//! TAAT BM25·BM25+ 검색: 질의 단어마다 포스팅 전체를 누적기에 더하고(전수, 가지치기 없음), 상위 k 개를 힙으로 고른다.
//!
//! # 점수
//!
//! ```text
//! BM25     score(d) = Σ_t  c_t · idf(t) · q(t, d)
//! BM25+    score(d) = Σ_t  c_t · idf(t) · (q(t, d) + δ)         — δ ≥ 0, t 가 있는 문서에서만 더한다
//! q(t, d)  = tf·(k1+1) / (tf + k1·(1 − b + b·dl/avgdl))
//! idf(t)   = ln(1 + (N − df + 0.5) / (df + 0.5))          — 늘 양수(df ≤ N)
//! ```
//!
//! - dl 은 양자화하지 않은 정확한 토큰 수, avgdl = Σ dl / N 이다.
//! - 채점 종류는 [`Scorer`] 로 고른다. BM25+(Lv·Zhai 2011)는 단어가 있는 문서마다 `c_t · idf · δ` 를 더해, 문서가
//!   아무리 길어도 단어 하나가 있는 문서와 없는 문서의 점수 차가 그 아래로 내려가지 않게 한다(LB2 하한). δ = 0 이면
//!   BM25 와 점수 비트가 같다.
//! - **질의 단어의 중복**은 tantivy 베이스라인과 같다. 베이스라인은 분석한 단어마다 TermQuery 를 SHOULD 로 묶어
//!   같은 단어가 c 번 나오면 그 단어의 점수를 c 번 더한다. 여기서는 단어를 처음 나온 순서로 한 번씩만 남기고
//!   가중치에 c 를 곱한다(`c_t`). 수학적으로 같은 점수이고 포스팅은 한 번만 읽는다.
//! - 질의에서 사전에 없는 단어는 건너뛴다. 남는 단어가 없으면 결과도 없다. 점수가 0 인 문서(질의 단어가 하나도
//!   없는 문서)는 내지 않는다.
//! - **순서**: 점수 내림차순, 동점은 docid 오름차순.
//!
//! # 부동소수점
//!
//! 점수는 f64 이고 연산 순서를 [`Bm25`] 의 세 함수와 [`Bm25Plus::term_score`] 로 고정한다. 문서 점수는 0.0 에서
//! 시작해 질의 단어(처음 나온 순서)마다 그 단어의 몫을 차례로 더한 값이다. [`crate::oracle`] 이 같은 [`Scorer`]·같은
//! 순서로 계산하므로 두 구현의 점수는 비트 단위로 같아야 한다. `ln` 은 플랫폼 libm 을 쓴다 — 다른 플랫폼에서는
//! 끝자리가 다를 수 있다.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use crate::index::Index;

/// BM25 매개변수와 점수 계산. 엔진과 oracle 이 이 함수들을 같이 써서 연산 순서가 같다.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Bm25 {
    pub k1: f64,
    pub b: f64,
}

impl Bm25 {
    /// k1 의 상한. dl / avgdl ≤ N < 2^31 이라 norm ≤ 1e6 · 2^31 ≈ 2.1e15 로 유한하고, 가장 작은 몫
    /// (idf ≈ 2.3e-10, tf 1)도 0 으로 내려가지 않는다.
    pub const MAX_K1: f64 = 1e6;

    /// 0 ≤ k1 ≤ [`Bm25::MAX_K1`], 0 ≤ b ≤ 1 이어야 한다(그래야 모든 몫이 유한한 양수다).
    pub fn new(k1: f64, b: f64) -> Result<Self> {
        ensure!(
            k1.is_finite() && (0.0..=Self::MAX_K1).contains(&k1),
            "k1 {k1} 은 0 이상 {} 이하여야 한다 — 더 크면 길이 정규화가 inf 로 넘쳐 점수가 NaN 이 될 수 있다",
            Self::MAX_K1
        );
        ensure!(
            b.is_finite() && (0.0..=1.0).contains(&b),
            "b {b} 는 0 이상 1 이하여야 한다"
        );
        Ok(Self { k1, b })
    }

    /// `ln(1 + (N − df + 0.5) / (df + 0.5))`. `df ≤ N` 이면 양수다.
    #[inline]
    pub fn idf(n: u32, df: u32) -> f64 {
        let (n, df) = (f64::from(n), f64::from(df));
        (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
    }

    /// 문서 길이 정규화 `k1 · ((1 − b) + b · (dl / avgdl))`.
    #[inline]
    pub fn norm(&self, dl: u32, avgdl: f64) -> f64 {
        self.k1 * ((1.0 - self.b) + self.b * (f64::from(dl) / avgdl))
    }

    /// 단어 하나의 몫 `weight · ((tf · (k1 + 1)) / (tf + norm))`. `weight` 는 `c_t · idf`.
    #[inline]
    pub fn term_score(&self, weight: f64, tf: u32, norm: f64) -> f64 {
        let tf = f64::from(tf);
        weight * ((tf * (self.k1 + 1.0)) / (tf + norm))
    }

    /// 질의 단어의 가중치 `c_t · idf`.
    #[inline]
    pub fn weight(count: u32, n: u32, df: u32) -> f64 {
        f64::from(count) * Self::idf(n, df)
    }
}

/// BM25+(Lv·Zhai 2011) 매개변수와 단어 몫. BM25 의 단어 몫 괄호 안(`q`)에 δ 를 더한 뒤 가중치를 곱한다.
///
/// δ 는 포화 **밖**에 더한다. 그래서 단어가 있는 문서의 몫은 문서 길이와 상관없이 `c_t · idf · δ` 아래로 내려가지
/// 않는다. 몫의 범위는 [`Bm25Plus::term_score`] 에 적었다.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Bm25Plus {
    bm25: Bm25,
    delta: f64,
}

impl Bm25Plus {
    /// δ 의 상한. [`Bm25::MAX_K1`] 과 같은 까닭이다: 질의 단어 가중치(`c_t · idf` ≤ 2^32 · 22.2 남짓)에
    /// `q + δ` ≤ MAX_K1 + 1 + MAX_DELTA 를 곱해도 유한하다.
    pub const MAX_DELTA: f64 = 1e6;

    /// δ 는 유한하고 0 이상 [`Bm25Plus::MAX_DELTA`] 이하여야 한다. 음수면 단어 몫이 0 이하가 될 수 있고(처음 닿음
    /// 판정과 "포스팅에 있는 문서 = 점수가 양수인 문서"가 깨진다), NaN·inf 면 점수가 유한하지 않다. −0 은 +0 으로 둔다
    /// (run 이름에 `-0` 이 찍히지 않게).
    pub fn new(bm25: Bm25, delta: f64) -> Result<Self> {
        ensure!(
            delta.is_finite() && (0.0..=Self::MAX_DELTA).contains(&delta),
            "δ {delta} 는 0 이상 {} 이하의 유한한 수여야 한다 — 음수면 단어 몫이 0 이하가 될 수 있고, NaN·inf 면 \
             점수가 유한하지 않다",
            Self::MAX_DELTA
        );
        let delta = if delta == 0.0 { 0.0 } else { delta };
        Ok(Self { bm25, delta })
    }

    pub fn bm25(&self) -> Bm25 {
        self.bm25
    }

    pub fn delta(&self) -> f64 {
        self.delta
    }

    /// 단어 하나의 몫 `weight · (q + δ)`, `q = (tf · (k1 + 1)) / (tf + norm)`. `weight` 는 `c_t · idf`.
    ///
    /// `q` 는 [`Bm25::term_score`] 의 괄호 안과 같은 식·같은 연산 순서다. q > 0 이라 δ = 0 이면 `q + 0.0 = q` 이고
    /// 점수 비트가 BM25 와 같다.
    ///
    /// 몫의 범위(tf ≥ 1): 수학적으로는 k1 > 0 이면 `c_t·idf·δ < 몫 < c_t·idf·(k1+1+δ)` 다(k1 = 0 이면 q = 1 이라
    /// 위쪽이 등호). f64 에서는 늘 `0 < 몫` 이고 `c_t·idf·δ ≤ 몫` 이지만, 경계에서 반올림이 걸린다.
    /// - 위쪽: norm 이 tf 에 비해 아주 작아 `tf + norm` 이 tf 로 반올림되면 q 는 `(tf·(k1+1))/tf` 를 반올림한 값이라
    ///   k1 + 1 과 같거나 끝자리 하나만큼 클 수 있다(예: k1 1e-20).
    /// - 아래쪽: q 가 δ 에 비해 아주 작아 `q + δ` 가 δ 로 반올림되면 등호가 된다.
    ///
    /// 엄격한 부등식을 보는 시험(`tests/scorer.rs`, I-8)은 반올림이 닿지 않는 범위(k1 ≥ 0.1)에서 돈다.
    #[inline]
    pub fn term_score(&self, weight: f64, tf: u32, norm: f64) -> f64 {
        let tf = f64::from(tf);
        let q = (tf * (self.bm25.k1 + 1.0)) / (tf + norm);
        weight * (q + self.delta)
    }
}

/// 채점 종류. 엔진([`Searcher`])과 oracle 이 이 값 하나를 받아 같은 함수를 부른다.
///
/// 갈래마다 단어 몫이 다를 뿐, 가중치(`c_t · idf`, 문서 단위 df)·합산 순서·동점 규칙은 같다. 필드별 정규화를 쓰는
/// 채점(BM25F·BM25F+)은 같은 자리의 새 갈래로 들어온다. 그래서 `#[non_exhaustive]` 다 — 이 crate 밖에서 갈래를
/// match 하면 와일드카드 갈래가 있어야 한다.
///
/// [`Scorer::bm25`]·[`Scorer::norm`]·[`Scorer::term_score`] 는 **BM25 계열(단일 필드: BM25·BM25+) 전용**이다.
/// BM25F 갈래는 문서 길이 하나와 tf 하나가 아니라 문서마다 필드별 정규화 값과 단어의 필드별 tf 를 받아
/// pseudo-tf 를 만드는 다른 경로를 쓴다.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum Scorer {
    Bm25(Bm25),
    Bm25Plus(Bm25Plus),
}

impl Scorer {
    /// 사람이 읽는 이름(`bm25`, `bm25+`).
    pub fn name(&self) -> &'static str {
        match self {
            Self::Bm25(_) => "bm25",
            Self::Bm25Plus(_) => "bm25+",
        }
    }

    /// 길이 정규화에 쓰는 BM25 매개변수(k1, b). BM25 계열(단일 필드) 전용이다 — 필드마다 b 가 다른 BM25F 에는
    /// 문서 하나에 b 하나가 없다.
    pub fn bm25(&self) -> Bm25 {
        match self {
            Self::Bm25(params) => *params,
            Self::Bm25Plus(params) => params.bm25(),
        }
    }

    /// BM25+ 의 δ. BM25 면 `None`.
    pub fn delta(&self) -> Option<f64> {
        match self {
            Self::Bm25(_) => None,
            Self::Bm25Plus(params) => Some(params.delta()),
        }
    }

    /// 문서 길이 정규화. 두 갈래 모두 [`Bm25::norm`] 이다. BM25 계열(단일 필드) 전용이다 — BM25F 는 문서마다
    /// 필드별 정규화 값을 따로 미리 계산하는 다른 경로를 쓴다.
    #[inline]
    pub fn norm(&self, dl: u32, avgdl: f64) -> f64 {
        self.bm25().norm(dl, avgdl)
    }

    /// 단어가 있는 문서(tf ≥ 1)의 단어 몫. `weight` 는 [`Bm25::weight`]. BM25 계열(단일 필드) 전용이다 — BM25F 는
    /// tf 하나와 norm 하나가 아니라 필드별 tf 와 필드별 정규화 값으로 몫을 내는 다른 경로를 쓴다.
    #[inline]
    pub fn term_score(&self, weight: f64, tf: u32, norm: f64) -> f64 {
        match self {
            Self::Bm25(params) => params.term_score(weight, tf, norm),
            Self::Bm25Plus(params) => params.term_score(weight, tf, norm),
        }
    }
}

impl From<Bm25> for Scorer {
    fn from(params: Bm25) -> Self {
        Self::Bm25(params)
    }
}

impl From<Bm25Plus> for Scorer {
    fn from(params: Bm25Plus) -> Self {
        Self::Bm25Plus(params)
    }
}

/// 중복을 묶은 질의 단어: 처음 나온 순서, 나온 횟수.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryTerm<'q> {
    pub term: &'q str,
    pub count: u32,
}

/// 분석한 질의 단어 열을 (단어, 횟수)로 묶는다. 순서는 처음 나온 순서다.
pub fn group_terms(terms: &[String]) -> Vec<QueryTerm<'_>> {
    let mut out: Vec<QueryTerm<'_>> = Vec::new();
    for term in terms {
        match out.iter_mut().find(|q| q.term == term.as_str()) {
            Some(q) => q.count += 1,
            None => out.push(QueryTerm {
                term: term.as_str(),
                count: 1,
            }),
        }
    }
    out
}

/// 검색 결과 하나.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub doc: u32,
    pub score: f64,
}

/// 순위 순서: 점수 내림차순, 동점은 docid 오름차순. `a` 가 앞이면 `Less`.
#[inline]
pub fn rank_cmp(a: &Hit, b: &Hit) -> Ordering {
    b.score.total_cmp(&a.score).then(a.doc.cmp(&b.doc))
}

/// 힙에서 가장 나쁜 결과가 맨 위에 오게 하는 감싸개.
struct Ranked(Hit);

impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        rank_cmp(&self.0, &other.0) == Ordering::Equal
    }
}
impl Eq for Ranked {}
impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> Ordering {
        rank_cmp(&self.0, &other.0)
    }
}

/// 힙을 미리 잡는 칸 수의 상한. 그보다 큰 k 는 힙이 자라면서 잡는다(맞은 수만큼만).
const TOP_K_RESERVE: usize = 1024;

/// 결과 열에서 상위 `k` 개를 순위 순서로 고른다. `k` 가 아주 커도(`usize::MAX`) 맞은 수만큼만 메모리를 쓴다.
pub fn top_k(hits: impl IntoIterator<Item = Hit>, k: usize) -> Vec<Hit> {
    if k == 0 {
        return Vec::new();
    }
    let mut heap: BinaryHeap<Ranked> =
        BinaryHeap::with_capacity(k.min(TOP_K_RESERVE).saturating_add(1));
    for hit in hits {
        if heap.len() < k {
            heap.push(Ranked(hit));
        } else if let Some(mut worst) = heap.peek_mut()
            && rank_cmp(&hit, &worst.0) == Ordering::Less
        {
            *worst = Ranked(hit);
        }
    }
    heap.into_sorted_vec().into_iter().map(|r| r.0).collect()
}

/// 검색기. 문서마다 길이 정규화 값을 미리 계산하고, 질의 사이에 누적기를 다시 쓴다(질의 하나씩 순서대로).
pub struct Searcher<'i> {
    index: &'i Index,
    scorer: Scorer,
    norms: Vec<f64>,
    acc: Vec<f64>,
    touched: Vec<u32>,
}

impl<'i> Searcher<'i> {
    /// `scorer` 는 [`Scorer`] 나 [`Bm25`]·[`Bm25Plus`] 다.
    pub fn new(index: &'i Index, scorer: impl Into<Scorer>) -> Self {
        Self::with_lengths(index, scorer, |dl| dl)
    }

    /// 실험용: 채점에 쓰는 문서 길이를 `length(dl)` 로 바꾼다(avgdl 은 그대로 정확한 Σ dl / N). 예를 들어
    /// tantivy 의 1바이트 길이 양자화를 재현해 그 몫만 떼어 잰다. oracle 과 같은 점수는 [`Searcher::new`] 만 낸다.
    pub fn with_lengths(
        index: &'i Index,
        scorer: impl Into<Scorer>,
        length: impl Fn(u32) -> u32,
    ) -> Self {
        let scorer = scorer.into();
        let avgdl = index.avgdl();
        let n = index.num_docs();
        let norms = (0..n)
            .map(|d| scorer.norm(length(index.dl(d)), avgdl))
            .collect();
        Self {
            index,
            scorer,
            norms,
            acc: vec![0.0; n as usize],
            touched: Vec::new(),
        }
    }

    pub fn scorer(&self) -> Scorer {
        self.scorer
    }

    /// 분석한 질의 단어 열로 상위 `k` 개를 낸다.
    pub fn search(&mut self, terms: &[String], k: usize) -> Result<Vec<Hit>> {
        let result = self.accumulate(terms);
        // 맞은 문서보다 많이 고를 수는 없다.
        let k = k.min(self.touched.len());
        let hits = match result {
            Ok(()) => Ok(top_k(
                self.touched.iter().map(|&doc| Hit {
                    doc,
                    score: self.acc[doc as usize],
                }),
                k,
            )),
            Err(e) => Err(e),
        };
        for &doc in &self.touched {
            self.acc[doc as usize] = 0.0;
        }
        self.touched.clear();
        hits
    }

    /// TAAT: 단어마다 포스팅을 디코딩해 누적기에 더한다. 몫은 늘 양수라서 누적기가 0 이면 처음 닿은 문서다.
    ///
    /// 몫이 양수인 까닭: 가중치 `c_t · idf` 는 c_t ≥ 1 이고 df ≤ N 이라 idf > 0 이다. 포스팅의 문서는 tf ≥ 1 이고
    /// norm 은 유한한 0 이상이라 `q = tf·(k1+1)/(tf + norm)` > 0 이다. BM25+ 는 여기에 δ ≥ 0 을 더하므로
    /// `q + δ` > 0 이다. 그래서 한 번 닿은 문서의 누적값은 0 보다 크고, 0.0 인 칸은 아직 닿지 않은 문서다. 몫이 0 이나
    /// 음수일 수 있는 채점(δ < 0, 필드 가중치 0)을 들이면 이 판정을 바꿔야 한다.
    fn accumulate(&mut self, terms: &[String]) -> Result<()> {
        let n = self.index.num_docs();
        for query in group_terms(terms) {
            let Some(postings) = self.index.term(query.term)? else {
                continue;
            };
            let weight = Bm25::weight(query.count, n, postings.df);
            let mut docs = postings.docs();
            while let Some((doc, tf)) = docs.next_doc()? {
                let slot = self
                    .acc
                    .get_mut(doc as usize)
                    .context("포스팅의 docid 가 N 을 넘는다")?;
                let score = self.scorer.term_score(weight, tf, self.norms[doc as usize]);
                if *slot == 0.0 {
                    self.touched.push(doc);
                }
                *slot += score;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicates_are_grouped_in_first_occurrence_order() {
        let terms: Vec<String> = ["b", "a", "b", "c", "b"].map(String::from).into();
        let grouped = group_terms(&terms);
        assert_eq!(
            grouped,
            [
                QueryTerm {
                    term: "b",
                    count: 3
                },
                QueryTerm {
                    term: "a",
                    count: 1
                },
                QueryTerm {
                    term: "c",
                    count: 1
                }
            ]
        );
        assert!(group_terms(&[]).is_empty());
    }

    #[test]
    fn top_k_orders_by_score_then_doc() {
        let hits = [(3, 1.0), (1, 2.0), (2, 1.0), (0, 1.0), (5, 3.0)]
            .map(|(doc, score)| Hit { doc, score });
        let top = top_k(hits, 4);
        let order: Vec<u32> = top.iter().map(|h| h.doc).collect();
        assert_eq!(order, [5, 1, 0, 2]);
        assert!(top_k(hits, 0).is_empty());
        assert_eq!(top_k(hits, 99).len(), 5);
        // 큰 k 도 미리 잡지 않으므로 abort·넘침 없이 끝난다.
        assert_eq!(top_k(hits, usize::MAX), top_k(hits, 5));
        assert_eq!(top_k(hits, 1 << 40).len(), 5);
    }

    #[test]
    fn idf_is_positive_and_weights_scale() {
        for (n, df) in [(1, 1), (10, 10), (1_486_752, 1_486_752), (1_486_752, 1)] {
            assert!(Bm25::idf(n, df) > 0.0, "{n} {df}");
        }
        assert_eq!(Bm25::weight(2, 10, 3), 2.0 * Bm25::idf(10, 3));
        assert!(Bm25::new(-1.0, 0.5).is_err());
        assert!(Bm25::new(1.2, 1.5).is_err());
        assert!(Bm25::new(f64::NAN, 0.5).is_err());
    }

    #[test]
    fn k1_is_bounded_so_scores_stay_finite_and_positive() {
        assert!(Bm25::new(Bm25::MAX_K1, 1.0).is_ok());
        for k1 in [Bm25::MAX_K1 * 1.0001, 1e308, f64::INFINITY] {
            let error = Bm25::new(k1, 1.0).unwrap_err().to_string();
            assert!(error.contains("NaN"), "{error}");
        }
        // 가장 나쁜 경우: k1 상한, b 1, dl / avgdl 이 N(< 2^31)에 닿는 문서, 가장 흔한 단어, tf 1·tf 최대.
        let params = Bm25::new(Bm25::MAX_K1, 1.0).unwrap();
        let n = (1u32 << 31) - 1;
        let avgdl = f64::from(u32::MAX) / f64::from(n);
        let norm = params.norm(u32::MAX, avgdl);
        assert!(norm.is_finite());
        for tf in [1, u32::MAX] {
            let score = params.term_score(Bm25::weight(1, n, n), tf, norm);
            assert!(score.is_finite() && score > 0.0, "tf {tf}: {score}");
        }
    }

    #[test]
    fn delta_must_be_finite_and_non_negative() {
        let bm25 = Bm25::new(0.9, 0.4).unwrap();
        for delta in [
            -1.0,
            -f64::MIN_POSITIVE,
            f64::NAN,
            -f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            Bm25Plus::MAX_DELTA * 1.0001,
            f64::MAX,
        ] {
            let error = Bm25Plus::new(bm25, delta).unwrap_err().to_string();
            assert!(error.contains("0 이상"), "{delta}: {error}");
        }
        for delta in [0.0, f64::MIN_POSITIVE, 0.5, 1.0, Bm25Plus::MAX_DELTA] {
            let plus = Bm25Plus::new(bm25, delta).unwrap();
            assert_eq!((plus.bm25(), plus.delta()), (bm25, delta));
        }
        // −0 은 +0 으로 둔다.
        let zero = Bm25Plus::new(bm25, -0.0).unwrap().delta();
        assert_eq!(zero.to_bits(), 0.0f64.to_bits());
        assert_eq!(format!("{zero}"), "0");
    }

    #[test]
    fn scorer_dispatches_and_names() {
        let bm25 = Bm25::new(1.2, 0.75).unwrap();
        let plus = Bm25Plus::new(bm25, 1.0).unwrap();
        let (a, b) = (Scorer::from(bm25), Scorer::from(plus));
        assert_eq!((a.name(), a.bm25(), a.delta()), ("bm25", bm25, None));
        assert_eq!((b.name(), b.bm25(), b.delta()), ("bm25+", bm25, Some(1.0)));
        let norm = a.norm(7, 4.0);
        assert_eq!(norm.to_bits(), bm25.norm(7, 4.0).to_bits());
        assert_eq!(norm.to_bits(), b.norm(7, 4.0).to_bits());
        let weight = Bm25::weight(2, 10, 3);
        assert_eq!(
            a.term_score(weight, 3, norm).to_bits(),
            bm25.term_score(weight, 3, norm).to_bits()
        );
        // BM25+ 의 몫 = BM25 의 몫 + c_t·idf·δ (끝자리까지는 아니다).
        let gap = b.term_score(weight, 3, norm) - a.term_score(weight, 3, norm);
        assert!((gap - weight).abs() < 1e-12, "{gap} != {weight}");
    }

    /// 가장 나쁜 경우에도 BM25+ 몫은 유한한 양수다: k1·δ 상한, b 1, dl / avgdl 이 N 에 닿는 문서, 가장 드문 단어를
    /// 질의에 u32::MAX 번 적은 가중치, 가장 흔한 단어, tf 1·tf 최대.
    #[test]
    fn delta_is_bounded_so_scores_stay_finite_and_positive() {
        let bm25 = Bm25::new(Bm25::MAX_K1, 1.0).unwrap();
        let plus = Bm25Plus::new(bm25, Bm25Plus::MAX_DELTA).unwrap();
        let n = (1u32 << 31) - 1;
        let avgdl = f64::from(u32::MAX) / f64::from(n);
        for dl in [1, u32::MAX] {
            let norm = bm25.norm(dl, avgdl);
            for weight in [Bm25::weight(u32::MAX, n, 1), Bm25::weight(1, n, n)] {
                for tf in [1, u32::MAX] {
                    let score = plus.term_score(weight, tf, norm);
                    assert!(score.is_finite() && score > 0.0, "dl {dl} tf {tf}: {score}");
                }
            }
        }
    }
}
