//! tantivy 기준선: 분석기 두 팔(ws·M), 색인, 검색.
//!
//! 두 팔 모두 tantivy 0.27 BM25(k1 1.2, b 0.75 — tantivy 소스 상수), 제목+본문 한 필드, 위치 없음(빈도만)이다.
//! 질의는 같은 분석기로 자른 단어마다 TermQuery 를 SHOULD 로 묶는다(같은 단어가 두 번 나오면 두 번 더한다).
//!
//! 재현성: 색인은 쓰기 스레드 하나·병합 없이 세그먼트 하나로 만든다. 세그먼트 안 문서 번호가 말뭉치 순서(`ord`)와
//! 같아서 점수(f32)와 동점 순서(문서 번호가 작은 쪽이 먼저, 상위 k 경계 포함)가 (코드, 데이터)만으로 정해진다.
//! 쓰기 스레드가 여럿이면 문서가 세그먼트에 비결정적으로 나뉘어, 빌드마다 동점 순서와 점수의 마지막 비트가 달라졌다.
//! 점수의 마지막 비트와 근접 동점 순서는 질의당 결과 수 k 에도 달려 있다(Block-WAND 가 문턱에 따라 절 점수를
//! 다른 순서로 더하는 탓으로 본다). 그래서 run 은 (코드, 데이터, k)가 같을 때 바이트 단위로 같다.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail, ensure};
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
use serde::{Deserialize, Serialize};
use tantivy::collector::TopDocs;
use tantivy::indexer::NoMergePolicy;
use tantivy::query::{BooleanQuery, Occur, Query, TermQuery};
use tantivy::schema::{FAST, IndexRecordOption, Schema, TextFieldIndexing, TextOptions};
use tantivy::tokenizer::{LowerCaser, TextAnalyzer, WhitespaceTokenizer};
use tantivy::{Index, IndexWriter, Term, doc};
use unicode_general_category::{GeneralCategory as Gc, get_general_category};

use crate::miracl::Passage;

/// Lucene Nori `KoreanPartOfSpeechStopFilter.DEFAULT_STOP_TAGS`(어미·조사·감탄사·부사·관형사·접사 등).
pub const NORI_STOP_TAGS: [&str; 30] = [
    "EP", "EF", "EC", "ETN", "ETM", "IC", "JKS", "JKC", "JKG", "JKO", "JKB", "JKV", "JKQ", "JX",
    "JC", "MAG", "MAJ", "MM", "SP", "SSC", "SSO", "SC", "SE", "XPN", "XSA", "XSN", "XSV", "UNA",
    "NA", "VSV",
];

/// Lucene Nori `KoreanTokenizer.isPunctuation`. Nori 는 기본으로(`discardPunctuation`) 토큰의 **첫 UTF-16 단위**가
/// 이 판정에 걸리면 토큰을 버린다. 기본 다국어 평면 밖 글자(이모지 등)는 첫 단위가 서로게이트라 Java 의
/// `Character.getType` 이 SURROGATE 를 내므로 구두점이 아니다. ㆍ(U+318D, 아래아)는 Nori 의 특례다.
/// 범주표는 유니코드 16.0 이다(Lucene 9 를 도는 JDK 21 은 15.0 — 그 사이 새로 정해진 글자만 다를 수 있다).
pub fn is_punctuation(c: char) -> bool {
    if c == '\u{318D}' {
        return true;
    }
    if u32::from(c) > 0xFFFF {
        return false;
    }
    NORI_PUNCT_CATEGORIES.contains(&get_general_category(c))
}

/// [`is_punctuation`] 이 구두점으로 보는 유니코드 일반 범주 16개(Nori 와 같은 목록).
pub const NORI_PUNCT_CATEGORIES: [Gc; 16] = [
    Gc::SpaceSeparator,
    Gc::LineSeparator,
    Gc::ParagraphSeparator,
    Gc::Control,
    Gc::Format,
    Gc::DashPunctuation,
    Gc::OpenPunctuation,
    Gc::ClosePunctuation,
    Gc::ConnectorPunctuation,
    Gc::OtherPunctuation,
    Gc::MathSymbol,
    Gc::CurrencySymbol,
    Gc::ModifierSymbol,
    Gc::OtherSymbol,
    Gc::InitialPunctuation,
    Gc::FinalPunctuation,
];

/// 분석기 팔.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Arm {
    /// tantivy 기본 토크나이저(영숫자 경계로 자르기 + 40바이트 이상 제거 + 소문자). 한국어는 어절 단위가 된다.
    Ws,
    /// lindera ko-dic 형태소 + 복합어·활용형 분해(Nori `discard`) + Nori 기본 품사 제외 + Nori 구두점 제외 + 소문자.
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
    discard_punct: bool,
}

impl Morph {
    /// `discard_punct` 면 첫 글자가 [`is_punctuation`] 인 토큰을 버린다 — Nori 기본 동작이다.
    pub fn new(discard_punct: bool) -> Result<Self> {
        let dictionary =
            load_dictionary("embedded://ko-dic").map_err(|e| anyhow!("ko-dic 사전 적재: {e}"))?;
        let segmenter = Segmenter::new(Mode::Normal, dictionary, None);
        let mut tokenizer = LinderaTokenizer::new(segmenter);
        tokenizer.append_token_filter(BoxTokenFilter::from(KoreanDecompoundTokenFilter::new(
            KoreanDecompoundMode::Discard,
            KoreanDecompoundTokenFilter::default_types(),
        )));
        let tags: HashSet<String> = NORI_STOP_TAGS.iter().map(|t| t.to_string()).collect();
        tokenizer.append_token_filter(BoxTokenFilter::from(KoreanStopTagsTokenFilter::new(tags)));
        Ok(Self {
            tokenizer,
            discard_punct,
        })
    }

    pub fn analyze(&self, text: &str) -> Result<String> {
        let mut out = String::with_capacity(text.len());
        self.push_terms(text, &mut out)?;
        Ok(out)
    }

    /// Nori 를 따라 토큰을 거른다.
    /// - 미등록어는 구두점 경계에서 끊는다. Nori 는 미등록어를 구두점 여부가 바뀌는 곳에서 끊는데, lindera(mecab 방식)는
    ///   문자 부류만 보고 묶어서 `ㆍ교량` 같은 토큰을 낸다. 구두점 아닌 조각은 다시 분석하고(그 조각엔 구두점이 없으니
    ///   한 번만 되돌아온다), 구두점 조각은 버린다(`discard_punct` 가 꺼져 있으면 단어로 남긴다).
    /// - 그 밖의 토큰은 첫 글자가 구두점이면 버린다.
    fn push_terms(&self, text: &str, out: &mut String) -> Result<()> {
        let tokens = self
            .tokenizer
            .tokenize(text)
            .map_err(|e| anyhow!("lindera 분석: {e}"))?;
        for token in &tokens {
            let surface: &str = &token.surface;
            let mixed = surface.chars().any(is_punctuation) && !surface.chars().all(is_punctuation);
            if token.word_id.is_unknown() && mixed {
                for (punct, run) in punctuation_runs(surface) {
                    if !punct {
                        self.push_terms(run, out)?;
                    } else if !self.discard_punct {
                        push_term(out, run);
                    }
                }
                continue;
            }
            if self.discard_punct && surface.chars().next().is_some_and(is_punctuation) {
                continue;
            }
            for piece in surface.split_whitespace() {
                push_term(out, piece);
            }
        }
        Ok(())
    }
}

fn push_term(out: &mut String, term: &str) {
    if !out.is_empty() {
        out.push(' ');
    }
    out.push_str(term);
}

/// 글자열을 구두점 여부가 같은 가장 긴 조각들로 나눈다: (구두점인가, 조각).
fn punctuation_runs(text: &str) -> Vec<(bool, &str)> {
    let mut runs = Vec::new();
    let mut start = 0;
    let mut current = None;
    for (i, c) in text.char_indices() {
        let punct = is_punctuation(c);
        match current {
            Some(previous) if previous != punct => {
                runs.push((previous, &text[start..i]));
                start = i;
                current = Some(punct);
            }
            None => current = Some(punct),
            _ => {}
        }
    }
    if let Some(punct) = current {
        runs.push((punct, &text[start..]));
    }
    runs
}

/// M 팔의 tantivy 분석기: 형태소 분석기가 공백으로 이어 낸 단어를 자르고 소문자로 바꾼다.
/// 색인([`register`])과 질의·탐침([`query_terms`])이 이 함수 하나를 같이 써서, 한쪽만 바뀌는 일이 없게 한다.
fn m_text_analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(WhitespaceTokenizer::default())
        .filter(LowerCaser)
        .build()
}

fn register(index: &Index) {
    index
        .tokenizers()
        .register(Arm::M.tokenizer(), m_text_analyzer());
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

/// 색인을 만든 조건. `search` 가 지금 조건과 대조해, 분석기나 말뭉치가 바뀐 뒤 낡은 색인으로 run 을 내지 않게 한다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Condition {
    /// 팔 이름(ws · m · m-keep-punct)
    pub variant: String,
    /// 분석 지문([`analyzer_fingerprint`])
    pub analyzer: String,
    /// 말뭉치 지문. MIRACL 은 매니페스트의 sha256 들과 문서 구성 규칙([`crate::miracl::corpus_fingerprint`]),
    /// 노트는 `notes:` 뒤에 얼린 사본의 sha256 이다
    pub corpus: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct IndexMeta {
    #[serde(flatten)]
    condition: Condition,
    docs: usize,
}

const META_FILE: &str = "hapax-index.json";

/// 색인 내용을 정하는 코드(분석 논리, 말뭉치 읽기·문서 구성)의 논리를 바꾸면 올린다. 설정 상수·스키마·
/// 의존성 판·탐침 출력은 지문에 따로 들어가므로 그것들만 바뀐 경우에는 올리지 않아도 된다. 논리만 바뀌고
/// 탐침 출력이 그대로인 변화는 이 번호로만 잡힌다. 분석 지문에 들어가므로 올리면 모든 색인이 낡은 것이 된다.
pub const ANALYSIS_REVISION: u32 = 1;

/// 분석기 탐침: 조사·어미·복합어·한자·영숫자·구두점·기호·이모지와, 정지 품사(관형사·접사·조사·어미)를 섞었다.
const PROBE: [&str; 5] = [
    "형태소 분석기는 검색을 어떻게 돕나요?",
    "도로ㆍ교량 공사와 3×4÷2=6 계산・검증",
    "大韓民國 憲法 제1조 — Rust의 BM25, 'tantivy' 0.27!",
    "기쁨😀 ★별★ (주)회사… ㈜ ①②",
    "그 학생들이 학교에서 공부했던 책을 다 읽었고, 아이고 참 빨리도 읽었네요.",
];

/// 색인 내용을 정하는 분석 규칙의 서술. 설정 상수를 그대로 적어서, 상수가 바뀌면 지문도 바뀐다.
fn recipe(arm: Arm, morph: Option<&Morph>) -> Result<String> {
    Ok(match arm {
        // ws 의 규칙(자르기·40바이트·소문자)은 tantivy 소스에 있으므로 tantivy 판이 대신한다.
        Arm::Ws => "ws;tokenizer=tantivy:default".to_owned(),
        Arm::M => {
            let morph = morph.context("M 팔에는 형태소 분석기가 필요하다")?;
            let mut types: Vec<String> = KoreanDecompoundTokenFilter::default_types()
                .into_iter()
                .collect();
            types.sort();
            format!(
                "m;dict=embedded:ko-dic;segmenter=normal;decompound=discard{types:?};\
                 stop_tags={NORI_STOP_TAGS:?};discard_punct={};punct=U+318D+bmp+{NORI_PUNCT_CATEGORIES:?};\
                 unknown_split=punct;join=whitespace;lowercase",
                morph.discard_punct
            )
        }
    })
}

/// 분석 지문: 개정 번호([`ANALYSIS_REVISION`]), 규칙 서술, 스키마, 분석 관련 의존성 판(Cargo.lock 의
/// tantivy·lindera·유니코드 범주표), 탐침 문장의 분석 결과를 FNV-1a 64 로 해시한다. 각 부분 뒤에 UTF-8 에
/// 나오지 않는 바이트(0xFE)를, 탐침 단어 뒤에 0xFF 를 넣어 이어 붙이기가 단사가 되게 한다.
pub fn analyzer_fingerprint(arm: Arm, morph: Option<&Morph>) -> Result<String> {
    use hapax_eval::stats::{FNV_OFFSET, fnv1a64};
    let parts = [
        format!("revision={ANALYSIS_REVISION}"),
        recipe(arm, morph)?,
        serde_json::to_string(&schema(arm))?,
        env!("HAPAX_ANALYSIS_DEPS").to_owned(),
    ];
    let mut hash = FNV_OFFSET;
    for part in &parts {
        hash = fnv1a64(hash, part.as_bytes());
        hash = fnv1a64(hash, &[0xFE]);
    }
    for text in PROBE {
        for term in query_terms(arm, morph, text)? {
            hash = fnv1a64(hash, term.as_bytes());
            hash = fnv1a64(hash, &[0xFF]);
        }
        hash = fnv1a64(hash, &[0xFE]);
    }
    Ok(format!("{hash:016x}"))
}

#[derive(Debug, Serialize)]
pub struct BuildStats {
    pub variant: String,
    pub docs: usize,
    /// 형태소 분석 스레드 수(분석만 병렬이고 색인 쓰기는 한 스레드다)
    pub threads: usize,
    pub analyze_secs: f64,
    pub index_secs: f64,
    /// 검색에 필요한 파일 전체(tantivy 파일 + docid 표 + 지문 파일)
    pub index_bytes: u64,
    /// 그중 docid 표(`ids.txt`)
    pub ids_bytes: u64,
}

/// 색인 쓰기 메모리. 말뭉치 전체가 세그먼트 하나에 들어가야 한다(넘치면 오류).
const WRITER_BUDGET: usize = 3 << 30;

/// `dir` 에 색인을 새로 만든다(있으면 지운다). docid 는 `ids.txt` 에 색인 순서대로 둔다.
pub fn build(
    dir: &Path,
    arm: Arm,
    passages: &[Passage],
    morph: Option<&Morph>,
    threads: usize,
    condition: &Condition,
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
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()?;
            Some(pool.install(|| {
                passages
                    .par_iter()
                    .map(|p| morph.analyze(&p.text))
                    .collect::<Result<_>>()
            })?)
        }
    };
    let analyze_secs = start.elapsed().as_secs_f64();

    let schema = schema(arm);
    let ord = schema.get_field("ord")?;
    let body = schema.get_field("body")?;
    let index = Index::create_in_dir(dir, schema)?;
    register(&index);
    let start = Instant::now();
    let mut writer: IndexWriter = index.writer_with_num_threads(1, WRITER_BUDGET)?;
    writer.set_merge_policy(Box::new(NoMergePolicy));
    for (i, passage) in passages.iter().enumerate() {
        let text = analyzed
            .as_ref()
            .map_or(passage.text.as_str(), |a| a[i].as_str());
        writer.add_document(doc!(ord => i as u64, body => text))?;
    }
    writer.commit()?;
    writer.wait_merging_threads()?;
    let index_secs = start.elapsed().as_secs_f64();
    let segments = index.searchable_segment_ids()?.len();
    ensure!(
        segments == 1,
        "세그먼트가 {segments}개다 — 쓰기 메모리({WRITER_BUDGET} B)가 모자라 동점 순서가 말뭉치 순서와 어긋날 수 있다"
    );

    let mut ids = String::with_capacity(passages.len() * 12);
    for passage in passages {
        ids.push_str(&passage.docid);
        ids.push('\n');
    }
    fs::write(dir.join("ids.txt"), &ids)?;
    let meta = IndexMeta {
        condition: condition.clone(),
        docs: passages.len(),
    };
    fs::write(dir.join(META_FILE), serde_json::to_string_pretty(&meta)?)?;
    Ok(BuildStats {
        variant: condition.variant.clone(),
        docs: passages.len(),
        threads,
        analyze_secs,
        index_secs,
        index_bytes: dir_bytes(dir)?,
        ids_bytes: ids.len() as u64,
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
    /// 같은 질의 묶음을 한 번 돌려 페이지 캐시·분석기를 데운 뒤 두 번째 바퀴를 잰다(따뜻한 캐시 한정).
    pub p50_ms: f64,
    pub p95_ms: f64,
}

pub type Hits = Vec<(String, f64)>;

/// 글을 줄마다 되풀이해 분석할 때 쓰는 분석기. 질의·색인과 같은 분석이다.
pub struct LineAnalyzer<'a> {
    arm: Arm,
    morph: Option<&'a Morph>,
    analyzer: TextAnalyzer,
}

impl<'a> LineAnalyzer<'a> {
    pub fn new(arm: Arm, morph: Option<&'a Morph>) -> Result<Self> {
        let analyzer = match arm {
            Arm::Ws => tantivy::tokenizer::TokenizerManager::default()
                .get(arm.tokenizer())
                .context("tantivy 기본 분석기")?,
            Arm::M => {
                ensure!(morph.is_some(), "M 팔에는 형태소 분석기가 필요하다");
                m_text_analyzer()
            }
        };
        Ok(Self {
            arm,
            morph,
            analyzer,
        })
    }

    /// (단어, 글 안 바이트 위치). M 은 분석이 글을 바꿔서 위치를 0 으로 둔다.
    pub fn tokens(&mut self, text: &str) -> Result<Vec<(String, usize)>> {
        let analyzed;
        let (input, keep_offsets) = match self.arm {
            Arm::Ws => (text, true),
            Arm::M => {
                analyzed = self
                    .morph
                    .context("M 팔에는 형태소 분석기가 필요하다")?
                    .analyze(text)?;
                (analyzed.as_str(), false)
            }
        };
        let mut stream = self.analyzer.token_stream(input);
        let mut out = Vec::new();
        while stream.advance() {
            let token = stream.token();
            out.push((
                token.text.clone(),
                if keep_offsets { token.offset_from } else { 0 },
            ));
        }
        Ok(out)
    }
}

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
        Arm::M => m_text_analyzer(),
    };
    let mut terms = Vec::new();
    let mut stream = analyzer.token_stream(&text);
    while stream.advance() {
        terms.push(stream.token().text.clone());
    }
    Ok(terms)
}

/// 질의마다 상위 `k` 개를 낸다. 순서는 점수 내림차순, 동점은 말뭉치 순서(`ord`)가 앞선 문서가 먼저다.
/// 색인의 지문이 `condition` 과 다르면 오류다.
pub fn search(
    dir: &Path,
    arm: Arm,
    morph: Option<&Morph>,
    topics: &[(String, String)],
    k: usize,
    condition: &Condition,
) -> Result<(Vec<(String, Hits)>, SearchStats)> {
    ensure!(k >= 1, "k 는 1 이상이어야 한다");
    let meta_path = dir.join(META_FILE);
    let Ok(meta) = fs::read_to_string(&meta_path) else {
        bail!(
            "{} 가 없다 — 지문이 없는 옛 색인이다. index 를 다시 돌려라",
            meta_path.display()
        );
    };
    let meta: IndexMeta = serde_json::from_str(&meta)?;
    ensure!(
        meta.condition == *condition,
        "색인을 만든 조건 {:?} 이 지금 조건 {:?} 과 다르다 — index 를 다시 돌려라",
        meta.condition,
        condition
    );
    let index = Index::open_in_dir(dir).with_context(|| format!("{} 색인", dir.display()))?;
    register(&index);
    let body = index.schema().get_field("body")?;
    let reader = index.reader()?;
    let searcher = reader.searcher();
    let ids: Vec<String> = fs::read_to_string(dir.join("ids.txt"))?
        .lines()
        .map(str::to_owned)
        .collect();
    ensure!(
        ids.len() == meta.docs && searcher.num_docs() as usize == meta.docs,
        "ids.txt {}줄·색인 {}문서가 지문의 {}문서와 다르다",
        ids.len(),
        searcher.num_docs(),
        meta.docs
    );
    ensure!(
        searcher.segment_readers().len() == 1,
        "세그먼트가 하나가 아니다 — index 를 다시 돌려라"
    );
    let ords = searcher
        .segment_readers()
        .iter()
        .map(|segment| segment.fast_fields().u64("ord"))
        .collect::<Result<Vec<_>, _>>()?;

    let mut results = Vec::with_capacity(topics.len());
    let mut latencies = Vec::with_capacity(topics.len());
    let mut total_terms = 0usize;
    let mut empty_queries = 0usize;
    // 0바퀴는 데우기다. 결과·시간은 1바퀴 것만 남긴다(두 바퀴의 결과는 같다).
    for (round, (qid, query)) in (0..2).flat_map(|round| topics.iter().map(move |t| (round, t))) {
        let start = Instant::now();
        let terms = query_terms(arm, morph, query)?;
        let hits = if terms.is_empty() {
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
        let elapsed = start.elapsed().as_secs_f64() * 1e3;
        if round == 1 {
            latencies.push(elapsed);
            total_terms += terms.len();
            empty_queries += usize::from(terms.is_empty());
            results.push((qid.clone(), hits));
        }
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

    /// Nori `isPunctuation` 과 같은 판정: 유니코드 구두점·기호·공백·제어 범주와 ㆍ, 기본 평면 밖은 아님.
    #[test]
    fn punctuation_follows_nori() {
        for c in [
            '?', '.', '·', 'ㆍ', '・', '×', '÷', '★', '—', '…', '\u{200B}', '$', '^',
        ] {
            assert!(is_punctuation(c), "{c:?} 는 구두점");
        }
        for c in ['가', 'ㄱ', 'a', '1', '①', '大', '😀', '\u{1F4A9}'] {
            assert!(!is_punctuation(c), "{c:?} 는 구두점 아님");
        }
    }

    /// 탐침 문장의 분석 결과. Nori 가 버리는 ㆍ·・·×·÷·★·… 가 남지 않고, lindera 가 `ㆍ교량` 으로 묶은 미등록어도
    /// 구두점 경계에서 끊겨 `교량` 이 산다. 이모지는 Nori 처럼 남는다(기본 평면 밖).
    /// 한자는 남는다 — Nori 의 한자 독음 변환(`KoreanReadingFormFilter`)은 옮기지 않았다.
    #[test]
    fn m_discards_punctuation_like_nori() {
        let discard = Morph::new(true).unwrap();
        let keep = Morph::new(false).unwrap();
        let terms = |morph: &Morph, i: usize| query_terms(Arm::M, Some(morph), PROBE[i]).unwrap();
        assert_eq!(
            terms(&discard, 1),
            ["도로", "교량", "공사", "3", "4", "2", "6", "계산", "검증"]
        );
        assert_eq!(
            terms(&keep, 1),
            [
                "도로", "ㆍ", "교량", "공사", "3", "×", "4", "÷", "2", "=", "6", "계산", "・",
                "검증"
            ]
        );
        assert_eq!(
            terms(&discard, 2),
            [
                "大韓", "民國", "憲法", "1", "조", "rust", "bm", "25", "tantivy", "0", "27"
            ]
        );
        assert_eq!(terms(&discard, 3), ["기쁨", "😀", "별", "주", "회사", "①②"]);
    }

    /// 분석 지문이 바뀌면(규칙 상수·스키마·의존성 판·탐침 출력·개정 번호) 이 테스트가 깨진다 — 색인을 다시
    /// 만들어야 한다는 신호다. 분석을 일부러 바꿨으면 값을 갱신한다. 분석 코드의 논리를 바꿨는데 이 값이
    /// 그대로면 [`ANALYSIS_REVISION`] 을 올린다.
    #[test]
    fn analyzer_fingerprint_is_pinned() {
        let discard = Morph::new(true).unwrap();
        let keep = Morph::new(false).unwrap();
        let ws = analyzer_fingerprint(Arm::Ws, None).unwrap();
        let m = analyzer_fingerprint(Arm::M, Some(&discard)).unwrap();
        let m_keep = analyzer_fingerprint(Arm::M, Some(&keep)).unwrap();
        assert_eq!(
            (ws.as_str(), m.as_str(), m_keep.as_str()),
            ("8bc698e162115bf2", "a09d71f63df7b916", "a79433a5b49d763a")
        );
    }

    #[test]
    fn analysis_deps_are_read_from_the_lockfile() {
        let deps = env!("HAPAX_ANALYSIS_DEPS");
        let lock = include_str!("../../../Cargo.lock");
        for dep in deps.split(';') {
            let (name, version) = dep.split_once(' ').unwrap();
            let entry = format!("name = \"{name}\"\nversion = \"{version}\"");
            assert!(lock.contains(&entry), "{dep}");
        }
        assert!(deps.contains("tantivy 0.27.") && deps.contains("lindera 7.3."));
        assert!(deps.contains("unicode-general-category 1."));
    }

    #[test]
    fn punctuation_runs_split_at_every_change() {
        assert_eq!(punctuation_runs("ㆍ교량"), [(true, "ㆍ"), (false, "교량")]);
        assert_eq!(
            punctuation_runs("a…b"),
            [(false, "a"), (true, "…"), (false, "b")]
        );
        assert!(punctuation_runs("").is_empty());
    }

    #[test]
    fn ws_is_tantivy_default_tokenizer() {
        let terms = query_terms(Arm::Ws, None, "Rust의 BM25, 어떻게?").unwrap();
        assert_eq!(terms, ["rust의", "bm25", "어떻게"]);
    }
}
