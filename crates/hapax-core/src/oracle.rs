//! oracle: 압축·사전 없이, 분석된 토큰 열에서 바로 세어 모든 문서를 채점하는 느리지만 뻔한 구현.
//!
//! 문서마다 토큰을 세어 (단어 번호, tf) 표를 만들고, df 는 그 표에 단어가 있는 문서 수로, dl 은 토큰 수로 센다.
//! 질의마다 모든 문서를 차례로 돌며 질의 단어(처음 나온 순서)마다 tf 를 찾아 [`Scorer`] 로 더한다. 점수가 0 보다 큰
//! 문서를 순위 순서로 정렬해 앞 k 개를 낸다. 엔진([`crate::search`])과 같은 점수 함수·같은 합산 순서를 쓰므로
//! 둘의 결과는 (docid, 점수 비트)까지 같아야 한다. 엔진이 따로 하는 일 — VByte·간격 부호화, fst 사전, 파일 배치,
//! 문서 길이 표, TAAT 누적, 힙 선택 — 은 여기 하나도 없다.
//!
//! 필드 묶음([`OracleDoc::Fields`])을 받으면 필드마다 tf_f·len_f 를 토큰에서 바로 센다(본문 tf 도 빼기가 아니라 직접
//! 센다). BM25F 는 Σ len_f / N 으로 avglen_f 를 낸다.
//!
//! 공유: 분석([`crate::analysis`]), 필드 규칙([`crate::fields::Layout::tokens`]), [`Scorer`](그 안의 [`Bm25`]·
//! [`Bm25Plus`](crate::search::Bm25Plus)·[`Bm25F`](crate::search::Bm25F) — BM25F 는 `inv`·`term_score`),
//! [`group_terms`], [`rank_cmp`]. 이것들이 틀리면 대조로는 잡히지 않는다. 그래서 `group_terms`·`rank_cmp` 는
//! 기대값을 박아 둔 단위 시험([`crate::search`])으로 고정했고, 분석은 `hapax-bench` 의 tantivy·베이스라인 토큰 열
//! 대조 시험이, `Bm25` 는 tantivy 길이 실험(MIRACL 네 지표 일치)이, BM25+ 는 손으로 센 고정값 시험
//! (`tests/scorer.rs`)이 따로 확인한다.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Result, bail};

use crate::analysis::Token;
use crate::fields::{FieldTokens, MAX_FIELDS};
use crate::search::{Bm25, Hit, Scorer, group_terms, rank_cmp};

/// [`Oracle::add_doc`] 이 받는 문서: 토큰 열 하나(필드 하나) 또는 필드별 토큰 열 묶음.
#[derive(Debug, Clone, Copy)]
pub enum OracleDoc<'a> {
    Tokens(&'a [Token]),
    Fields(&'a FieldTokens),
}

impl<'a> From<&'a [Token]> for OracleDoc<'a> {
    fn from(tokens: &'a [Token]) -> Self {
        Self::Tokens(tokens)
    }
}

impl<'a> From<&'a Vec<Token>> for OracleDoc<'a> {
    fn from(tokens: &'a Vec<Token>) -> Self {
        Self::Tokens(tokens)
    }
}

impl<'a> From<&'a FieldTokens> for OracleDoc<'a> {
    fn from(fields: &'a FieldTokens) -> Self {
        Self::Fields(fields)
    }
}

/// 토큰 열에서 센 말뭉치 통계.
pub struct Oracle {
    /// `Some` 이면 이 단어들의 tf 만 센다(질의 단어만 남겨 메모리를 줄인다)
    keep: Option<HashSet<String>>,
    vocab: HashMap<String, u32>,
    df: Vec<u32>,
    /// 필드 수(첫 문서가 정한다. 토큰 열 하나면 1). 0 이면 아직 문서가 없다.
    fields: usize,
    doc_lens: Vec<u32>,
    /// 문서 d 의 필드 f 길이는 `field_lens[d · F + f]`(본문이 마지막)
    field_lens: Vec<u32>,
    /// 필드마다 Σ len_f
    field_totals: Vec<u64>,
    total_tokens: u64,
    /// 문서 d 의 (단어 번호, tf, 본문 tf) 는 `entries[offsets[d]..offsets[d + 1]]`, 단어 번호 순
    offsets: Vec<usize>,
    entries: Vec<(u32, u32, u32)>,
    /// 문서 d 의 본문 밖 (단어 번호, 필드 번호, tf_f ≥ 1) 은 `outside[outside_offsets[d]..outside_offsets[d + 1]]`,
    /// (단어 번호, 필드 번호) 순
    outside_offsets: Vec<usize>,
    outside: Vec<(u32, u8, u32)>,
}

impl Oracle {
    /// `keep` 이 있으면 그 단어들의 tf 만 남긴다. dl·필드 길이는 늘 모든 토큰을 센다.
    pub fn new(keep: Option<HashSet<String>>) -> Self {
        Self {
            keep,
            vocab: HashMap::new(),
            df: Vec::new(),
            fields: 0,
            doc_lens: Vec::new(),
            field_lens: Vec::new(),
            field_totals: Vec::new(),
            total_tokens: 0,
            offsets: vec![0],
            entries: Vec::new(),
            outside_offsets: vec![0],
            outside: Vec::new(),
        }
    }

    /// 토큰 열들로 바로 만든다.
    pub fn from_docs<'a>(docs: impl IntoIterator<Item = &'a [Token]>) -> Self {
        let mut oracle = Self::new(None);
        for tokens in docs {
            oracle.add_doc(tokens);
        }
        oracle
    }

    /// 다음 문서(docid = 지금까지 더한 문서 수)를 더한다. 토큰 열 하나는 필드 하나(본문)인 문서다. 필드 묶음이면
    /// 필드마다 tf_f·len_f 를 토큰에서 바로 센다. 한 oracle 의 문서는 필드 수가 모두 같아야 한다(다르면 panic).
    pub fn add_doc<'a>(&mut self, doc: impl Into<OracleDoc<'a>>) {
        let lists: Vec<&[Token]> = match doc.into() {
            OracleDoc::Tokens(tokens) => vec![tokens],
            OracleDoc::Fields(fields) => fields.fields.iter().map(Vec::as_slice).collect(),
        };
        let count = lists.len();
        assert!(
            (1..=MAX_FIELDS).contains(&count),
            "필드 수 {count} 가 1..={MAX_FIELDS} 밖이다"
        );
        if self.fields == 0 {
            self.fields = count;
            self.field_totals = vec![0; count];
        }
        assert_eq!(
            self.fields, count,
            "oracle 의 문서는 필드 수가 모두 같아야 한다"
        );
        let body = count - 1;
        let mut dl = 0u32;
        // 단어 번호 → 필드별 tf
        let mut counts: BTreeMap<u32, [u32; MAX_FIELDS]> = BTreeMap::new();
        for (f, tokens) in lists.iter().enumerate() {
            let len = tokens.len() as u32;
            dl += len;
            self.field_lens.push(len);
            self.field_totals[f] += u64::from(len);
            for token in tokens.iter() {
                if let Some(keep) = &self.keep
                    && !keep.contains(&token.text)
                {
                    continue;
                }
                let next = self.vocab.len() as u32;
                let id = *self.vocab.entry(token.text.clone()).or_insert(next);
                if id == next {
                    self.df.push(0);
                }
                counts.entry(id).or_insert([0; MAX_FIELDS])[f] += 1;
            }
        }
        self.doc_lens.push(dl);
        self.total_tokens += u64::from(dl);
        for (id, tfs) in counts {
            self.df[id as usize] += 1;
            let tf: u32 = tfs[..count].iter().sum();
            self.entries.push((id, tf, tfs[body]));
            for (f, &tf_f) in tfs[..body].iter().enumerate() {
                if tf_f > 0 {
                    self.outside.push((id, f as u8, tf_f));
                }
            }
        }
        self.offsets.push(self.entries.len());
        self.outside_offsets.push(self.outside.len());
    }

    pub fn num_docs(&self) -> u32 {
        self.doc_lens.len() as u32
    }

    pub fn total_tokens(&self) -> u64 {
        self.total_tokens
    }

    pub fn doc_len(&self, doc: u32) -> u32 {
        self.doc_lens[doc as usize]
    }

    /// 필드 수(문서가 없으면 0).
    pub fn num_fields(&self) -> usize {
        self.fields
    }

    /// 문서 `doc` 의 필드 `field` 길이.
    pub fn field_len(&self, doc: u32, field: usize) -> u32 {
        self.field_lens[doc as usize * self.fields + field]
    }

    /// 필드 `field` 의 Σ len_f.
    pub fn field_total(&self, field: usize) -> u64 {
        self.field_totals[field]
    }

    /// 단어의 df(센 단어가 아니면 0).
    pub fn df(&self, term: &str) -> u32 {
        self.vocab.get(term).map_or(0, |&id| self.df[id as usize])
    }

    /// 모든 문서를 `scorer`([`Scorer`] 나 [`Bm25`]·`Bm25Plus`·`Bm25F`)로 채점해 상위 `k` 개를 낸다. `keep` 으로 거른
    /// oracle 에 걸러진 단어를 물으면 오류다. BM25F 의 필드 수가 oracle 의 필드 수와 다르면 오류다.
    pub fn search(
        &self,
        terms: &[String],
        scorer: impl Into<Scorer>,
        k: usize,
    ) -> Result<Vec<Hit>> {
        let scorer = scorer.into();
        let n = self.num_docs();
        let avg = |total: u64| {
            if n == 0 {
                0.0
            } else {
                total as f64 / f64::from(n)
            }
        };
        let avgdl = avg(self.total_tokens);
        let fields = scorer.fields();
        if let Some(params) = fields
            && n > 0
            && params.num_fields() != self.fields
        {
            bail!(
                "BM25F 의 필드 수 {} 가 oracle 의 필드 수 {} 와 다르다",
                params.num_fields(),
                self.fields
            );
        }
        let avglen: Vec<f64> = self.field_totals.iter().map(|&t| avg(t)).collect();
        let mut query = Vec::new();
        for q in group_terms(terms) {
            if let Some(keep) = &self.keep
                && !keep.contains(q.term)
            {
                bail!("oracle 이 단어 {:?} 를 세지 않았다(keep 밖)", q.term);
            }
            query.push((self.vocab.get(q.term).copied(), q.count));
        }
        let mut hits = Vec::new();
        let mut inv = [0.0f64; MAX_FIELDS];
        for doc in 0..n {
            let d = doc as usize;
            let entries = &self.entries[self.offsets[d]..self.offsets[d + 1]];
            let outside = &self.outside[self.outside_offsets[d]..self.outside_offsets[d + 1]];
            if let Some(params) = fields {
                for (f, slot) in inv.iter_mut().enumerate().take(self.fields) {
                    *slot = params.inv(f, self.field_len(doc, f), avglen[f]);
                }
            }
            let mut score = 0.0f64;
            let mut matched = false;
            for &(id, count) in &query {
                let Some(id) = id else { continue };
                if let Ok(i) = entries.binary_search_by_key(&id, |e| e.0) {
                    let weight = Bm25::weight(count, n, self.df[id as usize]);
                    score += match fields {
                        None => {
                            let norm = scorer.norm(self.doc_lens[d], avgdl);
                            scorer.term_score(weight, entries[i].1, norm)
                        }
                        Some(params) => {
                            let mut tfs = [0u32; MAX_FIELDS];
                            let body = self.fields - 1;
                            tfs[body] = entries[i].2;
                            for (f, tf) in tfs.iter_mut().enumerate().take(body) {
                                if let Ok(j) =
                                    outside.binary_search_by_key(&(id, f as u8), |e| (e.0, e.1))
                                {
                                    *tf = outside[j].2;
                                }
                            }
                            params.term_score(weight, &tfs[..self.fields], &inv[..self.fields])
                        }
                    };
                    matched = true;
                }
            }
            if matched {
                hits.push(Hit { doc, score });
            }
        }
        // docid 가 다 달라 순위 순서는 전순서다(안정 정렬이 아니어도 결과가 같다).
        hits.sort_unstable_by(rank_cmp);
        hits.truncate(k);
        // 맞은 문서가 수십만 개일 수 있다. 여러 질의의 결과를 모아 둘 때 그 용량이 남지 않게 줄인다.
        hits.shrink_to_fit();
        Ok(hits)
    }
}
