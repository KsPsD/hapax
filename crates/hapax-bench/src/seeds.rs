//! 에이전트 세션 기록(Claude Code jsonl)에서 특정 말뭉치를 검색한 호출을 뽑는다 — 실제 정보 요구의 씨앗.
//!
//! 한 씨앗 = 검색 호출 하나(rg·grep 셸 명령, Grep 도구, 또는 `hapax search` 셸 명령) + 그 직전 사용자 지시 일부 +
//! 검색 뒤 `lookahead` 번 안에 연(Read) 대상 말뭉치 노트(`.md`)들(암묵적 정답 후보).
//! 출력은 비공개 자료다. 저장소 밖이나 `data/private/` 아래에만 써라.
//!
//! 잡는 범위:
//! - rg·grep·Grep: 명령(또는 Grep 경로)에 말뭉치 경로 조각이 경로 성분으로 든 검색만 잡는다. 조각 앞뒤가 이름을
//!   잇는 글자면(`-Users-u-Documents-Notes-x` 같은 세션 기록 폴더 이름) 말뭉치가 아니다. 작업 폴더가 말뭉치라
//!   상대 경로로 검색한 호출과, 하위 폴더의 서브에이전트 기록은 빠진다. 그래서 씨앗 수는 실제 검색 수보다 적다.
//! - `hapax search <질의> … --corpus <이름>`: `--corpus` 가 [`extract`] 에 준 말뭉치 이름과 같을 때만 잡는다. 질의는
//!   셸 따옴표를 풀어 얻는다([`hapax_calls`]). 풀지 않은 셸 치환(`$`·백틱·`<<`)이 든 질의는 실제 검색어가 아니라
//!   버리고 센다. 명령에는 노트 경로가 없지만 hit 경로가 절대 경로라, 뒤에 연 노트는 다른 검색처럼 경로 조각으로
//!   가린다. 같은 명령에 rg·grep 검색도 있으면 그것도 따로 씨앗이다.
//!
//! 비밀처럼 보이는 줄([`crate::notes::looks_secret`])이 질의(`hapax search` 는 명령 전체)에 있으면 씨앗을 버리고,
//! 직전 지시에서는 그 줄을 지운다.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::str::Chars;

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;

use crate::notes::looks_secret;

#[derive(Debug, Serialize)]
pub struct Seed {
    pub project: String,
    pub session: String,
    pub timestamp: String,
    /// `bash`·`grep-tool`·`hapax`.
    pub tool: &'static str,
    /// 셸 명령 전체, Grep 패턴, 또는 `hapax search` 의 질의(따옴표를 푼 것).
    pub query: String,
    /// 검색 직전 마지막 사용자 지시(앞부분만).
    pub user_context: String,
    /// 검색 뒤에 연 대상 말뭉치 파일(말뭉치 루트 기준 경로, 순서대로, 중복 제거).
    pub opened: Vec<String>,
}

enum Event {
    Search {
        timestamp: String,
        tool: &'static str,
        query: String,
        /// 비밀·제외 주제 검사에 쓰는 원문(셸 명령 전체 또는 Grep 패턴).
        raw: String,
        user_context: String,
        /// `hapax search` 질의에 풀지 않은 셸 치환이 있다([`HapaxCall::unexpanded`]). 씨앗으로 쓰지 않고 센다.
        unexpanded: bool,
        /// `hapax search` 질의에 따옴표 밖 글롭 글자가 있다([`HapaxCall::glob`]). 씨앗으로 쓰지 않고 센다.
        glob: bool,
    },
    Read(String),
    Other,
}

const CONTEXT_CHARS: usize = 400;

fn is_search_command(command: &str) -> bool {
    command
        .split(|c: char| c.is_whitespace() || "|;&()`".contains(c))
        .any(|word| {
            matches!(
                word.rsplit('/').next(),
                Some("rg" | "grep" | "egrep" | "ugrep")
            )
        })
}

/// 셸 명령을 단순 명령(낱말 목록)으로 나눈다. [`shell_words`] 에서 낱말 글자만 남긴 것.
#[cfg(test)]
fn simple_commands(command: &str) -> Vec<Vec<String>> {
    shell_words(command)
        .into_iter()
        .map(|words| words.into_iter().map(|word| word.text).collect())
        .collect()
}

/// 셸 낱말 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Word {
    /// 따옴표·백슬래시를 푼 글자.
    text: String,
    /// 풀지 않은 셸 치환이 들었다: 따옴표 밖이나 큰따옴표 안에서 치환을 여는 `$`([`opens_expansion`])·백틱. 또는
    /// 따옴표 밖 here-doc(`<<`)이 있는 줄의 낱말과 그 본문 줄(종료 줄 앞까지).
    unexpanded: bool,
    /// 따옴표 밖 글롭 글자(`?`·`*`·`[`)가 들었다. 셸이 파일 이름으로 펼쳤을 수 있고, zsh 는 맞는 파일이 없으면
    /// 명령을 돌리지 않는다(`no matches found`).
    glob: bool,
}

/// `$` 바로 뒤 글자가 치환을 여는가: 이름 글자(글자·숫자·`_`)·`{`·`(`·`[`(`$[…]`, 옛 산술 치환. bash·zsh 모두
/// 큰따옴표 안에서도 펼친다)·특수 매개변수(`?` `!` `#` `@` `*` `-` `$`). 따옴표 밖이면 `'`(`$'…'`, ANSI-C 따옴표)와
/// `"`(`$"…"`, bash 는 로캘 번역으로 `$` 를 떼고 zsh 는 `$` 를 남긴다)도 연다. 그 밖(`US$`·`1$`·큰따옴표 안
/// `"$"`)은 글자 그대로다.
///
/// 이름 글자에 한글 같은 비ASCII 글자도 넣는다. bash 는 `"가격 $원"` 을 글자 그대로 두지만, Claude Code 의 Bash
/// 도구가 명령을 넘기는 zsh 는 기본 설정(`POSIX_IDENTIFIERS` 끔)에서 `$원` 을 변수로 읽어 빈 값으로 펼친다. 셸을
/// 모르니 펼쳐졌을 수 있는 쪽으로 버린다(버린 수는 `unexpanded` 로 센다).
fn opens_expansion(next: Option<char>, quoted: bool) -> bool {
    next.is_some_and(|c| {
        c.is_alphanumeric() || "_{([?!#@*-$".contains(c) || (!quoted && matches!(c, '\'' | '"'))
    })
}

/// [`shell_words`] 가 낱말을 모으는 상태.
#[derive(Default)]
struct Splitter {
    commands: Vec<Vec<Word>>,
    words: Vec<Word>,
    word: String,
    /// 지금 낱말이 비었어도 따옴표로 시작했으면 낱말이다(`''`).
    in_word: bool,
    /// 다음 낱말은 리다이렉트 대상이라 버린다.
    skip_next: bool,
    /// 버릴 다음 낱말이 here-doc 구분자다(값은 `<<-` 인가).
    delimiter_next: Option<bool>,
    /// 지금 낱말에 풀지 않은 치환이 있다.
    unexpanded: bool,
    /// 지금 낱말에 따옴표 밖 글롭 글자가 있다.
    glob: bool,
    /// 따옴표 밖 here-doc 을 지났고 본문이 아직 끝나지 않았다. 그동안 낱말을 모두 표시한다.
    heredoc: bool,
    /// 다음 줄부터 본문이 올 here-doc 들의 (구분자, 종료 줄 앞 탭 허용).
    pending: Vec<(String, bool)>,
}

impl Splitter {
    fn finish(&mut self) {
        if self.in_word {
            let text = std::mem::take(&mut self.word);
            if self.skip_next {
                self.skip_next = false;
                if let Some(strip_tabs) = self.delimiter_next.take() {
                    self.pending.push((text, strip_tabs));
                }
            } else {
                self.words.push(Word {
                    text,
                    unexpanded: self.unexpanded || self.heredoc,
                    glob: self.glob,
                });
            }
        }
        self.word.clear();
        self.in_word = false;
        self.unexpanded = false;
        self.glob = false;
    }

    fn end_command(&mut self) {
        self.finish();
        self.skip_next = false;
        self.delimiter_next = None;
        self.commands.push(std::mem::take(&mut self.words));
    }

    /// 줄이 끝났다. 그 줄의 here-doc 본문을 차례로 읽는다. 본문은 명령이 아니어서 셸 문법으로 나누지 않고(따옴표
    /// 하나가 뒤 명령까지 삼키지 않게) 공백으로만 나눠 표시한다. 종료 줄(구분자만 있는 줄, `<<-` 면 앞 탭 허용)을
    /// 만나면 다음 here-doc 으로 가고, 다 끝나면 표시를 멈춘다. 종료 줄이 없으면 끝까지 본문이다.
    fn read_bodies(&mut self, chars: &mut Peekable<Chars<'_>>) {
        for (delimiter, strip_tabs) in std::mem::take(&mut self.pending) {
            loop {
                if chars.peek().is_none() {
                    return;
                }
                let line: String = chars.by_ref().take_while(|&c| c != '\n').collect();
                let bare = if strip_tabs {
                    line.trim_start_matches('\t')
                } else {
                    line.as_str()
                };
                if bare == delimiter {
                    break;
                }
                self.commands.push(
                    line.split_whitespace()
                        .map(|text| Word {
                            text: text.to_owned(),
                            unexpanded: true,
                            glob: false,
                        })
                        .collect(),
                );
            }
        }
        self.heredoc = false;
    }
}

/// 셸 명령을 단순 명령(낱말 목록)으로 나눈다. 따옴표·백슬래시를 풀고, `|`·`;`·`&`·`&&`·`||`·괄호·줄바꿈에서
/// 끊고, 리다이렉트(`>`·`2>&1`·`< f`·`<<< s` 등)와 그 대상은 버리고, `#` 주석을 건너뛴다. 변수·명령 치환과
/// here-doc 은 풀지 않고 글자 그대로 두되, 그런 낱말에 [`Word::unexpanded`] 를 표시한다. 따옴표 밖 글롭 글자도 풀지
/// 않고 [`Word::glob`] 을 표시한다. 씨앗을 뽑으려는 근사라 셸
/// 문법 전부를 따르지는 않는다.
fn shell_words(command: &str) -> Vec<Vec<Word>> {
    let mut s = Splitter::default();
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                s.in_word = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    s.word.push(q);
                }
            }
            '"' => {
                s.in_word = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' => match chars.peek() {
                            Some(&next @ ('"' | '\\' | '$' | '`')) => {
                                s.word.push(next);
                                chars.next();
                            }
                            Some('\n') => {
                                chars.next();
                            }
                            _ => s.word.push('\\'),
                        },
                        // 큰따옴표 안 `<<` 는 글자 그대로다(`"$(cat <<EOF …)"` 는 `$(` 로 잡힌다).
                        '$' | '`' => {
                            if q == '`' || opens_expansion(chars.peek().copied(), true) {
                                s.unexpanded = true;
                            }
                            s.word.push(q);
                        }
                        _ => s.word.push(q),
                    }
                }
            }
            '\\' => match chars.next() {
                Some('\n') | None => {}
                Some(next) => {
                    s.in_word = true;
                    s.word.push(next);
                }
            },
            '$' | '`' => {
                s.in_word = true;
                if c == '`' || opens_expansion(chars.peek().copied(), false) {
                    s.unexpanded = true;
                }
                s.word.push(c);
            }
            '#' if !s.in_word => {
                let mut newline = false;
                for q in chars.by_ref() {
                    if q == '\n' {
                        newline = true;
                        break;
                    }
                }
                s.end_command();
                if newline {
                    s.read_bodies(&mut chars);
                }
            }
            '>' | '<' => {
                // 따옴표 밖 `<<`·`<<-`(here-doc): 본문은 다음 줄부터 종료 줄까지라, 이 줄의 낱말과 본문을 표시한다.
                // `<<<`(here-string)은 본문이 없는 보통 리다이렉트다.
                let mut ahead = chars.clone();
                let heredoc = c == '<' && ahead.next() == Some('<') && ahead.peek() != Some(&'<');
                if heredoc {
                    s.heredoc = true;
                    for earlier in &mut s.words {
                        earlier.unexpanded = true;
                    }
                }
                // 바로 앞이 숫자만인 낱말이면 파일 서술자 번호다(`2>`).
                if s.in_word && !s.word.is_empty() && s.word.chars().all(|d| d.is_ascii_digit()) {
                    s.word.clear();
                    s.in_word = false;
                    s.unexpanded = false;
                    s.glob = false;
                } else {
                    s.finish();
                }
                if heredoc {
                    chars.next();
                    s.delimiter_next = Some(chars.next_if_eq(&'-').is_some());
                } else {
                    while matches!(chars.peek(), Some('>' | '<' | '&' | '|')) {
                        chars.next();
                    }
                }
                s.skip_next = true;
            }
            '&' if chars.peek() == Some(&'>') => {
                s.finish();
                chars.next();
                if chars.peek() == Some(&'>') {
                    chars.next();
                }
                s.skip_next = true;
            }
            '\n' => {
                s.end_command();
                s.read_bodies(&mut chars);
            }
            '|' | ';' | '&' | '(' | ')' => s.end_command(),
            c if c.is_whitespace() => s.finish(),
            c => {
                s.in_word = true;
                s.glob |= matches!(c, '?' | '*' | '[');
                s.word.push(c);
            }
        }
    }
    s.end_command();
    s.commands.retain(|words| !words.is_empty());
    s.commands
}

/// `hapax search` 에서 값을 받는 선택지.
const HAPAX_SEARCH_VALUED: [&str; 8] = [
    "--corpus",
    "--k",
    "-k",
    "--arm",
    "--k1",
    "--b",
    "--refresh",
    "--threads",
];

/// 셸 명령 안의 `hapax search` 호출 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HapaxCall {
    /// 위치 인자를 공백으로 이은 질의.
    pub query: String,
    /// 질의 낱말에 풀지 않은 셸 치환이 있다(`$Q`·`$(cat <<EOF …)`·백틱 등). 질의 글자가 실제 검색어가 아니다.
    pub unexpanded: bool,
    /// 질의 낱말에 따옴표 밖 글롭 글자(`?`·`*`·`[`)가 있다(`뭐야?`). 질의 글자가 실제 검색어가 아닐 수 있고, zsh
    /// 에서는 검색이 돌지 않았을 수 있다.
    pub glob: bool,
}

/// 셸 명령 안의 `hapax search` 호출 가운데 `--corpus` 가 `corpus` 인 것의 질의(위치 인자를 공백으로 이은 것).
/// 풀지 않은 셸 치환·글롭 글자가 든 질의는 뺀다([`hapax_calls`] 는 표시해 돌려준다).
#[cfg(test)]
fn hapax_searches(command: &str, corpus: &str) -> Vec<String> {
    hapax_calls(command, corpus)
        .into_iter()
        .filter(|call| !call.unexpanded && !call.glob)
        .map(|call| call.query)
        .collect()
}

/// 셸 명령 안의 `hapax search` 호출 가운데 `--corpus` 가 `corpus` 인 것.
/// 명령 앞의 변수 대입(`A=1 hapax …`)과 `env`·`command`·`exec`·`time`·`nohup` 은 건너뛴다. `hapax` 는 경로
/// (`~/.cargo/bin/hapax`)여도 된다. `sh -c '…'`·`timeout 10 hapax …`·`for … do hapax …` 처럼 감싼 호출은 놓친다.
pub fn hapax_calls(command: &str, corpus: &str) -> Vec<HapaxCall> {
    let mut calls = Vec::new();
    for words in shell_words(command) {
        let mut rest = words.iter().skip_while(|word| {
            matches!(
                word.text.as_str(),
                "env" | "command" | "exec" | "time" | "nohup"
            ) || word.text.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
            })
        });
        if rest
            .next()
            .and_then(|program| program.text.rsplit('/').next())
            != Some("hapax")
            || rest.next().map(|word| word.text.as_str()) != Some("search")
        {
            continue;
        }
        let mut positional: Vec<&Word> = Vec::new();
        let mut found_corpus: Option<&str> = None;
        let mut options_done = false;
        while let Some(word) = rest.next() {
            let text = word.text.as_str();
            if options_done || !text.starts_with('-') || text == "-" {
                positional.push(word);
            } else if text == "--" {
                options_done = true;
            } else if let Some((name, value)) = text.split_once('=') {
                if name == "--corpus" {
                    found_corpus = Some(value);
                }
            } else if HAPAX_SEARCH_VALUED.contains(&text) {
                let value = rest.next().map(|word| word.text.as_str());
                if text == "--corpus" {
                    found_corpus = value;
                }
            }
            // 그 밖(`--json`·`--explain`·`-k5` 처럼 값이 붙은 짧은 선택지)은 질의가 아니다.
        }
        if found_corpus == Some(corpus) && !positional.is_empty() {
            calls.push(HapaxCall {
                query: positional
                    .iter()
                    .map(|word| word.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                unexpanded: positional.iter().any(|word| word.unexpanded),
                glob: positional.iter().any(|word| word.glob),
            });
        }
    }
    calls
}

/// 경로 이름을 잇는 글자. 말뭉치 경로 조각의 앞뒤에 이게 붙어 있으면 다른 이름의 일부다.
fn continues_name(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | '.')
}

/// `text` 에서 `root` 조각이 경로 성분 경계로 나오는 자리 뒤의 나머지들.
fn after_root<'a>(text: &'a str, root: &'a str) -> impl Iterator<Item = &'a str> {
    let root = root.trim_end_matches('/');
    text.match_indices(root).filter_map(move |(at, _)| {
        let rest = &text[at + root.len()..];
        // 조각이 `/` 로 시작하면 그 `/` 가 앞 경계다.
        let glued_before =
            !root.starts_with('/') && text[..at].chars().next_back().is_some_and(continues_name);
        let glued_after = rest.chars().next().is_some_and(continues_name);
        (!glued_before && !glued_after).then_some(rest)
    })
}

/// `path` 안에서 `root` 조각 뒤의 상대 경로. 조각 바로 뒤가 `/` 이거나 경로 끝이어야 한다
/// (`/notes` 가 `/notes-old/a.md` 를 잡지 않게).
fn relative(path: &str, root: &str) -> Option<String> {
    after_root(path, root).find_map(|rest| {
        (rest.is_empty() || rest.starts_with('/')).then(|| rest.trim_start_matches('/').to_owned())
    })
}

/// 명령이나 경로에 `root` 조각이 경로 성분으로 나오는가.
fn mentions_root(text: &str, root: &str) -> bool {
    after_root(text, root).next().is_some()
}

/// 하네스가 넣은 기록이라고 표시돼 있는가.
fn harness_flagged(record: &Value) -> bool {
    ["isMeta", "isCompactSummary", "isVisibleInTranscriptOnly"]
        .iter()
        .any(|key| record.get(key).and_then(Value::as_bool) == Some(true))
}

/// 사용자가 쓴 지시가 아니라 하네스가 넣은 글(스킬 본문·작업 알림·압축 요약·system-reminder 등)인가.
/// 슬래시 명령 기록은 인자까지 통째로 버린다. 인자가 사용자 지시일 수도 있지만(`/스킬 무엇을 찾아줘`),
/// 설정 명령(`/model opus`)과 가를 수 없어 직전 지시를 엉뚱한 글로 덮게 된다.
fn injected(record: &Value, text: &str) -> bool {
    let text = text.trim_start();
    harness_flagged(record)
        || [
            "<task-notification>",
            "<system-reminder>",
            "<command-name>",
            "<command-message>",
            "<local-command-stdout>",
            "Base directory for this skill",
            "This session is being continued",
            "Caveat: The messages below",
        ]
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

/// 비밀처럼 보이는 줄을 지운다.
fn without_secrets(text: &str) -> String {
    text.lines()
        .filter(|line| !looks_secret(line))
        .collect::<Vec<_>>()
        .join("\n")
}

fn user_text(message: &Value) -> Option<String> {
    match message.get("content")? {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => {
            let texts: Vec<&str> = items
                .iter()
                .filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect();
            (!texts.is_empty()).then(|| texts.join("\n"))
        }
        _ => None,
    }
}

fn session_events(path: &Path, root: &str, hapax_corpus: Option<&str>) -> Result<Vec<Event>> {
    let reader = BufReader::new(File::open(path)?);
    let mut events = Vec::new();
    let mut last_user = String::new();
    for line in reader.lines() {
        let line = line?;
        let Ok(record) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(message) = record.get("message") else {
            continue;
        };
        let timestamp = record
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        match record.get("type").and_then(Value::as_str) {
            Some("user") => {
                if let Some(text) = user_text(message).filter(|text| !injected(&record, text)) {
                    last_user = without_secrets(&text).chars().take(CONTEXT_CHARS).collect();
                }
            }
            Some("assistant") => {
                let Some(items) = message.get("content").and_then(Value::as_array) else {
                    continue;
                };
                for item in items {
                    if item.get("type").and_then(Value::as_str) != Some("tool_use") {
                        continue;
                    }
                    let input = item.get("input").cloned().unwrap_or(Value::Null);
                    let field = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or("");
                    let name = item.get("name").and_then(Value::as_str);
                    // `hapax search` 는 한 명령에 여럿일 수 있다(`hapax search a …; hapax search b …`). 하나씩 씨앗이다.
                    // 같은 명령의 rg·grep 검색도 아래에서 따로 본다(`hapax search … && rg … /Notes`).
                    let hapax = match (name, hapax_corpus) {
                        (Some("Bash"), Some(corpus)) => hapax_calls(field("command"), corpus),
                        _ => Vec::new(),
                    };
                    let has_hapax = !hapax.is_empty();
                    for call in hapax {
                        events.push(Event::Search {
                            timestamp: timestamp.clone(),
                            tool: "hapax",
                            query: call.query,
                            raw: field("command").to_owned(),
                            user_context: last_user.clone(),
                            unexpanded: call.unexpanded,
                            glob: call.glob,
                        });
                    }
                    let event = match name {
                        Some("Bash")
                            if mentions_root(field("command"), root)
                                && is_search_command(field("command")) =>
                        {
                            Event::Search {
                                timestamp: timestamp.clone(),
                                tool: "bash",
                                query: field("command").to_owned(),
                                raw: field("command").to_owned(),
                                user_context: last_user.clone(),
                                unexpanded: false,
                                glob: false,
                            }
                        }
                        Some("Grep") if mentions_root(field("path"), root) => Event::Search {
                            timestamp: timestamp.clone(),
                            tool: "grep-tool",
                            query: field("pattern").to_owned(),
                            raw: field("pattern").to_owned(),
                            user_context: last_user.clone(),
                            unexpanded: false,
                            glob: false,
                        },
                        Some("Read") => match relative(field("file_path"), root) {
                            Some(file) if file.ends_with(".md") => Event::Read(file),
                            _ => Event::Other,
                        },
                        _ => Event::Other,
                    };
                    // `hapax search` 만 든 명령은 전처럼 그 씨앗 말고는 사건을 남기지 않는다(뒤에 연 노트를 세는
                    // 창이 한 칸 밀리지 않게).
                    if !(has_hapax && matches!(event, Event::Other)) {
                        events.push(event);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(events)
}

fn session_files(sessions: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for project in std::fs::read_dir(sessions)
        .with_context(|| format!("{} 를 읽지 못했다", sessions.display()))?
    {
        let project = project?.path();
        if !project.is_dir() {
            continue;
        }
        for entry in std::fs::read_dir(&project)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

/// 어떤 세션·씨앗을 쓸지.
#[derive(Debug, Default)]
pub struct Filter {
    /// 비어 있지 않으면 프로젝트 폴더 이름에 이 중 하나가 들어 있어야 한다(화이트리스트).
    pub projects: Vec<String>,
    /// 프로젝트 폴더 이름에 이 중 하나가 들어 있으면 건너뛴다(예: 이 프로젝트 자신의 분석 세션).
    pub exclude_projects: Vec<String>,
    /// 질의·직전 지시에 이 중 하나가 들어 있으면 씨앗을 버린다(ASCII 대소문자 무시). 말뭉치에서 뺀 주제의 요구다.
    pub drop_if_contains: Vec<String>,
    /// 연 파일 중 이 접두 경로 아래 것은 뺀다(말뭉치에서 뺀 폴더). 연 파일이 있었는데 모두 빠지면 씨앗도 버린다.
    pub exclude_dirs: Vec<String>,
}

/// 프로젝트 폴더 이름 맞추기: `=이름` 은 정확히 같아야 하고, 그 밖은 부분 문자열이다.
fn project_matches(project: &str, pattern: &str) -> bool {
    match pattern.strip_prefix('=') {
        Some(exact) => project == exact,
        None => project.contains(pattern),
    }
}

impl Filter {
    fn takes_project(&self, project: &str) -> bool {
        (self.projects.is_empty() || self.projects.iter().any(|p| project_matches(project, p)))
            && !self
                .exclude_projects
                .iter()
                .any(|p| project_matches(project, p))
    }

    fn mentions_excluded(&self, text: &str) -> bool {
        let lower = text.to_ascii_lowercase();
        self.drop_if_contains
            .iter()
            .any(|word| lower.contains(&word.to_ascii_lowercase()))
    }

    fn excluded_file(&self, path: &str) -> bool {
        self.exclude_dirs
            .iter()
            .any(|dir| path.starts_with(dir.as_str()))
    }
}

/// 버린 씨앗 수.
#[derive(Debug, Default, Serialize)]
pub struct Dropped {
    /// 질의에 비밀처럼 보이는 줄이 있었다.
    pub secret: usize,
    /// 질의·직전 지시가 말뭉치에서 뺀 주제를 말했다.
    pub excluded_topic: usize,
    /// 연 노트가 있었는데 모두 말뭉치에서 뺀 폴더였다.
    pub excluded_files: usize,
    /// `hapax search` 질의에 풀지 않은 셸 치환(따옴표 밖이나 큰따옴표 안의 `$`·백틱·`<<`)이 있었다. 질의 글자가
    /// 실제 검색어가 아니다(`"$Q"`·`"$(cat <<'EOF' …)"`).
    pub unexpanded: usize,
    /// `hapax search` 질의에 따옴표 밖 글롭 글자(`?`·`*`·`[`)가 있었다(`뭐야?`). 셸이 파일 이름으로 펼쳤을 수 있고,
    /// Bash 도구가 쓰는 zsh 는 맞는 파일이 없으면 명령을 돌리지 않는다. 치환도 함께 있으면 `unexpanded` 로만 센다.
    pub glob: usize,
}

/// `sessions` 아래 프로젝트 폴더들의 세션 jsonl 에서 `root` 를 검색한 호출을 뽑는다. `hapax_corpus` 를 주면
/// 그 말뭉치를 `hapax search` 로 검색한 호출도 뽑는다.
pub fn extract(
    sessions: &Path,
    root: &str,
    hapax_corpus: Option<&str>,
    filter: &Filter,
    lookahead: usize,
) -> Result<(Vec<Seed>, Dropped)> {
    let mut seeds = Vec::new();
    let mut dropped = Dropped::default();
    for file in session_files(sessions)? {
        let project = file
            .parent()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !filter.takes_project(&project) {
            continue;
        }
        let session = file
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let events = session_events(&file, root, hapax_corpus)?;
        for (index, event) in events.iter().enumerate() {
            let Event::Search {
                timestamp,
                tool,
                query,
                raw,
                user_context,
                unexpanded,
                glob,
            } = event
            else {
                continue;
            };
            if raw.lines().any(looks_secret) || query.lines().any(looks_secret) {
                dropped.secret += 1;
                continue;
            }
            if *unexpanded {
                dropped.unexpanded += 1;
                continue;
            }
            if *glob {
                dropped.glob += 1;
                continue;
            }
            if filter.mentions_excluded(raw)
                || filter.mentions_excluded(query)
                || filter.mentions_excluded(user_context)
            {
                dropped.excluded_topic += 1;
                continue;
            }
            let mut opened: Vec<String> = Vec::new();
            let mut any_opened = false;
            for later in events.iter().skip(index + 1).take(lookahead) {
                if let Event::Read(path) = later {
                    any_opened = true;
                    if !filter.excluded_file(path) && !opened.contains(path) {
                        opened.push(path.clone());
                    }
                }
            }
            if any_opened && opened.is_empty() {
                dropped.excluded_files += 1;
                continue;
            }
            seeds.push(Seed {
                project: project.clone(),
                session: session.clone(),
                timestamp: timestamp.clone(),
                tool,
                query: query.clone(),
                user_context: user_context.clone(),
                opened,
            });
        }
    }
    Ok((seeds, dropped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_command_detection() {
        assert!(is_search_command("rg -n foo /notes"));
        assert!(is_search_command("cd /notes && grep -rl 'x' ."));
        assert!(is_search_command("/usr/bin/rg x | head"));
        assert!(!is_search_command("cat /notes/a.md"));
        assert!(!is_search_command("echo grepping"));
    }

    #[test]
    fn filter_whitelists_projects_and_drops_excluded_topics() {
        let filter = Filter {
            projects: vec!["Notes".into(), "-Users-u".into()],
            exclude_projects: vec!["work".into()],
            drop_if_contains: vec!["AcmeCorp".into()],
            exclude_dirs: vec!["Work/".into()],
        };
        assert!(filter.takes_project("-Users-u-Notes"));
        assert!(!filter.takes_project("-Users-u-Notes-work"));
        assert!(!filter.takes_project("-tmp"));
        assert!(filter.mentions_excluded("find acmecorp policy"));
        assert!(!filter.mentions_excluded("find recipe"));
        assert!(filter.excluded_file("Work/a.md"));
        assert!(!filter.excluded_file("Home/Work/a.md"));
        assert!(Filter::default().takes_project("anything"));
        let exact = Filter {
            projects: vec!["=-Users-u".into()],
            ..Default::default()
        };
        assert!(exact.takes_project("-Users-u"));
        assert!(!exact.takes_project("-Users-u-Notes"));
    }

    #[test]
    fn relative_path_under_root() {
        assert_eq!(
            relative("/home/u/notes/a/b.md", "/notes"),
            Some("a/b.md".into())
        );
        assert_eq!(relative("/elsewhere/b.md", "/notes"), None);
        // 조각 뒤가 경로 경계가 아니면 잡지 않는다. 뒤쪽에 경계가 맞는 자리가 있으면 그걸 쓴다.
        assert_eq!(relative("/home/u/notes-old/b.md", "/notes"), None);
        assert_eq!(
            relative("/x/notes-old/y/notes/c.md", "/notes/"),
            Some("c.md".into())
        );
        // 조각이 `/` 로 시작하지 않으면 앞쪽 경계도 본다(세션 기록 폴더 이름에 붙은 조각).
        assert_eq!(relative("/a/-Users-u-Notes/x.md", "Notes"), None);
        assert_eq!(relative("/a/Notes/x.md", "Notes"), Some("x.md".into()));
    }

    #[test]
    fn searches_count_only_when_the_root_is_a_path_component() {
        assert!(mentions_root("rg 빵 ~/Documents/Notes/a", "Notes"));
        assert!(mentions_root("cd ~/Documents/Notes; rg 빵", "Notes"));
        assert!(mentions_root("rg 빵 \"$HOME/Notes\"", "Notes"));
        assert!(mentions_root("/home/u/Notes", "/Notes"));
        assert!(!mentions_root(
            "rg 빵 ~/.claude/projects/-Users-u-Documents-Notes-x/",
            "Notes"
        ));
        assert!(!mentions_root(
            "rg 빵 ~/.claude/projects/-Users-u-Documents-Notes/",
            "Notes"
        ));
        assert!(!mentions_root("rg 빵 ~/NotesOld/a", "Notes"));
        assert!(!mentions_root("rg 빵 /home/u/Notes-old", "/Notes"));
    }

    #[test]
    fn shell_words_unquote_and_split_at_operators() {
        assert_eq!(
            simple_commands(
                r#"cd /n && hapax search '빵 레시피' "a \"b\"" c\ d 2>&1 | head -5 > out.txt # 주석"#
            ),
            vec![
                vec!["cd".to_owned(), "/n".to_owned()],
                vec![
                    "hapax".to_owned(),
                    "search".to_owned(),
                    "빵 레시피".to_owned(),
                    "a \"b\"".to_owned(),
                    "c d".to_owned()
                ],
                vec!["head".to_owned(), "-5".to_owned()],
            ]
        );
        assert_eq!(
            simple_commands("a; b\nc &>/dev/null || d ''"),
            vec![
                vec!["a".to_owned()],
                vec!["b".to_owned()],
                vec!["c".to_owned()],
                vec!["d".to_owned(), String::new()]
            ]
        );
    }

    #[test]
    fn hapax_search_queries_need_the_named_corpus() {
        let found = |command: &str| hapax_searches(command, "vault");
        assert_eq!(
            found("hapax search 빵 레시피 --corpus vault"),
            ["빵 레시피"]
        );
        assert_eq!(
            found(r#"~/.cargo/bin/hapax search --corpus=vault -k 5 --json "판정 기준""#),
            ["판정 기준"]
        );
        assert_eq!(
            found("cd /x && HAPAX_X=1 hapax search -k5 --arm m 'a b' --corpus vault | head"),
            ["a b"]
        );
        assert_eq!(
            found("hapax search --corpus vault -- -k 옵션처럼"),
            ["-k 옵션처럼"]
        );
        assert_eq!(
            found("hapax search 하나 --corpus vault; hapax search 둘 --corpus vault"),
            ["하나", "둘"]
        );
        assert!(found("hapax search 빵 --corpus other").is_empty());
        assert!(
            found("hapax search 빵").is_empty(),
            "--corpus 가 없으면 아니다"
        );
        assert!(found("hapax index --corpus vault").is_empty());
        assert!(found("echo hapax search 빵 --corpus vault").is_empty());
        assert!(
            found("hapax search --corpus vault --json").is_empty(),
            "질의가 없다"
        );
    }

    #[test]
    fn hapax_queries_with_unquoted_glob_characters_are_marked() {
        // PR #12 리뷰(Opus): zsh 는 따옴표 밖 `뭐야?` 에 맞는 파일이 없으면 `no matches found` 로 명령을 돌리지
        // 않는다. bash 는 맞는 파일이 있으면 그 이름으로 펼친다. 어느 쪽이든 질의 글자가 실제 검색어가 아니다.
        let calls = |command: &str| -> Vec<(String, bool, bool)> {
            hapax_calls(command, "vault")
                .into_iter()
                .map(|call| (call.query, call.unexpanded, call.glob))
                .collect()
        };
        for query in ["뭐야?", "정리*노트", "a[1]", "빵 레시피?"] {
            let got = calls(&format!("hapax search {query} --corpus vault"));
            assert_eq!(got, [(query.to_owned(), false, true)], "{query}");
        }
        // 따옴표 안이나 백슬래시로 막은 글롭 글자는 글자 그대로다. 선택지 값의 글롭 글자는 질의가 아니다.
        for (command, query) in [
            (r#"hapax search "뭐야?" --corpus vault"#, "뭐야?"),
            ("hapax search '정리*노트' --corpus vault", "정리*노트"),
            (r"hapax search 뭐야\? a\[1\] --corpus vault", "뭐야? a[1]"),
            ("hapax search 빵 --refresh x* --corpus vault", "빵"),
            ("hapax search 'a]' --corpus vault", "a]"),
        ] {
            assert_eq!(
                calls(command),
                [(query.to_owned(), false, false)],
                "{command}"
            );
        }
        // 치환과 글롭이 함께면 둘 다 표시한다(버린 수는 `unexpanded` 로만 센다).
        assert_eq!(
            calls("hapax search $? --corpus vault"),
            [("$?".to_owned(), true, true)]
        );
        assert!(hapax_searches("hapax search 뭐야? --corpus vault", "vault").is_empty());
    }

    #[test]
    fn hapax_queries_with_unexpanded_shell_substitution_are_marked() {
        let calls = |command: &str| -> Vec<(String, bool)> {
            hapax_calls(command, "vault")
                .into_iter()
                .map(|call| (call.query, call.unexpanded))
                .collect()
        };
        let one = |query: &str, unexpanded: bool| vec![(query.to_owned(), unexpanded)];
        // 큰따옴표 안이나 따옴표 밖의 `$`·백틱은 풀지 않은 치환이다.
        assert_eq!(
            calls(r#"hapax search "$Q" --corpus vault"#),
            one("$Q", true)
        );
        assert_eq!(
            calls("hapax search `cat q` --corpus vault"),
            one("`cat q`", true)
        );
        assert_eq!(
            calls("hapax search \"$(cat <<'EOF'\n질의 글\nEOF\n)\" --corpus vault"),
            one("$(cat <<'EOF'\n질의 글\nEOF\n)", true)
        );
        // `$(…)` 안 here-doc 은 따옴표 밖에서도 `$(` 로 잡힌다.
        assert_eq!(
            calls("hapax search --corpus vault $(cat <<'EOF'\n질의 글\nEOF\n)"),
            one("$", true)
        );
        // `$` 뒤 이름·숫자·`{`·특수 매개변수, 따옴표 밖 `$'…'` 은 치환이다.
        // 한글이 뒤에 오는 `$` 도 표시한다: zsh 는 `"가격 $원"` 의 `$원` 을 변수로 펼친다(bash 는 글자 그대로).
        // `$[…]`(옛 산술 치환)는 bash·zsh 모두 큰따옴표 안에서도 펼친다. 따옴표 밖 `$"…"` 은 bash 가 `$` 를 뗀다.
        for query in [
            "${Q}",
            "$1",
            "$?",
            "$$",
            "$@",
            "$'a\\tb'",
            "\"가격 $원\"",
            "$[1+2]",
            "\"$[1+2]\"",
            "$\"abc\"",
        ] {
            let got = calls(&format!("hapax search {query} --corpus vault"));
            assert!(got.len() == 1 && got[0].1, "{query}: {got:?}");
        }
        // 작은따옴표 안이나 백슬래시로 막은 것은 글자 그대로다. 선택지 값의 치환은 질의가 아니다.
        assert_eq!(
            calls("hapax search 'price $5' --corpus vault"),
            one("price $5", false)
        );
        assert_eq!(
            calls(r#"hapax search price\ \$5 "a \$b" --corpus vault"#),
            one("price $5 a $b", false)
        );
        assert_eq!(
            calls(r#"hapax search 빵 -k "$K" --corpus vault"#),
            one("빵", false)
        );
        // 따옴표 밖 here-doc: 그 줄의 명령과 본문(다음 줄부터 종료 줄 앞까지)을 표시한다. 종료 줄 뒤는 정상이다.
        assert_eq!(
            calls(
                "hapax search 빵 --corpus vault <<EOF\nhapax search 가짜 --corpus vault\nEOF\nhapax search 뒤 --corpus vault"
            ),
            vec![
                ("빵".to_owned(), true),
                ("가짜".to_owned(), true),
                ("뒤".to_owned(), false)
            ]
        );
        // `<<-` 는 종료 줄 앞 탭을 허용한다. `<<` 의 탭 든 줄은 종료 줄이 아니라 본문이 이어진다.
        assert_eq!(
            calls(
                "cat <<-EOF\n\thapax search 가짜 --corpus vault\n\tEOF\nhapax search 빵 --corpus vault"
            ),
            vec![("가짜".to_owned(), true), ("빵".to_owned(), false)]
        );
        assert_eq!(
            calls("cat <<EOF\n\tEOF\nhapax search 빵 --corpus vault"),
            one("빵", true)
        );
        // 본문의 따옴표 하나가 종료 줄 뒤 명령을 삼키지 않는다. 한 줄에 here-doc 이 둘이면 본문도 차례로 둘이다.
        assert_eq!(
            calls("cat <<'A' <<B # 주석\nit's\nA\nB 아님\nB\nhapax search 빵 --corpus vault"),
            one("빵", false)
        );
        // `<<<`(here-string)은 본문이 없다.
        assert_eq!(
            calls("hapax search 빵 --corpus vault <<< \"x\"\nhapax search 둘 --corpus vault"),
            vec![("빵".to_owned(), false), ("둘".to_owned(), false)]
        );
        // PR #10 재확인 반례: 셋 다 bash 에서 글자 그대로라 표시하지 않는다.
        assert_eq!(
            calls(r#"hapax search "비트 시프트 << 연산" --corpus vault"#),
            one("비트 시프트 << 연산", false)
        );
        assert_eq!(
            calls(r#"hapax search "가격 US$" 1$ "$"x --corpus vault"#),
            one("가격 US$ 1$ $x", false)
        );
        assert_eq!(
            calls("cat > f <<'EOF'\n본문\nEOF\nhapax search 빵 --corpus vault"),
            one("빵", false)
        );
        // 큰따옴표 안 `$'` 는 글자 그대로다(`$'…'` 는 따옴표 밖에서만 따옴표다).
        assert_eq!(
            calls(r#"hapax search "a$'b'" --corpus vault"#),
            one("a$'b'", false)
        );
        // 표시한 질의는 씨앗 질의 목록에서 빠진다.
        assert!(hapax_searches(r#"hapax search "$Q" --corpus vault"#, "vault").is_empty());
    }

    /// 합성 세션 기록: `hapax search` 뒤에 연 노트는 `--root` 조각으로 가리고, 비밀·다른 말뭉치·말뭉치 이름을
    /// 주지 않은 경우는 씨앗이 아니다.
    #[test]
    fn hapax_search_seeds_from_a_synthetic_session() {
        let dir = std::env::temp_dir().join(format!("hapax-seeds-{}", std::process::id()));
        let project = dir.join("-home-u-work");
        std::fs::create_dir_all(&project).unwrap();
        let bash = |command: &str| {
            serde_json::json!({"type": "assistant", "timestamp": "t", "message": {"content": [
                {"type": "tool_use", "name": "Bash", "input": {"command": command}}
            ]}})
        };
        let read = |path: &str| {
            serde_json::json!({"type": "assistant", "timestamp": "t", "message": {"content": [
                {"type": "tool_use", "name": "Read", "input": {"file_path": path}}
            ]}})
        };
        let lines = [
            serde_json::json!({"type": "user", "message": {"content": "빵 레시피 노트 찾아줘"}}),
            bash("hapax search '빵 레시피' --corpus vault -k 5"),
            read("/home/u/Notes/요리/빵.md"),
            read("/home/u/Other/x.md"),
            read("/home/u/Notes/요리/빵.md"),
            bash("hapax search 빵 --corpus other"),
            bash("GITHUB_TOKEN=ghp_a1b2c3d4e5f6g7h8i9j0k1l2 hapax search 토큰 --corpus vault"),
        ];
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(project.join("s1.jsonl"), text).unwrap();
        let (seeds, dropped) =
            extract(&dir, "/Notes", Some("vault"), &Filter::default(), 30).unwrap();
        assert_eq!(seeds.len(), 1);
        let seed = &seeds[0];
        assert_eq!(
            (seed.tool, seed.query.as_str(), seed.user_context.as_str()),
            ("hapax", "빵 레시피", "빵 레시피 노트 찾아줘")
        );
        assert_eq!(seed.opened, ["요리/빵.md"]);
        assert_eq!(
            (dropped.secret, dropped.unexpanded, dropped.glob),
            (1, 0, 0)
        );
        // 말뭉치 이름을 주지 않으면 `hapax search` 는 씨앗이 아니다.
        let (seeds, _) = extract(&dir, "/Notes", None, &Filter::default(), 30).unwrap();
        assert!(seeds.is_empty());
        // 둘째 세션: 따옴표 밖 글롭 글자나 풀지 않은 치환이 든 질의는 버리고 센다. `hapax search` 와 rg 가 한 명령에 있으면 둘 다 씨앗이다.
        let lines = [
            bash("hapax search 뭐야? --corpus vault"),
            bash(r#"hapax search "$Q" --corpus vault"#),
            bash("hapax search \"$(cat <<'EOF'\n질의 글\nEOF\n)\" --corpus vault"),
            bash("hapax search 국수 --corpus vault && rg -l 국수 /home/u/Notes"),
            read("/home/u/Notes/요리/국수.md"),
        ];
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(project.join("s2.jsonl"), text).unwrap();
        let (seeds, dropped) =
            extract(&dir, "/Notes", Some("vault"), &Filter::default(), 30).unwrap();
        let found: Vec<(&str, &str)> = seeds
            .iter()
            .map(|seed| (seed.session.as_str(), seed.tool))
            .collect();
        assert_eq!(found, [("s1", "hapax"), ("s2", "hapax"), ("s2", "bash")]);
        assert_eq!(seeds[1].query, "국수");
        assert!(seeds[2].query.starts_with("hapax search 국수"));
        assert_eq!(seeds[1].opened, ["요리/국수.md"]);
        assert_eq!(seeds[2].opened, ["요리/국수.md"]);
        assert_eq!(
            (dropped.secret, dropped.unexpanded, dropped.glob),
            (1, 2, 1)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn injected_text_is_not_user_context() {
        let plain = serde_json::json!({"type": "user"});
        assert!(!injected(&plain, "노트에서 빵 레시피 찾아줘"));
        assert!(injected(&plain, "<system-reminder>\n…"));
        assert!(injected(&plain, "Base directory for this skill: /x"));
        assert!(injected(&serde_json::json!({"isMeta": true}), "아무 글"));
        // 슬래시 명령은 인자가 있어도 버린다(설정 명령과 가를 수 없다).
        assert!(injected(
            &plain,
            "<command-message>x</command-message>\n<command-name>/model</command-name>\n<command-args>opus</command-args>"
        ));
        assert_eq!(
            without_secrets("찾아줘\nexport GITHUB_TOKEN=ghp_a1b2c3d4e5f6g7h8i9j0k1l2\n끝"),
            "찾아줘\n끝"
        );
    }
}
