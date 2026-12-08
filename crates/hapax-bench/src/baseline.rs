//! tantivy 기준선: 분석기 두 팔(ws·M), 색인, 검색.
//!
//! 두 팔 모두 tantivy 0.27 BM25(k1 1.2, b 0.75 — tantivy 소스 상수), 제목+본문 한 필드, 위치 없음(빈도만)이다.
//! 질의는 같은 분석기로 자른 단어마다 TermQuery 를 SHOULD 로 묶는다(같은 단어가 두 번 나오면 두 번 더한다).

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use clap::ValueEnum;
use lindera::analysis::token_filter::BoxTokenFilter;
use lindera::analysis::token_filter::korean_decompound::{
    KoreanDecompoundMode, KoreanDecompoundTokenFilter,
};
use lindera::analysis::token_filter::korean_stop_tags::KoreanStopTagsTokenFilter;
use lindera::analysis::tokenizer::Tokenizer as LinderaTokenizer;
use lindera::dictionary::load_dictionary;
use lindera::mode::Mode;
use lindera::segmenter::Segmenter;
use rayon::prelude::*;
use serde::Serialize;
use tantivy::collector::TopDocs;
use tantivy::query::{BooleanQuery, Occur, Query, TermQuery};
use tantivy::schema::{FAST, IndexRecordOption, Schema, TextFieldIndexing, TextOptions};
use tantivy::tokenizer::{LowerCaser, TextAnalyzer, WhitespaceTokenizer};
use tantivy::{Index, IndexWriter, Term, doc};

use crate::miracl::Passage;

/// Lucene Nori `KoreanPartOfSpeechStopFilter.DEFAULT_STOP_TAGS`(어미·조사·감탄사·부사·관형사·접사 등).
pub const NORI_STOP_TAGS: [&str; 30] = [
    "EP", "EF", "EC", "ETN", "ETM", "IC", "JKS", "JKC", "JKG", "JKO", "JKB", "JKV", "JKQ", "JX",
    "JC", "MAG", "MAJ", "MM", "SP", "SSC", "SSO", "SC", "SE", "XPN", "XSA", "XSN", "XSV", "UNA",
    "NA", "VSV",
];

/// Nori 토크나이저는 기본으로 구두점 토큰을 버린다(`discardPunctuation`). ko-dic 에서 그 몫의 품사가 SF·SY 다.
pub const PUNCT_TAGS: [&str; 2] = ["SF", "SY"];

/// 분석기 팔.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Arm {
    /// tantivy 기본 토크나이저(영숫자 경계로 자르기 + 40바이트 초과 제거 + 소문자). 한국어는 어절 단위가 된다.
    Ws,
    /// lindera ko-dic 형태소 + 복합어·활용형 분해(Nori `discard`) + Nori 기본 품사 제외 + 소문자.
    M,
}

impl Arm {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ws => "ws",
            Self::M => "m",
        }
    }

    fn tokenizer(self) -> &'static str {
        match self {
            Self::Ws => "default",
            Self::M => "hapax_m",
        }
    }
}

/// 형태소 분석기(M 팔). 표면형을 공백으로 이어 붙여 tantivy 공백 토크나이저에 넘긴다.
pub struct Morph {
    tokenizer: LinderaTokenizer,
}

impl Morph {
    /// `drop_punct` 면 SF·SY(구두점·기호)도 버린다 — Nori 기본 동작과 같다.
    pub fn new(drop_punct: bool) -> Result<Self> {
        let dictionary =
            load_dictionary("embedded://ko-dic").map_err(|e| anyhow!("ko-dic 사전 적재: {e}"))?;
        let segmenter = Segmenter::new(Mode::Normal, dictionary, None);
        let mut tokenizer = LinderaTokenizer::new(segmenter);
        tokenizer.append_token_filter(BoxTokenFilter::from(KoreanDecompoundTokenFilter::new(
            KoreanDecompoundMode::Discard,
            KoreanDecompoundTokenFilter::default_types(),
        )));
        let mut tags: HashSet<String> = NORI_STOP_TAGS.iter().map(|t| t.to_string()).collect();
        if drop_punct {
            tags.extend(PUNCT_TAGS.iter().map(|t| t.to_string()));
        }
        tokenizer.append_token_filter(BoxTokenFilter::from(KoreanStopTagsTokenFilter::new(tags)));
        Ok(Self { tokenizer })
    }

    pub fn analyze(&self, text: &str) -> Result<String> {
        let tokens = self
            .tokenizer
            .tokenize(text)
            .map_err(|e| anyhow!("lindera 분석: {e}"))?;
        let mut out = String::with_capacity(text.len());
        for token in &tokens {
            for piece in token.surface.split_whitespace() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(piece);
            }
        }
        Ok(out)
    }
}

fn register(index: &Index) {
    index.tokenizers().register(
        Arm::M.tokenizer(),
        TextAnalyzer::builder(WhitespaceTokenizer::default())
            .filter(LowerCaser)
            .build(),
    );
}

fn schema(arm: Arm) -> Schema {
    let mut builder = Schema::builder();
    builder.add_u64_field("ord", FAST);
    let indexing = TextFieldIndexing::default()
        .set_tokenizer(arm.tokenizer())
        .set_index_option(IndexRecordOption::WithFreqs);
    builder.add_text_field(
        "body",
        TextOptions::default().set_indexing_options(indexing),
    );
    builder.build()
}

#[derive(Debug, Serialize)]
pub struct BuildStats {
    pub arm: &'static str,
    pub docs: usize,
    pub analyze_secs: f64,
    pub index_secs: f64,
    pub index_bytes: u64,
}

/// `dir` 에 색인을 새로 만든다(있으면 지운다). docid 는 `ids.txt` 에 색인 순서대로 둔다.
pub fn build(
    dir: &Path,
    arm: Arm,
    passages: &[Passage],
    morph: Option<&Morph>,
    threads: usize,
) -> Result<BuildStats> {
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    fs::create_dir_all(dir)?;

    let start = Instant::now();
    let analyzed: Option<Vec<String>> = match arm {
        Arm::Ws => None,
        Arm::M => {
            let morph = morph.context("M 팔에는 형태소 분석기가 필요하다")?;
            Some(
                passages
                    .par_iter()
                    .map(|p| morph.analyze(&p.text))
                    .collect::<Result<_>>()?,
            )
        }
    };
    let analyze_secs = start.elapsed().as_secs_f64();

    let schema = schema(arm);
    let ord = schema.get_field("ord")?;
    let body = schema.get_field("body")?;
    let index = Index::create_in_dir(dir, schema)?;
    register(&index);
    let start = Instant::now();
    let mut writer: IndexWriter = index.writer_with_num_threads(threads, threads * (512 << 20))?;
    for (i, passage) in passages.iter().enumerate() {
        let text = analyzed
            .as_ref()
            .map_or(passage.text.as_str(), |a| a[i].as_str());
        writer.add_document(doc!(ord => i as u64, body => text))?;
    }
    writer.commit()?;
    writer.wait_merging_threads()?;
    let index_secs = start.elapsed().as_secs_f64();
    let index_bytes = dir_bytes(dir)?;

    let mut ids = String::with_capacity(passages.len() * 12);
    for passage in passages {
        ids.push_str(&passage.docid);
        ids.push('\n');
    }
    fs::write(dir.join("ids.txt"), ids)?;
    Ok(BuildStats {
        arm: arm.name(),
        docs: passages.len(),
        analyze_secs,
        index_secs,
        index_bytes,
    })
}

fn dir_bytes(dir: &Path) -> Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(dir)? {
        let meta = entry?.metadata()?;
        if meta.is_file() {
            total += meta.len();
        }
    }
    Ok(total)
}

#[derive(Debug, Serialize)]
pub struct SearchStats {
    pub arm: &'static str,
    pub queries: usize,
    /// 분석 뒤 질의당 평균 단어 수(중복 포함).
    pub mean_terms: f64,
    /// 분석 뒤 단어가 하나도 없는 질의 수.
    pub empty_queries: usize,
    /// 질의 하나의 분석 + 검색 + docid 회수 시간(단일 스레드, 같은 프로세스에서 연속 실행).
    pub p50_ms: f64,
    pub p95_ms: f64,
}

pub type Hits = Vec<(String, f64)>;

/// 질의 분석만 한다(색인 불필요).
pub fn query_terms(arm: Arm, morph: Option<&Morph>, query: &str) -> Result<Vec<String>> {
    let text = match arm {
        Arm::Ws => query.to_owned(),
        Arm::M => morph
            .context("M 팔에는 형태소 분석기가 필요하다")?
            .analyze(query)?,
    };
    let mut analyzer = match arm {
        Arm::Ws => tantivy::tokenizer::TokenizerManager::default()
            .get(arm.tokenizer())
            .context("tantivy 기본 분석기")?,
        Arm::M => TextAnalyzer::builder(WhitespaceTokenizer::default())
            .filter(LowerCaser)
            .build(),
    };
    let mut terms = Vec::new();
    let mut stream = analyzer.token_stream(&text);
    while stream.advance() {
        terms.push(stream.token().text.clone());
    }
    Ok(terms)
}

/// 질의마다 상위 `k` 개를 낸다. 결과 순서는 tantivy 가 돌려준 순서(점수 내림차순)다.
pub fn search(
    dir: &Path,
    arm: Arm,
    morph: Option<&Morph>,
    topics: &[(String, String)],
    k: usize,
) -> Result<(Vec<(String, Hits)>, SearchStats)> {
    let index = Index::open_in_dir(dir).with_context(|| format!("{} 색인", dir.display()))?;
    register(&index);
    let body = index.schema().get_field("body")?;
    let reader = index.reader()?;
    let searcher = reader.searcher();
    let ids: Vec<String> = fs::read_to_string(dir.join("ids.txt"))?
        .lines()
        .map(str::to_owned)
        .collect();
    let ords = searcher
        .segment_readers()
        .iter()
        .map(|segment| segment.fast_fields().u64("ord"))
        .collect::<Result<Vec<_>, _>>()?;

    let mut results = Vec::with_capacity(topics.len());
    let mut latencies = Vec::with_capacity(topics.len());
    let mut total_terms = 0usize;
    let mut empty_queries = 0usize;
    for (qid, query) in topics {
        let start = Instant::now();
        let terms = query_terms(arm, morph, query)?;
        total_terms += terms.len();
        let hits = if terms.is_empty() {
            empty_queries += 1;
            Vec::new()
        } else {
            let clauses: Vec<(Occur, Box<dyn Query>)> = terms
                .iter()
                .map(|term| {
                    let query: Box<dyn Query> = Box::new(TermQuery::new(
                        Term::from_field_text(body, term),
                        IndexRecordOption::WithFreqs,
                    ));
                    (Occur::Should, query)
                })
                .collect();
            let top = searcher.search(
                &BooleanQuery::new(clauses),
                &TopDocs::with_limit(k).order_by_score(),
            )?;
            top.into_iter()
                .map(|(score, address)| {
                    let ord = ords[address.segment_ord as usize]
                        .first(address.doc_id)
                        .context("ord 빠른 필드가 비었다")?;
                    let docid = ids
                        .get(ord as usize)
                        .context("ids.txt 와 색인이 맞지 않는다")?;
                    Ok((docid.clone(), f64::from(score)))
                })
                .collect::<Result<Hits>>()?
        };
        latencies.push(start.elapsed().as_secs_f64() * 1e3);
        results.push((qid.clone(), hits));
    }
    latencies.sort_unstable_by(f64::total_cmp);
    let stats = SearchStats {
        arm: arm.name(),
        queries: topics.len(),
        mean_terms: total_terms as f64 / topics.len().max(1) as f64,
        empty_queries,
        p50_ms: hapax_eval::stats::quantile_sorted(&latencies, 0.50),
        p95_ms: hapax_eval::stats::quantile_sorted(&latencies, 0.95),
    };
    Ok((results, stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// lindera·ko-dic 판이 바뀌어 분석 결과가 달라지면 여기서 먼저 깨진다(기준선 수치가 같이 움직인다).
    #[test]
    fn m_drops_particles_endings_and_punctuation() {
        let morph = Morph::new(true).unwrap();
        let terms = query_terms(
            Arm::M,
            Some(&morph),
            "형태소 분석기는 검색을 어떻게 돕나요?",
        )
        .unwrap();
        assert_eq!(terms, ["형태", "소", "분석", "기", "검색", "돕"]);
        let keep = Morph::new(false).unwrap();
        let kept = query_terms(Arm::M, Some(&keep), "돕나요?").unwrap();
        assert!(kept.iter().any(|t| t == "?"), "{kept:?}");
    }

    #[test]
    fn ws_is_tantivy_default_tokenizer() {
        let terms = query_terms(Arm::Ws, None, "Rust의 BM25, 어떻게?").unwrap();
        assert_eq!(terms, ["rust의", "bm25", "어떻게"]);
    }
}
