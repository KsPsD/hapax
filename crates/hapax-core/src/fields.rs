//! 필드: 색인 글을 줄 단위로 필드에 나누는 규칙(layout).
//!
//! 필드는 **색인 글의 줄을 나눈 것**이다. 글을 더하거나 빼지 않는다. 그래서 필드 토큰 열을 위치 순으로 합치면 지금
//! 색인의 토큰 열이고(I-9), 필드 길이의 합은 문서 길이(dl)다(I-1). 팔 사이 차이는 tf 정규화에서만 난다.
//!
//! # 줄
//!
//! 색인 글(노트는 [`crate::corpus::Filter::note_text`] 가 만든 `파일 이름\n본문`, BOM·비밀 줄 처리 뒤)을 `\n` 에서
//! 나눈다. 줄 판정은 `\n` 바로 앞의 `\r` 하나를 줄 끝(CRLF)으로 보고 뺀 글에 건다(CLI snippet 과 같다). 분석은 `\n`
//! 사이의 글 그대로(`\r` 포함)에 건다. 글이 `\n` 으로 끝나면 그 뒤의 빈 글도 한 줄이다(토큰이 없어 결과는 같다).
//!
//! # layout
//!
//! 필드 번호는 layout 의 필드 순서이고 본문(`body`)이 늘 마지막이다.
//!
//! | layout | 필드(번호 순) | 규칙 |
//! |---|---|---|
//! | `single` | body | 모든 줄이 body |
//! | `first-line` | title, body | 0번 줄이 title, 나머지 body |
//! | `note` | title, heading, body | 아래 |
//!
//! # `note`
//!
//! - 0번 줄(파일 이름)은 늘 `title` 이다.
//! - front matter: 1번 줄이 `---`(끝 공백·탭 허용)이고 그 뒤에 `---` 줄이 또 있으면 그 사이(경계 줄 포함)다.
//!   `body` 다. 닫히지 않으면 front matter 가 아니다.
//! - 첫 H1: front matter 뒤, 코드 펜스·HTML 주석 밖에서 처음 나오는 ATX 1단계 헤딩 한 줄. `title` 이다.
//! - 나머지 헤딩 줄(ATX 1–6단계, setext 의 글 줄과 밑줄 줄)은 `heading` 이다. setext 1단계도 `heading` 이다.
//!   펜스·주석·front matter 안은 헤딩이 아니다.
//! - 그 밖의 모든 줄은 `body` 다. 별칭·태그·front matter `title`·코드 블록도 `body` 다.
//! - 겹침은 따로 다루지 않는다. 첫 H1 이 파일 이름과 같아도 둘 다 `title` 이다.
//!
//! 줄 판정 함수([`atx_heading`]·[`fence_open`]·[`fence_closes`]·[`setext_underline`]·[`comment_open`]·
//! [`paragraph_line`])는 CLI snippet 의 헤딩 경로와 같이 쓴다. 헤딩을 찾는 순서도 그것과 같다.
//!
//! # 토큰 열
//!
//! 필드의 토큰 열은 그 필드에 속한 줄마다 분석해 이은 것이다([`Layout::tokens`]). 위치는 문서 전체의 순번이다: 줄의
//! 위치를 앞 줄들이 차지한 위치 칸 수([`Analyzer::tokens_into`])만큼 민다.
//!
//! I-9: 줄마다 분석해 이은 열 = 글 전체를 한 번에 분석한 열(단어·위치). ws·G 는 줄바꿈이 늘 경계라 정의로 성립한다.
//! M·M-mixed(lindera)는 잰 사실이다 — 시험(proptest)과 벤치 `notes-field-stats`·`field-stats` 의 말뭉치 대조가 지킨다.
//!
//! 규칙의 판은 [`FIELD_RULES_REVISION`], 지문은 [`Layout::fingerprint`] 다.

use anyhow::Result;
use sha2::{Digest, Sha256};

use crate::analysis::{Analyzer, Token};

/// 필드 규칙의 판. 어느 layout 이든 줄 → 필드 배정을 바꾸면 올린다. 고정 지문 시험
/// (`fingerprints_are_pinned`)이 깨지면 이 판도 올린다. 지문 시험은 탐침([`PROBE`])이 지나는 갈래의 변경만 잡는다.
/// 줄 판정 함수(CLI snippet 과 같이 쓴다)를 고칠 때는 탐침에 그 갈래가 있는지 먼저 본다.
///
/// 판: 1 — 첫 판(`single`·`first-line`·`note`).
pub const FIELD_RULES_REVISION: u32 = 1;

/// 필드.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    Title,
    Heading,
    Body,
}

impl Field {
    pub fn name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Heading => "heading",
            Self::Body => "body",
        }
    }
}

/// 줄을 필드에 나누는 규칙.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
pub enum Layout {
    /// 모든 줄이 `body`(필드 하나).
    Single,
    /// 0번 줄이 `title`, 나머지가 `body`.
    FirstLine,
    /// `title`(파일 이름 줄 + 첫 H1), `heading`(나머지 헤딩 줄), `body`.
    Note,
}

const NOTE_TITLE: u8 = 0;
const NOTE_HEADING: u8 = 1;
const NOTE_BODY: u8 = 2;

impl Layout {
    pub const ALL: [Layout; 3] = [Layout::Single, Layout::FirstLine, Layout::Note];

    pub fn name(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::FirstLine => "first-line",
            Self::Note => "note",
        }
    }

    /// 이름([`Layout::name`])으로 찾는다.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|layout| layout.name() == name)
    }

    /// 필드(번호 순). 본문이 늘 마지막이다.
    pub fn fields(self) -> &'static [Field] {
        match self {
            Self::Single => &[Field::Body],
            Self::FirstLine => &[Field::Title, Field::Body],
            Self::Note => &[Field::Title, Field::Heading, Field::Body],
        }
    }

    /// 필드의 번호. 이 layout 에 없는 필드면 `None`.
    pub fn number(self, field: Field) -> Option<u8> {
        self.fields()
            .iter()
            .position(|&f| f == field)
            .map(|n| n as u8)
    }

    /// 본문 필드의 번호(마지막).
    pub fn body(self) -> u8 {
        (self.fields().len() - 1) as u8
    }

    /// 색인 글의 줄(`\n` 으로 나눈 것)마다 필드 번호. 길이는 `text.split('\n').count()` 다(빈 글도 한 줄).
    pub fn line_fields(self, text: &str) -> Vec<u8> {
        let raw: Vec<&str> = text.split('\n').collect();
        match self {
            Self::Single => vec![0; raw.len()],
            Self::FirstLine => {
                let mut out = vec![1; raw.len()];
                out[0] = 0;
                out
            }
            Self::Note => {
                let last = raw.len() - 1;
                let lines: Vec<&str> = raw
                    .iter()
                    .enumerate()
                    .map(|(i, line)| {
                        if i < last {
                            line.strip_suffix('\r').unwrap_or(line)
                        } else {
                            line
                        }
                    })
                    .collect();
                note_fields(&lines)
            }
        }
    }

    /// 색인 글을 필드별 토큰 열로 나눈다. 줄마다 분석해 그 줄의 필드 뒤에 붙이고, 위치는 문서 전체 순번이다(모듈 설명).
    pub fn tokens(self, analyzer: &Analyzer, text: &str) -> Result<FieldTokens> {
        let assigned = self.line_fields(text);
        let mut fields = vec![Vec::new(); self.fields().len()];
        let mut line = Vec::new();
        let mut base: u32 = 0;
        for (raw, &field) in text.split('\n').zip(&assigned) {
            line.clear();
            let slots = analyzer.tokens_into(raw, &mut line)?;
            fields[field as usize].extend(line.drain(..).map(|t| Token {
                text: t.text,
                position: base.wrapping_add(t.position),
            }));
            base = base.wrapping_add(slots);
        }
        Ok(FieldTokens { fields })
    }

    /// layout 지문: 규칙 이름, 판([`FIELD_RULES_REVISION`]), 필드 이름, 고정 탐침 글의 줄 → 필드 배정을 sha256 으로
    /// 해시한다. 각 부분 뒤에 UTF-8 에 나오지 않는 바이트(0xFE)를 넣는다(필드 번호는 0xFE 보다 작다). 분석 지문
    /// ([`Analyzer::fingerprint`])과 같은 방식이다. 분석기와는 무관하다.
    pub fn fingerprint(self) -> [u8; 32] {
        let names: Vec<&str> = self.fields().iter().map(|f| f.name()).collect();
        let parts = [
            "hapax-core-fields".to_owned(),
            format!("revision={FIELD_RULES_REVISION}"),
            format!("layout={}", self.name()),
            format!("fields={}", names.join(",")),
        ];
        let mut hasher = Sha256::new();
        for part in &parts {
            hasher.update(part.as_bytes());
            hasher.update([0xFE]);
        }
        for text in PROBE {
            hasher.update(self.line_fields(text));
            hasher.update([0xFE]);
        }
        hasher.finalize().into()
    }
}

/// 필드별 토큰 열.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldTokens {
    /// 필드 번호마다 토큰 열. 줄 순서이고 위치는 문서 전체 순번이라 필드 안에서 줄지 않는다(M-mixed 는 원형과 첫
    /// 조각이 같은 위치라 엄격히 늘지는 않는다).
    pub fields: Vec<Vec<Token>>,
}

impl FieldTokens {
    /// 필드별 길이(토큰 수). M-mixed 의 원형도 센다(dl 과 같은 셈법). 합이 문서 길이다(I-1).
    pub fn lengths(&self) -> Vec<u32> {
        self.fields.iter().map(|f| f.len() as u32).collect()
    }

    /// 필드 열을 위치 순으로 합친 문서 전체 토큰 열. 위치가 같으면 필드 번호가 작은 쪽이 먼저다. 같은 위치의 토큰
    /// (M-mixed 원형과 첫 조각)은 한 줄 안이라 한 필드에 있고, 필드 안에서는 줄 순서 그대로 둔다.
    ///
    /// I-9 가 성립하면 이 열은 글 전체를 한 번에 분석한 열(단어·위치)과 같다. 필드 색인은 이 열로 문서 블록·위치
    /// 블록을 만든다(분석은 문서마다 한 번, 필드 열이 정본이다).
    pub fn merged(&self) -> Vec<Token> {
        self.order()
            .into_iter()
            .map(|(f, i)| self.fields[f as usize][i].clone())
            .collect()
    }

    /// [`FieldTokens::merged`] 와 같은 열을 토큰을 옮겨 만들고, 토큰마다 필드 번호를 함께 낸다.
    pub fn into_merged(self) -> (Vec<Token>, Vec<u8>) {
        let order = self.order();
        let mut fields: Vec<std::vec::IntoIter<Token>> =
            self.fields.into_iter().map(Vec::into_iter).collect();
        let mut tokens = Vec::with_capacity(order.len());
        let mut numbers = Vec::with_capacity(order.len());
        for (f, _) in order {
            tokens.push(
                fields[f as usize]
                    .next()
                    .expect("순서는 필드마다 앞에서부터"),
            );
            numbers.push(f);
        }
        (tokens, numbers)
    }

    /// 합친 열의 차례: (필드 번호, 필드 안 순번).
    fn order(&self) -> Vec<(u8, usize)> {
        let total: usize = self.fields.iter().map(Vec::len).sum();
        let mut cursors = vec![0usize; self.fields.len()];
        let mut out = Vec::with_capacity(total);
        while out.len() < total {
            let (f, _) = self
                .fields
                .iter()
                .enumerate()
                .filter_map(|(f, tokens)| tokens.get(cursors[f]).map(|t| (f, t.position)))
                .min_by_key(|&(f, position)| (position, f))
                .expect("남은 토큰이 있다");
            out.push((f as u8, cursors[f]));
            cursors[f] += 1;
        }
        out
    }
}

/// 색인 형식(판 2·3)이 받는 필드 수의 상한.
pub const MAX_FIELDS: usize = 4;

/// `note` 의 줄 → 필드. `lines` 는 줄 끝(`\n`, 그 앞의 `\r`)을 뗀 줄이고 하나 이상이다.
fn note_fields(lines: &[&str]) -> Vec<u8> {
    let n = lines.len();
    let mut out = vec![NOTE_BODY; n];
    out[0] = NOTE_TITLE;
    let is_marker = |i: usize| lines[i].trim_end_matches([' ', '\t']) == "---";
    let mut i = 1;
    if n > 1
        && is_marker(1)
        && let Some(close) = (2..n).find(|&j| is_marker(j))
    {
        i = close + 1;
    }
    let mut fence: Option<(char, usize)> = None;
    let mut comment = false;
    let mut h1 = false;
    // 앞 줄이 블록을 끝냈는가(front matter 뒤 처음·빈 줄·헤딩·펜스·주석). 그 뒤의 한 줄 문단만 setext 글 줄이 된다.
    let mut after_block = true;
    while i < n {
        let line = lines[i];
        i += 1;
        if let Some(open) = fence {
            if fence_closes(line, open) {
                fence = None;
                after_block = true;
            }
            continue;
        }
        if comment {
            if line.contains("-->") {
                comment = false;
                after_block = true;
            }
            continue;
        }
        if let Some(closed) = comment_open(line) {
            comment = !closed;
            after_block = true;
            continue;
        }
        if let Some(open) = fence_open(line) {
            fence = Some(open);
            continue;
        }
        if let Some((level, _)) = atx_heading(line) {
            out[i - 1] = if level == 1 && !h1 {
                h1 = true;
                NOTE_TITLE
            } else {
                NOTE_HEADING
            };
            after_block = true;
            continue;
        }
        if after_block && i < n && paragraph_line(line) && setext_underline(lines[i]).is_some() {
            out[i - 1] = NOTE_HEADING;
            out[i] = NOTE_HEADING;
            i += 1; // 밑줄
            after_block = true;
            continue;
        }
        after_block = line.trim().is_empty();
    }
    out
}

/// layout 지문의 탐침. `note` 가 줄 판정 함수에서 쓰는 갈래마다 그 갈래가 배정을 가르는 줄이 있다: front matter
/// (닫힘·안 닫힘·끝 탭), 펜스(백틱·물결, 길이, 들여쓰기, 정보 문자열의 백틱, 닫는 줄 뒤 글), 주석(여러 줄·한 줄·
/// 들여쓰기·줄 중간에서 닫힘), ATX(단계·들여쓰기·`#` 뒤 공백·탭·태그), setext(밑줄 꼴·들여쓰기·끝 공백, 글 줄이 못
/// 되는 인용·목록(표지 뒤 공백·탭)·들여쓴 코드·밑줄 모양, 앞 블록 — 문서 처음·빈 줄·공백만 있는 줄·펜스·주석·ATX·
/// setext), H1 둘, CRLF(끝 줄의 `\r` 포함), 빈 글. 시험
/// `probe_covers_note_branches` 가 배정을 고정한다. 갈래를 끄거나 경계값(들여쓰기·자릿수·단계)을 한 칸 옮기는 변이로
/// 지문이 바뀌는지 확인했다. 탐침에 없는 갈래·경계의 변경은 잡지 못한다. 배정에 영향이 없는 코드(ATX 글 다듬기
/// 등)는 지문에 들지 않는다.
const PROBE: [&str; 20] = [
    "",
    "file",
    "file\n---\ntitle: a\n# in front matter\n--- \n# First\nbody\n## Second\n# Again\n### Third ###",
    "file\n---\nnot closed\n# First",
    "file\n```\n# in fence\n```\n~~~~\n# in tilde\n~~~\n~~~~~\n````\n```\n# still in fence\n````\n# Out",
    "file\n<!--\n# in comment\n-->\n<!-- one line -->\n# Out\n<!-- open\n# hidden",
    "file\n\nText\n===\n\nSub\n---\nPara one\nPara two\n===\n- item\n---",
    "file\n   # three\n    # four\n#tag #other\n\t# tab\n####### seven\n#",
    "file\r\n---\r\nk: v\r\n---\r\n# H1\r\nSetext\r\n---\r\nend\r",
    "file\n## no h1\nbody\nTitle\n=====",
    // 글 줄이 못 되는 것: 인용·목록(`-`·`*`·`+`·`1.`·`1)`, 표지만)·들여쓴 코드·공백만·밑줄 모양. 표지 뒤 공백이 없거나
    // 숫자가 열 자리면 글 줄이다.
    "file\n> q\n===\n\n1. x\n---\n\n1) y\n===\n\n* z\n---\n\n+ w\n---\n\n*\n===\n\n-x\n===\n\n1.x\n===\n\n\
     1234567890. x\n===\n\n    code\n===\n\n   \n===\n\n---\n---",
    // 블록 뒤(공백만 있는 줄·펜스·주석·한 줄 주석·ATX)의 setext, `#` 뒤 탭, 들여쓰기 4칸 주석.
    "file\npara\n   \nT\n===\np\n```\nc\n```\nU\n===\np\n<!--\nc\n-->\nV\n===\np\n<!-- c -->\nW\n===\np\n#\tt\n\
     X\n===\n    <!--\n# y",
    // 펜스: 정보 문자열의 백틱, 닫는 줄 뒤 글, 다른 글자, 들여쓰기 4칸, 두 개짜리.
    "file\n``` a`b\n# x\n```\n``` y\n# in\n~~~\n    ```\n```\n``\n# z\n    ```\n# w",
    // front matter 끝 탭, setext 밑줄의 들여쓰기·끝 공백·섞인 글자.
    "file\n---\t\nk: v\n---\n\nT\n    ===\n\nU\n===  \n\nV\n=-=\n\n# h",
    // 문서 처음과 front matter 바로 뒤도 블록 뒤다.
    "file\nT\n===",
    "file\n---\n---\nT\n===",
    // 목록 표지 뒤 탭, 줄 중간에서 닫히는 주석, setext 바로 뒤 setext, 끝 줄의 `\r`(떼지 않는다).
    "file\n\n-\tx\n===\n<!--\nx -->\n# h\nA\n===\nB\n---\nT\n===\r",
    // 경계값: 숫자 없는 `.`·`)` 는 목록 표지가 아니다.
    "file\n. x\n===\n\n) y\n---",
    // 경계값: 앞 공백이 있는 `---` 는 front matter 경계가 아니다.
    "file\n  ---\n# in\n  ---\n# h",
    // 경계값: 들여쓰기 3칸(펜스 열기·닫기, 주석, setext 글 줄·밑줄), 아홉 자리 순번, 6단계 ATX.
    "file\n   ```\n# a\n   ```\n   <!--\n# b\n   -->\n\n   T\n   ===\n\n123456789. x\n===\n###### six",
];

// ── 줄 판정(CLI snippet 의 헤딩 경로와 같이 쓴다) ─────────────────────────────────────────────

/// ATX 헤딩이면 (단계, 글).
pub fn atx_heading(line: &str) -> Option<(usize, String)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let level = rest.len() - rest.trim_start_matches('#').len();
    if !(1..=6).contains(&level) {
        return None;
    }
    let after = &rest[level..];
    if !(after.is_empty() || after.starts_with(' ') || after.starts_with('\t')) {
        return None;
    }
    let mut title = after.trim_matches(|c| c == ' ' || c == '\t');
    // 닫는 `#` 열: 공백 뒤에 오거나 제목 전체일 때만 뗀다.
    let stripped = title.trim_end_matches('#');
    if stripped.is_empty() {
        title = "";
    } else if stripped.len() < title.len() && stripped.ends_with([' ', '\t']) {
        title = stripped.trim_end_matches([' ', '\t']);
    }
    Some((level, title.to_owned()))
}

/// 코드 펜스 여는 줄이면 (글자, 길이).
pub fn fence_open(line: &str) -> Option<(char, usize)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let c = rest.chars().next()?;
    if c != '`' && c != '~' {
        return None;
    }
    let run = rest.len() - rest.trim_start_matches(c).len();
    if run < 3 {
        return None;
    }
    // 백틱 펜스의 정보 문자열에는 백틱이 없다(CommonMark).
    if c == '`' && rest[run..].contains('`') {
        return None;
    }
    Some((c, run))
}

/// [`fence_open`] 이 연 펜스 `(글자, 길이)` 를 이 줄이 닫는가.
pub fn fence_closes(line: &str, (c, len): (char, usize)) -> bool {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return false;
    }
    let rest = &line[indent..];
    let run = rest.len() - rest.trim_start_matches(c).len();
    run >= len && rest[run..].trim_matches([' ', '\t']).is_empty()
}

/// setext 밑줄(`=` 줄은 1단계, `-` 줄은 2단계)이면 단계. 들여쓰기 3칸까지, 같은 글자만, 끝 공백 허용.
pub fn setext_underline(line: &str) -> Option<usize> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = line[indent..].trim_end_matches([' ', '\t']);
    let c = rest.chars().next()?;
    match c {
        '=' | '-' if rest.chars().all(|x| x == c) => Some(if c == '=' { 1 } else { 2 }),
        _ => None,
    }
}

/// HTML 주석 여는 줄(들여쓰기 3칸까지 `<!--` 로 시작)이면 그 줄 안에서 닫히는가.
pub fn comment_open(line: &str) -> Option<bool> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let rest = line[indent..].strip_prefix("<!--")?;
    (indent <= 3).then(|| rest.contains("-->"))
}

/// setext 헤딩의 글 줄이 될 수 있는 문단 줄인가. 빈 줄, 들여쓴 코드(4칸), ATX 헤딩, 펜스, 밑줄 모양, 인용, 목록
/// 항목, HTML 주석은 아니다.
pub fn paragraph_line(line: &str) -> bool {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if line.trim().is_empty() || indent > 3 {
        return false;
    }
    let rest = &line[indent..];
    if atx_heading(line).is_some()
        || fence_open(line).is_some()
        || setext_underline(line).is_some()
        || comment_open(line).is_some()
        || rest.starts_with('>')
    {
        return false;
    }
    let marker_then_space = |after: &str| after.is_empty() || after.starts_with([' ', '\t']);
    if let Some(after) = rest.strip_prefix(['-', '*', '+'])
        && marker_then_space(after)
    {
        return false;
    }
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if (1..=9).contains(&digits)
        && let Some(after) = rest[digits..].strip_prefix(['.', ')'])
        && marker_then_space(after)
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{Arm, hex};

    /// `note` 배정을 글자로: T(title)·H(heading)·B(body).
    fn note(text: &str) -> String {
        Layout::Note
            .line_fields(text)
            .into_iter()
            .map(|f| match f {
                NOTE_TITLE => 'T',
                NOTE_HEADING => 'H',
                NOTE_BODY => 'B',
                _ => unreachable!(),
            })
            .collect()
    }

    #[test]
    fn field_numbers_end_with_body() {
        assert_eq!(Layout::Note.number(Field::Title), Some(0));
        assert_eq!(Layout::Note.number(Field::Heading), Some(1));
        assert_eq!(Layout::Note.number(Field::Body), Some(2));
        assert_eq!(Layout::FirstLine.number(Field::Title), Some(0));
        assert_eq!(Layout::FirstLine.number(Field::Body), Some(1));
        assert_eq!(Layout::FirstLine.number(Field::Heading), None);
        assert_eq!(Layout::Single.number(Field::Body), Some(0));
        for layout in Layout::ALL {
            assert_eq!(layout.number(Field::Body), Some(layout.body()));
            assert_eq!(Layout::from_name(layout.name()), Some(layout));
        }
        assert_eq!(Layout::from_name("notes"), None);
    }

    #[test]
    fn front_matter_is_body_only_when_closed() {
        // 닫힌 front matter: 경계 줄까지 body, 안의 `# x` 는 헤딩이 아니다.
        assert_eq!(
            note("이름\n---\ntitle: 별칭\n# 안\n---\n# 첫\n본문"),
            "TBBBBTB"
        );
        // 닫는 줄 끝 공백·탭은 허용한다.
        assert_eq!(note("이름\n--- \na\n---\t\n# 첫"), "TBBBT");
        // 닫히지 않으면 front matter 가 아니다: 그 안의 H1 이 첫 H1 이다.
        assert_eq!(note("이름\n---\n열린 채\n# 첫\n본문"), "TBBTB");
        // 1번 줄이 아니면 front matter 가 아니다.
        assert_eq!(note("이름\n\n---\n# 첫\n---"), "TBBTB");
    }

    #[test]
    fn fences_hide_headings() {
        assert_eq!(
            note("이름\n```\n# 안\n```\n~~~\n# 물결\n~~~\n# 밖"),
            "TBBBBBBT"
        );
        // 같은 글자로 같은 길이 이상이어야 닫힌다.
        assert_eq!(note("이름\n````\n```\n# 안\n~~~~\n````\n## 밖"), "TBBBBBH");
        // 들여쓰기 4칸은 펜스가 아니다.
        assert_eq!(note("이름\n    ```\n# 첫"), "TBT");
        // 닫히지 않은 펜스는 끝까지 간다.
        assert_eq!(note("이름\n```rust\n# 안\n## 안"), "TBBB");
    }

    #[test]
    fn html_comments_hide_headings() {
        assert_eq!(
            note("이름\n<!--\n# 안\n-->\n<!-- 한 줄 -->\n# 밖\n<!-- 열림\n## 숨음"),
            "TBBBBTBB"
        );
    }

    #[test]
    fn setext_headings_are_heading() {
        // setext 1단계도 heading 이다(첫 H1 은 ATX 만).
        assert_eq!(note("이름\n제목\n===\n\n둘째\n---\n본문"), "THHBHHB");
        assert_eq!(note("이름\n제목\n===\n# 첫"), "THHT");
        // 두 줄 문단의 둘째 줄은 글 줄이 아니다. 목록 항목도 아니다.
        assert_eq!(note("이름\n\n하나\n둘\n===\n- 항목\n---"), "TBBBBBB");
    }

    #[test]
    fn h1_rules() {
        // H1 이 없으면 title 은 파일 이름 줄뿐이다.
        assert_eq!(note("이름\n## 둘\n본문\n### 셋"), "THBH");
        // H1 이 둘 이상이면 첫째만 title, 나머지는 heading.
        assert_eq!(note("이름\n# 하나\n본문\n# 둘\n# 셋"), "TTBHH");
        // 들여쓰기 3칸까지 ATX, 4칸은 아니다. `#` 뒤 공백이 없으면(태그) 헤딩이 아니다.
        assert_eq!(
            note("이름\n    # 넷\n   # 셋\n#태그 #다른\n\t# 탭"),
            "TBTBB"
        );
        // 글 없는 `#` 도 ATX 1단계다. 일곱 개는 아니다.
        assert_eq!(note("이름\n####### 일곱\n#\n# 둘"), "TBTH");
        // 첫 H1 이 파일 이름과 같아도 둘 다 title 이다.
        assert_eq!(note("같음\n# 같음"), "TT");
    }

    #[test]
    fn empty_and_name_only() {
        assert_eq!(note(""), "T");
        assert_eq!(note("이름"), "T");
        assert_eq!(note("이름\n"), "TB");
        // 0번 줄은 모양과 상관없이 title 이다.
        assert_eq!(note("# 이름\n---\n---"), "TBB");
    }

    #[test]
    fn crlf_is_a_line_end_like_snippet() {
        assert_eq!(note("이름\r\n---\r\na: b\r\n---\r\n# 첫\r\n본문"), "TBBBTB");
        assert_eq!(note("이름\r\n글\r\n===\r\n"), "THHB");
        // 마지막 줄의 `\r` 은 줄 끝이 아니다(snippet 과 같다): 닫는 줄로 보지 않는다.
        assert_eq!(note("이름\n---\n# 안\n---\r"), "TBTB");
    }

    #[test]
    fn first_line_and_single() {
        assert_eq!(Layout::FirstLine.line_fields("제목\n# a\n본문"), [0, 1, 1]);
        assert_eq!(Layout::FirstLine.line_fields("제목"), [0]);
        assert_eq!(Layout::FirstLine.line_fields(""), [0]);
        assert_eq!(Layout::FirstLine.line_fields("제목\n"), [0, 1]);
        assert_eq!(Layout::Single.line_fields("제목\n# a\n본문"), [0, 0, 0]);
        assert_eq!(Layout::Single.line_fields(""), [0]);
    }

    fn pairs(tokens: &[Token]) -> Vec<(&str, u32)> {
        tokens
            .iter()
            .map(|t| (t.text.as_str(), t.position))
            .collect()
    }

    #[test]
    fn field_tokens_keep_document_positions() {
        let ws = Analyzer::new(Arm::Ws).unwrap();
        let text = "이름 A\n# 머리\n본문 b\n## 둘째 c";
        let note = Layout::Note.tokens(&ws, text).unwrap();
        assert_eq!(pairs(&note.fields[0]), [("이름", 0), ("a", 1), ("머리", 2)]);
        assert_eq!(pairs(&note.fields[1]), [("둘째", 5), ("c", 6)]);
        assert_eq!(pairs(&note.fields[2]), [("본문", 3), ("b", 4)]);
        assert_eq!(note.lengths(), [3, 2, 2]);
        let first = Layout::FirstLine.tokens(&ws, text).unwrap();
        assert_eq!(first.lengths(), [2, 5]);
        let single = Layout::Single.tokens(&ws, text).unwrap();
        assert_eq!(single.fields, [ws.tokens(text).unwrap()]);
    }

    /// 줄 끝의 버린 긴 토큰(ws·G 는 40바이트 이상)도 위치 한 칸을 차지한다. 그 칸만큼 다음 줄을 민다.
    #[test]
    fn dropped_tokens_at_line_end_still_shift_positions() {
        let long = "a".repeat(40);
        let text = format!("x {long}\ny\n{long}\nz");
        for arm in [Arm::Ws, Arm::G] {
            let analyzer = Analyzer::new(arm).unwrap();
            let single = Layout::Single.tokens(&analyzer, &text).unwrap();
            assert_eq!(pairs(&single.fields[0]), [("x", 0), ("y", 2), ("z", 4)]);
            assert_eq!(single.fields[0], analyzer.tokens(&text).unwrap());
        }
    }

    /// 규칙(줄 → 필드 배정)이나 이름이 바뀌면 이 값이 바뀐다. 그때는 [`FIELD_RULES_REVISION`] 을 올린다.
    #[test]
    fn fingerprints_are_pinned() {
        let got: Vec<(&str, String)> = Layout::ALL
            .iter()
            .map(|l| (l.name(), hex(&l.fingerprint())))
            .collect();
        let pinned: Vec<(&str, String)> = PINNED
            .iter()
            .map(|&(name, hash)| (name, hash.to_owned()))
            .collect();
        assert_eq!(got, pinned);
    }

    const PINNED: [(&str, &str); 3] = [
        (
            "single",
            "bc7aaf7a637c1374a7e1df2990fa8e10cb0be792a82255c5d0866f0375564952",
        ),
        (
            "first-line",
            "88c21b7c7c7985e6fc249817244424377e26e40757d6f1e260ad6177c0cab359",
        ),
        (
            "note",
            "0884769030af12d5b00cfbbc635c09176e71202695940bcd18988c53f9257e66",
        ),
    ];

    /// 탐침의 `note` 배정. 갈래 하나를 바꾸면 이 값과 지문이 같이 바뀐다(변이로 확인한 갈래는 [`PROBE`] 설명).
    #[test]
    fn probe_covers_note_branches() {
        let all: String = PROBE.iter().map(|t| note(t)).collect::<Vec<_>>().join("|");
        assert_eq!(
            all,
            "T|T|TBBBBTBHHH|TBBT|TBBBBBBBBBBBT|TBBBBTBB|TBHHBHHBBBBB|TTBBBBH|TBBBTHHB|THBBB|\
             TBBBBBBBBBBBBBBBBBBHHBHHBHHBBBBBBBBB|TBBHHBBBBHHBBBBHHBBHHBTHHBH|TBTBBBBBBBHBH|TBBBBBBBHHBBBBT|THH|TBBHH|TBBBBBTHHHHBB|THHBHH|TBTBH|TBBBBBBBHHBBBH"
        );
    }
}
