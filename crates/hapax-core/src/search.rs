//! BM25·BM25+·BM25F·BM25F+ 검색. 기본은 TAAT 전수다: 질의 단어마다 포스팅 전체를 누적기에 더하고, 상위 k 개를 힙으로
//! 고른다. [`Strategy::MaxScore`]·[`Strategy::Auto`] 를 고르면 BM25·BM25+ 를 DAAT MaxScore 로 가지친다([`prune`]).
//! 가지쳐도 결과는 전수와 (docid, 순위, 점수 비트)까지 같다.
//!
//! # 점수
//!
//! ```text
//! BM25     score(d) = Σ_t  c_t · idf(t) · q(t, d)
//! BM25+    score(d) = Σ_t  c_t · idf(t) · (q(t, d) + δ)         — δ ≥ 0, t 가 있는 문서에서만 더한다
//! q(t, d)  = tf·(k1+1) / (tf + k1·(1 − b + b·dl/avgdl))
//! idf(t)   = ln(1 + (N − df + 0.5) / (df + 0.5))          — 늘 양수(df ≤ N)
//! BM25F    score(d) = Σ_t  c_t · idf(t) · (sat(x(t, d)) + δ)   — BM25F 는 δ = 0, 필드 색인(판 2)이 있어야 한다
//! x(t, d)  = Σ_{f: tf_f > 0} w_f · tf_f / ((1 − b_f) + b_f · len_f / avglen_f),  sat(x) = x(k1+1)/(x + k1)
//! ```
//!
//! BM25F 의 정의·연산 순서·매개변수 범위는 [`Bm25F`] 에 있다. BM25·BM25+ 는 판 2 색인에서도 필드 블록을 읽지 않는다.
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
//!
//! 곱셈·덧셈을 `mul_add`(FMA)로 합치지 않는다. 합치면 점수 비트가 바뀌고, 가지치기 상한([`bounds`])의 오차 모형
//! (`proofs/Hapax/Float.lean`)이 깨진다.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use crate::fields::{Layout, MAX_FIELDS};
use crate::index::{Index, TermPostings};

/// 셈 하나를 더한다(`counters` 기능을 켰을 때만). 끄면 아무 코드도 남지 않는다 — 기본 빌드의 비용이 0 이다.
/// `$n` 은 꺼졌을 때 계산하지 않으므로 셈에만 쓰는 값을 따로 만들지 않는다.
macro_rules! count {
    ($counts:expr, $field:ident, $n:expr) => {{
        #[cfg(feature = "counters")]
        {
            $counts.$field += ($n) as u64;
        }
        #[cfg(not(feature = "counters"))]
        {
            let _ = &$counts;
        }
    }};
}

pub mod bounds;
pub mod prune;

pub use prune::{Audit, BOUND_AUDIT, COUNTERS, Counts, Fallback, Route, SearchStats, Strategy};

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
    ///
    /// `(1 − b) + b · x` 를 `mul_add` 로 바꾸지 않는다(clippy `suboptimal_flops` 가 권해도). 비트가 바뀌고 가지치기
    /// 상한의 오차 모형이 깨진다([`bounds`]).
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

/// BM25F(필드별 정규화, 포화 한 번)와 BM25F+ 의 매개변수와 단어 몫.
///
/// ```text
/// B_f(d)   = (1 − b_f) + b_f · len_f(d) / avglen_f
/// x(t, d)  = Σ_{f : tf_f > 0} w_f · tf_f(t, d) / B_f(d)          — 필드 번호 오름차순
/// 몫       = c_t · idf(t) · (x(k1+1) / (x + k1) + δ)              — BM25F 는 δ = 0
/// ```
///
/// - idf 는 문서 단위 df 다([`Bm25::weight`] 그대로). avglen_f 는 빈 필드도 분모 N 에 넣은 평균이다.
/// - 연산 순서: 문서마다 [`Bm25F::inv`] 로 `inv_f[d] = w_f / B_f(d)` 를 미리 계산하고, [`Bm25F::term_score`] 가
///   `x` 를 필드 번호 오름차순으로 `tf_f as f64 * inv_f[d]` 를 더해(tf_f = 0 인 필드는 더하지 않는다) 만든 뒤
///   `q = (x * (k1 + 1.0)) / (x + k1)`, 몫 = `weight * (q + δ)` 다. 엔진과 oracle 이 이 두 함수를 부른다.
/// - tf_f = 0 인 필드를 곱하지 않고 건너뛰는 까닭: b_f = 1 이고 len_f = 0 이면 B_f = 0 이라 inv 가 inf 다(0 × inf).
///   tf_f ≥ 1 이면 len_f ≥ 1 이라 B_f > 0 이다.
/// - δ 는 포화 밖에 더한다(BM25+ 와 같은 자리). δ 를 주지 않으면 BM25F, 주면 BM25F+ 다(δ = 0 이면 비트가 BM25F 와
///   같다: `q + 0.0 = q`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bm25F {
    layout: Layout,
    k1: f64,
    b: [f64; MAX_FIELDS],
    w: [f64; MAX_FIELDS],
    delta: Option<f64>,
}

impl Bm25F {
    /// 필드 가중치의 상한. [`Bm25::MAX_K1`] 과 같은 까닭이다: inv_f ≤ w_f · avglen_f / 1 ≤ w_f · 2^32 이고 tf_f < 2^32
    /// 라 x ≤ F · 2^64 · 1e6 로 유한하다.
    pub const MAX_WEIGHT: f64 = 1e6;
    /// 필드 가중치의 하한. 몫이 0 으로 내려가지 않게 한다: x ≥ w_f / B_f ≥ w_f / 2^31(len_f / avglen_f ≤ N < 2^31)
    /// 이고, 가장 작은 가중치(idf ≈ 2.3e-10)를 곱해도 f64 의 양수 범위 안에 넉넉히 있다. 0 은 받지 않는다 — 받으면
    /// "포스팅에 있는 문서 = 몫이 양수인 문서"가 깨져 누적기의 처음 닿음 판정이 틀어진다.
    pub const MIN_WEIGHT: f64 = 1e-6;

    /// `b`·`w` 는 layout 의 필드 번호 순(본문이 마지막)으로 필드 수만큼 준다. 0 ≤ k1 ≤ [`Bm25::MAX_K1`],
    /// 0 ≤ b_f ≤ 1, [`Bm25F::MIN_WEIGHT`] ≤ w_f ≤ [`Bm25F::MAX_WEIGHT`](유한)이어야 한다.
    pub fn new(layout: Layout, k1: f64, b: &[f64], w: &[f64]) -> Result<Self> {
        let fields = layout.fields().len();
        ensure!(fields <= MAX_FIELDS, "필드가 {MAX_FIELDS} 개를 넘는다");
        ensure!(
            b.len() == fields && w.len() == fields,
            "layout {} 은 필드가 {fields}개다 — b {}개, w {}개를 받았다",
            layout.name(),
            b.len(),
            w.len()
        );
        // k1 의 범위는 BM25 와 같다.
        Bm25::new(k1, 0.0)?;
        let mut out = Self {
            layout,
            k1,
            b: [0.0; MAX_FIELDS],
            w: [0.0; MAX_FIELDS],
            delta: None,
        };
        for (f, (&b_f, &w_f)) in b.iter().zip(w).enumerate() {
            let name = layout.fields()[f].name();
            ensure!(
                b_f.is_finite() && (0.0..=1.0).contains(&b_f),
                "필드 {name} 의 b {b_f} 는 0 이상 1 이하여야 한다"
            );
            ensure!(
                w_f.is_finite() && (Self::MIN_WEIGHT..=Self::MAX_WEIGHT).contains(&w_f),
                "필드 {name} 의 w {w_f} 는 {} 이상 {} 이하의 유한한 수여야 한다 — 0 이면 단어가 있어도 몫이 0 이 될 \
                 수 있고, NaN·inf 면 점수가 유한하지 않다",
                Self::MIN_WEIGHT,
                Self::MAX_WEIGHT
            );
            // −0 은 +0 으로 둔다(run 이름에 `-0` 이 찍히지 않게).
            out.b[f] = if b_f == 0.0 { 0.0 } else { b_f };
            out.w[f] = w_f;
        }
        Ok(out)
    }

    /// BM25F+: 포화 밖에 δ 를 더한다. δ 의 범위는 [`Bm25Plus::new`] 와 같다(−0 은 +0).
    pub fn with_delta(mut self, delta: f64) -> Result<Self> {
        let plus = Bm25Plus::new(Bm25::new(self.k1, 0.0)?, delta)?;
        self.delta = Some(plus.delta());
        Ok(self)
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }

    pub fn k1(&self) -> f64 {
        self.k1
    }

    /// 필드 번호 순 b_f.
    pub fn b(&self) -> &[f64] {
        &self.b[..self.layout.fields().len()]
    }

    /// 필드 번호 순 w_f.
    pub fn w(&self) -> &[f64] {
        &self.w[..self.layout.fields().len()]
    }

    /// BM25F+ 의 δ. BM25F 면 `None`.
    pub fn delta(&self) -> Option<f64> {
        self.delta
    }

    /// 필드 수.
    pub fn num_fields(&self) -> usize {
        self.layout.fields().len()
    }

    /// 필드 `f` 의 `inv_f(d) = w_f / ((1.0 − b_f) + b_f · (len_f(d) as f64 / avglen_f))`. len_f = 0 이면 쓰이지
    /// 않는다(tf_f = 0 이라 더하지 않는다).
    #[inline]
    pub fn inv(&self, f: usize, len: u32, avglen: f64) -> f64 {
        let b = self.b[f];
        self.w[f] / ((1.0 - b) + b * (f64::from(len) / avglen))
    }

    /// 단어 하나의 몫. `tfs`·`inv` 는 필드 번호 순(본문이 마지막)이고 길이가 필드 수다. `weight` 는 [`Bm25::weight`].
    /// tf 가 모두 0 이면 x = 0 이라 몫이 `weight · δ`(BM25F 는 NaN 이 될 수 있다) — 부르는 쪽은 단어가 있는 문서에만
    /// 부른다.
    #[inline]
    pub fn term_score(&self, weight: f64, tfs: &[u32], inv: &[f64]) -> f64 {
        let mut x = 0.0f64;
        for (&tf, &inv) in tfs.iter().zip(inv) {
            if tf > 0 {
                x += f64::from(tf) * inv;
            }
        }
        let q = (x * (self.k1 + 1.0)) / (x + self.k1);
        weight * (q + self.delta.unwrap_or(0.0))
    }
}

/// 채점 종류. 엔진([`Searcher`])과 oracle 이 이 값 하나를 받아 같은 함수를 부른다.
///
/// 갈래마다 단어 몫이 다를 뿐, 가중치(`c_t · idf`, 문서 단위 df)·합산 순서·동점 규칙은 같다. 필드별 정규화를 쓰는
/// 채점(BM25F·BM25F+)은 [`Scorer::Bm25F`] 갈래다(δ 가 있으면 BM25F+). `#[non_exhaustive]` 다 — 이 crate 밖에서
/// 갈래를 match 하면 와일드카드 갈래가 있어야 한다.
///
/// [`Scorer::bm25`] 는 BM25 계열(단일 필드: BM25·BM25+)에서만 `Some` 이다. BM25F 는 문서마다 필드별 `inv_f` 와
/// 단어의 필드별 tf 를 받는 [`Bm25F::inv`]·[`Bm25F::term_score`] 경로를 쓴다.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum Scorer {
    Bm25(Bm25),
    Bm25Plus(Bm25Plus),
    Bm25F(Bm25F),
}

impl Scorer {
    /// 사람이 읽는 이름(`bm25`, `bm25+`, `bm25f`, `bm25f+`).
    pub fn name(&self) -> &'static str {
        match self {
            Self::Bm25(_) => "bm25",
            Self::Bm25Plus(_) => "bm25+",
            Self::Bm25F(params) if params.delta.is_some() => "bm25f+",
            Self::Bm25F(_) => "bm25f",
        }
    }

    /// 길이 정규화에 쓰는 BM25 매개변수(k1, b). BM25 계열(단일 필드)만 `Some` 이다 — 필드마다 b 가 다른 BM25F 에는
    /// 문서 하나에 b 하나가 없어 `None` 이다(그쪽은 [`Scorer::fields`]).
    pub fn bm25(&self) -> Option<Bm25> {
        match self {
            Self::Bm25(params) => Some(*params),
            Self::Bm25Plus(params) => Some(params.bm25()),
            Self::Bm25F(_) => None,
        }
    }

    /// BM25F 갈래의 매개변수. BM25 계열이면 `None`.
    pub fn fields(&self) -> Option<&Bm25F> {
        match self {
            Self::Bm25F(params) => Some(params),
            _ => None,
        }
    }

    /// BM25+·BM25F+ 의 δ. BM25·BM25F 면 `None`.
    pub fn delta(&self) -> Option<f64> {
        match self {
            Self::Bm25(_) => None,
            Self::Bm25Plus(params) => Some(params.delta()),
            Self::Bm25F(params) => params.delta,
        }
    }

    /// run 이름 조각. BM25 `k1_<k1>-b_<b>`, BM25+ 는 그 뒤에 `-delta_<δ>`. BM25F 는
    /// `bm25f_<layout>-k1_<k1>-b_<b_0>_<b_1>…-w_<w_0>_<w_1>…`(필드 번호 순)이고 BM25F+ 면 `-delta_<δ>` 를 붙인다.
    /// BM25·BM25+ 의 조각은 BM25F 가 생기기 전 이름과 같다.
    pub fn label(&self) -> String {
        let join = |values: &[f64]| {
            values
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("_")
        };
        let mut name = match self {
            Self::Bm25(Bm25 { k1, b }) => format!("k1_{k1}-b_{b}"),
            Self::Bm25Plus(params) => {
                let Bm25 { k1, b } = params.bm25();
                format!("k1_{k1}-b_{b}")
            }
            Self::Bm25F(params) => format!(
                "bm25f_{}-k1_{}-b_{}-w_{}",
                params.layout.name(),
                params.k1,
                join(params.b()),
                join(params.w())
            ),
        };
        if let Some(delta) = self.delta() {
            name.push_str(&format!("-delta_{delta}"));
        }
        name
    }

    /// 사람이 읽는 매개변수: `k1 0.9, b 0.4`(BM25), `k1 0.9, b 0.4, δ 1`(BM25+),
    /// `bm25f first-line, k1 0.9, b [0.5, 0.4], w [2, 1]`(BM25F, BM25F+ 면 `, δ 1` 을 붙인다).
    pub fn describe(&self) -> String {
        let list = |values: &[f64]| {
            let items: Vec<String> = values.iter().map(|v| v.to_string()).collect();
            format!("[{}]", items.join(", "))
        };
        let mut text = match self {
            Self::Bm25F(params) => format!(
                "bm25f {}, k1 {}, b {}, w {}",
                params.layout.name(),
                params.k1,
                list(params.b()),
                list(params.w())
            ),
            Self::Bm25(Bm25 { k1, b }) => format!("k1 {k1}, b {b}"),
            Self::Bm25Plus(params) => {
                let Bm25 { k1, b } = params.bm25();
                format!("k1 {k1}, b {b}")
            }
        };
        if let Some(delta) = self.delta() {
            text.push_str(&format!(", δ {delta}"));
        }
        text
    }

    /// 문서 길이 정규화. 두 갈래 모두 [`Bm25::norm`] 이다. BM25 계열(단일 필드) 전용이라 crate 안에서만 쓴다 —
    /// BM25F 는 문서마다 필드별 정규화 값을 따로 미리 계산하는 다른 경로를 쓴다. crate 안의 호출은 모두 BM25F 를
    /// 먼저 가른다(BM25F 로 부르면 panic 한다). 바깥에서는 [`Bm25::norm`] 을 쓴다.
    #[inline]
    pub(crate) fn norm(&self, dl: u32, avgdl: f64) -> f64 {
        self.bm25()
            .expect("Scorer::norm 은 BM25 계열 전용이다")
            .norm(dl, avgdl)
    }

    /// 단어가 있는 문서(tf ≥ 1)의 단어 몫. `weight` 는 [`Bm25::weight`]. BM25 계열(단일 필드) 전용이라 crate 안에서만
    /// 쓴다 — BM25F 는 필드별 tf 와 필드별 정규화 값으로 몫을 내는 다른 경로([`Bm25F::term_score`])를 쓴다. crate
    /// 안의 호출은 모두 BM25F 를 먼저 가른다(BM25F 로 부르면 panic 한다). 바깥에서는 [`Bm25::term_score`]·
    /// [`Bm25Plus::term_score`] 를 쓴다.
    #[inline]
    pub(crate) fn term_score(&self, weight: f64, tf: u32, norm: f64) -> f64 {
        match self {
            Self::Bm25(params) => params.term_score(weight, tf, norm),
            Self::Bm25Plus(params) => params.term_score(weight, tf, norm),
            Self::Bm25F(_) => {
                panic!("Scorer::term_score 는 BM25 계열 전용이다(BM25F 는 Bm25F::term_score)")
            }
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

impl From<Bm25F> for Scorer {
    fn from(params: Bm25F) -> Self {
        Self::Bm25F(params)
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

/// 검색기. 문서마다 길이 정규화 값(BM25F 는 필드별 `inv_f`)을 미리 계산하고, 질의 사이에 누적기를 다시 쓴다(질의
/// 하나씩 순서대로).
pub struct Searcher<'i> {
    index: &'i Index,
    scorer: Scorer,
    /// BM25 계열: 문서마다 norm. BM25F: 문서마다 필드 수만큼 `inv_f`(문서 d 의 필드 f 는 `d · F + f`).
    norms: Vec<f64>,
    /// BM25F 의 필드 수(BM25 계열이면 0)
    fields: usize,
    /// norms 를 색인의 dl 그대로 계산했는가. [`Searcher::try_new`] 경로만 `true` 다. `with_lengths` 로 만들면(길이
    /// 함수가 항등이어도) `false` 이고 [`Searcher::bounds`] 가 `None` 이다.
    exact_lengths: bool,
    /// 검색 전략. 기본은 [`Strategy::Exhaustive`].
    strategy: Strategy,
    /// 마지막 검색의 길·셈([`Searcher::last_stats`])
    stats: SearchStats,
    acc: Vec<f64>,
    touched: Vec<u32>,
    /// 질의 단어(사전에 있는 것, 질의 순서)의 (횟수, 포스팅). 질의 사이에 다시 쓴다.
    lists: Vec<(u32, TermPostings<'i>)>,
    /// 가지치기 순회의 버퍼(커서·칸·힙). 질의 사이에 다시 쓴다.
    scratch: prune::Scratch<'i>,
}

impl<'i> Searcher<'i> {
    /// `scorer` 는 [`Scorer`] 나 [`Bm25`]·[`Bm25Plus`]·[`Bm25F`] 다. BM25F 의 layout 이 색인과 다르면 panic 한다
    /// ([`Searcher::try_new`] 는 오류를 낸다).
    pub fn new(index: &'i Index, scorer: impl Into<Scorer>) -> Self {
        Self::try_new(index, scorer).expect("BM25F 의 layout 이 색인과 다르다")
    }

    /// [`Searcher::new`] 와 같되, BM25F 의 layout 이 색인의 layout 과 다르면 오류다.
    pub fn try_new(index: &'i Index, scorer: impl Into<Scorer>) -> Result<Self> {
        let mut searcher = Self::try_with_lengths(index, scorer, |dl| dl)?;
        searcher.exact_lengths = true;
        Ok(searcher)
    }

    /// 실험용: 채점에 쓰는 문서 길이를 `length(dl)` 로 바꾼다(avgdl 은 그대로 정확한 Σ dl / N). 예를 들어
    /// tantivy 의 1바이트 길이 양자화를 재현해 그 몫만 떼어 잰다. oracle 과 같은 점수는 [`Searcher::new`] 만 낸다.
    /// BM25F 면 필드 길이마다 `length` 를 건다(avglen_f 는 그대로). layout 이 다르면 panic 한다. 가지치기 상한은
    /// 없다([`Searcher::bounds`] 가 `None`).
    pub fn with_lengths(
        index: &'i Index,
        scorer: impl Into<Scorer>,
        length: impl Fn(u32) -> u32,
    ) -> Self {
        Self::try_with_lengths(index, scorer, length).expect("BM25F 의 layout 이 색인과 다르다")
    }

    /// [`Searcher::with_lengths`] 와 같되, BM25F 의 layout 이 색인의 layout 과 다르면 오류다.
    pub fn try_with_lengths(
        index: &'i Index,
        scorer: impl Into<Scorer>,
        length: impl Fn(u32) -> u32,
    ) -> Result<Self> {
        let scorer = scorer.into();
        let n = index.num_docs();
        let (norms, fields) = match scorer.fields() {
            None => {
                let avgdl = index.avgdl();
                let norms = (0..n)
                    .map(|d| scorer.norm(length(index.dl(d)), avgdl))
                    .collect();
                (norms, 0)
            }
            Some(params) => {
                ensure!(
                    params.layout() == index.layout(),
                    "BM25F 의 layout {} 이 색인의 layout {} 와 다르다",
                    params.layout().name(),
                    index.layout().name()
                );
                let fields = params.num_fields();
                debug_assert_eq!(fields, index.num_fields());
                let avglen: Vec<f64> = (0..fields)
                    .map(|f| index.avg_field_len(f))
                    .collect::<Result<_>>()?;
                let mut norms = Vec::with_capacity(n as usize * fields);
                for d in 0..n {
                    for (f, &avg) in avglen.iter().enumerate() {
                        norms.push(params.inv(f, length(index.flen(d, f)), avg));
                    }
                }
                (norms, fields)
            }
        };
        Ok(Self {
            index,
            scorer,
            norms,
            fields,
            exact_lengths: false,
            strategy: Strategy::Exhaustive,
            stats: SearchStats::default(),
            acc: vec![0.0; n as usize],
            touched: Vec::new(),
            lists: Vec::new(),
            scratch: prune::Scratch::default(),
        })
    }

    /// 검색 전략을 바꾼다. 기본은 [`Strategy::Exhaustive`](가지치기 없음)다. 어느 전략이든 결과는 (docid, 순위, 점수
    /// 비트)까지 같다 — 전략은 속도만 바꾼다. 가지칠 수 없는 검색기·색인·질의는 전략과 상관없이 전수로 답한다
    /// ([`Fallback`]).
    pub fn with_strategy(mut self, strategy: Strategy) -> Self {
        self.strategy = strategy;
        self
    }

    /// [`Searcher::with_strategy`] 의 `&mut` 판.
    pub fn set_strategy(&mut self, strategy: Strategy) {
        self.strategy = strategy;
    }

    pub fn strategy(&self) -> Strategy {
        self.strategy
    }

    /// 마지막 [`Searcher::search`] 가 실제로 돈 길([`Route`])과 셈. 셈([`SearchStats::counts`])은 `counters` 기능,
    /// 상한 감시([`SearchStats::audit`])는 `bound-audit` 기능을 켰을 때만 채운다(끄면 0). 검색이 오류로 끝났으면 셈은
    /// 중간값이다.
    pub fn last_stats(&self) -> SearchStats {
        self.stats
    }

    pub fn scorer(&self) -> Scorer {
        self.scorer
    }

    /// 가지치기 상한([`bounds::Bounds`]). 상한을 얻는 길은 이것 하나다. 이 검색기의 채점, 색인의 avgdl(norms 를
    /// 계산한 그 값), 문서마다 미리 계산한 norms 를 그대로 쓴다. 그래서 상한의 재료가 최종 점수의 재료와 어긋날 수
    /// 없다(Lean `flTerm_le_corner` 의 `M ≤ n` 은 두 norm 이 같은 함수·같은 avgdl·같은 길이에서 나와야 선다).
    ///
    /// 다음이면 `None` 이다. 가지치기 없이 전수로 답한다.
    /// - `with_lengths` 로 만들었다: norm 이 바꾼 길이의 것이라 블록의 min dl 로 낸 꼭짓점이 상한이 아니다.
    /// - BM25F·BM25F+: 필드 블록을 찾아가는 상한이 없다.
    /// - 채점 매개변수나 avgdl 이 범위 밖이다(빈 색인·길이 0 문서뿐인 색인의 avgdl 0 등. [`bounds::Bounds`]).
    pub fn bounds(&self) -> Option<bounds::Bounds<'_>> {
        if !self.exact_lengths {
            return None;
        }
        bounds::Bounds::new(self.scorer, self.index.avgdl(), &self.norms)
    }

    /// 분석한 질의 단어 열로 상위 `k` 개를 낸다. 전략([`Searcher::with_strategy`])과 상관없이 결과는 같다.
    pub fn search(&mut self, terms: &[String], k: usize) -> Result<Vec<Hit>> {
        let mut lists = std::mem::take(&mut self.lists);
        let result = self.lookup(terms, &mut lists).and_then(|grouped| {
            let route = self.route(grouped, &lists);
            self.stats = SearchStats::new(route);
            count!(self.stats.counts, terms, lists.len());
            count!(
                self.stats.counts,
                postings,
                lists.iter().map(|(_, p)| u64::from(p.df)).sum::<u64>()
            );
            match route {
                Route::MaxScore => self.maxscore(&lists, k),
                Route::Exhaustive(_) => self.exhaustive(&lists, k),
            }
        });
        lists.clear();
        self.lists = lists;
        result
    }

    /// 질의 단어를 묶어(처음 나온 순서) 사전에 있는 단어의 (횟수, 포스팅)을 `lists` 에 채운다. 묶은 단어 수(사전에
    /// 없는 단어 포함)를 낸다.
    fn lookup(&self, terms: &[String], lists: &mut Vec<(u32, TermPostings<'i>)>) -> Result<usize> {
        let index: &'i Index = self.index;
        let grouped = group_terms(terms);
        for query in &grouped {
            if let Some(postings) = index.term(query.term)? {
                lists.push((query.count, postings));
            }
        }
        Ok(grouped.len())
    }

    /// 이 질의를 어느 길로 답할지 정한다(설계 1.5 의 자동 규칙). 가지칠 수 없으면 전략과 상관없이 전수다.
    fn route(&self, grouped: usize, lists: &[(u32, TermPostings<'_>)]) -> Route {
        let min_postings = match self.strategy {
            Strategy::Exhaustive => return Route::Exhaustive(Fallback::Requested),
            Strategy::MaxScore => None,
            Strategy::Auto { min_postings } => Some(min_postings),
        };
        if self.index.block_size().is_none() {
            return Route::Exhaustive(Fallback::Format);
        }
        if !self.exact_lengths {
            return Route::Exhaustive(Fallback::Lengths);
        }
        if self.bounds().is_none() {
            return Route::Exhaustive(Fallback::Scorer);
        }
        if !bounds::within_margin(grouped) {
            return Route::Exhaustive(Fallback::Terms);
        }
        if let Some(min) = min_postings {
            let postings: u64 = lists.iter().map(|(_, p)| u64::from(p.df)).sum();
            if postings < min {
                return Route::Exhaustive(Fallback::Postings);
            }
        }
        Route::MaxScore
    }

    /// 전수 TAAT 로 상위 `k` 개를 낸다.
    fn exhaustive(&mut self, lists: &[(u32, TermPostings<'i>)], k: usize) -> Result<Vec<Hit>> {
        let result = self.accumulate(lists);
        count!(
            self.stats.counts,
            decoded,
            lists.iter().map(|(_, p)| u64::from(p.df)).sum::<u64>()
        );
        count!(
            self.stats.counts,
            scanned,
            lists.iter().map(|(_, p)| u64::from(p.df)).sum::<u64>()
        );
        count!(
            self.stats.counts,
            scored,
            lists.iter().map(|(_, p)| u64::from(p.df)).sum::<u64>()
        );
        count!(self.stats.counts, candidates, self.touched.len());
        count!(self.stats.counts, evaluated, self.touched.len());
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
    /// `q + δ` > 0 이다. BM25F 는 tf ≥ 1 인 필드가 하나 이상이고 그 필드는 len_f ≥ 1 이라 `inv_f` 가 유한한 양수
    /// (w_f ≥ [`Bm25F::MIN_WEIGHT`])여서 x > 0, q > 0 이다. 그래서 한 번 닿은 문서의 누적값은 0 보다 크고, 0.0 인
    /// 칸은 아직 닿지 않은 문서다. 몫이 0 이나 음수일 수 있는 채점(δ < 0, 필드 가중치 0)을 들이면 이 판정을 바꿔야
    /// 한다.
    fn accumulate(&mut self, lists: &[(u32, TermPostings<'i>)]) -> Result<()> {
        let n = self.index.num_docs();
        for &(count, postings) in lists {
            let weight = Bm25::weight(count, n, postings.df);
            let mut docs = postings.docs();
            match self.scorer {
                Scorer::Bm25F(params) => {
                    // 필드 블록(본문 밖 필드에 단어가 있는 문서만)을 문서 블록과 나란히 읽는다. BM25·BM25+ 는
                    // 필드 블록을 읽지 않는다.
                    let fields = self.fields;
                    let body = fields - 1;
                    let mut reader = postings.fields();
                    let mut pending = reader.next_entry()?;
                    while let Some((doc, tf)) = docs.next_doc()? {
                        let mut tfs = [0u32; MAX_FIELDS];
                        let mut rest = tf;
                        if let Some((field_doc, outside)) = pending {
                            ensure!(
                                field_doc >= doc,
                                "필드 블록의 문서 {field_doc} 가 문서 블록에 없다"
                            );
                            if field_doc == doc {
                                for (slot, &t) in tfs[..body].iter_mut().zip(&outside[..body]) {
                                    *slot = t;
                                    rest = rest.checked_sub(t).with_context(|| {
                                        format!("문서 {doc} 의 본문 밖 tf 합이 tf {tf} 를 넘는다")
                                    })?;
                                }
                                pending = reader.next_entry()?;
                            }
                        }
                        tfs[body] = rest;
                        let at = doc as usize * fields;
                        let inv = self
                            .norms
                            .get(at..at + fields)
                            .context("포스팅의 docid 가 N 을 넘는다")?;
                        let score = params.term_score(weight, &tfs[..fields], inv);
                        // 정상 색인에서는 늘 유한한 양수다. 체크섬을 다시 맞춘 위조 파일(필드 길이 0 인데 그 필드에 tf
                        // ≥ 1, b_f = 1)이면 B_f = 0 → inv = inf → x = inf → q = NaN 이 된다. NaN 은 `total_cmp` 로
                        // 맨 위에 오므로 조용히 1위가 되지 않게 오류로 바꾼다(BM25·BM25+ 경로에는 이 검사가 없다).
                        ensure!(
                            score.is_finite(),
                            "문서 {doc} 의 BM25F 몫이 유한하지 않다({score}) — 색인의 필드 길이가 깨졌다"
                        );
                        let slot = &mut self.acc[doc as usize];
                        if *slot == 0.0 {
                            self.touched.push(doc);
                        }
                        *slot += score;
                    }
                    ensure!(
                        pending.is_none(),
                        "필드 블록의 문서가 문서 블록에 없다(블록 끝 뒤)"
                    );
                }
                _ => {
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
        assert_eq!((a.name(), a.bm25(), a.delta()), ("bm25", Some(bm25), None));
        assert_eq!(
            (b.name(), b.bm25(), b.delta()),
            ("bm25+", Some(bm25), Some(1.0))
        );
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
