//! hapax 검색 엔진 핵심.
//!
//! - [`corpus`]: 마크다운 노트 폴더 → (docid, 글) 열. 설정(제외 규칙)·걷기·비밀 줄 제거·docid.
//! - [`analysis`]: 글 → 토큰 열. ws(tantivy `default` 와 같은 토큰 열), M(lindera ko-dic + Nori 기본값),
//!   G(한글·한자 bigram + 공백 접기), M-mixed(M 에 Nori `mixed` 분해).
//! - [`vbyte`]: u32 VByte 부호화.
//! - [`index`]: 단일 파일 역색인(fst 사전 + VByte 포스팅·위치 + 정확한 문서 길이)의 빌드와 읽기.
//! - [`search`]: TAAT 전수 누적 BM25·BM25+([`search::Scorer`])와 상위 k 선택. 고르면 DAAT MaxScore 로 가지친다
//!   ([`search::Strategy`], [`search::prune`], 결과는 전수와 점수 비트까지 같다). 가지치기 상한·문턱은
//!   [`search::bounds`].
//! - [`oracle`]: 압축·사전 없이 토큰 열에서 바로 채점하는 대조용 구현.
//! - [`fusion`]: 팔별 상위 목록을 질의 때 합치는 RRF(Σ 1/(k + rank)).
//! - [`fields`]: 색인 글을 줄 단위로 필드(title·heading·body)에 나누는 규칙(layout)과 필드별 토큰 열.
//!
//! ```no_run
//! use hapax_core::analysis::{Analyzer, Arm};
//! use hapax_core::index::{self, Index};
//! use hapax_core::search::{Bm25, Searcher};
//!
//! let analyzer = Analyzer::new(Arm::Ws)?;
//! let docs = [("d1", "형태소 분석기"), ("d2", "BM25 검색 엔진")];
//! index::build(&analyzer, &docs, 1, "x.idx".as_ref())?;
//! let index = Index::open("x.idx".as_ref())?;
//! let mut searcher = Searcher::new(&index, Bm25::new(0.9, 0.4)?);
//! for hit in searcher.search(&analyzer.terms("검색")?, 10)? {
//!     println!("{} {}", index.external_id(hit.doc)?, hit.score);
//! }
//! # anyhow::Ok(())
//! ```

pub mod analysis;
pub mod corpus;
pub mod fields;
pub mod fusion;
pub mod index;
pub mod oracle;
pub mod search;
pub mod vbyte;
