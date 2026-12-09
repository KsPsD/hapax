//! 분석: 글 → 토큰 열(단어, 위치). 색인과 질의가 같은 분석기를 쓴다.
//!
//! - [`Arm::Ws`] 는 tantivy 0.27 `default` 토크나이저(`SimpleTokenizer` → `RemoveLongFilter::limit(40)` →
//!   `LowerCaser`)와 토큰 열이 단어·위치까지 같다. 규칙은 tantivy 소스를 옮긴 것이다.
//!   - 자르기: `char::is_alphanumeric` 이 아닌 글자에서 자른다. 영숫자 글자가 이어진 가장 긴 조각이 토큰이다.
//!   - 긴 토큰: 소문자로 바꾸기 **전** UTF-8 바이트 길이가 [`WS_TOKEN_BYTES_LIMIT`] **미만**인 것만 남긴다
//!     (40바이트 이상은 버린다). 버린 토큰도 위치 번호는 하나 차지한다(tantivy 처럼 위치에 빈칸이 생긴다).
//!   - 소문자: ASCII 만으로 된 토큰은 ASCII 소문자, 아니면 글자마다 `char::to_lowercase` 를 이어 붙인다
//!     (그리스어 끝 시그마 특례가 없다 — `Σ` 는 늘 `σ`).
//!   - 위치: 자른 조각의 순번(0부터).
//! - [`Arm::M`] 은 [`Morph`](lindera ko-dic + Nori 기본값)가 공백으로 이어 낸 단어를 ASCII 공백에서 자르고
//!   위와 같은 규칙으로 소문자로 바꾼다. tantivy 베이스라인이 이 글을 `WhitespaceTokenizer` + `LowerCaser` 로
//!   색인하는 것과 같은 열이다. 위치는 단어 순번이다.
//!
//! 유니코드 판정(`is_alphanumeric`·`to_lowercase`)은 rustc 판에 딸린 유니코드 표를 쓴다. 그래서 그 판
//! ([`char::UNICODE_VERSION`])을 분석 fingerprint 에 넣는다.

use std::collections::HashSet;
use std::thread;

use anyhow::{Context, Result, anyhow};
use lindera::analysis::token_filter::BoxTokenFilter;
use lindera::analysis::token_filter::korean_decompound::{
    KoreanDecompoundMode, KoreanDecompoundTokenFilter,
};
use lindera::analysis::token_filter::korean_stop_tags::KoreanStopTagsTokenFilter;
use lindera::analysis::tokenizer::Tokenizer as LinderaTokenizer;
use lindera::dictionary::load_dictionary;
use lindera::mode::Mode;
use lindera::segmenter::Segmenter;
use sha2::{Digest, Sha256};
use unicode_general_category::{GeneralCategory as Gc, get_general_category};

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

/// 분석기 arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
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

    /// 색인 파일 헤더에 적는 번호.
    pub fn code(self) -> u8 {
        match self {
            Self::Ws => 0,
            Self::M => 1,
        }
    }

    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Ws),
            1 => Some(Self::M),
            _ => None,
        }
    }
}

/// 형태소 분석기(M arm). 표면형을 공백으로 이어 붙인 글을 낸다.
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

    pub fn discard_punct(&self) -> bool {
        self.discard_punct
    }

    /// 분석 규칙의 서술. 설정 상수를 그대로 적어서, 상수가 바뀌면 fingerprint 도 바뀐다.
    /// tantivy 베이스라인의 분석 fingerprint 도 이 글을 쓴다 — 바꾸면 베이스라인 색인이 모두 낡은 것이 된다.
    pub fn recipe(&self) -> String {
        let mut types: Vec<String> = KoreanDecompoundTokenFilter::default_types()
            .into_iter()
            .collect();
        types.sort();
        format!(
            "m;dict=embedded:ko-dic;segmenter=normal;decompound=discard{types:?};\
             stop_tags={NORI_STOP_TAGS:?};discard_punct={};punct=U+318D+bmp+{NORI_PUNCT_CATEGORIES:?};\
             unknown_split=punct;join=whitespace;lowercase",
            self.discard_punct
        )
    }

    /// 분석한 표면형을 공백 하나로 이어 낸다(소문자로 바꾸기 전).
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

/// tantivy `RemoveLongFilter::limit(40)`(`default` 토크나이저): 소문자로 바꾸기 전 UTF-8 바이트 길이가
/// 이 값 **미만**인 토큰만 남긴다.
pub const WS_TOKEN_BYTES_LIMIT: usize = 40;

/// 분석된 토큰 하나: 색인 단어와 글 안 위치(토큰 순번).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub text: String,
    pub position: u32,
}

/// tantivy `LowerCaser`: ASCII 만으로 된 글은 ASCII 소문자, 아니면 글자마다 `char::to_lowercase`.
fn lowercase(text: &str) -> String {
    if text.is_ascii() {
        text.to_ascii_lowercase()
    } else {
        text.chars().flat_map(char::to_lowercase).collect()
    }
}

fn ws_tokens(text: &str, out: &mut Vec<Token>) {
    let mut position: u32 = 0;
    let mut push = |raw: &str, out: &mut Vec<Token>| {
        if raw.len() < WS_TOKEN_BYTES_LIMIT {
            out.push(Token {
                text: lowercase(raw),
                position,
            });
        }
        position = position.wrapping_add(1);
    };
    let mut start: Option<usize> = None;
    for (offset, c) in text.char_indices() {
        if c.is_alphanumeric() {
            start.get_or_insert(offset);
        } else if let Some(from) = start.take() {
            push(&text[from..offset], out);
        }
    }
    if let Some(from) = start {
        push(&text[from..], out);
    }
}

fn m_tokens(morph: &Morph, text: &str, out: &mut Vec<Token>) -> Result<()> {
    let joined = morph.analyze(text)?;
    let pieces = joined
        .split(|c: char| c.is_ascii_whitespace())
        .filter(|piece| !piece.is_empty());
    for (position, piece) in pieces.enumerate() {
        out.push(Token {
            text: lowercase(piece),
            position: position as u32,
        });
    }
    Ok(())
}

/// 분석 코드의 논리를 바꾸면 올린다. 규칙 서술·의존성 판·유니코드 판·탐침 출력은 fingerprint 에 따로 들어가므로
/// 그것들만 바뀐 경우에는 올리지 않아도 된다. 올리면 이 크레이트로 만든 모든 색인이 낡은 것이 된다.
///
/// `Morph` 의 논리를 바꾸면 `hapax-bench::baseline::ANALYSIS_REVISION` 도 올린다. 베이스라인(tantivy) M 색인도 같은
/// `Morph` 를 쓰지만, 그 fingerprint 는 이 상수를 보지 않는다.
pub const ANALYSIS_REVISION: u32 = 1;

/// 분석기 탐침. 베이스라인 탐침 5문장에 ws 경계 조건(39·40바이트 토큰, ASCII 아닌 대문자, 끝 시그마)을 더했다.
const PROBE: [&str; 8] = [
    "형태소 분석기는 검색을 어떻게 돕나요?",
    "도로ㆍ교량 공사와 3×4÷2=6 계산・검증",
    "大韓民國 憲法 제1조 — Rust의 BM25, 'tantivy' 0.27!",
    "기쁨😀 ★별★ (주)회사… ㈜ ①②",
    "그 학생들이 학교에서 공부했던 책을 다 읽었고, 아이고 참 빨리도 읽었네요.",
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb c",
    "ÉCOLE İstanbul ΣΟΦΟΣ Straße ǅ",
    "가나다라마바사아자차카타파하가나다라마바사아자차카 x",
];

/// 분석기. 색인과 질의가 같은 분석기를 쓴다. 스레드 사이에 나눠 쓸 수 있다(`Sync`).
pub struct Analyzer {
    arm: Arm,
    morph: Option<Morph>,
}

impl Analyzer {
    /// M 은 ko-dic 사전을 싣는다(Nori 처럼 구두점을 버린다).
    pub fn new(arm: Arm) -> Result<Self> {
        let morph = match arm {
            Arm::Ws => None,
            Arm::M => Some(Morph::new(true)?),
        };
        Ok(Self { arm, morph })
    }

    pub fn arm(&self) -> Arm {
        self.arm
    }

    /// 글을 토큰 열로 나눈다.
    pub fn tokens(&self, text: &str) -> Result<Vec<Token>> {
        let mut out = Vec::new();
        match self.arm {
            Arm::Ws => ws_tokens(text, &mut out),
            Arm::M => m_tokens(self.morph()?, text, &mut out)?,
        }
        Ok(out)
    }

    /// 글을 단어 열로 나눈다(위치 없이). 질의 분석에 쓴다.
    pub fn terms(&self, text: &str) -> Result<Vec<String>> {
        Ok(self.tokens(text)?.into_iter().map(|t| t.text).collect())
    }

    /// 여러 글을 `threads` 스레드로 나눠 분석한다. 결과는 입력 순서다.
    pub fn tokens_batch<T: AsRef<str> + Sync>(
        &self,
        texts: &[T],
        threads: usize,
    ) -> Result<Vec<Vec<Token>>> {
        let threads = threads.clamp(1, texts.len().max(1));
        if threads == 1 {
            return texts.iter().map(|t| self.tokens(t.as_ref())).collect();
        }
        let chunk = texts.len().div_ceil(threads);
        thread::scope(|scope| {
            let handles: Vec<_> = texts
                .chunks(chunk)
                .map(|part| {
                    scope.spawn(move || {
                        part.iter()
                            .map(|t| self.tokens(t.as_ref()))
                            .collect::<Result<Vec<_>>>()
                    })
                })
                .collect();
            let mut out = Vec::with_capacity(texts.len());
            for handle in handles {
                let part = handle
                    .join()
                    .map_err(|_| anyhow!("분석 스레드가 panic 했다"))??;
                out.extend(part);
            }
            Ok(out)
        })
    }

    fn morph(&self) -> Result<&Morph> {
        self.morph
            .as_ref()
            .context("M arm 에는 형태소 분석기가 필요하다")
    }

    /// 분석 규칙의 서술.
    pub fn recipe(&self) -> Result<String> {
        Ok(match self.arm {
            Arm::Ws => format!(
                "ws;split=!char::is_alphanumeric;keep=bytes<{WS_TOKEN_BYTES_LIMIT};\
                 lowercase=ascii|char::to_lowercase;position=split_ordinal"
            ),
            Arm::M => format!(
                "{};split=ascii_whitespace;lowercase=ascii|char::to_lowercase;position=ordinal",
                self.morph()?.recipe()
            ),
        })
    }

    /// 분석 fingerprint: 개정 번호([`ANALYSIS_REVISION`]), 규칙 서술, 분석 관련 의존성 판(M 만: Cargo.lock 의
    /// lindera·유니코드 범주표), rustc 의 유니코드 판, 탐침 문장의 토큰 열(단어·위치)을 sha256 으로 해시한다.
    /// 각 부분 뒤에 UTF-8 에 나오지 않는 바이트(0xFE)를, 탐침 단어 뒤에 0xFF 와 위치(u32 LE)를 넣어 이어 붙이기가
    /// 단사가 되게 한다.
    pub fn fingerprint(&self) -> Result<[u8; 32]> {
        let deps = match self.arm {
            Arm::Ws => "",
            Arm::M => env!("HAPAX_CORE_ANALYSIS_DEPS"),
        };
        let (major, minor, update) = char::UNICODE_VERSION;
        let parts = [
            "hapax-core-analysis".to_owned(),
            format!("revision={ANALYSIS_REVISION}"),
            self.recipe()?,
            deps.to_owned(),
            format!("unicode={major}.{minor}.{update}"),
        ];
        let mut hasher = Sha256::new();
        for part in &parts {
            hasher.update(part.as_bytes());
            hasher.update([0xFE]);
        }
        for text in PROBE {
            for token in self.tokens(text)? {
                hasher.update(token.text.as_bytes());
                hasher.update([0xFF]);
                hasher.update(token.position.to_le_bytes());
            }
            hasher.update([0xFE]);
        }
        Ok(hasher.finalize().into())
    }
}

/// 바이트를 소문자 16진수로.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(text: &str) -> Vec<(String, u32)> {
        Analyzer::new(Arm::Ws)
            .unwrap()
            .tokens(text)
            .unwrap()
            .into_iter()
            .map(|t| (t.text, t.position))
            .collect()
    }

    fn pairs(items: &[(&str, u32)]) -> Vec<(String, u32)> {
        items.iter().map(|&(t, p)| (t.to_owned(), p)).collect()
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

    #[test]
    fn punctuation_runs_split_at_every_change() {
        assert_eq!(punctuation_runs("ㆍ교량"), [(true, "ㆍ"), (false, "교량")]);
        assert_eq!(
            punctuation_runs("a…b"),
            [(false, "a"), (true, "…"), (false, "b")]
        );
        assert!(punctuation_runs("").is_empty());
    }

    /// 40바이트 이상 토큰은 버리고 위치는 하나 차지한다. 길이는 소문자화 전 바이트다.
    #[test]
    fn ws_drops_long_tokens_but_keeps_their_position() {
        let a39 = "a".repeat(39);
        let a40 = "a".repeat(40);
        assert_eq!(ws(&format!("{a39} {a40} X")), pairs(&[(&a39, 0), ("x", 2)]));
        // 한글 13글자 = 39바이트(남음), 14글자 = 42바이트(버림).
        let k13 = "가".repeat(13);
        let k14 = "가".repeat(14);
        assert_eq!(ws(&format!("{k14},{k13}")), pairs(&[(&k13, 1)]));
    }

    #[test]
    fn ws_lowercases_like_tantivy() {
        assert_eq!(
            ws("Rust의 BM25, 어떻게? ΣΟΦΟΣ İ"),
            pairs(&[
                ("rust의", 0),
                ("bm25", 1),
                ("어떻게", 2),
                ("σοφοσ", 3),
                ("i\u{307}", 4)
            ])
        );
        assert!(ws("").is_empty());
        assert!(ws(" ,.!? ").is_empty());
    }

    #[test]
    fn m_terms_are_lowercased_morphemes() {
        let analyzer = Analyzer::new(Arm::M).unwrap();
        let tokens = analyzer
            .tokens("형태소 분석기는 검색을 어떻게 돕나요? Rust")
            .unwrap();
        let got: Vec<(&str, u32)> = tokens
            .iter()
            .map(|t| (t.text.as_str(), t.position))
            .collect();
        assert_eq!(
            got,
            [
                ("형태", 0),
                ("소", 1),
                ("분석", 2),
                ("기", 3),
                ("검색", 4),
                ("돕", 5),
                ("rust", 6)
            ]
        );
    }

    #[test]
    fn batch_keeps_input_order() {
        let analyzer = Analyzer::new(Arm::Ws).unwrap();
        let texts: Vec<String> = (0..37).map(|i| format!("doc{i} word")).collect();
        let batch = analyzer.tokens_batch(&texts, 4).unwrap();
        for (i, tokens) in batch.iter().enumerate() {
            assert_eq!(tokens[0].text, format!("doc{i}"));
        }
        assert!(analyzer.tokens_batch::<&str>(&[], 4).unwrap().is_empty());
    }

    /// 분석 fingerprint 가 바뀌면(규칙·의존성 판·유니코드 판·탐침 출력·개정 번호) 이 테스트가 깨진다 — 이 크레이트로
    /// 만든 색인을 다시 만들어야 한다는 신호다. 분석을 일부러 바꿨으면 값을 갱신한다. 분석 코드의 논리를 바꿨는데 이
    /// 값이 그대로면 [`ANALYSIS_REVISION`] 을 올린다.
    #[test]
    fn analysis_fingerprint_is_pinned() {
        let ws = hex(&Analyzer::new(Arm::Ws).unwrap().fingerprint().unwrap());
        let m = hex(&Analyzer::new(Arm::M).unwrap().fingerprint().unwrap());
        assert_eq!(
            (&ws[..16], &m[..16]),
            ("d6ac93d5398591d6", "9acb9c10e7a99ea0")
        );
    }
}
