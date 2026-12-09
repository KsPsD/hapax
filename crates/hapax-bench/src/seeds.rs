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
//!   셸 따옴표를 풀어 얻는다([`hapax_searches`]). 명령에는 노트 경로가 없지만 hit 경로가 절대 경로라, 뒤에 연
//!   노트는 다른 검색처럼 경로 조각으로 가린다.
//!
//! 비밀처럼 보이는 줄([`crate::notes::looks_secret`])이 질의(`hapax search` 는 명령 전체)에 있으면 씨앗을 버리고,
//! 직전 지시에서는 그 줄을 지운다.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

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

/// 셸 명령을 단순 명령(낱말 목록)으로 나눈다. 따옴표·백슬래시를 풀고, `|`·`;`·`&`·`&&`·`||`·괄호·줄바꿈에서
/// 끊고, 리다이렉트(`>`·`2>&1`·`< f` 등)와 그 대상은 버리고, `#` 주석을 건너뛴다. 변수·명령 치환은 풀지 않고 글자
/// 그대로 둔다. 씨앗을 뽑으려는 근사라 셸 문법 전부를 따르지는 않는다(here-doc 등).
fn simple_commands(command: &str) -> Vec<Vec<String>> {
    let mut commands: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    // 지금 낱말이 비었어도 따옴표로 시작했으면 낱말이다(`''`).
    let mut in_word = false;
    let mut skip_next = false;
    let mut chars = command.chars().peekable();
    let finish =
        |word: &mut String, in_word: &mut bool, words: &mut Vec<String>, skip: &mut bool| {
            if *in_word {
                if *skip {
                    *skip = false;
                } else {
                    words.push(std::mem::take(word));
                }
            }
            word.clear();
            *in_word = false;
        };
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    word.push(q);
                }
            }
            '"' => {
                in_word = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' => match chars.peek() {
                            Some(&next @ ('"' | '\\' | '$' | '`')) => {
                                word.push(next);
                                chars.next();
                            }
                            Some('\n') => {
                                chars.next();
                            }
                            _ => word.push('\\'),
                        },
                        _ => word.push(q),
                    }
                }
            }
            '\\' => match chars.next() {
                Some('\n') | None => {}
                Some(next) => {
                    in_word = true;
                    word.push(next);
                }
            },
            '#' if !in_word => {
                for q in chars.by_ref() {
                    if q == '\n' {
                        break;
                    }
                }
                finish(&mut word, &mut in_word, &mut words, &mut skip_next);
                commands.push(std::mem::take(&mut words));
            }
            '>' | '<' => {
                // 바로 앞이 숫자만인 낱말이면 파일 서술자 번호다(`2>`).
                if in_word && !word.is_empty() && word.chars().all(|d| d.is_ascii_digit()) {
                    word.clear();
                    in_word = false;
                } else {
                    finish(&mut word, &mut in_word, &mut words, &mut skip_next);
                }
                while matches!(chars.peek(), Some('>' | '<' | '&' | '|')) {
                    chars.next();
                }
                skip_next = true;
            }
            '&' if chars.peek() == Some(&'>') => {
                finish(&mut word, &mut in_word, &mut words, &mut skip_next);
                chars.next();
                if chars.peek() == Some(&'>') {
                    chars.next();
                }
                skip_next = true;
            }
            '|' | ';' | '&' | '(' | ')' | '\n' => {
                finish(&mut word, &mut in_word, &mut words, &mut skip_next);
                skip_next = false;
                commands.push(std::mem::take(&mut words));
            }
            c if c.is_whitespace() => finish(&mut word, &mut in_word, &mut words, &mut skip_next),
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    finish(&mut word, &mut in_word, &mut words, &mut skip_next);
    commands.push(words);
    commands.retain(|words| !words.is_empty());
    commands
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

/// 셸 명령 안의 `hapax search` 호출 가운데 `--corpus` 가 `corpus` 인 것의 질의(위치 인자를 공백으로 이은 것).
/// 명령 앞의 변수 대입(`A=1 hapax …`)과 `env`·`command`·`exec`·`time`·`nohup` 은 건너뛴다. `hapax` 는 경로
/// (`~/.cargo/bin/hapax`)여도 된다.
pub fn hapax_searches(command: &str, corpus: &str) -> Vec<String> {
    let mut queries = Vec::new();
    for words in simple_commands(command) {
        let mut rest = words.iter().map(String::as_str).skip_while(|word| {
            matches!(*word, "env" | "command" | "exec" | "time" | "nohup")
                || word.split_once('=').is_some_and(|(name, _)| {
                    !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
                })
        });
        if rest.next().and_then(|program| program.rsplit('/').next()) != Some("hapax")
            || rest.next() != Some("search")
        {
            continue;
        }
        let mut positional: Vec<&str> = Vec::new();
        let mut found_corpus: Option<&str> = None;
        let mut options_done = false;
        while let Some(word) = rest.next() {
            if options_done || !word.starts_with('-') || word == "-" {
                positional.push(word);
            } else if word == "--" {
                options_done = true;
            } else if let Some((name, value)) = word.split_once('=') {
                if name == "--corpus" {
                    found_corpus = Some(value);
                }
            } else if HAPAX_SEARCH_VALUED.contains(&word) {
                let value = rest.next();
                if word == "--corpus" {
                    found_corpus = value;
                }
            }
            // 그 밖(`--json`·`--explain`·`-k5` 처럼 값이 붙은 짧은 선택지)은 질의가 아니다.
        }
        if found_corpus == Some(corpus) && !positional.is_empty() {
            queries.push(positional.join(" "));
        }
    }
    queries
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
                    let hapax = match (name, hapax_corpus) {
                        (Some("Bash"), Some(corpus)) => hapax_searches(field("command"), corpus),
                        _ => Vec::new(),
                    };
                    if !hapax.is_empty() {
                        for query in hapax {
                            events.push(Event::Search {
                                timestamp: timestamp.clone(),
                                tool: "hapax",
                                query,
                                raw: field("command").to_owned(),
                                user_context: last_user.clone(),
                            });
                        }
                        continue;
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
                            }
                        }
                        Some("Grep") if mentions_root(field("path"), root) => Event::Search {
                            timestamp: timestamp.clone(),
                            tool: "grep-tool",
                            query: field("pattern").to_owned(),
                            raw: field("pattern").to_owned(),
                            user_context: last_user.clone(),
                        },
                        Some("Read") => match relative(field("file_path"), root) {
                            Some(file) if file.ends_with(".md") => Event::Read(file),
                            _ => Event::Other,
                        },
                        _ => Event::Other,
                    };
                    events.push(event);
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
            } = event
            else {
                continue;
            };
            if raw.lines().any(looks_secret) || query.lines().any(looks_secret) {
                dropped.secret += 1;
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
        assert_eq!(dropped.secret, 1);
        // 말뭉치 이름을 주지 않으면 `hapax search` 는 씨앗이 아니다.
        let (seeds, _) = extract(&dir, "/Notes", None, &Filter::default(), 30).unwrap();
        assert!(seeds.is_empty());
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
