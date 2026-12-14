//! oracle: 압축·사전 없이, 분석된 토큰 열에서 바로 세어 모든 문서를 채점하는 느리지만 뻔한 구현.
//!
//! 문서마다 토큰을 세어 (단어 번호, tf) 표를 만들고, df 는 그 표에 단어가 있는 문서 수로, dl 은 토큰 수로 센다.
//! 질의마다 모든 문서를 차례로 돌며 질의 단어(처음 나온 순서)마다 tf 를 찾아 [`Scorer`] 로 더한다. 점수가 0 보다 큰
//! 문서를 순위 순서로 정렬해 앞 k 개를 낸다. 엔진([`crate::search`])과 같은 점수 함수·같은 합산 순서를 쓰므로
//! 둘의 결과는 (docid, 점수 비트)까지 같아야 한다. 엔진이 따로 하는 일 — VByte·간격 부호화, fst 사전, 파일 배치,
//! 문서 길이 표, TAAT 누적, 힙 선택 — 은 여기 하나도 없다.
//!
//! 공유: 분석([`crate::analysis`]), [`Scorer`](그 안의 [`Bm25`]·[`Bm25Plus`](crate::search::Bm25Plus)),
//! [`group_terms`], [`rank_cmp`]. 이것들이 틀리면 대조로는 잡히지 않는다. 그래서 `group_terms`·`rank_cmp` 는
//! 기대값을 박아 둔 단위 시험([`crate::search`])으로 고정했고, 분석은 `hapax-bench` 의 tantivy·베이스라인 토큰 열
//! 대조 시험이, `Bm25` 는 tantivy 길이 실험(MIRACL 네 지표 일치)이, BM25+ 는 손으로 센 고정값 시험
//! (`tests/scorer.rs`)이 따로 확인한다.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Result, bail};

use crate::analysis::Token;
use crate::search::{Bm25, Hit, Scorer, group_terms, rank_cmp};

/// 토큰 열에서 센 말뭉치 통계.
pub struct Oracle {
    /// `Some` 이면 이 단어들의 tf 만 센다(질의 단어만 남겨 메모리를 줄인다)
    keep: Option<HashSet<String>>,
    vocab: HashMap<String, u32>,
    df: Vec<u32>,
    doc_lens: Vec<u32>,
    total_tokens: u64,
    /// 문서 d 의 (단어 번호, tf) 는 `entries[offsets[d]..offsets[d + 1]]`, 단어 번호 순
    offsets: Vec<usize>,
    entries: Vec<(u32, u32)>,
}

impl Oracle {
    /// `keep` 이 있으면 그 단어들의 tf 만 남긴다. dl 은 늘 모든 토큰을 센다.
    pub fn new(keep: Option<HashSet<String>>) -> Self {
        Self {
            keep,
            vocab: HashMap::new(),
            df: Vec::new(),
            doc_lens: Vec::new(),
            total_tokens: 0,
            offsets: vec![0],
            entries: Vec::new(),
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

    /// 다음 문서(docid = 지금까지 더한 문서 수)를 더한다.
    pub fn add_doc(&mut self, tokens: &[Token]) {
        self.doc_lens.push(tokens.len() as u32);
        self.total_tokens += tokens.len() as u64;
        let mut counts: BTreeMap<u32, u32> = BTreeMap::new();
        for token in tokens {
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
            *counts.entry(id).or_insert(0) += 1;
        }
        for (id, tf) in counts {
            self.df[id as usize] += 1;
            self.entries.push((id, tf));
        }
        self.offsets.push(self.entries.len());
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

    /// 단어의 df(센 단어가 아니면 0).
    pub fn df(&self, term: &str) -> u32 {
        self.vocab.get(term).map_or(0, |&id| self.df[id as usize])
    }

    /// 모든 문서를 `scorer`([`Scorer`] 나 [`Bm25`]·`Bm25Plus`)로 채점해 상위 `k` 개를 낸다. `keep` 으로 거른
    /// oracle 에 걸러진 단어를 물으면 오류다.
    pub fn search(
        &self,
        terms: &[String],
        scorer: impl Into<Scorer>,
        k: usize,
    ) -> Result<Vec<Hit>> {
        let scorer = scorer.into();
        let n = self.num_docs();
        let avgdl = if n == 0 {
            0.0
        } else {
            self.total_tokens as f64 / f64::from(n)
        };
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
        for doc in 0..n {
            let entries = &self.entries[self.offsets[doc as usize]..self.offsets[doc as usize + 1]];
            let mut score = 0.0f64;
            let mut matched = false;
            for &(id, count) in &query {
                let Some(id) = id else { continue };
                if let Ok(i) = entries.binary_search_by_key(&id, |e| e.0) {
                    let weight = Bm25::weight(count, n, self.df[id as usize]);
                    let norm = scorer.norm(self.doc_lens[doc as usize], avgdl);
                    score += scorer.term_score(weight, entries[i].1, norm);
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
