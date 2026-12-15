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
//! - [`Arm::G`] 는 한글·한자 연속열을 겹치는 bigram 으로 자르고(한 글자면 unigram), 가로 공백으로만 떨어진
//!   연속열은 이어서 자른다(공백 접기, G-spacefold). 그 밖의 영숫자는 ws 규칙이다. 규칙은 [`g_tokens`] 에 있다.
//! - [`Arm::MMixed`] 는 M 과 같되 복합어·활용형 분해가 Nori `mixed` 다. 원형을 첫 조각과 같은 위치에 함께 남긴다.
//!   규칙은 [`Morph::mixed`] 에 있다.
//!
//! 유니코드 판정(`is_alphanumeric`·`to_lowercase`)은 rustc 판에 딸린 유니코드 표를 쓴다. 그래서 그 판
//! ([`char::UNICODE_VERSION`])을 분석 fingerprint 에 넣는다.

use std::collections::HashSet;
use std::thread;

use anyhow::{Context, Result, anyhow, ensure};
use lindera::analysis::token_filter::BoxTokenFilter;
use lindera::analysis::token_filter::korean_decompound::{
    KoreanDecompoundMode, KoreanDecompoundTokenFilter,
};
use lindera::analysis::token_filter::korean_stop_tags::KoreanStopTagsTokenFilter;
use lindera::analysis::tokenizer::Tokenizer as LinderaTokenizer;
use lindera::dictionary::load_dictionary;
use lindera::mode::Mode;
use lindera::segmenter::Segmenter;
use lindera::token::Token as LinderaToken;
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
///
/// `G`·`MMixed` 는 비교 팔이라 명령행 값(`clap`)에는 내놓지 않는다(tantivy 기준선 명령이 이 값을 받는다). 쓰는
/// 도구가 따로 연다: `hapax-bench` 의 `core-*`·`notes-core-*` 는 넷 다, `hapax` CLI 는 ws·m·m-mixed 를
/// (`hapax_cli::arm::CliArm`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
pub enum Arm {
    /// tantivy 기본 토크나이저(영숫자 경계로 자르기 + 40바이트 이상 제거 + 소문자). 한국어는 어절 단위가 된다.
    Ws,
    /// lindera ko-dic 형태소 + 복합어·활용형 분해(Nori `discard`) + Nori 기본 품사 제외 + Nori 구두점 제외 + 소문자.
    M,
    /// G-spacefold: 한글·한자 연속열의 겹치는 bigram(한 글자면 unigram), 가로 공백으로만 떨어진 연속열은 이어
    /// 자른다. 그 밖의 영숫자는 ws 규칙.
    #[cfg_attr(feature = "clap", value(skip))]
    G,
    /// M 과 같되 분해가 Nori `mixed`: 복합어·활용형의 원형을 첫 조각과 같은 위치에 함께 남긴다.
    #[cfg_attr(feature = "clap", value(skip))]
    MMixed,
}

impl Arm {
    /// 모든 arm(색인 번호 순서).
    pub const ALL: [Arm; 4] = [Arm::Ws, Arm::M, Arm::G, Arm::MMixed];

    pub fn name(self) -> &'static str {
        match self {
            Self::Ws => "ws",
            Self::M => "m",
            Self::G => "g",
            Self::MMixed => "m-mixed",
        }
    }

    /// 색인 파일 헤더에 적는 번호. 새 arm 은 새 번호를 더하기만 한다(형식 판은 그대로). 번호를 모르는 옛 바이너리는
    /// [`Arm::from_code`] 가 `None` 을 내서 그 색인을 열지 않는다.
    pub fn code(self) -> u8 {
        match self {
            Self::Ws => 0,
            Self::M => 1,
            Self::G => 2,
            Self::MMixed => 3,
        }
    }

    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Ws),
            1 => Some(Self::M),
            2 => Some(Self::G),
            3 => Some(Self::MMixed),
            _ => None,
        }
    }

    /// 이름([`Arm::name`])으로 찾는다.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|arm| arm.name() == name)
    }
}

/// 형태소 분석기(M·M-mixed arm). M 은 표면형을 공백으로 이어 붙인 글을([`Morph::analyze`]), M-mixed 는 위치를
/// 나누는 조각 열을([`Morph::mixed_pieces`]) 낸다.
pub struct Morph {
    tokenizer: LinderaTokenizer,
    discard_punct: bool,
    decompound: KoreanDecompoundMode,
}

/// M-mixed 가 내는 조각 하나(소문자로 바꾸기 전).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub text: String,
    /// 앞 조각과 같은 위치인가. 복합어·활용형의 원형 바로 뒤에 오는 첫 조각이 그렇다.
    pub shares_position: bool,
}

impl Morph {
    /// `discard_punct` 면 첫 글자가 [`is_punctuation`] 인 토큰을 버린다 — Nori 기본 동작이다. 분해는 Nori `discard`.
    pub fn new(discard_punct: bool) -> Result<Self> {
        Self::with_decompound(discard_punct, KoreanDecompoundMode::Discard)
    }

    /// M-mixed 의 형태소 분석기: 분해만 Nori `mixed` 로 바꾸고 나머지(사전·품사 제외·구두점)는 [`Morph::new`] 와 같다.
    ///
    /// - lindera `KoreanDecompoundMode::Mixed` 는 분해 대상(ko-dic `type` 이 Compound·Inflect·Preanalysis)의 원형을
    ///   남기고 그 뒤에 조각을 낸다. 원형과 첫 조각은 같은 위치다(Nori 가 첫 조각의 위치 증가를 0 으로 두는 것과 같다).
    /// - 품사 제외는 Nori 처럼 **왼쪽 품사**(태그의 첫 조각, Nori `getLeftPOS`)로 본다. lindera 의 품사 걸러내기는
    ///   태그 전체(`EC+JX`)를 정지 품사와 견주므로, 원형이 `에선`(JKB+JX)·`었네`(EP+EF) 같은 조사·어미 덩어리면
    ///   남는다. Nori 는 왼쪽 품사(JKB·EP)가 정지 품사라 버린다. 그래서 lindera 걸러내기 뒤에 왼쪽 품사로 한 번 더
    ///   거른다. `discard` 는 원형을 내지 않으므로 이 차이가 M 에는 없다.
    /// - 한계: 사전 밖 단어(사전에 없는 외래어·제품명)는 분해 정보가 없어 원형이 따로 남지 않는다. lindera 가 그런
    ///   단어를 조각내면 조각만 남는다. 그 경우는 G 가 맡는다.
    pub fn mixed(discard_punct: bool) -> Result<Self> {
        Self::with_decompound(discard_punct, KoreanDecompoundMode::Mixed)
    }

    fn with_decompound(discard_punct: bool, decompound: KoreanDecompoundMode) -> Result<Self> {
        let dictionary =
            load_dictionary("embedded://ko-dic").map_err(|e| anyhow!("ko-dic 사전 적재: {e}"))?;
        let segmenter = Segmenter::new(Mode::Normal, dictionary, None);
        let mut tokenizer = LinderaTokenizer::new(segmenter);
        tokenizer.append_token_filter(BoxTokenFilter::from(KoreanDecompoundTokenFilter::new(
            decompound,
            KoreanDecompoundTokenFilter::default_types(),
        )));
        let tags: HashSet<String> = NORI_STOP_TAGS.iter().map(|t| t.to_string()).collect();
        tokenizer.append_token_filter(BoxTokenFilter::from(KoreanStopTagsTokenFilter::new(tags)));
        Ok(Self {
            tokenizer,
            discard_punct,
            decompound,
        })
    }

    pub fn discard_punct(&self) -> bool {
        self.discard_punct
    }

    /// 분해가 Nori `mixed` 인가(M-mixed).
    pub fn is_mixed(&self) -> bool {
        self.decompound == KoreanDecompoundMode::Mixed
    }

    /// 분석 규칙의 서술. 설정 상수를 그대로 적어서, 상수가 바뀌면 fingerprint 도 바뀐다.
    /// tantivy 베이스라인의 분석 fingerprint 도 이 글을 쓴다 — 바꾸면 베이스라인 색인이 모두 낡은 것이 된다.
    /// (M 의 글은 M-mixed 를 더하기 전과 한 글자도 다르지 않다.)
    pub fn recipe(&self) -> String {
        let mut types: Vec<String> = KoreanDecompoundTokenFilter::default_types()
            .into_iter()
            .collect();
        types.sort();
        match self.decompound {
            KoreanDecompoundMode::Discard => format!(
                "m;dict=embedded:ko-dic;segmenter=normal;decompound=discard{types:?};\
                 stop_tags={NORI_STOP_TAGS:?};discard_punct={};punct=U+318D+bmp+{NORI_PUNCT_CATEGORIES:?};\
                 unknown_split=punct;join=whitespace;lowercase",
                self.discard_punct
            ),
            KoreanDecompoundMode::Mixed => format!(
                "m-mixed;dict=embedded:ko-dic;segmenter=normal;decompound=mixed{types:?};\
                 stop_tags={NORI_STOP_TAGS:?}@full_tag+left_pos;discard_punct={};\
                 punct=U+318D+bmp+{NORI_PUNCT_CATEGORIES:?};unknown_split=punct;\
                 position=original_shares_first_kept_fragment;same_term_same_position=once;lowercase",
                self.discard_punct
            ),
        }
    }

    /// 분석한 표면형을 공백 하나로 이어 낸다(소문자로 바꾸기 전). M 전용이다 — M-mixed 는 위치를 나누므로
    /// [`Morph::mixed_pieces`] 를 쓴다.
    pub fn analyze(&self, text: &str) -> Result<String> {
        ensure!(
            !self.is_mixed(),
            "M-mixed 는 위치를 나누므로 이어 붙인 글로 낼 수 없다 — mixed_pieces 를 써라"
        );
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

    /// M-mixed 의 조각 열(소문자로 바꾸기 전). 거르는 규칙은 [`Morph::analyze`] 와 같고, 원형의 왼쪽 품사 걸러내기가
    /// 더해진다([`Morph::mixed`]). 남은 토큰 가운데 lindera 위치가 바로 앞에 남은 토큰과 같은 것(원형 뒤의 첫 조각)은
    /// `shares_position` 이다. 원형의 첫 조각이 걸러져 없으면 원형은 제 위치를 하나 차지한다.
    pub fn mixed_pieces(&self, text: &str) -> Result<Vec<Piece>> {
        ensure!(self.is_mixed(), "mixed_pieces 는 M-mixed 분석기에서만 쓴다");
        let mut out = Vec::new();
        self.push_pieces(text, &mut out, None)?;
        Ok(out)
    }

    /// [`Morph::mixed_pieces`] 와 같은 조각 열에 조각마다 ko-dic 품사 태그(토큰의 첫 상세 칸. 형태소가 여럿이면
    /// `VCP+EF` 처럼 `+` 로 잇는다)를 붙인다. 원형은 사전의 태그를 그대로, 분해 조각은 제 태그를 갖는다. 미등록어에서
    /// 떼어 낸 구두점 조각(`discard_punct` 가 꺼졌을 때만 남는다)은 빈 태그다. 조각은 [`Morph::mixed_pieces`] 와 한
    /// 글자도 다르지 않다 — 분석 결과·fingerprint 와는 상관없고, 질의 꼴을 재는 도구(hapax-bench `ab-score` 의 문장형
    /// 규칙)가 쓴다.
    pub fn mixed_pieces_tagged(&self, text: &str) -> Result<Vec<(Piece, String)>> {
        ensure!(
            self.is_mixed(),
            "mixed_pieces_tagged 는 M-mixed 분석기에서만 쓴다"
        );
        let mut out = Vec::new();
        let mut tags = Vec::new();
        self.push_pieces(text, &mut out, Some(&mut tags))?;
        ensure!(out.len() == tags.len(), "조각과 태그 수가 다르다");
        Ok(out.into_iter().zip(tags).collect())
    }

    /// `tags` 가 있으면 `out` 에 조각을 넣을 때마다 그 태그도 넣는다(색인 길에서는 None 이라 태그를 만들지 않는다).
    fn push_pieces(
        &self,
        text: &str,
        out: &mut Vec<Piece>,
        mut tags: Option<&mut Vec<String>>,
    ) -> Result<()> {
        let mut tokens = self
            .tokenizer
            .tokenize(text)
            .map_err(|e| anyhow!("lindera 분석: {e}"))?;
        // 이 호출에서 마지막으로 남긴 토큰의 lindera 위치. 같은 위치의 다음 토큰은 위치를 나눈다.
        let mut previous: Option<usize> = None;
        for token in &mut tokens {
            if stopped_by_left_pos(token) {
                continue;
            }
            let surface: &str = &token.surface;
            let mixed = surface.chars().any(is_punctuation) && !surface.chars().all(is_punctuation);
            if token.word_id.is_unknown() && mixed {
                for (punct, run) in punctuation_runs(surface) {
                    if !punct {
                        self.push_pieces(run, out, tags.as_deref_mut())?;
                    } else if !self.discard_punct {
                        out.push(Piece {
                            text: run.to_owned(),
                            shares_position: false,
                        });
                        if let Some(tags) = tags.as_deref_mut() {
                            tags.push(String::new());
                        }
                    }
                }
                previous = None;
                continue;
            }
            if self.discard_punct && surface.chars().next().is_some_and(is_punctuation) {
                continue;
            }
            let shares = previous == Some(token.position);
            let pieces_before = out.len();
            for (i, piece) in token.surface.split_whitespace().enumerate() {
                out.push(Piece {
                    text: piece.to_owned(),
                    shares_position: shares && i == 0,
                });
            }
            if let Some(tags) = tags.as_deref_mut() {
                let tag = token.get_detail(0).unwrap_or("").to_owned();
                tags.extend(std::iter::repeat_n(tag, out.len() - pieces_before));
            }
            previous = Some(token.position);
        }
        Ok(())
    }
}

/// 태그가 여러 형태소(`VV+EP`)이고 그 왼쪽 품사가 정지 품사인가. 한 형태소 태그는 lindera 걸러내기가 이미 봤다.
fn stopped_by_left_pos(token: &mut LinderaToken<'_>) -> bool {
    let Some(tag) = token.get_detail(0) else {
        return false;
    };
    match tag.split_once('+') {
        Some((left, _)) => NORI_STOP_TAGS.contains(&left),
        None => false,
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

/// 위치 칸 수(버린 긴 토큰도 한 칸)를 돌려준다.
fn ws_tokens(text: &str, out: &mut Vec<Token>) -> u32 {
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
    position
}

/// 위치 칸 수(= 낸 토큰 수)를 돌려준다.
fn m_tokens(morph: &Morph, text: &str, out: &mut Vec<Token>) -> Result<u32> {
    let joined = morph.analyze(text)?;
    let pieces = joined
        .split(|c: char| c.is_ascii_whitespace())
        .filter(|piece| !piece.is_empty());
    let mut slots: u32 = 0;
    for piece in pieces {
        out.push(Token {
            text: lowercase(piece),
            position: slots,
        });
        slots = slots.wrapping_add(1);
    }
    Ok(slots)
}

/// G 가 한글로 보는 글자(아래 범위 가운데 `char::is_alphanumeric` 인 것, 한글 채움 글자([`is_hangul_filler`])는
/// 뺀다): 한글 자모(U+1100–11FF), 호환 자모(U+3131–318E, ㆍ U+318D 는 뺀다 — Nori 처럼 가운뎃점으로 쓰이는
/// 경계다), 자모 확장 A(U+A960–A97F), 음절(U+AC00–D7A3), 자모 확장 B(U+D7B0–D7FF), 반각 자모(U+FFA0–FFDC).
pub fn is_hangul(c: char) -> bool {
    matches!(
        u32::from(c),
        0x1100..=0x11FF
            | 0x3131..=0x318C
            | 0x318E
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7A3
            | 0xD7B0..=0xD7FF
            | 0xFFA0..=0xFFDC
    ) && c.is_alphanumeric()
        && !is_hangul_filler(c)
}

/// 한글 채움 글자: 초성 채움(U+115F)·중성 채움(U+1160)·호환 채움(U+3164)·반각 채움(U+FFA0). 소리 없는 자리 표시라
/// 범주는 Lo(`char::is_alphanumeric`)지만 보이지 않는다. G 는 이것을 한글에서 빼고 가로 공백처럼 다룬다(공백 접기가
/// 건너고, 토큰에 들어가지 않는다).
pub fn is_hangul_filler(c: char) -> bool {
    matches!(c, '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}')
}

/// G 가 없는 글자로 보는 것: 이체자 선택자(U+FE00–FE0F, U+E0100–E01EF)와 방점(U+302E·U+302F). 앞 글자의 모양·성조를
/// 꾸밀 뿐이라 연속열을 끊지 않고 토큰에도 넣지 않는다(글에서 지운 것과 같다).
pub fn is_g_ignorable(c: char) -> bool {
    matches!(
        u32::from(c),
        0xFE00..=0xFE0F | 0xE0100..=0xE01EF | 0x302E | 0x302F
    )
}

/// G 가 한자로 보는 글자(아래 범위 가운데 `char::is_alphanumeric` 인 것): CJK 통합 한자 확장 A(U+3400–4DBF),
/// 통합 한자(U+4E00–9FFF), 호환 한자(U+F900–FAFF), 보조 평면 2·3 전체(U+20000–3FFFF — 확장 B–I 와 호환 한자 보충).
pub fn is_han(c: char) -> bool {
    matches!(
        u32::from(c),
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x2_0000..=0x3_FFFF
    ) && c.is_alphanumeric()
}

/// G 의 공백 접기가 건너는 가로 공백: 유니코드 White_Space(`char::is_whitespace`) 가운데 줄을 바꾸는 글자
/// (LF·VT·FF·CR·NEL·U+2028·U+2029)를 뺀 것. 띄어쓰기·탭·NBSP·전각 공백(U+3000) 등이다.
pub fn is_horizontal_space(c: char) -> bool {
    c.is_whitespace()
        && !matches!(
            c,
            '\n' | '\u{B}' | '\u{C}' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
}

/// G 의 글자 부류.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GClass {
    /// 한글·한자: bigram 으로 자른다.
    Cjk,
    /// 그 밖의 영숫자: ws 규칙으로 자른다.
    Word,
    /// 가로 공백·한글 채움 글자: 한글·한자 사이에 있으면 건너 잇는다.
    Space,
    /// 이체자 선택자·방점: 없는 글자로 본다.
    Ignored,
    /// 나머지(구두점·기호·줄바꿈·ㆍ 등): 경계.
    Other,
}

fn g_class(c: char) -> GClass {
    if is_g_ignorable(c) {
        GClass::Ignored
    } else if is_hangul(c) || is_han(c) {
        GClass::Cjk
    } else if is_horizontal_space(c) || is_hangul_filler(c) {
        GClass::Space
    } else if c.is_alphanumeric() && c != '\u{318D}' {
        GClass::Word
    } else {
        GClass::Other
    }
}

/// G-spacefold 분석.
///
/// 1. 글자를 다섯으로 가른다: 한글·한자([`is_hangul`]·[`is_han`]), 그 밖의 영숫자(`char::is_alphanumeric`, ㆍ·한글
///    채움 글자 제외), 가로 공백([`is_horizontal_space`])과 한글 채움 글자([`is_hangul_filler`]), 없는 글자로 볼 것
///    ([`is_g_ignorable`] — 이체자 선택자·방점. 연속열을 끊지 않고 토큰에도 넣지 않는다), 나머지.
/// 2. 한글·한자 연속열은 겹치는 bigram 으로 자른다(`재무제표` → 재무·무제·제표). 한 글자면 그 글자 하나(unigram)다.
/// 3. **공백 접기**: 한글·한자 연속열 둘 사이에 가로 공백만 있으면 둘을 이어 한 연속열로 본다(`재무 제표` →
///    재무·무제·제표, `가 나 다` → 가나·나다). 줄바꿈·구두점·기호·그 밖의 영숫자(라틴·숫자 등)가 끼면 잇지 않는다.
/// 4. 그 밖의 영숫자 연속열은 ws 와 같다: 소문자로 바꾸기 전 UTF-8 40바이트 이상은 버리되 위치 하나를 차지하고,
///    ASCII 면 ASCII 소문자, 아니면 `char::to_lowercase`. 한글·한자와 붙어 있어도 거기서 끊는다(`Rust의` → rust·의,
///    `제1조` → 제·1·조).
/// 5. 위치는 낸 토큰의 순번이다(버린 긴 토큰도 한 칸).
///
/// NFC 정규화·폭 접기(NFKC)는 하지 않는다(ws·M 과 같다). 그래서 NFD 로 풀린 한글은 첫가끝 자모의 bigram 이 되고,
/// 전각 라틴(`ＡＢ`)은 `ａｂ` 로 남는다.
///
/// 위치 칸 수(버린 긴 토큰도 한 칸)를 돌려준다.
fn g_tokens(text: &str, out: &mut Vec<Token>) -> u32 {
    struct State<'o> {
        out: &'o mut Vec<Token>,
        position: u32,
        cjk: Vec<char>,
    }
    impl State<'_> {
        fn word(&mut self, raw: &str) {
            if raw.len() < WS_TOKEN_BYTES_LIMIT {
                self.out.push(Token {
                    text: lowercase(raw),
                    position: self.position,
                });
            }
            self.position = self.position.wrapping_add(1);
        }
        fn flush_cjk(&mut self) {
            match self.cjk.len() {
                0 => {}
                1 => {
                    self.out.push(Token {
                        text: self.cjk[0].to_string(),
                        position: self.position,
                    });
                    self.position = self.position.wrapping_add(1);
                }
                _ => {
                    for pair in self.cjk.windows(2) {
                        self.out.push(Token {
                            text: pair.iter().collect(),
                            position: self.position,
                        });
                        self.position = self.position.wrapping_add(1);
                    }
                }
            }
            self.cjk.clear();
        }
    }
    let mut state = State {
        out,
        position: 0,
        cjk: Vec::new(),
    };
    // 진행 중인 영숫자 연속열(없는 글자로 보는 것은 뺀 글자들).
    let mut word = String::new();
    for c in text.chars() {
        let class = g_class(c);
        if class == GClass::Ignored {
            continue;
        }
        if class != GClass::Word && !word.is_empty() {
            state.word(&word);
            word.clear();
        }
        match class {
            // 앞 연속열 뒤에 가로 공백만 있었으면 이어 붙는다(공백은 연속열을 닫지 않는다).
            GClass::Cjk => state.cjk.push(c),
            GClass::Word => {
                state.flush_cjk();
                word.push(c);
            }
            GClass::Space | GClass::Ignored => {}
            GClass::Other => state.flush_cjk(),
        }
    }
    if !word.is_empty() {
        state.word(&word);
    }
    state.flush_cjk();
    state.position
}

/// M-mixed 토큰: [`Morph::mixed_pieces`] 를 소문자로 바꾸고 위치를 매긴다. 위치는 M 처럼 단어 순번이되 원형 뒤의 첫
/// 조각은 원형과 같은 위치다. 같은 위치에 같은 단어가 또 오면(조각 하나짜리 원형) 한 번만 남긴다 — 색인은 한 단어의
/// 위치가 엄격히 늘어야 한다.
///
/// 위치 칸 수(마지막 위치 + 1, 토큰이 없으면 0)를 돌려준다.
fn m_mixed_tokens(morph: &Morph, text: &str, out: &mut Vec<Token>) -> Result<u32> {
    let start = out.len();
    // 지금 위치를 나누는 토큰들의 시작.
    let mut group = start;
    let mut position: u32 = 0;
    for piece in morph.mixed_pieces(text)? {
        let text = lowercase(&piece.text);
        if piece.shares_position && out.len() > start {
            if out[group..].iter().any(|t| t.text == text) {
                continue;
            }
        } else {
            if out.len() > start {
                position = position.wrapping_add(1);
            }
            group = out.len();
        }
        out.push(Token { text, position });
    }
    Ok(if out.len() > start {
        position.wrapping_add(1)
    } else {
        0
    })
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

/// G·M-mixed 에만 더하는 탐침(공백 접기·줄바꿈 경계·자모·한자 공백, 복합어·활용형 원형). ws·M 의 fingerprint 는
/// [`PROBE`] 만 보므로 이것을 더해도 바뀌지 않는다.
const PROBE_W3: [&str; 5] = [
    "재무 제표와 재무제표\n재무\t제표 가 나 다",
    "대한민국 憲法 第一條 ㄱㄴ ㆍ 가ㆍ나 ｶﾅ ＡＢ ﾡﾢ",
    "무궁화 꽃이 피었습니다. 수영장에선 갔다",
    "Rust의 BM25검색 제1조 x 가a나",
    "\u{1100}\u{1161}\u{11A8} 漢字 \u{20000}字 끝",
];

/// G 에만 더하는 탐침: 보이지 않는 글자(한글 채움 글자 넷, 이체자 선택자, 방점). M-mixed 의 fingerprint 는
/// [`PROBE_W3`] 까지만 보므로 이것을 더해도 바뀌지 않는다.
const PROBE_G: [&str; 2] = [
    "가\u{3164}나 가\u{FFA0}나 가\u{115F}\u{1160}나 a\u{3164}b",
    "漢\u{E0100}字 漢\u{FE00}字 가\u{302E}나\u{302F} a\u{FE0F}b 😀\u{FE0F}",
];

/// 분석기. 색인과 질의가 같은 분석기를 쓴다. 스레드 사이에 나눠 쓸 수 있다(`Sync`).
pub struct Analyzer {
    arm: Arm,
    morph: Option<Morph>,
}

impl Analyzer {
    /// M·M-mixed 는 ko-dic 사전을 싣는다(Nori 처럼 구두점을 버린다).
    pub fn new(arm: Arm) -> Result<Self> {
        let morph = match arm {
            Arm::Ws | Arm::G => None,
            Arm::M => Some(Morph::new(true)?),
            Arm::MMixed => Some(Morph::mixed(true)?),
        };
        Ok(Self { arm, morph })
    }

    pub fn arm(&self) -> Arm {
        self.arm
    }

    /// 글을 토큰 열로 나눈다.
    pub fn tokens(&self, text: &str) -> Result<Vec<Token>> {
        let mut out = Vec::new();
        self.tokens_into(text, &mut out)?;
        Ok(out)
    }

    /// 글의 토큰을 `out` 뒤에 붙이고(위치는 이 글 안의 순번, 0부터) 이 글이 차지한 위치 칸 수를 돌려준다. 칸 수는
    /// 다음 글을 이어 붙일 때 위치를 미는 양이다. ws·G 는 버린 긴 토큰의 칸도 세므로 마지막 토큰 위치 + 1 보다 클 수
    /// 있다. M 은 토큰 수, M-mixed 는 마지막 위치 + 1(토큰이 없으면 0)이다.
    ///
    /// 필드 규칙([`crate::fields`])이 줄마다 분석해 이을 때 쓴다. 토큰은 [`Analyzer::tokens`] 와 같다.
    pub fn tokens_into(&self, text: &str, out: &mut Vec<Token>) -> Result<u32> {
        Ok(match self.arm {
            Arm::Ws => ws_tokens(text, out),
            Arm::M => m_tokens(self.morph()?, text, out)?,
            Arm::G => g_tokens(text, out),
            Arm::MMixed => m_mixed_tokens(self.morph()?, text, out)?,
        })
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
            .context("M·M-mixed arm 에는 형태소 분석기가 필요하다")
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
            Arm::G => format!(
                "g;cjk=hangul[1100-11FF,3131-318C,318E,A960-A97F,AC00-D7A3,D7B0-D7FF,FFA0-FFDC]\
                 +han[3400-4DBF,4E00-9FFF,F900-FAFF,20000-3FFFF]&char::is_alphanumeric-filler;\
                 cjk_run=overlapping_bigram|single=unigram;\
                 space_fold=char::is_whitespace-[LF,VT,FF,CR,NEL,2028,2029]+filler[115F,1160,3164,FFA0];\
                 ignore=[FE00-FE0F,E0100-E01EF,302E,302F];\
                 word=char::is_alphanumeric-cjk-filler-U+318D;keep=bytes<{WS_TOKEN_BYTES_LIMIT};\
                 lowercase=ascii|char::to_lowercase;boundary=other;\
                 position=token_ordinal(dropped_word_keeps_slot);nfc=none;width_fold=none"
            ),
            Arm::MMixed => format!(
                "{};lowercase=ascii|char::to_lowercase;position=ordinal",
                self.morph()?.recipe()
            ),
        })
    }

    /// 분석 fingerprint: 개정 번호([`ANALYSIS_REVISION`]), 규칙 서술, 분석 관련 의존성 판(M·M-mixed 만: Cargo.lock 의
    /// lindera·유니코드 범주표), rustc 의 유니코드 판, 탐침 문장의 토큰 열(단어·위치. G·M-mixed 는 [`PROBE_W3`] 도,
    /// G 는 [`PROBE_G`] 도)을 sha256 으로 해시한다.
    /// 각 부분 뒤에 UTF-8 에 나오지 않는 바이트(0xFE)를, 탐침 단어 뒤에 0xFF 와 위치(u32 LE)를 넣어 이어 붙이기가
    /// 단사가 되게 한다.
    pub fn fingerprint(&self) -> Result<[u8; 32]> {
        let deps = match self.arm {
            Arm::Ws | Arm::G => "",
            Arm::M | Arm::MMixed => env!("HAPAX_CORE_ANALYSIS_DEPS"),
        };
        // 새 arm 은 탐침을 더 본다. ws·M 은 예전 탐침만, M-mixed 는 PROBE_W3 까지만 본다(fingerprint 를 그대로 두려고).
        let extra: &[&[&str]] = match self.arm {
            Arm::Ws | Arm::M => &[],
            Arm::G => &[&PROBE_W3, &PROBE_G],
            Arm::MMixed => &[&PROBE_W3],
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
        for text in PROBE.iter().chain(extra.iter().copied().flatten()) {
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

    fn tokens(arm: Arm, text: &str) -> Vec<(String, u32)> {
        Analyzer::new(arm)
            .unwrap()
            .tokens(text)
            .unwrap()
            .into_iter()
            .map(|t| (t.text, t.position))
            .collect()
    }

    fn g(text: &str) -> Vec<(String, u32)> {
        tokens(Arm::G, text)
    }

    #[test]
    fn arm_codes_round_trip_and_unknown_codes_are_rejected() {
        for arm in Arm::ALL {
            assert_eq!(Arm::from_code(arm.code()), Some(arm));
            assert_eq!(Arm::from_name(arm.name()), Some(arm));
        }
        assert_eq!(
            Arm::ALL.map(|a| (a.code(), a.name())),
            [(0, "ws"), (1, "m"), (2, "g"), (3, "m-mixed")]
        );
        for code in 4..=u8::MAX {
            assert_eq!(Arm::from_code(code), None);
        }
        assert_eq!(Arm::from_name("mixed"), None);
    }

    /// 공백 접기: 가로 공백만 사이에 있으면 잇고, 줄바꿈·구두점·라틴·숫자에서는 끊는다.
    #[test]
    fn g_folds_horizontal_space_only() {
        let fold = pairs(&[("재무", 0), ("무제", 1), ("제표", 2)]);
        for text in [
            "재무제표",
            "재무 제표",
            "재무   제표",
            "재무\t제표",
            "재무\u{A0}제표",
            "재무\u{3000}제표",
        ] {
            assert_eq!(g(text), fold, "{text:?}");
        }
        let split = pairs(&[("재무", 0), ("제표", 1)]);
        for text in [
            "재무\n제표",
            "재무\r\n제표",
            "재무 \n 제표",
            "재무\u{2028}제표",
            "재무, 제표",
            "재무ㆍ제표",
            "재무·제표",
            "재무\u{200B}제표",
        ] {
            assert_eq!(g(text), split, "{text:?}");
        }
        assert_eq!(
            g("재무 x 제표"),
            pairs(&[("재무", 0), ("x", 1), ("제표", 2)])
        );
        assert_eq!(
            g("재무 1 제표"),
            pairs(&[("재무", 0), ("1", 1), ("제표", 2)])
        );
        assert_eq!(g("가 나 다"), pairs(&[("가나", 0), ("나다", 1)]));
    }

    #[test]
    fn g_bigrams_and_unigrams() {
        assert_eq!(g("가"), pairs(&[("가", 0)]));
        assert_eq!(g("가, 나"), pairs(&[("가", 0), ("나", 1)]));
        assert_eq!(
            g("大韓民國 憲法"),
            pairs(&[
                ("大韓", 0),
                ("韓民", 1),
                ("民國", 2),
                ("國憲", 3),
                ("憲法", 4)
            ])
        );
        // 한글과 한자는 한 부류다(Lucene CJKBigramFilter 처럼 글자 체계를 넘어 잇는다).
        assert_eq!(g("국憲"), pairs(&[("국憲", 0)]));
        assert!(g("").is_empty());
        assert!(g(" ,.!? \n").is_empty());
        assert!(g("😀 ★").is_empty());
    }

    /// 라틴·숫자는 ws 규칙(소문자, 40바이트 이상 버림·위치는 차지)이고 한글·한자와 붙어 있어도 끊는다.
    #[test]
    fn g_words_follow_ws() {
        assert_eq!(
            g("Rust의 BM25검색 제1조"),
            pairs(&[
                ("rust", 0),
                ("의", 1),
                ("bm25", 2),
                ("검색", 3),
                ("색제", 4),
                ("1", 5),
                ("조", 6)
            ])
        );
        let a40 = "a".repeat(40);
        assert_eq!(g(&format!("가나 {a40} X")), pairs(&[("가나", 0), ("x", 2)]));
        assert_eq!(g("ÉCOLE ΣΟΦΟΣ"), pairs(&[("école", 0), ("σοφοσ", 1)]));
        // 한글·한자가 아닌 영숫자(가나·전각 라틴)는 ws 처럼 어절이다. 폭 접기는 하지 않는다.
        assert_eq!(g("ｶﾅ ＡＢ"), pairs(&[("ｶﾅ", 0), ("ａｂ", 1)]));
        // ws 와 견준다: 한글·한자가 없는 글은 같은 토큰 열이다.
        for text in [
            "Rust BM25, 'tantivy' 0.27!",
            "ÉCOLE İstanbul ΣΟΦΟΣ Straße ǅ",
            PROBE[5],
        ] {
            assert_eq!(g(text), ws(text), "{text:?}");
        }
    }

    /// 보이지 않는 글자: 한글 채움 글자는 가로 공백처럼(접고, 토큰에 넣지 않는다), 이체자 선택자·방점은 없는 글자처럼
    /// (연속열을 끊지 않고 토큰에 넣지 않는다) 다룬다.
    #[test]
    fn g_invisible_characters() {
        let fold = pairs(&[("가나", 0)]);
        for text in [
            "가\u{3164}나",
            "가\u{FFA0}나",
            "가\u{115F}\u{1160}나",
            "가 \u{3164} 나",
            "가\u{302E}나",
            "가\u{302E}\u{302F}나\u{302F}",
        ] {
            assert_eq!(g(text), fold, "{text:?}");
        }
        assert_eq!(g("漢\u{E0100}字"), pairs(&[("漢字", 0)]));
        assert_eq!(g("漢\u{FE00}字"), pairs(&[("漢字", 0)]));
        // 채움 글자는 줄바꿈처럼 끊지 않지만, 줄바꿈 경계는 그대로다.
        assert_eq!(g("가\u{3164}\n나"), pairs(&[("가", 0), ("나", 1)]));
        // 라틴·숫자에서도 같다: 채움 글자는 공백, 이체자 선택자는 없는 글자.
        assert_eq!(g("a\u{3164}b"), pairs(&[("a", 0), ("b", 1)]));
        assert_eq!(g("a\u{FE0F}b"), pairs(&[("ab", 0)]));
        // 40바이트 한도는 없는 글자를 뺀 단어로 잰다.
        let a39 = "a".repeat(39);
        assert_eq!(g(&format!("{a39}\u{FE0F}")), pairs(&[(a39.as_str(), 0)]));
        // 홀로 있으면 아무 토큰도 내지 않는다.
        for text in [
            "\u{3164}",
            "\u{115F}\u{1160}",
            "\u{FE0F}",
            "😀\u{FE0F}",
            "\u{302E}",
        ] {
            assert!(g(text).is_empty(), "{text:?}");
        }
    }

    #[test]
    fn g_character_classes() {
        for c in [
            '가', '힣', 'ㄱ', 'ㅏ', '\u{1100}', '\u{11A8}', '\u{A960}', '\u{D7B0}', 'ﾡ',
        ] {
            assert!(is_hangul(c), "{c:?}");
        }
        for c in [
            'ㆍ', 'a', '1', '大', '㈜', '①', '\u{115F}', '\u{1160}', '\u{3164}', '\u{FFA0}',
        ] {
            assert!(!is_hangul(c), "{c:?}");
        }
        for c in ['\u{115F}', '\u{1160}', '\u{3164}', '\u{FFA0}'] {
            assert!(is_hangul_filler(c) && c.is_alphanumeric(), "{c:?}");
        }
        for c in [
            '\u{FE00}',
            '\u{FE0F}',
            '\u{E0100}',
            '\u{E01EF}',
            '\u{302E}',
            '\u{302F}',
        ] {
            assert!(is_g_ignorable(c), "{c:?}");
        }
        for c in [
            '\u{FDFF}',
            '\u{FE10}',
            '\u{E00FF}',
            '\u{E01F0}',
            '\u{302D}',
            '\u{3030}',
        ] {
            assert!(!is_g_ignorable(c), "{c:?}");
        }
        for c in ['大', '韓', '\u{3400}', '\u{F900}', '\u{20000}', '\u{2A700}'] {
            assert!(is_han(c), "{c:?}");
        }
        for c in ['가', 'a', '〇', '々', '⺀'] {
            assert!(!is_han(c), "{c:?}");
        }
        for c in [' ', '\t', '\u{A0}', '\u{3000}', '\u{2003}'] {
            assert!(is_horizontal_space(c), "{c:?}");
        }
        for c in [
            '\n', '\r', '\u{B}', '\u{C}', '\u{85}', '\u{2028}', '\u{2029}', '\u{200B}', 'a',
        ] {
            assert!(!is_horizontal_space(c), "{c:?}");
        }
    }

    /// M-mixed 는 복합어·활용형의 원형을 첫 조각과 같은 위치에 남긴다. 조사·어미 덩어리 원형(왼쪽 품사가 정지 품사)은
    /// 버린다(`에선` JKB+JX).
    #[test]
    fn m_mixed_keeps_originals_at_the_first_fragment() {
        assert_eq!(tokens(Arm::M, "무궁화"), pairs(&[("무궁", 0), ("화", 1)]));
        assert_eq!(
            tokens(Arm::MMixed, "무궁화"),
            pairs(&[("무궁화", 0), ("무궁", 0), ("화", 1)])
        );
        assert_eq!(
            tokens(Arm::M, "수영장에선 갔다"),
            pairs(&[("수영", 0), ("장", 1), ("가", 2)])
        );
        assert_eq!(
            tokens(Arm::MMixed, "수영장에선 갔다"),
            pairs(&[("수영장", 0), ("수영", 0), ("장", 1), ("갔", 2), ("가", 2)])
        );
        // 사전 밖 단어는 분해 정보가 없어 원형이 남지 않는다(한계 — G 가 맡는다).
        assert_eq!(
            tokens(Arm::MMixed, "쿠버네티스"),
            tokens(Arm::M, "쿠버네티스")
        );
        let morph = Morph::mixed(true).unwrap();
        assert!(morph.analyze("무궁화").is_err());
        assert!(Morph::new(true).unwrap().mixed_pieces("무궁화").is_err());
        assert!(
            Morph::new(true)
                .unwrap()
                .mixed_pieces_tagged("무궁화")
                .is_err()
        );
    }

    /// 태그를 붙인 조각은 [`Morph::mixed_pieces`] 와 같은 조각 열이다. 원형은 사전의 여러 형태소 태그를 갖는다.
    #[test]
    fn m_mixed_pieces_carry_dictionary_tags() {
        for discard in [true, false] {
            let morph = Morph::mixed(discard).unwrap();
            for text in PROBE
                .iter()
                .chain(&PROBE_W3)
                .chain(&["검색 평가 방법은 무엇인가요?", "도로ㆍ교량"])
            {
                let tagged = morph.mixed_pieces_tagged(text).unwrap();
                let pieces: Vec<Piece> = tagged.iter().map(|(piece, _)| piece.clone()).collect();
                assert_eq!(pieces, morph.mixed_pieces(text).unwrap(), "{text:?}");
            }
        }
        let morph = Morph::mixed(true).unwrap();
        let tag_of = |text: &str, piece: &str| -> Vec<String> {
            morph
                .mixed_pieces_tagged(text)
                .unwrap()
                .into_iter()
                .filter(|(p, _)| p.text == piece)
                .map(|(_, tag)| tag)
                .collect()
        };
        // 활용형 원형과 그 조각(어미 조각은 정지 품사라 빠진다).
        assert_eq!(tag_of("수영장에선 갔다", "갔"), ["VV+EP"]);
        assert_eq!(tag_of("수영장에선 갔다", "가"), ["VV"]);
        assert_eq!(tag_of("무궁화", "무궁화"), ["NNG"]);
        // ko-dic 은 의문 어미 `-ㄴ가요` 를 연결 어미(EC)로 단다.
        assert_eq!(tag_of("검색 평가 방법은 무엇인가요", "인가요"), ["VCP+EC"]);
        // 구두점을 남기는 분석기에서 미등록어의 구두점 조각은 빈 태그다.
        let keep = Morph::mixed(false).unwrap();
        let tagged = keep.mixed_pieces_tagged("ㆍ교량 a.b").unwrap();
        let tags: Vec<(&str, &str)> = tagged
            .iter()
            .map(|(p, tag)| (p.text.as_str(), tag.as_str()))
            .collect();
        assert_eq!(
            tags,
            [
                ("ㆍ", ""),
                ("교량", "NNG"),
                ("a", "SL"),
                (".", "SY"),
                ("b", "SL")
            ]
        );
    }

    /// M-mixed = M 의 토큰 + 원형: M 의 단어는 모두 남고, (단어, 위치)는 겹치지 않으며 위치는 0 에서 0 또는 1 씩 는다.
    #[test]
    fn m_mixed_is_m_plus_originals() {
        let m = Analyzer::new(Arm::M).unwrap();
        let mixed = Analyzer::new(Arm::MMixed).unwrap();
        for text in PROBE
            .iter()
            .chain(&PROBE_W3)
            .chain(&["재무제표를 봤던 사람들은 했던 거예요"])
        {
            let a = m.terms(text).unwrap();
            let b = mixed.tokens(text).unwrap();
            let mut left: Vec<&str> = b.iter().map(|t| t.text.as_str()).collect();
            for term in &a {
                let at = left.iter().position(|t| t == term);
                assert!(at.is_some(), "{text:?}: M 의 {term:?} 가 M-mixed 에 없다");
                left.remove(at.unwrap());
            }
            let mut seen = HashSet::new();
            let mut last: Option<u32> = None;
            for token in &b {
                assert!(
                    seen.insert((token.text.clone(), token.position)),
                    "{text:?}"
                );
                match last {
                    None => assert_eq!(token.position, 0),
                    Some(p) => assert!(token.position == p || token.position == p + 1, "{text:?}"),
                }
                last = Some(token.position);
            }
        }
    }

    /// 분석 fingerprint 가 바뀌면(규칙·의존성 판·유니코드 판·탐침 출력·개정 번호) 이 테스트가 깨진다 — 이 크레이트로
    /// 만든 색인을 다시 만들어야 한다는 신호다. 분석을 일부러 바꿨으면 값을 갱신한다. 분석 코드의 논리를 바꿨는데 이
    /// 값이 그대로면 [`ANALYSIS_REVISION`] 을 올린다. ws·M 값은 G·M-mixed 를 더하기 전과 같다.
    #[test]
    fn analysis_fingerprint_is_pinned() {
        let fingerprint =
            |arm| hex(&Analyzer::new(arm).unwrap().fingerprint().unwrap())[..16].to_owned();
        assert_eq!(
            Arm::ALL.map(fingerprint),
            [
                "d6ac93d5398591d6",
                "9acb9c10e7a99ea0",
                "70693b1c8bd8cd9c",
                "d5e308db7fe1f120"
            ]
        );
    }
}
