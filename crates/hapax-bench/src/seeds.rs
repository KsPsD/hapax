//! 에이전트 세션 기록(Claude Code jsonl)에서 특정 말뭉치를 검색한 호출을 뽑는다 — 실제 정보 요구의 씨앗.
//!
//! 한 씨앗 = 검색 호출 하나(rg·grep 셸 명령 또는 Grep 도구) + 그 직전 사용자 지시 일부 +
//! 검색 뒤 `lookahead` 번 안에 연(Read) 대상 말뭉치 노트(`.md`)들(암묵적 정답 후보).
//! 출력은 비공개 자료다. 저장소 밖이나 `data/private/` 아래에만 써라.
//!
//! 잡는 범위: 명령(또는 Grep 경로)에 말뭉치 경로 조각이 든 검색만 잡는다. 작업 폴더가 말뭉치라 상대 경로로
//! 검색한 호출과, 하위 폴더의 서브에이전트 기록은 빠진다. 그래서 씨앗 수는 실제 검색 수보다 적다.
//! 비밀처럼 보이는 줄([`crate::notes::looks_secret`])이 질의에 있으면 씨앗을 버리고, 직전 지시에서는 그 줄을 지운다.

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
    /// `bash` 또는 `grep-tool`.
    pub tool: &'static str,
    /// 셸 명령 전체 또는 Grep 패턴.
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

/// `path` 안에서 `root` 조각 뒤의 상대 경로. 조각 바로 뒤가 `/` 이거나 경로 끝이어야 한다
/// (`/notes` 가 `/notes-old/a.md` 를 잡지 않게).
fn relative(path: &str, root: &str) -> Option<String> {
    let root = root.trim_end_matches('/');
    path.match_indices(root).find_map(|(at, _)| {
        let rest = &path[at + root.len()..];
        (rest.is_empty() || rest.starts_with('/')).then(|| rest.trim_start_matches('/').to_owned())
    })
}

/// 사용자가 쓴 지시가 아니라 하네스가 넣은 글(스킬 본문·작업 알림·압축 요약·system-reminder 등)인가.
fn injected(record: &Value, text: &str) -> bool {
    let flag = |key: &str| record.get(key).and_then(Value::as_bool) == Some(true);
    let text = text.trim_start();
    flag("isMeta")
        || flag("isCompactSummary")
        || flag("isVisibleInTranscriptOnly")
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

fn session_events(path: &Path, root: &str) -> Result<Vec<Event>> {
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
                    let event = match item.get("name").and_then(Value::as_str) {
                        Some("Bash")
                            if field("command").contains(root)
                                && is_search_command(field("command")) =>
                        {
                            Event::Search {
                                timestamp: timestamp.clone(),
                                tool: "bash",
                                query: field("command").to_owned(),
                                user_context: last_user.clone(),
                            }
                        }
                        Some("Grep") if field("path").contains(root) => Event::Search {
                            timestamp: timestamp.clone(),
                            tool: "grep-tool",
                            query: field("pattern").to_owned(),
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

/// `sessions` 아래 프로젝트 폴더들의 세션 jsonl 에서 `root` 를 검색한 호출을 뽑는다.
pub fn extract(
    sessions: &Path,
    root: &str,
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
        let events = session_events(&file, root)?;
        for (index, event) in events.iter().enumerate() {
            let Event::Search {
                timestamp,
                tool,
                query,
                user_context,
            } = event
            else {
                continue;
            };
            if query.lines().any(looks_secret) {
                dropped.secret += 1;
                continue;
            }
            if filter.mentions_excluded(query) || filter.mentions_excluded(user_context) {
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
    }

    #[test]
    fn injected_text_is_not_user_context() {
        let plain = serde_json::json!({"type": "user"});
        assert!(!injected(&plain, "노트에서 빵 레시피 찾아줘"));
        assert!(injected(&plain, "<system-reminder>\n…"));
        assert!(injected(&plain, "Base directory for this skill: /x"));
        assert!(injected(&serde_json::json!({"isMeta": true}), "아무 글"));
        assert_eq!(
            without_secrets("찾아줘\nexport GITHUB_TOKEN=ghp_a1b2c3d4e5f6g7h8i9j0k1l2\n끝"),
            "찾아줘\n끝"
        );
    }
}
