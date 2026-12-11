//! 검색 한 번: 질의 분석 → TAAT BM25 → hit 마다 지금 파일로 신선도 확인·제외 규칙 다시 걸기·snippet·헤딩 경로
//! (·explain).

use anyhow::{Context, Result, ensure};
use hapax_core::analysis::{Analyzer, hex};
use hapax_core::corpus::{Filter, docid};
use hapax_core::index::Index;
use hapax_core::search::{Bm25, Searcher, group_terms};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::guard::Root;
use crate::manifest::{Manifest, mtime_ns};
use crate::secret;
use crate::snippet::{self, Terms};
use crate::timing::Timings;

/// `hapax search` 의 hit 수 기본값. MCP 도구의 기본은 min(이것, `--max-k`)이다(`crate::mcp`).
pub const DEFAULT_K: usize = 20;
/// hit 수 상한.
pub const MAX_K: usize = 50;
/// 질의 길이 상한(바이트). 응답 64 KiB 안에 질의가 들어가야 한다.
pub const MAX_QUERY_BYTES: usize = 4096;

/// 질의 단어 하나(중복을 묶었다, 처음 나온 순서).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QueryTerm {
    pub term: String,
    /// 질의에서 나온 횟수(가중치에 곱한다).
    pub count: u32,
    pub df: u32,
    pub idf: f64,
}

/// explain 의 단어 하나. `contribution` 을 질의 단어 순서로 더하면 hit 점수다.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExplainTerm {
    pub term: String,
    pub count: u32,
    pub df: u32,
    pub idf: f64,
    pub tf: u32,
    pub contribution: f64,
}

/// hit 하나(`--json` 계약).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HitOut {
    pub id: String,
    /// 절대 경로.
    pub path: String,
    pub heading_path: Vec<String>,
    /// 원본 파일 바이트 `[s, e)`. snippet 이 비었으면 없다.
    pub byte_range: Option<[usize; 2]>,
    /// 1부터 세는 닫힌 줄 범위. snippet 이 비었으면 없다.
    pub line_range: Option<[usize; 2]>,
    pub score: f64,
    pub snippet: String,
    /// 색인 뒤 파일 내용이 바뀌었거나 파일이 없다.
    pub stale: bool,
    pub explain: Option<Vec<ExplainTerm>>,
}

/// 질의를 검사하고 분석한다. 빈 질의·너무 긴 질의·분석해 단어가 남지 않는 질의는 오류다. 색인이 필요 없으므로
/// 신선도 확인·재색인보다 먼저 부른다(잘못된 질의가 재색인을 일으키지 않게).
pub fn terms(analyzer: &Analyzer, query: &str) -> Result<Vec<String>> {
    ensure!(!query.trim().is_empty(), "빈 질의다");
    ensure!(
        query.len() <= MAX_QUERY_BYTES,
        "질의가 {} 바이트로 너무 길다(상한 {MAX_QUERY_BYTES})",
        query.len()
    );
    let terms = analyzer.terms(query)?;
    ensure!(
        !terms.is_empty(),
        "질의 {query:?} 를 {} 로 분석하니 단어가 남지 않는다",
        analyzer.arm().name()
    );
    Ok(terms)
}

/// 질의를 분석해 묶는다([`terms`] 의 검사를 거친다).
pub fn analyze(
    analyzer: &Analyzer,
    index: &Index,
    query: &str,
) -> Result<(Vec<String>, Vec<QueryTerm>)> {
    let terms = terms(analyzer, query)?;
    let n = index.num_docs();
    let mut grouped = Vec::new();
    for q in group_terms(&terms) {
        let df = index.term(q.term)?.map_or(0, |p| p.df);
        grouped.push(QueryTerm {
            term: q.term.to_owned(),
            count: q.count,
            df,
            idf: Bm25::idf(n, df),
        });
    }
    Ok((terms, grouped))
}

/// 문서 `doc` 의 점수를 질의 단어별로 나눈다. 엔진과 같은 함수·같은 순서로 계산하므로 합이 엔진 점수와 같다.
pub fn explain(
    index: &Index,
    params: Bm25,
    terms: &[QueryTerm],
    doc: u32,
) -> Result<Vec<ExplainTerm>> {
    let n = index.num_docs();
    let norm = params.norm(index.doc_len(doc)?, index.avgdl());
    let mut out = Vec::with_capacity(terms.len());
    for q in terms {
        let mut tf = 0;
        if let Some(postings) = index.term(&q.term)? {
            let mut docs = postings.docs();
            while let Some((d, f)) = docs.next_doc()? {
                if d >= doc {
                    if d == doc {
                        tf = f;
                    }
                    break;
                }
            }
        }
        let contribution = if tf == 0 {
            0.0
        } else {
            params.term_score(Bm25::weight(q.count, n, q.df), tf, norm)
        };
        out.push(ExplainTerm {
            term: q.term.clone(),
            count: q.count,
            df: q.df,
            idf: q.idf,
            tf,
            contribution,
        });
    }
    Ok(out)
}

/// 검색 요청.
#[derive(Debug, Clone, Copy)]
pub struct Request<'q> {
    pub query: &'q str,
    pub k: usize,
    pub params: Bm25,
    pub explain: bool,
}

/// 검색 결과: 낸 hit 와, 지금 제외 규칙에 걸려 내지 않은 hit 수.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub hits: Vec<HitOut>,
    pub filtered: usize,
    /// `stale` 인 hit 가운데 지금 파일의 (크기, mtime)이 manifest 와 같은 것의 수. 말뭉치 수준 확인(stat)으로는 보이지
    /// 않는 변경(크기·mtime 을 보존한 쓰기, 읽기 권한 변경)이라 `auto` 재색인으로는 고쳐지지 않는다. 응답 JSON 에는 싣지
    /// 않고 stderr 안내에만 쓴다.
    pub stale_same_stat: usize,
}

/// 루트 아래 `relative` 가 지금 정규 파일이고 그 (크기, mtime)이 `(size, mtime)` 과 같은가(stat 만 한다).
fn same_stat(root: &std::path::Path, relative: &str, size: u64, mtime: i64) -> bool {
    std::fs::symlink_metadata(root.join(relative))
        .is_ok_and(|m| m.file_type().is_file() && m.len() == size && mtime_ns(&m) == mtime)
}

/// 검색해 hit 를 만든다. `index` 와 `manifest` 는 짝이 맞아야 한다(문서 번호 ↔ 파일).
///
/// `filter` 는 **지금** 설정의 제외 규칙이다. hit 마다 다시 건다: 상대 경로가 제외 폴더 아래이거나, 지금 파일
/// 바이트(또는 파일 이름)에 제외 문자열이 있으면 그 hit 는 내지 않고 [`Found::filtered`] 에 센다. 색인 뒤에 파일에
/// 제외 문자열을 넣은 경우를 막는다. 그래서 hit 가 k 개보다 적을 수 있다.
pub fn search(
    index: &Index,
    manifest: &Manifest,
    filter: &Filter,
    analyzer: &Analyzer,
    request: Request<'_>,
    timings: &mut Timings,
) -> Result<Found> {
    let Request {
        query,
        k,
        params,
        explain: with_explain,
    } = request;
    ensure!(
        (1..=MAX_K).contains(&k),
        "k 는 1 이상 {MAX_K} 이하다(받은 값 {k})"
    );
    let (terms, grouped) = analyze(analyzer, index, query)?;
    let hits = Searcher::new(index, params).search(&terms, k)?;
    timings.mark("search");
    ensure!(
        manifest.docs == index.num_docs(),
        "manifest 의 문서 수 {} 가 색인 {} 와 다르다",
        manifest.docs,
        index.num_docs()
    );
    let doc_files = manifest.doc_files()?;
    let snippet_terms = Terms::new(grouped.iter().map(|q| (q.term.clone(), q.idf)));
    // 루트 안의 정규 파일만 읽는다(링크로 바뀐 파일·폴더는 읽지 않고 stale 로 둔다).
    let mut root = Root::new(&manifest.root).ok();
    let mut out = Vec::with_capacity(hits.len());
    let mut filtered = 0;
    let mut stale_same_stat = 0;
    for hit in hits {
        let entry = &manifest.files[doc_files[hit.doc as usize]];
        let id = index.external_id(hit.doc)?;
        ensure!(
            id == docid(&entry.path),
            "색인의 문서 {} id {id} 가 manifest 의 경로와 맞지 않는다",
            hit.doc
        );
        if filter.excluded_by_dir(&entry.path) {
            filtered += 1;
            continue;
        }
        let path = manifest.root.join(&entry.path);
        let bytes = root.as_mut().and_then(|r| r.read(&entry.path).ok());
        if bytes
            .as_deref()
            .is_some_and(|b| filter.excluded_by_content(std::path::Path::new(&entry.path), b))
        {
            filtered += 1;
            continue;
        }
        let stale = match (&bytes, &entry.sha256) {
            (Some(bytes), Some(expected)) => hex(&Sha256::digest(bytes)) != *expected,
            _ => true,
        };
        if stale && same_stat(&manifest.root, &entry.path, entry.size, entry.mtime_ns) {
            stale_same_stat += 1;
        }
        let title = secret::title(std::path::Path::new(&entry.path));
        let snippet = match bytes.as_deref().map(std::str::from_utf8) {
            Some(Ok(text)) => snippet::make(text, &title, analyzer, &snippet_terms)
                .with_context(|| format!("{} 의 snippet", path.display()))?,
            _ => snippet::Snippet::empty(),
        };
        let explain = if with_explain {
            Some(explain(index, params, &grouped, hit.doc)?)
        } else {
            None
        };
        out.push(HitOut {
            id: id.to_owned(),
            path: path.to_string_lossy().into_owned(),
            heading_path: snippet.heading_path,
            byte_range: snippet.byte_range.map(|(s, e)| [s, e]),
            line_range: snippet.line_range.map(|(s, e)| [s, e]),
            score: hit.score,
            snippet: snippet.text,
            stale,
            explain,
        });
    }
    timings.mark("snippet");
    Ok(Found {
        hits: out,
        filtered,
        stale_same_stat,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hapax_core::analysis::Arm;
    use hapax_core::index;

    /// explain 의 몫을 질의 단어 순서로 더하면 엔진 점수와 비트까지 같다(두 arm, 매개변수 두 벌).
    #[test]
    fn explain_sums_to_the_engine_score_bit_for_bit() {
        let docs = [
            ("d0", "Rust rust 검색 검색 검색 엔진 BM25"),
            ("d1", "형태소 분석기는 검색을 돕는다"),
            ("d2", "BM25 는 단어 빈도와 문서 길이로 점수를 낸다 rust"),
            ("d3", "아무 관계 없는 글"),
            (
                "d4",
                "검색 엔진 색인 사전 포스팅 위치 간격 VByte 체크섬 검색",
            ),
        ];
        for arm in [Arm::Ws, Arm::M] {
            let analyzer = Analyzer::new(arm).unwrap();
            let index =
                Index::from_bytes(index::build_bytes(&analyzer, &docs, 1).unwrap()).unwrap();
            for (k1, b) in [(0.9, 0.4), (1.2, 0.75)] {
                let params = Bm25::new(k1, b).unwrap();
                let query = "검색 rust 엔진 검색 없는낱말 bm25";
                let (terms, grouped) = analyze(&analyzer, &index, query).unwrap();
                let hits = Searcher::new(&index, params).search(&terms, 10).unwrap();
                assert!(hits.len() >= 3);
                for hit in hits {
                    let parts = explain(&index, params, &grouped, hit.doc).unwrap();
                    let sum = parts.iter().fold(0.0, |acc, t| acc + t.contribution);
                    assert_eq!(sum.to_bits(), hit.score.to_bits(), "{arm:?} {k1} {b}");
                    assert!(parts.iter().any(|t| t.tf > 0));
                }
            }
        }
        let analyzer = Analyzer::new(Arm::Ws).unwrap();
        let index = Index::from_bytes(index::build_bytes(&analyzer, &docs, 1).unwrap()).unwrap();
        for bad in ["", "  ", "!!!"] {
            assert!(analyze(&analyzer, &index, bad).is_err(), "{bad:?}");
        }
        assert!(analyze(&analyzer, &index, &"a ".repeat(MAX_QUERY_BYTES)).is_err());
    }
}
