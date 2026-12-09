//! hit 의 snippet 창과 헤딩 경로. 지금 디스크의 원본 파일에서 만든다.
//!
//! # 줄
//!
//! 파일을 줄로 나눈다. 맨 앞 BOM(`EF BB BF`)은 어느 줄에도 들지 않는다. 줄 끝은 `\n` 이고, 그 앞의 `\r` 하나는
//! 줄 끝(CRLF)으로 본다. 마지막 줄에 개행이 없어도 한 줄이다. 파일이 `\n` 으로 끝나면 그 뒤에 빈 줄을 세지 않는다.
//! 줄 번호는 1부터다.
//!
//! # 창
//!
//! 창은 비밀 줄([`crate::secret`])이 아닌 이어진 줄들이고, 원본 바이트 `[s, e)` 를 그대로 잘라 낸 글이
//! snippet 이다(가운데 줄 끝 `\n`·`\r\n` 도 들어간다). 글자(char) 수가 [`MAX_CHARS`] 이하여야 한다.
//!
//! - 점수: 창을 줄마다 같은 분석기로 분석했을 때 들어 있는 **서로 다른 질의 단어의 idf 합**.
//! - 고르기: 점수가 가장 큰 창, 동점이면 앞쪽 창.
//! - 후보: 일치하는 줄에서 시작해 [`MAX_CHARS`] 안에서 아래로 가장 길게 늘인 창. 일치하지 않는 줄로 시작하는 창은
//!   그 첫 일치 줄에서 시작하는 창과 점수가 같고 더 늘일 수도 있으므로 후보에서 빼도 최고 점수는 같다. 이렇게 하면
//!   창이 첫 일치 줄에서 시작하고, 헤딩 경로도 그 줄의 것이 된다.
//! - [`MAX_CHARS`] 를 넘는 한 줄은 첫 일치 단어 주변 [`MAX_CHARS`] 글자(`…` 포함)로 자르고 자른 쪽에 `…` 를
//!   붙인다. `byte_range` 는 `…` 를 뺀 부분이다. 점수는 잘라 낸 부분으로 다시 잰다.
//! - 일치하는 줄이 없으면(파일 이름에서만 맞은 경우) 비밀이 아닌 첫 줄부터 본문 첫 창을 낸다.
//! - 비밀이 아닌 줄이 없으면(빈 파일 등) snippet 은 빈 문자열이고 범위는 없다.
//!
//! # 헤딩 경로
//!
//! 창 시작 줄과 그 위에 있는 헤딩의 스택이다.
//!
//! - ATX 헤딩: `#`–`######`, 들여쓰기 3칸까지, `#` 뒤에 공백·탭이나 줄 끝.
//! - setext 헤딩: 한 줄 문단(앞이 문서 처음·빈 줄·헤딩·펜스·주석) 바로 아래 `=` 줄(1단계)이나 `-` 줄(2단계).
//!   목록 항목·인용·들여쓴 코드 줄은 글 줄이 아니다.
//! - 헤딩이 아닌 곳: 코드 펜스(``` · ~~~, 3개 이상, 들여쓰기 3칸까지, 같은 글자로 같은 길이 이상이어야 닫힌다) 안,
//!   HTML 주석(`<!--` 로 시작하는 줄부터 `-->` 가 든 줄까지) 안, YAML frontmatter(첫 줄 `---` 부터 다음 `---` 까지,
//!   닫히지 않으면 frontmatter 가 아니다). frontmatter 의 닫는 `---` 는 setext 밑줄이 아니다.
//! - 비밀 줄은 헤딩으로 쓰지 않는다(경로로 새어 나가지 않게).
//! - 헤딩 글 하나는 200자, 경로 전체는 1 KiB(UTF-8)로 자르고 자른 끝에 `…` 를 붙인다.
//!
//! # 비밀 줄
//!
//! 판정은 [`crate::secret::flags`] 를 (파일 이름 줄 + 파일 줄들)에 건 것이다. 색인 글과 같은 줄 목록이라, 색인에서
//! 빠진 줄과 snippet 에서 빠진 줄이 같다.

use std::collections::HashMap;

use anyhow::Result;
use hapax_core::analysis::{Analyzer, Arm};

use crate::secret;

/// snippet 글자 수 상한(`…` 포함).
pub const MAX_CHARS: usize = 320;
pub const ELLIPSIS: char = '…';

/// 질의 단어(중복 없이, 처음 나온 순서)와 idf.
#[derive(Debug, Clone)]
pub struct Terms {
    idf: Vec<f64>,
    index: HashMap<String, usize>,
}

impl Terms {
    pub fn new(terms: impl IntoIterator<Item = (String, f64)>) -> Self {
        let mut idf = Vec::new();
        let mut index = HashMap::new();
        for (term, value) in terms {
            if let std::collections::hash_map::Entry::Vacant(slot) = index.entry(term) {
                slot.insert(idf.len());
                idf.push(value);
            }
        }
        Self { idf, index }
    }

    fn words(&self) -> usize {
        self.idf.len().div_ceil(64).max(1)
    }

    /// 글에 든 질의 단어 집합(비트).
    fn matches(&self, analyzer: &Analyzer, text: &str) -> Result<Bits> {
        let mut bits = Bits(vec![0; self.words()]);
        for term in analyzer.terms(text)? {
            if let Some(&i) = self.index.get(&term) {
                bits.set(i);
            }
        }
        Ok(bits)
    }

    /// 집합의 idf 합. 단어 순서로 더해 같은 집합은 같은 값이다.
    fn score(&self, bits: &Bits) -> f64 {
        let mut total = 0.0;
        for (i, idf) in self.idf.iter().enumerate() {
            if bits.get(i) {
                total += idf;
            }
        }
        total
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Bits(Vec<u64>);

impl Bits {
    fn set(&mut self, i: usize) {
        self.0[i / 64] |= 1 << (i % 64);
    }
    fn get(&self, i: usize) -> bool {
        self.0[i / 64] >> (i % 64) & 1 == 1
    }
    fn any(&self) -> bool {
        self.0.iter().any(|&w| w != 0)
    }
    fn union(&mut self, other: &Bits) {
        for (a, b) in self.0.iter_mut().zip(&other.0) {
            *a |= b;
        }
    }
}

/// 원본 파일의 줄 하나.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    /// 내용 시작 바이트.
    pub start: usize,
    /// 내용 끝 바이트(줄 끝 문자 제외).
    pub end: usize,
    /// 줄 끝 문자 바이트 수: 0(마지막 줄, 개행 없음), 1(`\n`), 2(`\r\n`). 모두 ASCII 라 글자 수와 같다.
    pub newline: usize,
}

/// 줄로 나눈다(BOM 제외, CRLF 처리).
pub fn lines(text: &str) -> Vec<Line> {
    let bytes = text.as_bytes();
    let mut start = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let mut out = Vec::new();
    while start < bytes.len() {
        let line = match bytes[start..].iter().position(|&b| b == b'\n') {
            Some(at) => {
                let nl = start + at;
                if nl > start && bytes[nl - 1] == b'\r' {
                    Line {
                        start,
                        end: nl - 1,
                        newline: 2,
                    }
                } else {
                    Line {
                        start,
                        end: nl,
                        newline: 1,
                    }
                }
            }
            None => Line {
                start,
                end: bytes.len(),
                newline: 0,
            },
        };
        start = line.end + line.newline;
        out.push(line);
    }
    out
}

/// 만든 snippet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    pub text: String,
    /// 원본 파일 바이트 `[s, e)`(`…` 제외).
    pub byte_range: Option<(usize, usize)>,
    /// 1부터 세는 닫힌 줄 범위.
    pub line_range: Option<(usize, usize)>,
    pub heading_path: Vec<String>,
}

impl Snippet {
    pub fn empty() -> Self {
        Self {
            text: String::new(),
            byte_range: None,
            line_range: None,
            heading_path: Vec::new(),
        }
    }
}

/// 고른 창.
struct Window {
    first: usize,
    last: usize,
    start: usize,
    end: usize,
    left_cut: bool,
    right_cut: bool,
}

/// 파일 줄마다 비밀인가. `title` 은 색인 글 첫 줄(파일 이름, 확장자 뺀 것)로, 첫 본문 줄의 문맥이 된다.
pub fn secret_lines(text: &str, title: &str, lines: &[Line]) -> Vec<bool> {
    let mut all = Vec::with_capacity(lines.len() + 1);
    all.push(title);
    all.extend(lines.iter().map(|l| &text[l.start..l.end]));
    let mut flags = secret::flags(&all);
    flags.remove(0);
    flags
}

/// 파일 글 `text` 에서 질의 단어 `terms` 의 snippet 을 만든다. `title` 은 [`secret_lines`] 를 보라.
pub fn make(text: &str, title: &str, analyzer: &Analyzer, terms: &Terms) -> Result<Snippet> {
    let lines = lines(text);
    let content = |l: &Line| &text[l.start..l.end];
    let secret = secret_lines(text, title, &lines);
    let chars: Vec<usize> = lines.iter().map(|l| content(l).chars().count()).collect();
    let mut bits = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        bits.push(if secret[i] {
            Bits(vec![0; terms.words()])
        } else {
            terms.matches(analyzer, content(line))?
        });
    }

    // 줄 i 에서 시작해 MAX_CHARS 안에서 가장 길게 늘인 창(i 는 MAX_CHARS 이하, 비밀 아님).
    let extend = |i: usize| -> (usize, Bits) {
        let mut total = chars[i];
        let mut j = i;
        let mut set = bits[i].clone();
        while j + 1 < lines.len() && !secret[j + 1] {
            let add = lines[j].newline + chars[j + 1];
            if total + add > MAX_CHARS {
                break;
            }
            total += add;
            j += 1;
            set.union(&bits[j]);
        }
        (j, set)
    };

    let mut best: Option<(f64, Window)> = None;
    for i in 0..lines.len() {
        if secret[i] || !bits[i].any() {
            continue;
        }
        let (score, window) = if chars[i] > MAX_CHARS {
            let line = content(&lines[i]);
            let center = first_match(analyzer, terms, line)?;
            let (from, to, left_cut, right_cut) = cut(line, center);
            let piece = terms.matches(analyzer, &line[from..to])?;
            (
                terms.score(&piece),
                Window {
                    first: i,
                    last: i,
                    start: lines[i].start + from,
                    end: lines[i].start + to,
                    left_cut,
                    right_cut,
                },
            )
        } else {
            let (j, set) = extend(i);
            (
                terms.score(&set),
                Window {
                    first: i,
                    last: j,
                    start: lines[i].start,
                    end: lines[j].end,
                    left_cut: false,
                    right_cut: false,
                },
            )
        };
        if best.as_ref().is_none_or(|(top, _)| score > *top) {
            best = Some((score, window));
        }
    }

    let window = match best {
        Some((_, window)) => window,
        None => {
            // 일치하는 줄이 없다: 비밀이 아닌 첫 줄부터 본문 첫 창.
            let Some(i) = (0..lines.len()).find(|&i| !secret[i]) else {
                return Ok(Snippet::empty());
            };
            if chars[i] > MAX_CHARS {
                let line = content(&lines[i]);
                let (from, to, left_cut, right_cut) = cut(line, None);
                Window {
                    first: i,
                    last: i,
                    start: lines[i].start + from,
                    end: lines[i].start + to,
                    left_cut,
                    right_cut,
                }
            } else {
                let (j, _) = extend(i);
                Window {
                    first: i,
                    last: j,
                    start: lines[i].start,
                    end: lines[j].end,
                    left_cut: false,
                    right_cut: false,
                }
            }
        }
    };
    let mut snippet = String::new();
    if window.left_cut {
        snippet.push(ELLIPSIS);
    }
    snippet.push_str(&text[window.start..window.end]);
    if window.right_cut {
        snippet.push(ELLIPSIS);
    }
    Ok(Snippet {
        text: snippet,
        byte_range: Some((window.start, window.end)),
        line_range: Some((window.first + 1, window.last + 1)),
        heading_path: heading_path(text, &lines, &secret, window.first),
    })
}

/// 긴 줄에서 질의 단어가 처음 나오는 조각의 바이트 범위. ws 는 토큰 경계(영숫자가 아닌 글자)로, M 은 공백으로
/// 자른 조각을 하나씩 분석한다(M 은 문맥 없이 분석하므로 근사다). 찾지 못하면 `None`.
fn first_match(analyzer: &Analyzer, terms: &Terms, line: &str) -> Result<Option<(usize, usize)>> {
    // G·M-mixed 는 CLI 에 열려 있지 않다(W4). 열면 G 는 ws 처럼, M-mixed 는 M 처럼 자른다.
    let boundary: fn(char) -> bool = match analyzer.arm() {
        Arm::Ws | Arm::G => |c| !c.is_alphanumeric(),
        Arm::M | Arm::MMixed => char::is_whitespace,
    };
    let mut start: Option<usize> = None;
    let pieces = line
        .char_indices()
        .map(|(at, c)| (at, Some(c)))
        .chain(std::iter::once((line.len(), None)));
    for (at, c) in pieces {
        match c {
            Some(c) if !boundary(c) => {
                start.get_or_insert(at);
            }
            _ => {
                if let Some(from) = start.take()
                    && terms.matches(analyzer, &line[from..at])?.any()
                {
                    return Ok(Some((from, at)));
                }
            }
        }
    }
    Ok(None)
}

/// [`MAX_CHARS`] 를 넘는 줄을 `center`(바이트 범위) 주변 [`MAX_CHARS`] 글자(`…` 포함)로 자른다.
/// (시작 바이트, 끝 바이트, 왼쪽을 잘랐나, 오른쪽을 잘랐나). `center` 가 없으면 줄 처음부터 자른다.
fn cut(line: &str, center: Option<(usize, usize)>) -> (usize, usize, bool, bool) {
    let offsets: Vec<usize> = line
        .char_indices()
        .map(|(at, _)| at)
        .chain(std::iter::once(line.len()))
        .collect();
    let total = offsets.len() - 1;
    debug_assert!(total > MAX_CHARS);
    let char_at = |byte: usize| offsets.partition_point(|&o| o < byte);
    let (from, to) = match center {
        None => (0, MAX_CHARS - 1),
        Some((start, end)) => {
            let (ms, me) = (char_at(start), char_at(end));
            let budget = MAX_CHARS - 2; // 양쪽을 자르면 `…` 두 개
            let slack = budget.saturating_sub(me - ms);
            let from = ms.saturating_sub(slack / 2);
            if from == 0 {
                (0, MAX_CHARS - 1)
            } else if from + budget >= total {
                (total - (MAX_CHARS - 1), total)
            } else {
                (from, from + budget)
            }
        }
    };
    (offsets[from], offsets[to], from > 0, to < total)
}

/// ATX 헤딩이면 (단계, 글).
fn atx_heading(line: &str) -> Option<(usize, String)> {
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
fn fence_open(line: &str) -> Option<(char, usize)> {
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

fn fence_closes(line: &str, (c, len): (char, usize)) -> bool {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return false;
    }
    let rest = &line[indent..];
    let run = rest.len() - rest.trim_start_matches(c).len();
    run >= len && rest[run..].trim_matches([' ', '\t']).is_empty()
}

/// setext 밑줄(`=` 줄은 1단계, `-` 줄은 2단계)이면 단계. 들여쓰기 3칸까지, 같은 글자만, 끝 공백 허용.
fn setext_underline(line: &str) -> Option<usize> {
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
fn comment_open(line: &str) -> Option<bool> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let rest = line[indent..].strip_prefix("<!--")?;
    (indent <= 3).then(|| rest.contains("-->"))
}

/// setext 헤딩의 글 줄이 될 수 있는 문단 줄인가. 빈 줄, 들여쓴 코드(4칸), ATX 헤딩, 펜스, 밑줄 모양, 인용, 목록
/// 항목, HTML 주석은 아니다.
fn paragraph_line(line: &str) -> bool {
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

/// 헤딩 글 하나의 글자(char) 상한(`…` 포함).
pub const MAX_HEADING_CHARS: usize = 200;
/// 헤딩 경로 전체의 바이트(UTF-8) 상한(`…` 포함).
pub const MAX_HEADING_PATH_BYTES: usize = 1024;

/// 헤딩 글마다 [`MAX_HEADING_CHARS`] 로, 경로 전체를 [`MAX_HEADING_PATH_BYTES`] 로 자른다. 자른 끝에는 `…` 를 붙인다.
/// 경로 상한에 걸리면 그 헤딩을 남은 바이트에 맞춰 자르고 그 아래 헤딩은 버린다. 그래서 아주 긴 헤딩 하나가 응답
/// 상한(64 KiB)을 넘겨 hit 를 모두 밀어내는 일이 없다.
fn cap_headings(titles: Vec<String>) -> Vec<String> {
    let clip = |text: &str, fits: &dyn Fn(usize, usize) -> bool| -> String {
        let mut out = String::new();
        for (n, c) in text.chars().enumerate() {
            if !fits(n + 1, out.len() + c.len_utf8()) {
                break;
            }
            out.push(c);
        }
        out.push(ELLIPSIS);
        out
    };
    let mut out = Vec::with_capacity(titles.len());
    let mut room = MAX_HEADING_PATH_BYTES;
    for title in titles {
        let title = if title.chars().count() > MAX_HEADING_CHARS {
            clip(&title, &|chars, _| chars < MAX_HEADING_CHARS)
        } else {
            title
        };
        if title.len() <= room {
            room -= title.len();
            out.push(title);
            continue;
        }
        if room >= ELLIPSIS.len_utf8() {
            let budget = room - ELLIPSIS.len_utf8();
            out.push(clip(&title, &|_, bytes| bytes <= budget));
        }
        break;
    }
    out
}

/// `first`(0부터) 줄과 그 위의 헤딩 스택. 글은 [`cap_headings`] 로 자른다.
///
/// - ATX 헤딩과 setext 헤딩(빈 줄·문서 처음·헤딩·펜스·주석 뒤의 한 줄 문단 + `=`·`-` 밑줄)을 본다.
/// - 코드 펜스 안, HTML 주석(`<!--` 로 시작하는 줄부터 `-->` 가 있는 줄까지) 안, frontmatter 는 보지 않는다.
///   frontmatter 의 닫는 `---` 는 밑줄이 아니다.
/// - 비밀 줄인 헤딩(setext 면 글 줄)은 넣지 않는다.
fn heading_path(text: &str, lines: &[Line], secret: &[bool], first: usize) -> Vec<String> {
    let content = |i: usize| &text[lines[i].start..lines[i].end];
    let is_marker = |i: usize| content(i).trim_end_matches([' ', '\t']) == "---";
    let mut i = 0;
    if !lines.is_empty()
        && is_marker(0)
        && let Some(close) = (1..lines.len()).find(|&j| is_marker(j))
    {
        i = close + 1;
    }
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut push = |level: usize, title: String| {
        while stack.last().is_some_and(|(top, _)| *top >= level) {
            stack.pop();
        }
        stack.push((level, title));
    };
    let mut fence: Option<(char, usize)> = None;
    let mut comment = false;
    // 앞 줄이 블록을 끝냈는가(문서 처음·빈 줄·헤딩·펜스·주석). 그 뒤의 한 줄 문단만 setext 글 줄이 된다.
    let mut after_block = true;
    while i <= first && i < lines.len() {
        let line = content(i);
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
        if let Some((level, title)) = atx_heading(line) {
            if !secret[i - 1] {
                push(level, title);
            }
            after_block = true;
            continue;
        }
        if after_block
            && i < lines.len()
            && paragraph_line(line)
            && let Some(level) = setext_underline(content(i))
        {
            if !secret[i - 1] {
                push(level, line.trim_matches([' ', '\t']).to_owned());
            }
            i += 1; // 밑줄
            after_block = true;
            continue;
        }
        after_block = line.trim().is_empty();
    }
    cap_headings(stack.into_iter().map(|(_, title)| title).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> Analyzer {
        Analyzer::new(Arm::Ws).unwrap()
    }

    /// 파일 이름 줄 "t" 로 만든다.
    fn make_t(text: &str, analyzer: &Analyzer, terms: &Terms) -> Result<Snippet> {
        make(text, "t", analyzer, terms)
    }

    fn terms(words: &[(&str, f64)]) -> Terms {
        Terms::new(words.iter().map(|(t, idf)| ((*t).to_owned(), *idf)))
    }

    /// snippet 이 원본 바이트 범위와 같고 줄 범위가 그 바이트를 덮는지.
    fn check_ranges(text: &str, snippet: &Snippet) {
        let Some((s, e)) = snippet.byte_range else {
            assert!(snippet.text.is_empty() && snippet.line_range.is_none());
            return;
        };
        let inner = snippet.text.strip_prefix(ELLIPSIS).unwrap_or(&snippet.text);
        let inner = inner.strip_suffix(ELLIPSIS).unwrap_or(inner);
        assert_eq!(&text[s..e], inner);
        assert!(snippet.text.chars().count() <= MAX_CHARS);
        let lines = lines(text);
        let (a, b) = snippet.line_range.unwrap();
        assert!(lines[a - 1].start <= s && e <= lines[b - 1].end, "{a}-{b}");
    }

    #[test]
    fn lines_handle_bom_crlf_and_missing_last_newline() {
        let text = "\u{feff}a\r\nb\n\nc";
        let got = lines(text);
        let parts: Vec<&str> = got.iter().map(|l| &text[l.start..l.end]).collect();
        assert_eq!(parts, ["a", "b", "", "c"]);
        assert_eq!(got[0].newline, 2);
        assert_eq!(got[3].newline, 0);
        assert!(lines("").is_empty());
        assert!(lines("\u{feff}").is_empty());
        assert_eq!(lines("x\n").len(), 1);
        assert_eq!(lines("\n").len(), 1);
    }

    #[test]
    fn picks_the_window_with_the_most_idf_and_the_earliest_on_ties() {
        let text = "intro\nrust only\nfiller\nbm25 and rust here\nrust only again\n";
        let t = terms(&[("rust", 1.0), ("bm25", 2.0)]);
        let s = make_t(text, &ws(), &t).unwrap();
        // 두 단어를 다 담는 창 가운데 맨 앞은 둘째 줄에서 시작한다(320자 안에 넷째 줄까지 든다).
        assert_eq!(s.line_range, Some((2, 5)));
        check_ranges(text, &s);
        // 상한을 넘는 줄은 혼자 창이 되고, 잘라 낸 부분으로 점수를 다시 잰다.
        let long = format!("{}\nbm25 rust\n", "rust ".repeat(70));
        let s = make_t(&long, &ws(), &t).unwrap();
        assert_eq!(s.line_range, Some((2, 2)));
        check_ranges(&long, &s);
    }

    #[test]
    fn no_match_gives_the_first_window() {
        let text = "첫 줄\n둘째 줄\n";
        let s = make_t(text, &ws(), &terms(&[("없는말", 1.0)])).unwrap();
        assert_eq!(s.text, "첫 줄\n둘째 줄");
        assert_eq!(s.line_range, Some((1, 2)));
        check_ranges(text, &s);
    }

    #[test]
    fn long_lines_are_cut_around_the_first_match() {
        let line = format!("{} needle {}", "a".repeat(400) + " ", "b ".repeat(300));
        let s = make_t(&line, &ws(), &terms(&[("needle", 1.0)])).unwrap();
        assert!(s.text.starts_with(ELLIPSIS) && s.text.ends_with(ELLIPSIS));
        assert!(s.text.contains("needle"));
        assert_eq!(s.text.chars().count(), MAX_CHARS);
        check_ranges(&line, &s);
        // 줄 처음 가까이에서 맞으면 왼쪽은 자르지 않는다.
        let early = format!("needle {}", "c ".repeat(400));
        let s = make_t(&early, &ws(), &terms(&[("needle", 1.0)])).unwrap();
        assert!(s.text.starts_with("needle") && s.text.ends_with(ELLIPSIS));
        assert_eq!(s.text.chars().count(), MAX_CHARS);
        check_ranges(&early, &s);
        // 줄 끝 가까이에서 맞으면 오른쪽은 자르지 않는다.
        let late = format!("{}needle", "d ".repeat(400));
        let s = make_t(&late, &ws(), &terms(&[("needle", 1.0)])).unwrap();
        assert!(s.text.starts_with(ELLIPSIS) && s.text.ends_with("needle"));
        check_ranges(&late, &s);
    }

    #[test]
    fn secret_lines_never_appear() {
        let secret = "password: Xy7pQ2rT9vW4zK8mN3bL rust";
        let text = format!("rust 앞\n{secret}\nrust 뒤\n# {secret}\n본문");
        let t = terms(&[("rust", 1.0), ("password", 5.0)]);
        let s = make_t(&text, &ws(), &t).unwrap();
        assert!(!s.text.contains("Xy7pQ2rT9vW4zK8mN3bL"), "{s:?}");
        assert!(
            s.heading_path
                .iter()
                .all(|h| !h.contains("Xy7pQ2rT9vW4zK8mN3bL"))
        );
        check_ranges(&text, &s);
        let only = format!("{secret}\n{secret}");
        assert_eq!(make_t(&only, &ws(), &t).unwrap(), Snippet::empty());
    }

    /// 문맥으로 잡는 비밀 줄(라벨 아래 값, 펜스 안 값, URL 인코딩 Bearer, 따옴표 값, 문장 안 무작위 값)은
    /// 창에도 헤딩에도 없다. 값은 합성이다(무작위 값은 고정 시드).
    #[test]
    fn context_secret_lines_never_appear() {
        let value = "qwertzuiopasdfghjklyxcvbnm";
        let mixed = crate::secret::test_value(1, 24);
        let mixed = mixed.as_str();
        let text = format!(
            "# 접속\nrust 앞\nAPI token:\n{value}\nrust 뒤\n접속 토큰:\n\n```\n{value}\n```\n\
             rust curl -H Authorization%3A%20Bearer%20{mixed}\n\"{mixed}\"\n## {mixed}\n\
             rust 문장 안 {mixed} 값\nrust 끝\n"
        );
        let t = terms(&[("rust", 1.0), ("token", 3.0)]);
        let s = make_t(&text, &ws(), &t).unwrap();
        for needle in [value, mixed] {
            assert!(!s.text.contains(needle), "{s:?}");
            assert!(s.heading_path.iter().all(|h| !h.contains(needle)), "{s:?}");
        }
        check_ranges(&text, &s);
        // 끝 줄을 고르는 질의라도 그 위 헤딩(값)은 경로에 없다.
        let s = make_t(&text, &ws(), &terms(&[("끝", 1.0)])).unwrap();
        assert_eq!(s.heading_path, ["접속"]);
        // 파일 이름 줄이 라벨이면 첫 본문 줄의 값이 빠진다(색인 글과 같은 문맥).
        let s = make(
            &format!("{value}\n본문"),
            "api token",
            &ws(),
            &terms(&[("본문", 1.0)]),
        )
        .unwrap();
        assert_eq!(s.text, "본문");
    }

    #[test]
    fn crlf_and_bom_ranges_slice_the_original() {
        let text = "\u{feff}# 제목\r\n\r\n본문 rust 줄\r\n다음 줄";
        let s = make_t(text, &ws(), &terms(&[("rust", 1.0)])).unwrap();
        assert_eq!(s.text, "본문 rust 줄\r\n다음 줄");
        assert_eq!(s.line_range, Some((3, 4)));
        assert_eq!(s.heading_path, ["제목"]);
        check_ranges(text, &s);
        assert_eq!(
            make_t("", &ws(), &terms(&[("x", 1.0)])).unwrap(),
            Snippet::empty()
        );
    }

    #[test]
    fn headings_follow_nesting_fences_and_frontmatter() {
        let text = "---\ntitle: x\n# 가짜\n---\n# A\n## B\n```\n# 코드 안\n```\n### C\n## D\n~~~~\n## 펜스\n~~~~~\n본문 target\n";
        let lines = lines(text);
        let secret = vec![false; lines.len()];
        let at = |line: usize| heading_path(text, &lines, &secret, line - 1);
        assert!(at(3).is_empty(), "frontmatter 안");
        assert_eq!(at(5), ["A"]);
        assert_eq!(at(8), ["A", "B"]);
        assert_eq!(at(10), ["A", "B", "C"]);
        assert_eq!(at(15), ["A", "D"]);
        let s = make_t(text, &ws(), &terms(&[("target", 1.0)])).unwrap();
        assert_eq!(s.heading_path, ["A", "D"]);
        // 닫히지 않은 frontmatter 는 frontmatter 가 아니다.
        let open = "---\n# 진짜\n본문";
        let open_lines = super::lines(open);
        assert_eq!(heading_path(open, &open_lines, &[false; 3], 2), ["진짜"]);
        // 헤딩 없는 파일.
        let plain = "그냥 본문\n둘째 줄";
        assert!(
            make_t(plain, &ws(), &terms(&[("둘째", 1.0)]))
                .unwrap()
                .heading_path
                .is_empty()
        );
    }

    fn path_at(text: &str, line: usize) -> Vec<String> {
        let lines = lines(text);
        let secret = vec![false; lines.len()];
        heading_path(text, &lines, &secret, line - 1)
    }

    #[test]
    fn setext_headings() {
        assert_eq!(path_at("제목\n===\n본문", 3), ["제목"]);
        assert_eq!(
            path_at("제목\n===\n본문", 1),
            ["제목"],
            "창이 글 줄에서 시작"
        );
        assert_eq!(path_at("A\n===\n\nB\n---\n본문\n\nC\n=\n끝", 6), ["A", "B"]);
        assert_eq!(path_at("A\n===\n\nB\n---\n본문\n\nC\n=\n끝", 10), ["C"]);
        assert_eq!(path_at("# A\n하위\n--- \n본문", 4), ["A", "하위"]);
        assert_eq!(
            path_at("  들여쓴 제목  \n   ====\n본문", 3),
            ["들여쓴 제목"]
        );
        // 여러 줄 문단, 목록, 인용, 들여쓴 코드, 빈 줄 뒤 `---`(구분선)는 헤딩이 아니다.
        assert!(path_at("문단 첫 줄\n둘째 줄\n---\n본문", 4).is_empty());
        assert!(path_at("- 목록\n---\n본문", 3).is_empty());
        assert!(path_at("1. 목록\n===\n본문", 3).is_empty());
        assert!(path_at("> 인용\n---\n본문", 3).is_empty());
        assert!(path_at("    코드\n---\n본문", 3).is_empty());
        assert!(path_at("본문\n\n---\n끝", 4).is_empty());
        assert!(path_at("제목\n= =\n본문", 3).is_empty());
        // frontmatter 의 닫는 `---` 는 밑줄이 아니다.
        assert!(path_at("---\ntitle: x\n---\n본문", 4).is_empty());
        assert_eq!(path_at("---\ntitle: x\n---\n제목\n---\n본문", 6), ["제목"]);
        // 펜스 안은 헤딩이 아니다.
        assert!(path_at("```\n가짜\n===\n```\n본문", 5).is_empty());
        // 비밀 글 줄
        let text = format!("{}\n===\n본문", crate::secret::test_value(2, 24));
        let lines = lines(&text);
        let secret = secret_lines(&text, "t", &lines);
        assert!(heading_path(&text, &lines, &secret, 2).is_empty());
    }

    #[test]
    fn html_comments_hide_headings() {
        assert_eq!(path_at("<!--\n# 숨김\n-->\n# 보임\n본문", 5), ["보임"]);
        assert_eq!(path_at("<!-- 메모 -->\n# A\n본문", 3), ["A"]);
        assert_eq!(
            path_at("# A\n<!-- 여러\n# 숨김\n제목\n===\n끝 -->\n본문", 7),
            ["A"]
        );
        // 주석 뒤 한 줄 문단 + 밑줄은 헤딩이다.
        assert_eq!(path_at("<!-- x -->\n제목\n---\n본문", 4), ["제목"]);
        // 닫히지 않은 주석은 끝까지 간다.
        assert_eq!(path_at("# A\n<!--\n# 숨김\n본문", 4), ["A"]);
        // 줄 가운데의 `<!--` 는 주석을 열지 않는다(문단 안 인라인).
        assert_eq!(path_at("글 <!-- x\n# B\n본문", 3), ["B"]);
    }

    #[test]
    fn headings_are_capped() {
        let long = "가".repeat(100_000);
        let text = format!("# {long}\n본문");
        let path = path_at(&text, 2);
        assert_eq!(path.len(), 1);
        assert_eq!(path[0].chars().count(), MAX_HEADING_CHARS);
        assert!(path[0].ends_with(ELLIPSIS));
        assert!(long.starts_with(path[0].trim_end_matches(ELLIPSIS)));
        // 경로 전체는 1 KiB 다: 200자 한글(600 바이트) 헤딩 넷이면 둘째에서 자르고 나머지는 버린다.
        let h = "나".repeat(300);
        let text = format!("# {h}\n## {h}\n### {h}\n#### {h}\n본문");
        let path = path_at(&text, 5);
        assert_eq!(path.len(), 2, "{path:?}");
        let total: usize = path.iter().map(String::len).sum();
        assert!(total <= MAX_HEADING_PATH_BYTES, "{total}");
        assert!(path.iter().all(|t| t.ends_with(ELLIPSIS)));
        // 짧은 헤딩은 그대로다.
        assert_eq!(path_at("# a\n## b\n본문", 3), ["a", "b"]);
    }

    proptest::proptest! {
        /// 아무 글에서나: snippet 이 원본 바이트 범위와 같고(`…` 제외), 320자 이하이고, 줄 범위가 그 바이트를 덮는다.
        #[test]
        fn ranges_hold_on_random_text(
            bom in proptest::bool::ANY,
            pieces in proptest::collection::vec(
                proptest::sample::select(vec![
                    "needle", "rust", "가나다", " ", "\n", "\r\n", "\r", "# ", "```", "---",
                    "😀", "password: Xy7pQ2rT9vW4zK8mN3bL", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                ]),
                0..200,
            ),
        ) {
            let mut text = String::new();
            if bom {
                text.push('\u{feff}');
            }
            for piece in pieces {
                text.push_str(piece);
            }
            let t = terms(&[("needle", 2.0), ("rust", 1.0)]);
            let s = make_t(&text, &ws(), &t).unwrap();
            check_ranges(&text, &s);
            proptest::prop_assert!(!s.text.contains("Xy7pQ2rT9vW4zK8mN3bL"));
        }
    }

    #[test]
    fn atx_rules() {
        assert_eq!(atx_heading("# a"), Some((1, "a".into())));
        assert_eq!(atx_heading("   ### a ###"), Some((3, "a".into())));
        assert_eq!(atx_heading("## a#"), Some((2, "a#".into())));
        assert_eq!(atx_heading("#"), Some((1, String::new())));
        assert_eq!(atx_heading("### ###"), Some((3, String::new())));
        assert_eq!(atx_heading("#a"), None);
        assert_eq!(atx_heading("    # a"), None);
        assert_eq!(atx_heading("####### a"), None);
        assert_eq!(fence_open("```rust"), Some(('`', 3)));
        assert_eq!(fence_open("``` a`b"), None);
        assert_eq!(fence_open("~~"), None);
        assert!(fence_closes("````", ('`', 3)));
        assert!(!fence_closes("``", ('`', 3)));
        assert!(!fence_closes("~~~", ('`', 3)));
    }
}
