//! TAAT BM25 검색: 질의 단어마다 포스팅 전체를 누적기에 더하고(전수, 가지치기 없음), 상위 k 개를 힙으로 고른다.
//!
//! # 점수
//!
//! ```text
//! score(d) = Σ_t  c_t · idf(t) · tf·(k1+1) / (tf + k1·(1 − b + b·dl/avgdl))
//! idf(t)   = ln(1 + (N − df + 0.5) / (df + 0.5))          — 늘 양수(df ≤ N)
//! ```
//!
//! - dl 은 양자화하지 않은 정확한 토큰 수, avgdl = Σ dl / N 이다.
//! - **질의 단어의 중복**은 tantivy 베이스라인과 같다. 베이스라인은 분석한 단어마다 TermQuery 를 SHOULD 로 묶어
//!   같은 단어가 c 번 나오면 그 단어의 점수를 c 번 더한다. 여기서는 단어를 처음 나온 순서로 한 번씩만 남기고
//!   가중치에 c 를 곱한다(`c_t`). 수학적으로 같은 점수이고 포스팅은 한 번만 읽는다.
//! - 질의에서 사전에 없는 단어는 건너뛴다. 남는 단어가 없으면 결과도 없다. 점수가 0 인 문서(질의 단어가 하나도
//!   없는 문서)는 내지 않는다.
//! - **순서**: 점수 내림차순, 동점은 docid 오름차순.
//!
//! # 부동소수점
//!
//! 점수는 f64 이고 연산 순서를 [`Bm25`] 의 세 함수로 고정한다. 문서 점수는 0.0 에서 시작해 질의 단어(처음 나온
//! 순서)마다 그 단어의 몫을 차례로 더한 값이다. [`crate::oracle`] 이 같은 함수·같은 순서로 계산하므로 두 구현의
//! 점수는 비트 단위로 같아야 한다. `ln` 은 플랫폼 libm 을 쓴다 — 다른 플랫폼에서는 끝자리가 다를 수 있다.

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
    params: Bm25,
    norms: Vec<f64>,
    acc: Vec<f64>,
    touched: Vec<u32>,
}

impl<'i> Searcher<'i> {
    pub fn new(index: &'i Index, params: Bm25) -> Self {
        Self::with_lengths(index, params, |dl| dl)
    }

    /// 실험용: 채점에 쓰는 문서 길이를 `length(dl)` 로 바꾼다(avgdl 은 그대로 정확한 Σ dl / N). 예를 들어
    /// tantivy 의 1바이트 길이 양자화를 재현해 그 몫만 떼어 잰다. oracle 과 같은 점수는 [`Searcher::new`] 만 낸다.
    pub fn with_lengths(index: &'i Index, params: Bm25, length: impl Fn(u32) -> u32) -> Self {
        let avgdl = index.avgdl();
        let n = index.num_docs();
        let norms = (0..n)
            .map(|d| params.norm(length(index.dl(d)), avgdl))
            .collect();
        Self {
            index,
            params,
            norms,
            acc: vec![0.0; n as usize],
            touched: Vec::new(),
        }
    }

    pub fn params(&self) -> Bm25 {
        self.params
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
                let score = self.params.term_score(weight, tf, self.norms[doc as usize]);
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
}
