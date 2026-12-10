//! LLM 판정(비공개 평가용).
//!
//! 판정 묶음(`pool` 이 만든 `<qid>.md`)마다 새 맥락의 `claude -p` 를 한 번 부르고, 답을 풀과 대조해
//! qrels 로 쓴다.
//!
//! - 판정자는 기준과 묶음만 본다. 사용자 설정·CLAUDE.md·훅·스킬·플러그인·MCP 를 끄고([`CLAUDE_FLAGS`]),
//!   도구를 주지 않는다. 작업 폴더는 빈 임시 폴더다. 환경은 비우고 `ab-run` 과 같은 허용 목록만 넘긴다([`ENV_ALLOWLIST`]).
//! - 판정 기준은 이 크레이트에 고정한 [`RUBRIC`] 이다.
//! - 답의 문서 집합이 풀과 다르거나 호출이 실패하면 다시 부른다. 정해진 횟수 안에 안 맞으면 오류로 멈춘다.
//!   판정을 못 얻은 시도는 하나도 빠짐없이 `<qid>.failed-<n>.meta.json`(사유·비용·시간)으로, 원래 출력이
//!   있으면 `<qid>.failed-<n>.json` 으로도 남는다. 번호는 실행을 넘어 이어 매기므로 앞 기록을 덮지 않는다.
//! - 질의마다 판정 조건(모델·기준 지문·판정자에게 준 글의 지문·플래그·CLI 판·환경)을 `<qid>.meta.json` 에 남긴다.
//!   파일은 임시 이름으로 쓴 뒤 바꾸고, `<qid>.qrels` 를 마지막에 쓴다.
//! - 이미 qrels 가 있는 질의는 건너뛴다. 그래서 끊긴 판정을 같은 명령으로 이어 갈 수 있다. 부르기 전에 남은
//!   판정을 모두 지금 조건(모델 이름·기준·묶음·플래그·CLI 판)과 대조하고, qrels 가 풀과 같은 문서 집합인지
//!   확인한다. `--model` 별칭이 가리키는 실제 모델과 환경 조건도 폴더 안에서 하나여야 한다. 다르면 오류로 멈춘다.
//!   그래서 한 출력 폴더의 `all.qrels` 는 늘 한 조건의 판정이다. 환경 조건이 없는 옛 판정(`inherit`)만 든 폴더는
//!   요약만 할 수 있고, 새로 부를 질의가 있으면 멈춘다.
//! - 나뉜 질의(`pool --max-packet-chars`, `pool.json` 의 `parts`)는 조각마다 새 맥락으로 한 번씩 부르고 조각 판정을
//!   이어 질의 하나로 쓴다. 끝난 조각은 `<qid>.part-01.json`·`<qid>.part-01.meta.json` 으로 남아 끊겨도 다시 부르지
//!   않고, 조각이 다 끝나야 질의 출력을 쓴다(판정한 질의·`pending` 은 질의 단위 그대로). 질의 지문은 조각 지문들을
//!   이은 것의 sha256 이다. 나누기 한도는 판정 조건이라, 다른 한도로 남은 판정이 있는 폴더에는 이어 쓰지 않는다.
//! - `summary.json`([`Summary`])은 `hapax-eval disagree`·`median --judged` 가 읽어 판정 폴더끼리 조건을 견준다
//!   (`hapax_eval::judged`). 칸 이름을 바꾸면 그쪽도 바꾼다 — 시험 `summary_is_what_hapax_eval_reads` 가 지킨다.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail, ensure};
use hapax_eval::stats::{FNV_OFFSET, fnv1a64};
use serde::{Deserialize, Serialize};

/// 판정 기준. 묶음 앞에 붙여 판정자에게 준다.
pub const RUBRIC: &str = include_str!("judge_rubric.md");

pub fn rubric_fingerprint() -> String {
    fingerprint(RUBRIC)
}

fn fingerprint(text: &str) -> String {
    format!("{:016x}", fnv1a64(FNV_OFFSET, text.as_bytes()))
}

/// 판정 호출의 고정 플래그(`--model` 은 따로 붙인다).
///
/// - `--safe-mode`: CLAUDE.md·스킬·플러그인·훅·MCP 같은 사용자 맞춤을 끈다.
/// - `--setting-sources ""`: 사용자·프로젝트 설정 파일을 읽지 않는다.
/// - `--tools ""`·`--strict-mcp-config`: 도구가 없다.
/// - `--effort high`: 생각 수준을 못 박는다. 설정 파일을 안 읽으면 CLI 기본값을 따르고, 읽으면 사용자 설정을
///   따른다. 생각 양은 수준에 따라 는다 — 파일럿 20묶음(Opus)의 생각 토큰은 기본값 4,263(11묶음에서 생각)·
///   `high` 10,457(18묶음)·`xhigh` 21,207(20묶음)이었다. 같은 수준이어도 모델마다 다르다(같은 4묶음에서 Fable 은
///   Opus 의 2.2배). 그래서 질의마다 생각 토큰을 남긴다([`Call::thinking_tokens`]).
///
/// 이게 없으면 사용자의 전역 지시·훅 출력·생각 수준이 판정에 섞여 판정이 장비마다 달라진다(PR #4 리뷰).
pub const CLAUDE_FLAGS: &[&str] = &[
    "-p",
    "--safe-mode",
    "--setting-sources",
    "",
    "--effort",
    "high",
    "--tools",
    "",
    "--strict-mcp-config",
    "--no-session-persistence",
    "--output-format",
    "json",
];

/// 판정자 환경 조건: 환경을 비우고 허용 목록만 넘겼다([`crate::ab::ENV_PASS`]·`LC_*`, 자동 업데이트 끔).
///
/// `ab-run` 과 같은 함수([`crate::ab::set_child_env`])로 띄운다. 부모 세션의 `CLAUDE_*`(플러그인 폴더·맥락 한도·
/// 세션 연결), 셸의 비밀 토큰, 다른 에이전트로 가는 소켓이 판정자 프로세스에 가지 않는다.
///
/// `ab-run` 과 같이 `ZDOTDIR` 을 빈 임시 폴더로 준다. 판정자는 도구가 없어(`--tools ""`) 셸 명령을 돌리지 않으므로
/// 시작 파일이 변수를 다시 실을 길은 원래 없다 — 실행 조건을 `ab-run` 과 맞추려는 것이고 판정 조건(이 값)은 그대로다.
pub const ENV_ALLOWLIST: &str = "allowlist";
/// 환경 조건 칸이 없는 옛 판정: 부모 환경을 그대로 물려받았다.
pub const ENV_INHERIT: &str = "inherit";

fn env_inherit() -> String {
    ENV_INHERIT.to_owned()
}

/// 묶음 폴더의 발췌 규칙(`pool.json` 의 `excerpt`). 이 칸이나 `pool.json` 이 없으면 v2 전의 묶음이라 `v1` 이다.
const EXCERPT_BEFORE_V2: &str = "v1";

/// 판정자에게 준 글(기준 + 묶음)의 지문. 묶음의 발췌 규칙이 `v1` 이 아니면 규칙 이름도 함께 해시한다.
///
/// 긴 노트가 없는 묶음은 규칙과 무관하게 바이트가 같다. 규칙 이름을 넣어 두면 v1 묶음과 v2 묶음의 판정이 한
/// 폴더에 섞이지 않는다. `v1` 은 이름을 넣지 않아 v2 전의 판정(파일럿 공식 판정)과 지문이 그대로다. 앞에 붙이는
/// 0xFF 는 UTF-8 글에 나오지 않는 바이트라, 규칙 이름을 붙여 해시하는 바이트열은 어떤 글의 바이트열과도 같지 않다.
fn packet_fingerprint(prompt: &str, excerpt: &str) -> String {
    if excerpt == EXCERPT_BEFORE_V2 {
        return fingerprint(prompt);
    }
    let rule = fnv1a64(FNV_OFFSET, &[0xFF]);
    let rule = fnv1a64(rule, format!("excerpt {excerpt}").as_bytes());
    let rule = fnv1a64(rule, &[0xFF]);
    format!("{:016x}", fnv1a64(rule, prompt.as_bytes()))
}

/// 기록용 플래그 문자열. 빈 인자는 `""` 로 보인다.
pub fn flags_label() -> String {
    CLAUDE_FLAGS
        .iter()
        .map(|flag| if flag.is_empty() { "\"\"" } else { flag })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judgment {
    pub docid: String,
    pub grade: u8,
    pub reason: String,
}

/// 판정자 답에서 `qid\tdocid\t등급[\t근거]` 줄만 읽는다. 다른 줄(머리말, 코드 울타리)은 버린다.
/// 등급은 0·1·2 만 받는다.
///
/// 첫 칸(qid)은 보지 않는다. 한 번 부를 때 묶음이 하나라서, 답이 그 묶음의 것인지는 문서 집합이 풀과
/// 같은지([`match_pool`])로 가린다. 판정자가 기준의 예시(`q1`)를 따라 `p18` 을 `q18` 로 쓰는 일이 실제로 있었다.
pub fn parse_answer(text: &str) -> Vec<Judgment> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim().trim_matches('`');
        let mut cells = line.splitn(4, '\t');
        let (Some(_qid), Some(docid), Some(grade)) = (cells.next(), cells.next(), cells.next())
        else {
            continue;
        };
        let grade = match grade.trim() {
            "0" => 0,
            "1" => 1,
            "2" => 2,
            _ => continue,
        };
        if docid.trim().is_empty() {
            continue;
        }
        out.push(Judgment {
            docid: docid.trim().to_owned(),
            grade,
            reason: cells.next().unwrap_or("").trim().to_owned(),
        });
    }
    out
}

/// 답이 풀과 정확히 같은 문서 집합인지 본다. 같으면 풀 순서로 정렬해 돌려주고, 다르면 무엇이 다른지 말한다.
pub fn match_pool(
    pool: &[String],
    answer: &[Judgment],
) -> std::result::Result<Vec<Judgment>, String> {
    let mut sorted = Vec::with_capacity(pool.len());
    let mut missing = 0usize;
    for docid in pool {
        let found: Vec<&Judgment> = answer.iter().filter(|j| &j.docid == docid).collect();
        match found.as_slice() {
            [one] => sorted.push((*one).clone()),
            [] => missing += 1,
            many => {
                if many.iter().any(|j| j.grade != many[0].grade) {
                    return Err(format!("{docid} 를 서로 다른 등급으로 두 번 넘게 판정했다"));
                }
                sorted.push(many[0].clone());
            }
        }
    }
    let extra = answer.iter().filter(|j| !pool.contains(&j.docid)).count();
    if missing > 0 || extra > 0 {
        return Err(format!("풀과 다르다: 빠짐 {missing} · 풀 밖 {extra}"));
    }
    Ok(sorted)
}

/// `claude -p --output-format json` 출력에서 꺼낸 것.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Call {
    pub result: String,
    pub is_error: bool,
    pub model: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub output_tokens: u64,
    /// 출력 토큰 중 생각 토큰(`usage.output_tokens_details.thinking_tokens`). CLI 가 알려 주지 않았거나 이 칸이
    /// 생기기 전의 판정이면 비어 있다(그 수는 원래 출력 `<qid>.json` 의 usage 에 있다).
    #[serde(default)]
    pub thinking_tokens: Option<u64>,
    pub cost_usd: f64,
    pub duration_ms: u64,
}

pub fn parse_cli_json(text: &str) -> Result<Call> {
    let value: serde_json::Value =
        serde_json::from_str(text).context("claude 출력이 JSON 이 아니다")?;
    let usage = &value["usage"];
    let number = |v: &serde_json::Value| v.as_u64().unwrap_or(0);
    let model = value["modelUsage"]
        .as_object()
        .map(|models| models.keys().cloned().collect::<Vec<_>>().join("+"))
        .unwrap_or_default();
    Ok(Call {
        result: value["result"].as_str().unwrap_or("").to_owned(),
        is_error: value["is_error"].as_bool().unwrap_or(true),
        model,
        input_tokens: number(&usage["input_tokens"]),
        cache_read_tokens: number(&usage["cache_read_input_tokens"]),
        cache_creation_tokens: number(&usage["cache_creation_input_tokens"]),
        output_tokens: number(&usage["output_tokens"]),
        thinking_tokens: usage["output_tokens_details"]["thinking_tokens"].as_u64(),
        cost_usd: value["total_cost_usd"].as_f64().unwrap_or(0.0),
        duration_ms: number(&value["duration_ms"]),
    })
}

/// 새 맥락의 `claude -p` 를 빈 작업 폴더에서 한 번 부른다. 환경은 비우고 `env_pass` 만 넘긴다([`ENV_ALLOWLIST`]).
/// 원래 출력과, 실행이 실패로 끝났으면 그 사유를 돌려준다. 실패해도 출력을 버리지 않는다(비용이 남아 있을 수 있다).
fn call_claude(
    claude: &Path,
    model: &str,
    prompt: &str,
    workdir: &Path,
    zdotdir: &Path,
    env_pass: &[(String, String)],
) -> Result<(String, Option<String>)> {
    use std::io::Write as _;
    let mut command = Command::new(claude);
    crate::ab::set_child_env(&mut command, env_pass, None, Some(zdotdir))?;
    let mut child = command
        .args(CLAUDE_FLAGS)
        .args(["--model", model])
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("{} 를 실행하지 못했다", claude.display()))?;
    // 쓰기를 따로 돌린다. 자식이 stdin 을 다 읽기 전에 stdout·stderr 를 채우면 한 스레드로는 서로 기다린다.
    let mut stdin = child.stdin.take().context("stdin 을 열지 못했다")?;
    let input = prompt.to_owned();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let output = child.wait_with_output()?;
    let written = writer.join();
    let (stdout, not_utf8) = match String::from_utf8(output.stdout) {
        Ok(text) => (text, false),
        Err(error) => (String::from_utf8_lossy(error.as_bytes()).into_owned(), true),
    };
    // 자식이 일찍 끝나면 쓰기는 BrokenPipe 로 실패한다. 그때는 자식의 종료 상태와 stderr 가 더 쓸모 있다.
    let problem = if !output.status.success() {
        Some(format!(
            "claude 가 {} 로 끝났다: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    } else {
        match written {
            Ok(Err(error)) => Some(format!("claude 에 묶음을 다 쓰지 못했다: {error}")),
            Err(_) => Some("stdin 쓰기 스레드가 멈췄다".to_owned()),
            Ok(Ok(())) if not_utf8 => Some("claude 출력이 UTF-8 이 아니다".to_owned()),
            Ok(Ok(())) => None,
        }
    };
    Ok((stdout, problem))
}

/// 시도 하나에서 얻은 것.
enum Outcome {
    Judged(Call, Vec<Judgment>),
    /// 판정을 못 얻었다. 출력을 읽었으면 그 호출 기록(비용)도 있다.
    Failed(Option<Call>, String),
}

/// 원래 출력을 판정으로 읽는다. 실행 실패·오류 결과·형식 위반은 사유와 함께 돌려준다.
fn read_attempt(raw: &str, run_problem: Option<String>, docs: &[String]) -> Outcome {
    let call = parse_cli_json(raw);
    if let Some(problem) = run_problem {
        return Outcome::Failed(call.ok(), problem);
    }
    match call {
        Err(error) => Outcome::Failed(None, format!("{error:#}")),
        Ok(call) if call.is_error => {
            Outcome::Failed(Some(call), "claude 가 오류 결과를 냈다".to_owned())
        }
        Ok(call) => match match_pool(docs, &parse_answer(&call.result)) {
            Ok(judgments) => Outcome::Judged(call, judgments),
            Err(problem) => Outcome::Failed(Some(call), problem),
        },
    }
}

/// 판정을 못 얻은 시도 하나(`<qid>.failed-<n>.meta.json`). 원래 출력이 있으면 `<qid>.failed-<n>.json` 에 있다.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailedAttempt {
    pub qid: String,
    pub problem: String,
    /// 판정 조건(`QueryLog` 와 같은 칸). 요약은 지금 조건과 같은 실패만 비용에 넣는다.
    /// 조건 칸이 없던 옛 기록(8e07701)도 읽는다 — 빈 칸이라 다른 조건으로 센다.
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub rubric: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub flags: String,
    #[serde(default)]
    pub cli_version: String,
    /// 환경 조건([`ENV_ALLOWLIST`]). 이 칸이 없던 옛 기록은 [`ENV_INHERIT`] 다.
    #[serde(default = "env_inherit")]
    pub env: String,
    /// 묶음 나누기 한도(`pool.json` 의 `max_packet_chars`, 나누지 않았으면 0 이고 쓰지 않는다).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_packet_chars: usize,
    /// 나뉜 질의의 조각 하나를 부른 시도면 그 조각 묶음 파일 이름. 그때 `prompt` 는 조각의 지문이다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    /// 출력에 적힌 실제 모델(출력을 못 읽었으면 빈 칸).
    #[serde(default)]
    pub actual_model: String,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub wall_secs: f64,
}

impl FailedAttempt {
    /// 지금 조건(`expected`, 질의의 것)과 같은 시도인지. 조각 시도면 그 조각의 지문(`parts`: 나뉜 질의의 조각
    /// 파일 이름과 지문)과 견준다.
    fn same_condition(&self, expected: &QueryLog, parts: &[(String, String)]) -> bool {
        let prompt = match &self.part {
            None => &expected.prompt,
            Some(file) => match parts.iter().find(|(name, _)| name == file) {
                Some((_, fingerprint)) => fingerprint,
                None => return false,
            },
        };
        (
            &self.model,
            &self.rubric,
            &self.prompt,
            &self.flags,
            &self.cli_version,
            &self.env,
            self.max_packet_chars,
        ) == (
            &expected.model,
            &expected.rubric,
            prompt,
            &expected.flags,
            &expected.cli_version,
            &expected.env,
            expected.max_packet_chars,
        )
    }
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// 실패한 시도를 다음 빈 번호로 남기고 사유를 돌려준다. 앞선 실행의 기록을 덮지 않는다.
fn record_failure(out: &Path, raw: &str, failure: FailedAttempt) -> Result<String> {
    let prefix = format!("{}.failed-", failure.qid);
    let mut last = 0usize;
    for entry in fs::read_dir(out)? {
        let name = entry?.file_name();
        let Some(rest) = name.to_str().and_then(|name| name.strip_prefix(&prefix)) else {
            continue;
        };
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = digits.parse::<usize>() {
            last = last.max(n);
        }
    }
    let stem = format!("{prefix}{}", last + 1);
    if !raw.is_empty() {
        write_atomic(&out.join(format!("{stem}.json")), raw)?;
    }
    write_atomic(
        &out.join(format!("{stem}.meta.json")),
        &serde_json::to_string_pretty(&failure)?,
    )?;
    Ok(failure.problem)
}

/// 폴더에 남은 실패 기록.
fn read_failures(out: &Path) -> Result<Vec<FailedAttempt>> {
    let mut failures = Vec::new();
    for entry in fs::read_dir(out)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if !(name.contains(".failed-") && name.ends_with(".meta.json")) {
            continue;
        }
        failures.push(
            serde_json::from_str(&fs::read_to_string(&path)?)
                .with_context(|| format!("{} 를 읽지 못했다", path.display()))?,
        );
    }
    Ok(failures)
}

/// 질의 하나의 판정 조건과 결과(`<qid>.meta.json`). 나뉜 질의의 조각 하나의 판정 기록(`<qid>.part-01.meta.json`)도
/// 이 꼴이다(`part` 가 있고 `prompt` 는 조각의 지문).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryLog {
    pub qid: String,
    /// 조각 판정 기록이면 그 조각 묶음 파일 이름.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    /// `--model` 로 준 이름. 실제 모델은 `call.model` 이다.
    pub model: String,
    /// 판정 기준 지문.
    pub rubric: String,
    /// 판정자에게 준 글(기준 + 묶음)의 지문. 말뭉치·풀·본문 자르기가 바뀌면 달라진다. 묶음의 발췌 규칙이 v1 이
    /// 아니면 규칙 이름도 들어간다([`packet_fingerprint`]). 나뉜 질의는 조각 지문들을 이은 것의 sha256 이다
    /// ([`split_fingerprint`]).
    pub prompt: String,
    /// claude 호출 플래그([`flags_label`]).
    pub flags: String,
    /// `claude --version` 출력.
    pub cli_version: String,
    /// 환경 조건: [`ENV_ALLOWLIST`](새 판정) 또는 [`ENV_INHERIT`](이 칸이 없던 옛 판정 — 부모 환경을 물려받았다).
    #[serde(default = "env_inherit")]
    pub env: String,
    /// 묶음 나누기 한도(`pool.json` 의 `max_packet_chars`). 나누지 않았으면 0 이고 쓰지 않는다(그 칸이 생기기 전의
    /// 판정과 같은 꼴).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_packet_chars: usize,
    pub pairs: usize,
    /// 판정을 얻은 실행에서 부른 횟수(앞 시도들은 `<qid>.failed-<n>.meta.json` 에 있다). 나뉜 질의는 조각들의 합이다.
    pub attempts: usize,
    /// 판정을 얻은 시도의 벽시계 시간. 나뉜 질의는 조각들의 합이다.
    pub wall_secs: f64,
    /// 판정을 얻은 호출. 나뉜 질의는 조각 호출들의 토큰·비용·시간 합이다([`sum_calls`]).
    pub call: Call,
    /// 나뉜 질의면 조각마다의 기록(조각 순서). 나뉘지 않은 질의는 비어 있고 쓰지 않는다.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<PartLog>,
}

/// 나뉜 질의의 조각 하나의 판정(`<qid>.meta.json` 의 `parts`). 조건은 질의 기록과 같고 지문만 조각의 것이다.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartLog {
    /// 조각 묶음 파일 이름(`<qid>.part-01.md`).
    pub file: String,
    /// 판정자에게 준 글(기준 + 조각)의 지문.
    pub prompt: String,
    pub pairs: usize,
    pub attempts: usize,
    pub wall_secs: f64,
    pub call: Call,
}

/// 조각 호출들의 합: 토큰·비용·시간을 더한다. 생각 토큰은 모르는 조각이 하나라도 있으면 모른다. 실제 모델은 조각
/// 모두 같아야 한다 — 다르면 멈춘다. 부르기 전 대조와 [`answer`] 가 먼저 막지만, 질의 출력을 쓰기 전에 한 번 더 본다
/// (모델이 다른 조각 판정을 질의 하나로 합치지 않는다).
fn sum_calls(calls: &[&Call]) -> Result<Call> {
    let models: BTreeSet<&str> = calls.iter().map(|call| call.model.as_str()).collect();
    ensure!(
        models.len() == 1,
        "조각 판정의 실제 모델이 하나가 아니다: {models:?} — 다른 --out 을 써라"
    );
    Ok(Call {
        result: String::new(),
        is_error: false,
        model: calls[0].model.clone(),
        input_tokens: calls.iter().map(|call| call.input_tokens).sum(),
        cache_read_tokens: calls.iter().map(|call| call.cache_read_tokens).sum(),
        cache_creation_tokens: calls.iter().map(|call| call.cache_creation_tokens).sum(),
        output_tokens: calls.iter().map(|call| call.output_tokens).sum(),
        thinking_tokens: calls.iter().map(|call| call.thinking_tokens).sum(),
        cost_usd: calls.iter().map(|call| call.cost_usd).sum(),
        duration_ms: calls.iter().map(|call| call.duration_ms).sum(),
    })
}

/// 출력 폴더 전체의 요약(`summary.json`). 이번 실행분이 아니라 폴더에 있는 판정 전부를 모은다.
#[derive(Debug, Serialize)]
pub struct Summary {
    pub model: String,
    pub rubric: String,
    pub flags: String,
    /// 폴더 판정의 환경 조건(판정이 하나도 없으면 지금 조건). 섞임 검사가 하나로 묶는다.
    pub env: String,
    /// 묶음의 발췌 규칙(`pool.json` 의 `excerpt`, 없으면 `v1`).
    pub excerpt: String,
    /// 묶음 나누기 한도(`pool.json` 의 `max_packet_chars`, 없으면 0 = 나누지 않음). `hapax-eval` 이 판정 폴더끼리
    /// 견준다(나뉜 판정과 안 나뉜 판정을 합치지 않는다).
    pub max_packet_chars: usize,
    /// 판정에 쓰인 CLI 판. 이어 가기가 판이 다른 판정을 막으므로 하나다.
    pub cli_versions: BTreeSet<String>,
    /// 판정에 쓰인 실제 모델(`--model` 별칭이 가리킨 것). 하나여야 한다.
    pub models: BTreeSet<String>,
    /// 묶음을 만든 노트 사본의 sha256(`pool.json` 이 있으면).
    pub snapshot: Option<String>,
    /// 묶음 폴더 `pool.json` 의 sha256(없으면 비어 있다). `hapax-eval disagree`·`median --judged` 가 판정 폴더끼리
    /// 같은 묶음인지, 셋째 묶음의 `like` 가 이 묶음을 가리키는지 견준다.
    pub pool_json_sha256: Option<String>,
    /// 묶음 폴더 `pool.tsv` 의 sha256.
    pub pool_tsv_sha256: String,
    /// 묶음 `pool.json` 의 `like`(`pool --like` 로 만든 셋째 묶음이면 처음 묶음의 `pool.json`·`pool.tsv` sha256).
    pub like: Option<serde_json::Value>,
    pub judged_now: usize,
    pub skipped: usize,
    /// 판정이 끝난 질의 수와 아직 안 한 질의 수.
    pub judged: usize,
    pub pending: usize,
    pub pairs: usize,
    /// 판정을 얻은 시도의 시간 합. 실패한 시도의 시간은 `failed_wall_secs` 에 따로 있다.
    pub wall_secs: f64,
    /// 판정을 얻은 질의의 비용과, 지금 조건과 같은 실패한 시도의 비용 합. 끝나지 않은 나뉜 질의의 끝난 조각 비용은
    /// 넣지 않는다 — 질의가 끝나야 그 질의 비용으로 들고, 그 전에는 `pending_parts_cost_usd` 에 따로 있다.
    pub cost_usd: f64,
    /// 생각 토큰 합. 모르는 판정이 하나라도 있으면 비어 있다.
    pub thinking_tokens: Option<u64>,
    /// 폴더에 남은 실패 기록(앞선 실행 것 포함) 가운데 지금 조건과 같은 것의 수·비용·시간.
    pub failed_attempts: usize,
    pub failed_cost_usd: f64,
    pub failed_wall_secs: f64,
    /// 다른 조건(또는 풀에 없는 질의)의 실패 기록 수. 비용에 넣지 않는다.
    pub failed_other_conditions: usize,
    /// 끝나지 않은(`pending`) 나뉜 질의에 남은 끝난 조각 판정(`<qid>.part-01.meta.json` 등)의 수와 비용 합.
    /// `cost_usd` 에는 넣지 않는다. `--qid` 로 나눠 돌리거나 나뉜 질의를 끝내지 않고 멈췄을 때 이미 쓴 돈을 여기서
    /// 본다. 나누지 않은 묶음(한도 0)이면 쓰지 않는다.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_parts: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_parts_cost_usd: Option<f64>,
    pub queries: Vec<QueryLog>,
}

pub struct Options<'a> {
    pub packets: &'a Path,
    pub out: &'a Path,
    pub model: &'a str,
    /// claude 실행 파일. `/` 가 들어 있으면 지금 폴더 기준 경로로 풀고, 아니면 PATH 에서 찾는다.
    pub claude: &'a str,
    pub attempts: usize,
    pub qids: &'a [String],
    /// 판정자에게 넘길 부모 환경(보통 [`crate::ab::inherited_env_to_pass`]). 이 밖은 지운다.
    pub env_pass: &'a [(String, String)],
}

/// `packets/pool.tsv`(qid\tdocid, 묶음에 보인 순서)를 읽는다.
pub fn read_pool(packets: &Path) -> Result<Vec<(String, Vec<String>)>> {
    let path = packets.join("pool.tsv");
    let text =
        fs::read_to_string(&path).with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
    let mut pool: Vec<(String, Vec<String>)> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let Some((qid, docid)) = line.split_once('\t') else {
            bail!("{} {}행: qid 탭 docid 가 아니다", path.display(), index + 1);
        };
        match pool.last_mut() {
            Some((last, docs)) if last == qid => docs.push(docid.to_owned()),
            _ => {
                ensure!(
                    pool.iter().all(|(q, _)| q != qid),
                    "{} {}행: {qid} 가 떨어져 두 번 나온다",
                    path.display(),
                    index + 1
                );
                pool.push((qid.to_owned(), vec![docid.to_owned()]));
            }
        }
    }
    Ok(pool)
}

/// `path` 에 임시 이름으로 쓴 뒤 이름을 바꾼다. 쓰다 끊겨도 반쯤 쓴 파일이 제 이름으로 남지 않는다.
fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    let name = path
        .file_name()
        .context("파일 이름이 없다")?
        .to_string_lossy()
        .into_owned();
    let partial = path.with_file_name(format!("{name}.partial"));
    fs::write(&partial, contents)?;
    fs::rename(&partial, path)?;
    Ok(())
}

/// qrels 본문이 이 질의·풀과 맞는지 본다: 줄마다 `qid 0 docid 등급`, 등급 0–2, 문서 집합이 풀과 같다.
pub fn verify_qrels(qid: &str, pool: &[String], text: &str) -> std::result::Result<(), String> {
    let mut seen = BTreeSet::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let cells: Vec<&str> = line.split_whitespace().collect();
        let [q, _, docid, grade] = cells.as_slice() else {
            return Err(format!("qrels 줄 형식이 아니다: {line}"));
        };
        if *q != qid || !matches!(*grade, "0" | "1" | "2") {
            return Err(format!("qrels 줄이 이 질의의 0–2 등급이 아니다: {line}"));
        }
        if !seen.insert((*docid).to_owned()) {
            return Err(format!("qrels 에 {docid} 가 두 번 있다"));
        }
    }
    let expected: BTreeSet<String> = pool.iter().cloned().collect();
    if seen != expected {
        let missing = expected.difference(&seen).count();
        let extra = seen.difference(&expected).count();
        return Err(format!(
            "qrels 가 풀과 다르다: 빠짐 {missing} · 풀 밖 {extra}"
        ));
    }
    Ok(())
}

/// 남은 판정 기록이 지금 조건과 같은지 본다. 다르면 무엇이 다른지 말한다. 환경 조건(`env`)은 여기서 보지 않고
/// 폴더 단위로 본다([`run`]: 섞이면 멈추고, 옛 조건 폴더에 새로 부를 질의가 있으면 멈춘다).
fn same_condition(log: &QueryLog, expected: &QueryLog) -> std::result::Result<(), String> {
    let fields = [
        ("모델", &log.model, &expected.model),
        ("기준 지문", &log.rubric, &expected.rubric),
        ("묶음(판정자에게 준 글) 지문", &log.prompt, &expected.prompt),
        ("플래그", &log.flags, &expected.flags),
        ("CLI 판", &log.cli_version, &expected.cli_version),
        (
            "묶음 나누기 한도(max_packet_chars)",
            &log.max_packet_chars.to_string(),
            &expected.max_packet_chars.to_string(),
        ),
    ];
    for (name, had, now) in fields {
        if had != now {
            return Err(format!("{name}: 남은 판정 {had} · 지금 {now}"));
        }
    }
    Ok(())
}

/// `command` 에 `--version` 을 붙여 부른 출력. 실패하면 `?`. 부르는 쪽이 판정·실험 호출과 같은 비운 환경
/// ([`crate::ab::set_child_env`])을 먼저 입힌다.
pub(crate) fn version_of(mut command: Command) -> String {
    command
        .arg("--version")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .unwrap_or_else(|| "?".to_owned())
}

/// `/` 가 든 실행 파일 경로는 지금 폴더 기준으로 푼다(판정은 임시 폴더에서 돌아서 상대 경로가 깨진다).
pub(crate) fn resolve_claude(claude: &str) -> Result<PathBuf> {
    if claude.contains('/') {
        fs::canonicalize(claude).with_context(|| format!("{claude} 가 없다"))
    } else {
        Ok(PathBuf::from(claude))
    }
}

/// 판정 한 번의 임시 폴더: 빈 작업 폴더(`work/`)와 셸 시작 파일을 막는 빈 `ZDOTDIR`(`zdotdir/`). 놓을 때 지운다.
struct TempRoot {
    root: PathBuf,
    work: PathBuf,
    zdotdir: PathBuf,
}

impl TempRoot {
    fn new() -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hapax-judge-{}-{nanos}", std::process::id()));
        let work = root.join("work");
        let zdotdir = root.join("zdotdir");
        fs::create_dir_all(&work)?;
        fs::create_dir_all(&zdotdir)?;
        Ok(Self {
            root,
            work,
            zdotdir,
        })
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// 판정자를 한 번 부르는 단위: 묶음 파일 하나(나뉘지 않은 질의는 `<qid>.md`, 나뉜 질의는 조각 하나).
struct Unit {
    /// 묶음 파일 이름.
    file: String,
    docs: Vec<String>,
    /// 판정자에게 줄 글(기준 + 묶음)과 그 지문.
    prompt: String,
    fingerprint: String,
}

impl Unit {
    /// 조각 판정 기록의 이름 줄기(`<qid>.part-01`). 출력 폴더에 `<줄기>.json`(원래 출력)과 `<줄기>.meta.json`
    /// (조건·호출, 마지막에 쓴다)을 남긴다.
    fn stem(&self) -> &str {
        self.file.strip_suffix(".md").unwrap_or(&self.file)
    }
}

/// 나뉜 질의의 지문: 조각 지문들을 조각 순서대로 줄바꿈으로 이은 글의 sha256(64자). 나뉘지 않은 질의의 지문(16자)과
/// 겹치지 않고, 조각 하나라도 바뀌거나 나누는 자리가 바뀌면 달라진다. 질의 하나의 값이라 `hapax-eval` 의 질의별 지문
/// 대조가 그대로 돈다.
fn split_fingerprint(units: &[Unit]) -> String {
    let joined: Vec<&str> = units.iter().map(|unit| unit.fingerprint.as_str()).collect();
    crate::pool::sha256_hex(joined.join("\n").as_bytes())
}

/// 나뉜 질의 → 조각별 docid.
type Parts = std::collections::BTreeMap<String, Vec<Vec<String>>>;

/// 묶음 폴더 `pool.json` 의 나누기 기록: 한도(`max_packet_chars`, 없으면 0)와 나뉜 질의마다 조각별 docid(`parts`).
/// 조각은 `pool.tsv` 의 그 질의 문서를 순서대로 둘 이상으로 나눈 것이어야 한다.
fn read_split(
    meta: Option<&serde_json::Value>,
    pool: &[(String, Vec<String>)],
) -> Result<(usize, Parts)> {
    let Some(meta) = meta else {
        return Ok((0, Parts::new()));
    };
    let limit =
        match &meta["max_packet_chars"] {
            serde_json::Value::Null => 0,
            value => usize::try_from(value.as_u64().with_context(|| {
                format!("pool.json 의 max_packet_chars 가 수가 아니다: {value}")
            })?)?,
        };
    let parts: Parts = match &meta["parts"] {
        serde_json::Value::Null => Parts::new(),
        value => {
            serde_json::from_value(value.clone()).context("pool.json 의 parts 를 읽지 못했다")?
        }
    };
    ensure!(
        limit > 0 || parts.is_empty(),
        "pool.json 에 parts 가 있는데 max_packet_chars 가 없다"
    );
    let qids: BTreeSet<&str> = pool.iter().map(|(qid, _)| qid.as_str()).collect();
    for (qid, chunks) in &parts {
        let docs = pool
            .iter()
            .find(|(q, _)| q == qid)
            .map(|(_, docs)| docs)
            .with_context(|| format!("pool.json 의 parts 에 든 {qid} 가 pool.tsv 에 없다"))?;
        ensure!(
            chunks.len() >= 2
                && chunks.iter().all(|chunk| !chunk.is_empty())
                && chunks.iter().flatten().eq(docs.iter()),
            "pool.json 의 {qid} 조각이 pool.tsv 의 문서를 순서대로 둘 이상으로 나눈 것이 아니다"
        );
        for index in 0..chunks.len() {
            let file = crate::pool::part_file(qid, index, chunks.len());
            let stem = file.strip_suffix(".md").unwrap_or(&file);
            ensure!(
                !qids.contains(stem),
                "{qid} 의 조각 {file} 이 질의 {stem} 의 묶음 이름과 같다"
            );
        }
    }
    Ok((limit, parts))
}

/// 출력 폴더에 남은 판정 기록 가운데 묶음 나누기 한도가 지금과 다른 것이 있으면 멈춘다. 나뉜 판정과 안 나뉜 판정
/// (또는 다른 한도의 판정)을 한 폴더에 섞지 않는다. 끝나지 않은 질의의 조각 기록까지 보므로, 끝난 질의가 하나도
/// 없어도 다른 한도로 이어 가지 않는다.
///
/// 보는 것은 `pool.tsv` 의 qid 로 이름이 정해지는 기록뿐이다: 질의 기록 `<qid>.meta.json` 과 조각 기록
/// `<qid>.part-<번호>.meta.json`. 실패 기록(`<qid>.failed-<n>.meta.json`)은 요약이 조건을 따로 견주므로 뺀다. 같은
/// 폴더의 다른 `*.meta.json`(예: `hapax-eval median` 의 `merged.qrels.meta.json`)은 판정 기록이 아니라 보지 않는다.
fn check_split_limit(out: &Path, pool: &[(String, Vec<String>)], limit: usize) -> Result<()> {
    let qids: BTreeSet<&str> = pool.iter().map(|(qid, _)| qid.as_str()).collect();
    let is_record = |stem: &str| {
        qids.contains(stem)
            || stem.rsplit_once(".part-").is_some_and(|(qid, n)| {
                qids.contains(qid) && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
            })
    };
    for entry in fs::read_dir(out)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".meta.json") else {
            continue;
        };
        if name.contains(".failed-") || !is_record(stem) {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path)?)
            .with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
        let had = value["max_packet_chars"].as_u64().unwrap_or(0);
        ensure!(
            had == limit as u64,
            "{name}: 남은 판정과 지금 조건이 다르다 — 묶음 나누기 한도(max_packet_chars): 남은 판정 {had} · 지금 {limit}. \
             나뉜 판정과 안 나뉜 판정(또는 다른 한도의 판정)은 한 폴더에 섞지 않는다 — 다른 --out 을 써라"
        );
    }
    Ok(())
}

/// 판정을 못 얻은 시도의 기록. `expected` 는 부른 단위의 조건이다(조각이면 조각의 지문과 `part`).
fn failure_of(
    expected: &QueryLog,
    call: Option<&Call>,
    problem: String,
    wall_secs: f64,
) -> FailedAttempt {
    FailedAttempt {
        qid: expected.qid.clone(),
        problem,
        model: expected.model.clone(),
        rubric: expected.rubric.clone(),
        prompt: expected.prompt.clone(),
        flags: expected.flags.clone(),
        cli_version: expected.cli_version.clone(),
        env: expected.env.clone(),
        max_packet_chars: expected.max_packet_chars,
        part: expected.part.clone(),
        actual_model: call.map(|call| call.model.clone()).unwrap_or_default(),
        cost_usd: call.map_or(0.0, |call| call.cost_usd),
        wall_secs,
    }
}

/// 판정을 얻은 부름 하나.
struct Answered {
    raw: String,
    wall: f64,
    call: Call,
    judgments: Vec<Judgment>,
    attempts: usize,
}

/// 묶음 파일 하나(`unit`)를 판정자에게 준다. 실패하면 `attempts` 번까지 다시 부르고, 시도마다 실패 기록을 남긴다.
/// `models` 는 이 폴더 판정의 실제 모델이다 — 다른 모델이 답하면 바로 멈춘다. `label` 은 오류 문구의 앞머리다.
fn answer(
    claude: &Path,
    options: &Options<'_>,
    temp: &TempRoot,
    unit: &Unit,
    expected: &QueryLog,
    models: &BTreeSet<String>,
    label: &str,
) -> Result<Answered> {
    let mut last_problem = String::new();
    for attempt in 1..=options.attempts {
        let started = Instant::now();
        // 띄우지도 못했으면(실행 파일·입출력 문제) 판정 실패가 아니라 환경 문제라 바로 멈춘다.
        let (raw, run_problem) = call_claude(
            claude,
            options.model,
            &unit.prompt,
            &temp.work,
            &temp.zdotdir,
            options.env_pass,
        )
        .with_context(|| format!("{label}: claude 를 띄우지 못했다"))?;
        let wall = started.elapsed().as_secs_f64();
        let (call, problem) = match read_attempt(&raw, run_problem, &unit.docs) {
            Outcome::Judged(call, judgments) => match models.first() {
                // 별칭이 다른 모델을 가리키게 됐다. 다시 불러도 같으니 바로 멈춘다.
                Some(model) if *model != call.model => {
                    let problem = format!(
                        "실제 모델 {} 가 이 폴더의 판정({model})과 다르다 — 다른 --out 을 써라",
                        call.model
                    );
                    record_failure(
                        options.out,
                        &raw,
                        failure_of(expected, Some(&call), problem.clone(), wall),
                    )?;
                    bail!("{label}: {problem}");
                }
                _ => {
                    return Ok(Answered {
                        raw,
                        wall,
                        call,
                        judgments,
                        attempts: attempt,
                    });
                }
            },
            Outcome::Failed(call, problem) => (call, problem),
        };
        last_problem = record_failure(
            options.out,
            &raw,
            failure_of(expected, call.as_ref(), problem, wall),
        )?;
    }
    bail!(
        "{label}: {}번 불러도 판정을 얻지 못했다 — {last_problem} (시도마다 {}.failed-<n>.meta.json 에 남았다)",
        options.attempts,
        expected.qid
    )
}

/// 판정이 끝난 질의의 출력을 쓴다: `<qid>.json`(원래 출력)·`<qid>.reasons.tsv`·`<qid>.meta.json`, 마지막에
/// `<qid>.qrels`(있으면 그 질의의 판정이 다 쓰였다는 뜻이다).
fn write_query(out: &Path, raw: &str, judgments: &[&Judgment], log: &QueryLog) -> Result<()> {
    let qid = &log.qid;
    write_atomic(&out.join(format!("{qid}.json")), raw)?;
    let reasons: String = judgments
        .iter()
        .map(|j| format!("{}\t{}\t{}\n", j.docid, j.grade, j.reason))
        .collect();
    write_atomic(&out.join(format!("{qid}.reasons.tsv")), &reasons)?;
    write_atomic(
        &out.join(format!("{qid}.meta.json")),
        &serde_json::to_string_pretty(log)?,
    )?;
    let qrels: String = judgments
        .iter()
        .map(|j| format!("{qid} 0 {} {}\n", j.docid, j.grade))
        .collect();
    write_atomic(&out.join(format!("{qid}.qrels")), &qrels)
}

/// 묶음을 판정해 `out/<qid>.qrels`·`<qid>.reasons.tsv`·`<qid>.json`(원래 출력)·`<qid>.meta.json`(조건),
/// 끝에 폴더 전체의 `all.qrels`·`summary.json` 을 쓴다.
///
/// 나뉜 질의(`pool.json` 의 `parts`)는 조각마다 새 맥락으로 한 번씩 부르고, 답은 조각의 문서와 대조한다. 끝난 조각은
/// `<qid>.part-01.json`(원래 출력)·`<qid>.part-01.meta.json`(조건·호출)으로 남아, 끊겨도 다시 부르지 않는다. 조각이
/// 다 끝나야 질의 출력을 쓴다: `<qid>.json` 은 조각 원래 출력의 배열, `<qid>.reasons.tsv`·`<qid>.qrels` 는 조각
/// 판정을 묶음 순서로 이은 것, `<qid>.meta.json` 은 조각 호출의 합과 조각마다의 기록(`parts`)이다.
pub fn run(options: &Options<'_>) -> Result<Summary> {
    ensure!(options.attempts >= 1, "attempts 는 1 이상이어야 한다");
    let claude = resolve_claude(options.claude)?;
    let pool = read_pool(options.packets)?;
    let chosen: Vec<&(String, Vec<String>)> = if options.qids.is_empty() {
        pool.iter().collect()
    } else {
        options
            .qids
            .iter()
            .map(|qid| {
                pool.iter()
                    .find(|(q, _)| q == qid)
                    .with_context(|| format!("{qid} 가 pool.tsv 에 없다"))
            })
            .collect::<Result<_>>()?
    };
    fs::create_dir_all(options.out)?;
    let temp = TempRoot::new()?;
    // 판 확인도 판정 호출과 같은 비운 환경으로 부른다(부모 환경이 판정자 실행 파일에 가지 않게).
    let mut version = Command::new(&claude);
    crate::ab::set_child_env(&mut version, options.env_pass, None, Some(&temp.zdotdir))?;
    let cli_version = version_of(version);
    // 판을 못 읽으면 실행 파일부터 잘못됐다. 판정 실패로 세지 않고 바로 멈춘다.
    ensure!(
        cli_version != "?",
        "`{} --version` 이 실패했다 — claude 실행 파일을 확인하라",
        claude.display()
    );
    // 묶음 폴더의 기록. 없으면(파일럿 공식 묶음) 사본도 규칙도 모른다 — 규칙은 v2 전의 것(v1)이다.
    let pool_json: Option<Vec<u8>> = match fs::read(options.packets.join("pool.json")) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("pool.json 을 읽지 못했다"),
    };
    let pool_meta: Option<serde_json::Value> = pool_json
        .as_deref()
        .map(|bytes| serde_json::from_slice(bytes).context("pool.json 을 읽지 못했다"))
        .transpose()?;
    let pool_json_sha256 = pool_json.as_deref().map(crate::pool::sha256_hex);
    let pool_tsv_sha256 = crate::pool::sha256_hex(&fs::read(options.packets.join("pool.tsv"))?);
    let excerpt = match pool_meta.as_ref().map(|meta| &meta["excerpt"]) {
        None | Some(serde_json::Value::Null) => EXCERPT_BEFORE_V2.to_owned(),
        Some(serde_json::Value::String(rule)) => rule.clone(),
        Some(other) => bail!("pool.json 의 excerpt 가 글이 아니다: {other}"),
    };
    let (max_packet_chars, parts) = read_split(pool_meta.as_ref(), &pool)?;
    // 부르기 전에, 다른 나누기 한도로 남은 판정이 있으면 멈춘다.
    check_split_limit(options.out, &pool, max_packet_chars)?;
    // 질의의 부름 단위(나뉘지 않았으면 하나)와 질의의 지금 조건.
    let expected = |qid: &str, docs: &[String]| -> Result<(Vec<Unit>, QueryLog)> {
        let files: Vec<(String, Vec<String>)> = match parts.get(qid) {
            None => vec![(format!("{qid}.md"), docs.to_vec())],
            Some(chunks) => chunks
                .iter()
                .enumerate()
                .map(|(index, chunk)| {
                    (
                        crate::pool::part_file(qid, index, chunks.len()),
                        chunk.clone(),
                    )
                })
                .collect(),
        };
        let mut units = Vec::with_capacity(files.len());
        for (file, docs) in files {
            let packet_path = options.packets.join(&file);
            let packet = fs::read_to_string(&packet_path)
                .with_context(|| format!("{} 를 읽지 못했다", packet_path.display()))?;
            let prompt = format!("{RUBRIC}{packet}");
            let fingerprint = packet_fingerprint(&prompt, &excerpt);
            units.push(Unit {
                file,
                docs,
                prompt,
                fingerprint,
            });
        }
        let prompt = if parts.contains_key(qid) {
            split_fingerprint(&units)
        } else {
            units[0].fingerprint.clone()
        };
        let log = QueryLog {
            qid: qid.to_owned(),
            part: None,
            model: options.model.to_owned(),
            rubric: rubric_fingerprint(),
            prompt,
            flags: flags_label(),
            cli_version: cli_version.clone(),
            env: ENV_ALLOWLIST.to_owned(),
            max_packet_chars,
            pairs: 0,
            attempts: 0,
            wall_secs: 0.0,
            call: Call::default(),
            parts: Vec::new(),
        };
        Ok((units, log))
    };
    // 조각 하나의 지금 조건: 질의 조건에 조각 지문과 이름을 넣은 것.
    let part_expected = |expected: &QueryLog, unit: &Unit| QueryLog {
        part: Some(unit.file.clone()),
        prompt: unit.fingerprint.clone(),
        ..expected.clone()
    };
    // 남은 판정을 읽고 지금 조건·풀과 대조한다. 맞으면 그 기록을 돌려준다. 환경 조건은 폴더 단위로 따로 본다
    // (옛 판정만 든 폴더도 요약은 하게).
    let existing = |qid: &str, docs: &[String], expected: &QueryLog| -> Result<Option<QueryLog>> {
        let qrels_path = options.out.join(format!("{qid}.qrels"));
        if !qrels_path.exists() {
            return Ok(None);
        }
        let meta_path = options.out.join(format!("{qid}.meta.json"));
        let meta = fs::read_to_string(&meta_path).with_context(|| {
            format!(
                "{} 가 없다 — 조건 기록 없이 남은 판정이다. 그 질의의 파일을 지우고 다시 돌려라",
                meta_path.display()
            )
        })?;
        let log: QueryLog = serde_json::from_str(&meta)
            .with_context(|| format!("{} 를 읽지 못했다", meta_path.display()))?;
        if let Err(problem) = same_condition(&log, expected) {
            bail!(
                "{qid}: 남은 판정과 지금 조건이 다르다 — {problem}. 다른 --out 을 쓰거나 그 판정을 지워라"
            );
        }
        let text = fs::read_to_string(&qrels_path)?;
        if let Err(problem) = verify_qrels(qid, docs, &text) {
            bail!("{qid}: 남은 qrels 가 맞지 않는다 — {problem}");
        }
        Ok(Some(log))
    };
    // 나뉜 질의의 끝난 조각(`<줄기>.meta.json` 이 있는 조각)을 읽어 지금 조건·조각 문서와 대조한다.
    let done_part = |unit: &Unit,
                     expected: &QueryLog|
     -> Result<Option<(QueryLog, String, Vec<Judgment>)>> {
        let qid = &expected.qid;
        let meta_path = options.out.join(format!("{}.meta.json", unit.stem()));
        if !meta_path.exists() {
            return Ok(None);
        }
        let log: QueryLog = serde_json::from_str(&fs::read_to_string(&meta_path)?)
            .with_context(|| format!("{} 를 읽지 못했다", meta_path.display()))?;
        let problem = if log.qid != *qid || log.part.as_deref() != Some(unit.file.as_str()) {
            Some(format!("기록의 질의·조각 {}·{:?}", log.qid, log.part))
        } else {
            same_condition(&log, expected).err()
        };
        if let Some(problem) = problem {
            bail!(
                "{qid} 조각 {}: 남은 조각 판정과 지금 조건이 다르다 — {problem}. 다른 --out 을 쓰거나 그 조각 판정을 지워라",
                unit.file
            );
        }
        let raw_path = options.out.join(format!("{}.json", unit.stem()));
        let raw = fs::read_to_string(&raw_path)
            .with_context(|| format!("{} 를 읽지 못했다", raw_path.display()))?;
        match read_attempt(&raw, None, &unit.docs) {
            Outcome::Judged(_, judgments) => Ok(Some((log, raw, judgments))),
            Outcome::Failed(_, problem) => bail!(
                "{qid} 조각 {}: 남은 조각 판정이 맞지 않는다 — {problem}",
                unit.file
            ),
        }
    };
    // 부르기 전에 남은 판정(끝나지 않은 질의의 끝난 조각 포함)을 모두 대조한다. 조건이 다른 판정이 있으면 돈을
    // 쓰기 전에 멈춘다.
    let mut models = BTreeSet::new();
    let mut envs = BTreeSet::new();
    // 끝나지 않은 나뉜 질의의 끝난 조각 수·비용(요약의 `pending_parts`). 요약까지 끝나지 않은 질의는 이번 실행에서
    // 부르지 않은 질의라(부른 질의는 끝나거나 실행이 멈춘다) 그 조각 기록은 여기서 읽은 그대로다.
    let mut done_parts: std::collections::HashMap<String, (usize, f64)> =
        std::collections::HashMap::new();
    for (qid, docs) in &pool {
        let (units, expected) = expected(qid, docs)?;
        if let Some(log) = existing(qid, docs, &expected)? {
            models.insert(log.call.model);
            envs.insert(log.env);
        } else if units.len() > 1 {
            for unit in &units {
                if let Some((log, _, _)) = done_part(unit, &part_expected(&expected, unit))? {
                    let (count, cost) = done_parts.entry(qid.clone()).or_default();
                    *count += 1;
                    *cost += log.call.cost_usd;
                    models.insert(log.call.model);
                    envs.insert(log.env);
                }
            }
        }
    }
    ensure!(
        models.len() <= 1,
        "이 폴더의 판정에 실제 모델이 섞여 있다: {models:?}"
    );
    ensure!(
        envs.len() <= 1,
        "이 폴더의 판정에 환경 조건이 섞여 있다: {envs:?}"
    );
    // 새로 부를 질의가 있으면 폴더의 환경 조건이 지금 것(allowlist)이어야 한다. 옛 판정(inherit)만 든 폴더는
    // 부를 것이 없을 때(요약)만 된다.
    if let Some(env) = envs.first().filter(|env| *env != ENV_ALLOWLIST)
        && let Some((qid, _)) = chosen
            .iter()
            .find(|(qid, _)| !options.out.join(format!("{qid}.qrels")).exists())
    {
        bail!(
            "{qid}: 남은 판정과 지금 조건이 다르다 — 환경: 남은 판정 {env} · 지금 {ENV_ALLOWLIST}. 다른 --out 을 쓰거나 그 판정을 지워라"
        );
    }
    let mut judged_now = 0usize;
    let mut skipped = 0usize;
    let result = (|| -> Result<()> {
        for (qid, docs) in &chosen {
            let (units, expected) = expected(qid, docs)?;
            if existing(qid, docs, &expected)?.is_some() {
                skipped += 1;
                continue;
            }
            if let [unit] = units.as_slice() {
                let got = answer(&claude, options, &temp, unit, &expected, &models, qid)?;
                models.insert(got.call.model.clone());
                let log = QueryLog {
                    pairs: got.judgments.len(),
                    attempts: got.attempts,
                    wall_secs: got.wall,
                    call: Call {
                        result: String::new(),
                        ..got.call
                    },
                    ..expected
                };
                write_query(
                    options.out,
                    &got.raw,
                    &got.judgments.iter().collect::<Vec<_>>(),
                    &log,
                )?;
                judged_now += 1;
                continue;
            }
            // 나뉜 질의: 끝난 조각은 그 기록을 쓰고, 나머지 조각을 부른다.
            let mut done = Vec::with_capacity(units.len());
            for unit in &units {
                let part = part_expected(&expected, unit);
                if let Some(found) = done_part(unit, &part)? {
                    done.push(found);
                    continue;
                }
                let label = format!("{qid} 조각 {}", unit.file);
                let got = answer(&claude, options, &temp, unit, &part, &models, &label)?;
                models.insert(got.call.model.clone());
                let log = QueryLog {
                    pairs: got.judgments.len(),
                    attempts: got.attempts,
                    wall_secs: got.wall,
                    call: Call {
                        result: String::new(),
                        ..got.call
                    },
                    ..part
                };
                write_atomic(&options.out.join(format!("{}.json", unit.stem())), &got.raw)?;
                // 마지막에 쓴다. 이것이 있으면 그 조각의 판정이 다 쓰였다는 뜻이다.
                write_atomic(
                    &options.out.join(format!("{}.meta.json", unit.stem())),
                    &serde_json::to_string_pretty(&log)?,
                )?;
                done.push((log, got.raw, got.judgments));
            }
            let raws = done
                .iter()
                .map(|(_, raw, _)| serde_json::from_str(raw))
                .collect::<std::result::Result<Vec<serde_json::Value>, _>>()?;
            let judgments: Vec<&Judgment> = done.iter().flat_map(|(_, _, j)| j).collect();
            let calls: Vec<&Call> = done.iter().map(|(log, _, _)| &log.call).collect();
            let call = sum_calls(&calls).with_context(|| qid.to_string())?;
            let log = QueryLog {
                pairs: judgments.len(),
                attempts: done.iter().map(|(log, _, _)| log.attempts).sum(),
                wall_secs: done.iter().map(|(log, _, _)| log.wall_secs).sum(),
                call,
                parts: done
                    .iter()
                    .map(|(log, _, _)| PartLog {
                        file: log.part.clone().unwrap_or_default(),
                        prompt: log.prompt.clone(),
                        pairs: log.pairs,
                        attempts: log.attempts,
                        wall_secs: log.wall_secs,
                        call: log.call.clone(),
                    })
                    .collect(),
                ..expected
            };
            write_query(
                options.out,
                &serde_json::to_string(&raws)?,
                &judgments,
                &log,
            )?;
            judged_now += 1;
        }
        Ok(())
    })();
    drop(temp);
    result?;
    // 폴더 전체를 다시 대조하며 모은다. 다른 조건의 판정이 섞여 있으면 여기서 멈춘다.
    let snapshot = pool_meta
        .as_ref()
        .and_then(|meta| meta["snapshot"].as_str().map(str::to_owned));
    let like = pool_meta
        .as_ref()
        .map(|meta| meta["like"].clone())
        .filter(|like| !like.is_null());
    let mut summary = Summary {
        model: options.model.to_owned(),
        rubric: rubric_fingerprint(),
        flags: flags_label(),
        env: ENV_ALLOWLIST.to_owned(),
        excerpt: excerpt.clone(),
        max_packet_chars,
        cli_versions: BTreeSet::new(),
        models: BTreeSet::new(),
        snapshot,
        pool_json_sha256,
        pool_tsv_sha256,
        like,
        judged_now,
        skipped,
        judged: 0,
        pending: 0,
        pairs: 0,
        wall_secs: 0.0,
        cost_usd: 0.0,
        thinking_tokens: Some(0),
        failed_attempts: 0,
        failed_cost_usd: 0.0,
        failed_wall_secs: 0.0,
        failed_other_conditions: 0,
        pending_parts: None,
        pending_parts_cost_usd: None,
        queries: Vec::new(),
    };
    let (mut pending_parts, mut pending_parts_cost_usd) = (0usize, 0.0f64);
    let mut all = String::new();
    // 질의 → (지금 조건, 나뉜 질의면 조각 이름과 지문). 실패 기록을 견준다.
    let mut conditions = std::collections::HashMap::new();
    let mut envs = BTreeSet::new();
    for (qid, docs) in &pool {
        let (units, expected) = expected(qid, docs)?;
        let found = existing(qid, docs, &expected)?;
        let part_prints: Vec<(String, String)> = if units.len() > 1 {
            units
                .into_iter()
                .map(|unit| (unit.file, unit.fingerprint))
                .collect()
        } else {
            Vec::new()
        };
        conditions.insert(qid.clone(), (expected, part_prints));
        let Some(log) = found else {
            summary.pending += 1;
            if let Some((count, cost)) = done_parts.get(qid) {
                pending_parts += count;
                pending_parts_cost_usd += cost;
            }
            continue;
        };
        all.push_str(&fs::read_to_string(
            options.out.join(format!("{qid}.qrels")),
        )?);
        summary.judged += 1;
        summary.pairs += docs.len();
        summary.wall_secs += log.wall_secs;
        summary.cost_usd += log.call.cost_usd;
        // 이 칸이 생기기 전 판정이면 원래 출력에서 읽는다(나뉜 질의는 이 칸이 생긴 뒤의 판정이다).
        let thinking = log.call.thinking_tokens.or_else(|| {
            if !log.parts.is_empty() {
                return None;
            }
            fs::read_to_string(options.out.join(format!("{qid}.json")))
                .ok()
                .and_then(|raw| parse_cli_json(&raw).ok())
                .and_then(|call| call.thinking_tokens)
        });
        summary.thinking_tokens = summary
            .thinking_tokens
            .zip(thinking)
            .map(|(sum, tokens)| sum + tokens);
        summary.cli_versions.insert(log.cli_version.clone());
        summary.models.insert(log.call.model.clone());
        envs.insert(log.env.clone());
        summary.queries.push(log);
    }
    ensure!(
        summary.models.len() <= 1,
        "이 폴더의 판정에 실제 모델이 섞여 있다: {:?}",
        summary.models
    );
    ensure!(
        envs.len() <= 1,
        "이 폴더의 판정에 환경 조건이 섞여 있다: {envs:?}"
    );
    if let Some(env) = envs.pop_first() {
        summary.env = env;
    }
    // 실패 기록은 폴더의 환경 조건과 견준다(옛 폴더를 요약할 때 옛 실패도 같은 조건으로 센다).
    for (expected, _) in conditions.values_mut() {
        expected.env.clone_from(&summary.env);
    }
    // 지금 조건과 같은 실패만 센다. 판정을 지우고 다른 조건으로 폴더를 다시 쓴 경우의 앞 실패는 따로 센다.
    for failed in read_failures(options.out)? {
        match conditions.get(&failed.qid) {
            Some((expected, part_prints)) if failed.same_condition(expected, part_prints) => {
                summary.failed_attempts += 1;
                summary.failed_cost_usd += failed.cost_usd;
                summary.failed_wall_secs += failed.wall_secs;
            }
            _ => summary.failed_other_conditions += 1,
        }
    }
    summary.cost_usd += summary.failed_cost_usd;
    // 나눈 묶음에서만 쓴다(한도 0 이면 `parts` 가 없어 늘 0 이고, 요약 꼴을 나누기 전과 같게 둔다).
    if max_packet_chars > 0 {
        summary.pending_parts = Some(pending_parts);
        summary.pending_parts_cost_usd = Some(pending_parts_cost_usd);
    }
    write_atomic(&options.out.join("all.qrels"), &all)?;
    write_atomic(
        &options.out.join("summary.json"),
        &serde_json::to_string_pretty(&summary)?,
    )?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 가짜 claude 를 실행 파일로 쓴다(ETXTBSY 를 피해 다른 프로세스가 쓴다).
    #[cfg(unix)]
    use crate::testutil::write_executable as write_fake_claude;

    /// 시험 프로세스 환경 가운데 판정자에게 넘길 것(가짜 claude 가 `sh`·`cat` 을 찾게 PATH 가 든다).
    static PASS: std::sync::LazyLock<Vec<(String, String)>> =
        std::sync::LazyLock::new(crate::ab::inherited_env_to_pass);

    fn docs(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn answer_lines_are_read_and_noise_is_dropped() {
        // 첫 칸이 묶음의 qid 와 달라도(q18 ↔ p18) 받는다. 등급이 0–2 가 아닌 줄은 버린다.
        let text = "다음은 판정이다.\n```\np1\ta\t2\t핵심\np1\tb\t0\nq1\tc\t1\t예시를 따라 쓴 qid\np1\td\t3\t등급 밖\n```\n";
        let got = parse_answer(text);
        assert_eq!(
            got,
            vec![
                Judgment {
                    docid: "a".into(),
                    grade: 2,
                    reason: "핵심".into()
                },
                Judgment {
                    docid: "b".into(),
                    grade: 0,
                    reason: String::new()
                },
                Judgment {
                    docid: "c".into(),
                    grade: 1,
                    reason: "예시를 따라 쓴 qid".into()
                },
            ]
        );
    }

    #[test]
    fn answer_must_cover_the_pool_exactly() {
        let pool = docs(&["a", "b", "c"]);
        let answer = parse_answer("q\tc\t0\tx\nq\ta\t2\ty\nq\tb\t1\tz\n");
        let sorted = match_pool(&pool, &answer).unwrap();
        assert_eq!(
            sorted.iter().map(|j| j.docid.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        let short = parse_answer("q\ta\t2\nq\tb\t1\n");
        assert!(match_pool(&pool, &short).unwrap_err().contains("빠짐 1"));
        let outside = parse_answer("q\ta\t2\nq\tb\t1\nq\tc\t0\nq\tz\t0\n");
        assert!(match_pool(&pool, &outside).unwrap_err().contains("풀 밖 1"));
        let conflict = parse_answer("q\ta\t2\nq\ta\t0\nq\tb\t1\nq\tc\t0\n");
        assert!(match_pool(&pool, &conflict).is_err());
        let repeated = parse_answer("q\ta\t2\nq\ta\t2\nq\tb\t1\nq\tc\t0\n");
        assert_eq!(match_pool(&pool, &repeated).unwrap().len(), 3);
    }

    #[test]
    fn cli_json_fields_are_extracted() {
        let text = r#"{"type":"result","is_error":false,"result":"q\ta\t1\tx",
            "duration_ms":1200,"total_cost_usd":0.25,
            "usage":{"input_tokens":3,"cache_read_input_tokens":10,"cache_creation_input_tokens":500,"output_tokens":40,
                "output_tokens_details":{"thinking_tokens":7}},
            "modelUsage":{"claude-opus-5-5":{"inputTokens":3}}}"#;
        let call = parse_cli_json(text).unwrap();
        assert!(!call.is_error);
        assert_eq!(call.model, "claude-opus-5-5");
        assert_eq!(
            (
                call.input_tokens,
                call.cache_read_tokens,
                call.cache_creation_tokens,
                call.output_tokens
            ),
            (3, 10, 500, 40)
        );
        assert_eq!(call.thinking_tokens, Some(7));
        assert_eq!(call.duration_ms, 1200);
        assert!(
            parse_cli_json(r#"{"result":"x"}"#).unwrap().is_error,
            "is_error 가 없으면 오류로 본다"
        );
    }

    #[test]
    fn pool_table_keeps_shown_order_and_rejects_split_queries() {
        let dir = std::env::temp_dir().join(format!("hapax-judge-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("pool.tsv"), "q1\tb\nq1\ta\nq2\tc\n").unwrap();
        let pool = read_pool(&dir).unwrap();
        assert_eq!(
            pool,
            vec![
                ("q1".into(), docs(&["b", "a"])),
                ("q2".into(), docs(&["c"]))
            ]
        );
        fs::write(dir.join("pool.tsv"), "q1\tb\nq2\tc\nq1\ta\n").unwrap();
        assert!(read_pool(&dir).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn qrels_must_match_the_query_and_pool() {
        let pool = docs(&["a", "b"]);
        assert!(verify_qrels("q", &pool, "q 0 a 2\nq 0 b 0\n").is_ok());
        assert!(verify_qrels("q", &pool, "").unwrap_err().contains("빠짐 2"));
        assert!(
            verify_qrels("q", &pool, "q 0 a 2\n")
                .unwrap_err()
                .contains("빠짐 1")
        );
        assert!(verify_qrels("q", &pool, "q 0 a 2\nq 0 b 0\nq 0 c 1\n").is_err());
        assert!(verify_qrels("q", &pool, "q 0 a 2\nq 0 a 2\nq 0 b 0\n").is_err());
        assert!(verify_qrels("q", &pool, "q 0 a 3\nq 0 b 0\n").is_err());
        assert!(verify_qrels("q", &pool, "p 0 a 2\np 0 b 0\n").is_err());
    }

    /// 가짜 claude 로 판정·이어 가기·조건 대조를 확인한다.
    #[cfg(unix)]
    #[test]
    fn resume_refuses_judgments_made_under_another_condition() {
        let dir = std::env::temp_dir().join(format!("hapax-judge-run-{}", std::process::id()));
        let packets = dir.join("packets");
        fs::create_dir_all(&packets).unwrap();
        fs::write(packets.join("pool.tsv"), "q1\ta\nq1\tb\nq2\tc\n").unwrap();
        fs::write(packets.join("q1.md"), "# q1\n").unwrap();
        fs::write(packets.join("q2.md"), "# q2\n").unwrap();
        // 질의 번호를 보고 그 풀대로 답한다. CLI 판과 실제 모델은 옆 파일에서 읽는다.
        let script = dir.join("fake-claude");
        write_fake_claude(
            &script,
            r##"#!/bin/sh
d=$(dirname "$0")
[ "$1" = "--version" ] && { cat "$d/version"; exit 0; }
input=$(cat)
case "$input" in
  *"# q1"*) answer='q1\ta\t2\tx\nq1\tb\t0\ty' ;;
  *) answer='q2\tc\t1\tz' ;;
esac
printf '{"type":"result","is_error":false,"result":"%s","duration_ms":5,"total_cost_usd":0.5,"usage":{"input_tokens":1,"output_tokens":3,"output_tokens_details":{"thinking_tokens":2}},"modelUsage":{"%s":{}}}' "$answer" "$(cat "$d/model")"
"##,
        );
        fs::write(dir.join("version"), "fake 1.0\n").unwrap();
        fs::write(dir.join("model"), "fake-a").unwrap();
        let out = dir.join("out");
        let claude = script.to_string_lossy().into_owned();
        fn options<'a>(
            packets: &'a Path,
            out: &'a Path,
            claude: &'a str,
            model: &'a str,
            qids: &'a [String],
        ) -> Options<'a> {
            Options {
                packets,
                out,
                model,
                claude,
                attempts: 1,
                qids,
                env_pass: &PASS,
            }
        }
        let q1 = ["q1".to_owned()];
        let first = run(&options(&packets, &out, &claude, "m1", &q1)).unwrap();
        assert_eq!((first.judged_now, first.judged, first.pending), (1, 1, 1));
        let second = run(&options(&packets, &out, &claude, "m1", &[])).unwrap();
        assert_eq!(
            (second.judged_now, second.skipped, second.judged),
            (1, 1, 2)
        );
        assert_eq!(second.queries.len(), 2, "요약은 폴더 전체를 모은다");
        assert_eq!(second.cost_usd, 1.0);
        assert_eq!(second.thinking_tokens, Some(4));
        assert_eq!(second.models.iter().collect::<Vec<_>>(), ["fake-a"]);
        // 생각 토큰 칸이 없는 옛 meta 는 원래 출력에서 읽는다.
        let meta_path = out.join("q1.meta.json");
        let mut meta: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&meta_path).unwrap()).unwrap();
        meta["call"]
            .as_object_mut()
            .unwrap()
            .remove("thinking_tokens");
        fs::write(&meta_path, meta.to_string()).unwrap();
        let third = run(&options(&packets, &out, &claude, "m1", &[])).unwrap();
        assert_eq!((third.judged_now, third.thinking_tokens), (0, Some(4)));
        // 실행 파일이 없으면 판정 실패로 세지 않고 바로 멈춘다.
        let error = run(&options(&packets, &out, "hapax-없는-claude", "m1", &[])).unwrap_err();
        assert!(format!("{error:#}").contains("--version"), "{error:#}");
        assert!(
            !fs::read_dir(&out).unwrap().any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".failed-")),
            "실패 기록이 생기지 않는다"
        );
        assert_eq!(
            fs::read_to_string(out.join("all.qrels")).unwrap(),
            "q1 0 a 2\nq1 0 b 0\nq2 0 c 1\n"
        );
        // 다른 모델로 같은 폴더를 이어 가면 멈춘다.
        let error = run(&options(&packets, &out, &claude, "m2", &[])).unwrap_err();
        assert!(
            format!("{error:#}").contains("모델: 남은 판정 m1"),
            "{error:#}"
        );
        // 묶음이 바뀌어도 멈춘다.
        fs::write(packets.join("q2.md"), "# q2\n바뀐 본문\n").unwrap();
        let error = run(&options(&packets, &out, &claude, "m1", &[])).unwrap_err();
        assert!(
            format!("{error:#}").contains("묶음(판정자에게 준 글) 지문:"),
            "{error:#}"
        );
        fs::write(packets.join("q2.md"), "# q2\n").unwrap();
        // CLI 판이 바뀌어도 멈춘다.
        fs::write(dir.join("version"), "fake 2.0\n").unwrap();
        let error = run(&options(&packets, &out, &claude, "m1", &[])).unwrap_err();
        assert!(
            format!("{error:#}").contains("CLI 판: 남은 판정 fake 1.0"),
            "{error:#}"
        );
        fs::write(dir.join("version"), "fake 1.0\n").unwrap();
        // 같은 --model 이름이 다른 실제 모델을 가리키게 되면, 새로 판정할 질의를 쓰기 전에 멈춘다.
        fs::remove_file(out.join("q2.qrels")).unwrap();
        fs::write(dir.join("model"), "fake-b").unwrap();
        let error = run(&options(&packets, &out, &claude, "m1", &[])).unwrap_err();
        assert!(
            format!("{error:#}").contains("실제 모델 fake-b 가 이 폴더의 판정(fake-a)과 다르다"),
            "{error:#}"
        );
        assert!(!out.join("q2.qrels").exists());
        assert!(
            out.join("q2.failed-1.meta.json").exists(),
            "그 호출도 실패 기록으로 남는다"
        );
        fs::write(dir.join("model"), "fake-a").unwrap();
        // 반쯤 남은 qrels 도 멈춘다.
        fs::write(out.join("q2.qrels"), "").unwrap();
        let error = run(&options(&packets, &out, &claude, "m1", &[])).unwrap_err();
        assert!(format!("{error:#}").contains("빠짐 1"), "{error:#}");
        // 상대 경로 실행 파일은 지금 폴더 기준으로 푼다(없으면 그렇게 말한다).
        assert!(resolve_claude("./없는-claude").is_err());
        assert_eq!(resolve_claude("claude").unwrap(), PathBuf::from("claude"));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 형식을 어긴 시도는 실행을 넘어 번호를 이어 매겨 남기고, 다 실패해 멈춘 실행의 비용도 요약에 들어간다.
    #[cfg(unix)]
    #[test]
    fn failed_attempts_are_kept_and_counted() {
        let dir = std::env::temp_dir().join(format!("hapax-judge-retry-{}", std::process::id()));
        let packets = dir.join("packets");
        fs::create_dir_all(&packets).unwrap();
        fs::write(packets.join("pool.tsv"), "q1\ta\n").unwrap();
        fs::write(packets.join("q1.md"), "# q1\n").unwrap();
        // 처음 세 번은 표 형식으로 답해 실패하고, 네 번째부터 맞게 답한다.
        let script = dir.join("fake-claude");
        write_fake_claude(
            &script,
            r##"#!/bin/sh
d=$(dirname "$0")
[ "$1" = "--version" ] && { echo "fake 1.0"; exit 0; }
cat > /dev/null
n=$(( $(cat "$d/calls" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$d/calls"
if [ "$n" -le 3 ]; then answer="| q1 | a | call $n |"; else answer='q1\ta\t2\tx'; fi
printf '{"type":"result","is_error":false,"result":"%s","total_cost_usd":0.5,"usage":{},"modelUsage":{"fake":{}}}' "$answer"
"##,
        );
        let out = dir.join("out");
        let claude = script.to_string_lossy().into_owned();
        let options = Options {
            packets: &packets,
            out: &out,
            model: "m",
            claude: &claude,
            attempts: 2,
            qids: &[],
            env_pass: &PASS,
        };
        // 첫 실행: 두 번 다 실패해 멈춘다.
        let error = run(&options).unwrap_err();
        assert!(format!("{error:#}").contains("2번 불러도"), "{error:#}");
        // 둘째 실행: 한 번 더 실패하고 성공한다. 실패 기록은 3번으로 이어진다.
        let summary = run(&options).unwrap();
        assert_eq!(summary.judged, 1);
        assert_eq!(
            summary.thinking_tokens, None,
            "CLI 가 알려 주지 않으면 모른다고 적는다"
        );
        assert_eq!((summary.failed_attempts, summary.failed_cost_usd), (3, 1.5));
        assert_eq!(summary.cost_usd, 2.0, "멈춘 실행의 실패 비용도 센다");
        for n in 1..=3 {
            let raw = fs::read_to_string(out.join(format!("q1.failed-{n}.json"))).unwrap();
            assert!(
                raw.contains(&format!("call {n} |")),
                "{n}번 기록이 덮이지 않았다"
            );
            let failed: FailedAttempt = serde_json::from_str(
                &fs::read_to_string(out.join(format!("q1.failed-{n}.meta.json"))).unwrap(),
            )
            .unwrap();
            assert_eq!(
                (failed.actual_model.as_str(), failed.cost_usd),
                ("fake", 0.5)
            );
        }
        let meta: QueryLog =
            serde_json::from_str(&fs::read_to_string(out.join("q1.meta.json")).unwrap()).unwrap();
        assert_eq!(meta.attempts, 2);
        // 다른 조건(묶음 지문이 다르다)의 실패 기록은 비용에 넣지 않고 따로 센다.
        let mut other: FailedAttempt =
            serde_json::from_str(&fs::read_to_string(out.join("q1.failed-1.meta.json")).unwrap())
                .unwrap();
        other.prompt = "0000000000000000".into();
        fs::write(
            out.join("q1.failed-9.meta.json"),
            serde_json::to_string(&other).unwrap(),
        )
        .unwrap();
        let again = run(&options).unwrap();
        assert_eq!(
            (
                again.failed_attempts,
                again.failed_other_conditions,
                again.cost_usd
            ),
            (3, 1, 2.0)
        );
        // 조건 칸(기준·묶음·플래그)이 없던 옛 형식의 실패 기록도 읽고, 다른 조건으로 센다.
        fs::write(
            out.join("q1.failed-10.meta.json"),
            r#"{"qid":"q1","problem":"옛 형식","model":"fake","cli_version":"fake 1.0","actual_model":"fake","cost_usd":0.5,"wall_secs":1.0}"#,
        )
        .unwrap();
        let old = run(&options).unwrap();
        assert_eq!(
            (
                old.failed_attempts,
                old.failed_other_conditions,
                old.cost_usd
            ),
            (3, 2, 2.0)
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 판정자는 비운 환경에 허용 목록만 받고, 환경 조건 칸이 없는 옛 폴더는 요약만 된다. 묶음의 발췌 규칙은
    /// 묶음 지문에 들어간다.
    #[cfg(unix)]
    #[test]
    fn judge_env_is_an_allowlist_and_old_folders_only_summarize() {
        let dir = std::env::temp_dir().join(format!("hapax-judge-env-{}", std::process::id()));
        let packets = dir.join("packets");
        fs::create_dir_all(&packets).unwrap();
        fs::write(packets.join("pool.tsv"), "q1\ta\nq2\tb\n").unwrap();
        fs::write(packets.join("q1.md"), "# q1\n").unwrap();
        fs::write(packets.join("q2.md"), "# q2\n").unwrap();
        // 받은 환경 변수 이름과 자동 업데이트 설정을 적고, 부른 횟수를 센다.
        let script = dir.join("fake-claude");
        write_fake_claude(
            &script,
            r##"#!/bin/sh
d=$(dirname "$0")
[ "$1" = "--version" ] && { env | sed 's/=.*//' | sort > "$d/version.env"; echo "fake 1.0"; exit 0; }
input=$(cat)
env | sed 's/=.*//' | sort > "$d/env.names"
echo "${DISABLE_AUTOUPDATER:-unset}" > "$d/autoupdate"
[ -d "$ZDOTDIR" ] && [ -z "$(ls -A "$ZDOTDIR")" ] && echo "$ZDOTDIR" > "$d/zdotdir"
n=$(( $(cat "$d/calls" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$d/calls"
case "$input" in
  *"# q1"*) answer='q1\ta\t2\tx' ;;
  *) answer='q2\tb\t0\ty' ;;
esac
printf '{"type":"result","is_error":false,"result":"%s","total_cost_usd":0.5,"usage":{},"modelUsage":{"fake":{}}}' "$answer"
"##,
        );
        let out = dir.join("out");
        let claude = script.to_string_lossy().into_owned();
        let path = std::env::var("PATH").unwrap_or_default();
        let pass = vec![
            ("LANG".to_owned(), "C.UTF-8".to_owned()),
            ("PATH".to_owned(), path),
        ];
        let options = |qids: &'static [String]| Options {
            packets: &packets,
            out: &out,
            model: "m",
            claude: &claude,
            attempts: 1,
            qids,
            env_pass: &pass,
        };
        let calls = || fs::read_to_string(dir.join("calls")).unwrap();
        let first = run(&options(&[])).unwrap();
        assert_eq!(
            (first.judged_now, first.env.as_str(), first.excerpt.as_str()),
            (2, ENV_ALLOWLIST, "v1")
        );
        // 넘긴 것(과 sh 가 스스로 두는 PWD)과 자동 업데이트 끄기·빈 ZDOTDIR 말고는 아무것도 받지 않는다. 시험
        // 프로세스에는 HOME 이 있다.
        let names = fs::read_to_string(dir.join("env.names")).unwrap();
        assert_eq!(
            names.lines().collect::<Vec<_>>(),
            ["DISABLE_AUTOUPDATER", "LANG", "PATH", "PWD", "ZDOTDIR"]
        );
        // 판 확인(`--version`)도 같은 환경으로 부른다.
        assert_eq!(fs::read_to_string(dir.join("version.env")).unwrap(), names);
        // ZDOTDIR 은 빈 임시 폴더였고, 판정이 끝나면 지운다.
        let zdotdir = fs::read_to_string(dir.join("zdotdir")).unwrap();
        assert!(!Path::new(zdotdir.trim()).exists(), "{zdotdir}");
        assert_eq!(fs::read_to_string(dir.join("autoupdate")).unwrap(), "1\n");
        let meta = |qid: &str| out.join(format!("{qid}.meta.json"));
        let q2_meta = fs::read_to_string(meta("q2")).unwrap();
        let q2_qrels = fs::read_to_string(out.join("q2.qrels")).unwrap();
        assert!(q2_meta.contains("\"env\": \"allowlist\""), "{q2_meta}");
        // pool.json 이 규칙을 말하지 않으면 v1 이다. v2 묶음이면 묶음 지문이 달라 v1 판정을 이어 가지 않는다.
        fs::write(packets.join("pool.json"), r#"{"snapshot":"s"}"#).unwrap();
        let summary = run(&options(&[])).unwrap();
        assert_eq!(
            (summary.excerpt.as_str(), summary.snapshot.as_deref()),
            ("v1", Some("s"))
        );
        fs::write(
            packets.join("pool.json"),
            r#"{"snapshot":"s","excerpt":"v2"}"#,
        )
        .unwrap();
        let error = run(&options(&[])).unwrap_err();
        assert!(
            format!("{error:#}").contains("묶음(판정자에게 준 글) 지문:"),
            "{error:#}"
        );
        fs::write(packets.join("pool.json"), "{").unwrap();
        assert!(
            run(&options(&[])).is_err(),
            "읽지 못하는 pool.json 은 멈춘다"
        );
        fs::remove_file(packets.join("pool.json")).unwrap();
        assert_eq!(
            packet_fingerprint("글", "v1"),
            fingerprint("글"),
            "v1 은 v2 전 지문 그대로"
        );
        assert_ne!(packet_fingerprint("글", "v2"), fingerprint("글"));
        // 환경 칸이 없는 옛 판정만 든 폴더: 부를 것이 없으면 요약한다.
        for qid in ["q1", "q2"] {
            let mut log: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(meta(qid)).unwrap()).unwrap();
            log.as_object_mut().unwrap().remove("env");
            fs::write(meta(qid), log.to_string()).unwrap();
        }
        let old = run(&options(&[])).unwrap();
        assert_eq!(
            (old.judged_now, old.judged, old.env.as_str()),
            (0, 2, ENV_INHERIT)
        );
        // 새로 부를 질의가 있으면 부르기 전에 멈춘다. 고른 질의가 다 판정돼 있으면 요약은 된다.
        fs::remove_file(out.join("q2.qrels")).unwrap();
        let error = run(&options(&[])).unwrap_err();
        assert!(
            format!("{error:#}").contains("환경: 남은 판정 inherit · 지금 allowlist"),
            "{error:#}"
        );
        assert_eq!(calls(), "2\n", "부르지 않았다");
        static Q1: std::sync::LazyLock<[String; 1]> =
            std::sync::LazyLock::new(|| ["q1".to_owned()]);
        let partial = run(&options(&*Q1)).unwrap();
        assert_eq!((partial.judged, partial.pending), (1, 1));
        // 옛 판정과 새 판정이 한 폴더에 있으면 멈춘다.
        fs::write(out.join("q2.qrels"), &q2_qrels).unwrap();
        fs::write(meta("q2"), &q2_meta).unwrap();
        let error = run(&options(&[])).unwrap_err();
        assert!(
            format!("{error:#}").contains("환경 조건이 섞여 있다"),
            "{error:#}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// `summary.json` 의 칸을 `hapax-eval disagree`·`median --judged` 가 그대로 읽는다(칸 이름의 계약). 판정자 A·B 가
    /// 같은 묶음을, C 가 `like` 로 그 묶음을 가리키는 셋째 묶음을 판정하면 조건 확인을 지나 합쳐진다.
    #[cfg(unix)]
    #[test]
    fn summary_is_what_hapax_eval_reads() {
        use hapax_eval::{judged, merge};
        let dir = std::env::temp_dir().join(format!("hapax-judge-eval-{}", std::process::id()));
        let packets = dir.join("packets");
        let split = dir.join("packets-split");
        fs::create_dir_all(&packets).unwrap();
        fs::create_dir_all(&split).unwrap();
        fs::write(packets.join("pool.tsv"), "q1\ta\nq1\tb\n").unwrap();
        fs::write(packets.join("q1.md"), "# q1\n").unwrap();
        fs::write(
            packets.join("pool.json"),
            r#"{"snapshot":"s","excerpt":"v2"}"#,
        )
        .unwrap();
        // 모델 이름을 실제 모델로 적고, 모델 b 는 문서 b 를 1, 다른 모델은 0 으로 판정한다. 셋째 묶음에는 b 만 있다.
        let script = dir.join("fake-claude");
        write_fake_claude(
            &script,
            r##"#!/bin/sh
[ "$1" = "--version" ] && { echo "fake 1.0"; exit 0; }
prev=""; for a in "$@"; do [ "$prev" = "--model" ] && m=$a; prev=$a; done
input=$(cat)
g=0; [ "$m" = "b" ] && g=1; [ "$m" = "c" ] && g=2
case "$input" in
  *"# q1 split"*) answer="q1\tb\t$g\tz" ;;
  *) answer="q1\ta\t2\tx\nq1\tb\t$g\ty" ;;
esac
printf '{"type":"result","is_error":false,"result":"%s","total_cost_usd":0.5,"usage":{},"modelUsage":{"fake-%s":{}}}' "$answer" "$m"
"##,
        );
        let claude = script.to_string_lossy().into_owned();
        let judge = |packets: &Path, model: &str| {
            let out = dir.join(format!("out-{model}"));
            run(&Options {
                packets,
                out: &out,
                model,
                claude: &claude,
                attempts: 1,
                qids: &[],
                env_pass: &PASS,
            })
            .unwrap();
            judged::read_folder(&out).unwrap()
        };
        let a = judge(&packets, "a");
        let b = judge(&packets, "b");
        let (ca, cb) = (a.condition.as_ref().unwrap(), b.condition.as_ref().unwrap());
        assert_eq!(
            (ca.models.as_slice(), ca.env.as_str(), ca.excerpt.as_str()),
            (["fake-a".to_owned()].as_slice(), ENV_ALLOWLIST, "v2")
        );
        judged::check_same_packets(ca, cb).unwrap();
        let found = merge::disagreements(&a.qrels, &b.qrels).unwrap();
        assert_eq!(found.split, [("q1".to_owned(), "b".to_owned())]);
        // 셋째 묶음: 처음 묶음을 가리키는 like 가 있어야 한다.
        fs::write(split.join("pool.tsv"), "q1\tb\n").unwrap();
        fs::write(split.join("q1.md"), "# q1 split\n").unwrap();
        let like = |json: &str, tsv: &str| {
            serde_json::json!({
                "snapshot": "s", "excerpt": "v2",
                "like": {"pool_json_sha256": json, "pool_tsv_sha256": tsv},
            })
            .to_string()
        };
        let sha = |name: &str| crate::pool::sha256_hex(&fs::read(packets.join(name)).unwrap());
        fs::write(
            split.join("pool.json"),
            like(&sha("pool.json"), &sha("pool.tsv")),
        )
        .unwrap();
        let c = judge(&split, "c");
        let cc = c.condition.as_ref().unwrap();
        judged::check_third(ca, cc).unwrap();
        assert!(
            judged::check_same_packets(ca, cc).is_err(),
            "셋째 묶음은 다른 묶음이다"
        );
        let merged = merge::median(&a.qrels, &b.qrels, Some(&c.qrels)).unwrap();
        assert_eq!((merged.agreed, merged.resolved), (1, 1));
        assert_eq!(merged.grades[&("q1".to_owned(), "b".to_owned())], 1);
        // 다른 묶음을 가리키는 셋째 판정은 멈춘다(요약만 다시 쓴다 — 묶음 지문은 그대로라 이어 가기는 된다).
        fs::write(split.join("pool.json"), like(&sha("pool.json"), "다른")).unwrap();
        let c = judge(&split, "c");
        let error = judged::check_third(ca, c.condition.as_ref().unwrap())
            .unwrap_err()
            .to_string();
        assert!(error.contains("가리키지 않는다"), "{error}");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 나뉜 묶음 폴더: q1 은 조각 둘(a·b / c), q2 는 나뉘지 않았다. 조각 파일은 `## <docid>` 줄로 문서를 보인다.
    #[cfg(unix)]
    fn split_packets(packets: &Path, limit: usize) {
        fs::create_dir_all(packets).unwrap();
        fs::write(packets.join("pool.tsv"), "q1\ta\nq1\tb\nq1\tc\nq2\td\n").unwrap();
        let meta = serde_json::json!({
            "snapshot": "s", "excerpt": "v2", "max_packet_chars": limit,
            "parts": {"q1": [["a", "b"], ["c"]]},
        });
        fs::write(packets.join("pool.json"), meta.to_string()).unwrap();
        fs::write(packets.join("q1.part-01.md"), "# q1\n\n## a\n\n## b\n").unwrap();
        fs::write(packets.join("q1.part-02.md"), "# q1\n\n## c\n").unwrap();
        fs::write(packets.join("q2.md"), "# q2\n\n## d\n").unwrap();
    }

    /// 묶음에 보인 문서(`## <소문자 하나>` 줄)마다 답한다. 부를 때마다 본 문서를 `calls` 에 한 줄로 적고, `fail-on`
    /// 파일의 문서를 보면 형식을 어긴 답을 낸다. 모델 b 는 문서 b 를 1, c 는 2, 다른 모델은 0 으로 판정한다.
    /// `no-thinking` 파일의 문서를 보면 생각 토큰을 알리지 않는다.
    #[cfg(unix)]
    const SPLIT_FAKE: &str = r##"#!/bin/sh
d=$(dirname "$0")
[ "$1" = "--version" ] && { echo "fake 1.0"; exit 0; }
prev=""; for arg in "$@"; do [ "$prev" = "--model" ] && m=$arg; prev=$arg; done
input=$(cat)
docs=$(printf '%s\n' "$input" | sed -n 's/^## \([a-z]\)$/\1/p' | tr '\n' ' ')
echo "$docs" >> "$d/calls"
if [ -f "$d/fail-on" ] && printf '%s' "$docs" | grep -q "$(cat "$d/fail-on")"; then
  printf '{"type":"result","is_error":false,"result":"틀린 답","total_cost_usd":0.25,"usage":{},"modelUsage":{"fake-%s":{}}}' "$m"
  exit 0
fi
answer=""
for x in $docs; do
  case "$x$m" in a*) g=2 ;; bb) g=1 ;; bc) g=2 ;; b*) g=0 ;; *) g=1 ;; esac
  answer="${answer}q\\t${x}\\t${g}\\tr ${x}\\n"
done
usage='{"input_tokens":2,"output_tokens":3,"output_tokens_details":{"thinking_tokens":1}}'
if [ -f "$d/no-thinking" ] && printf '%s' "$docs" | grep -q "$(cat "$d/no-thinking")"; then
  usage='{"input_tokens":2,"output_tokens":3}'
fi
printf '{"type":"result","is_error":false,"result":"%s","duration_ms":10,"total_cost_usd":0.5,"usage":%s,"modelUsage":{"fake-%s":{}}}' "$answer" "$usage" "$m"
"##;

    /// 나뉜 묶음 폴더(한도 60)와 [`SPLIT_FAKE`] 를 `<임시>/hapax-judge-<name>-<pid>` 에 둔다.
    #[cfg(unix)]
    fn split_setup(name: &str) -> (PathBuf, PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("hapax-judge-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let packets = dir.join("packets");
        split_packets(&packets, 60);
        let script = dir.join("fake-claude");
        write_fake_claude(&script, SPLIT_FAKE);
        (dir, packets, script.to_string_lossy().into_owned())
    }

    /// 나뉜 질의는 조각마다 한 번 부르고 조각 판정을 묶음 순서로 이어 질의 하나로 쓴다. 조각 하나에서 멈춘 뒤
    /// 다시 돌리면 끝난 조각은 부르지 않는다. 다른 나누기 한도로 이어 가려 하면 부르기 전에 멈춘다.
    #[cfg(unix)]
    #[test]
    fn split_packets_are_judged_part_by_part_and_resumed() {
        let dir = std::env::temp_dir().join(format!("hapax-judge-split-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let packets = dir.join("packets");
        split_packets(&packets, 60);
        let script = dir.join("fake-claude");
        write_fake_claude(&script, SPLIT_FAKE);
        let claude = script.to_string_lossy().into_owned();
        let out = dir.join("out");
        let options = Options {
            packets: &packets,
            out: &out,
            model: "m",
            claude: &claude,
            attempts: 1,
            qids: &[],
            env_pass: &PASS,
        };
        let calls = || fs::read_to_string(dir.join("calls")).unwrap_or_default();
        // 판정 기록이 아닌 `*.meta.json`(`hapax-eval median` 의 출력 꼴)은 한도 대조에서 보지 않는다.
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("merged.qrels.meta.json"), r#"{"inputs":[]}"#).unwrap();
        // 첫 실행: q1 의 둘째 조각에서 멈춘다. 첫 조각 판정은 조각 기록으로만 남고 질의 출력은 쓰지 않는다.
        fs::write(dir.join("fail-on"), "c").unwrap();
        let error = run(&options).unwrap_err();
        assert!(
            format!("{error:#}").contains("q1 조각 q1.part-02.md: 1번 불러도"),
            "{error:#}"
        );
        assert_eq!(calls(), "a b \nc \n");
        assert!(out.join("q1.part-01.json").exists() && out.join("q1.part-01.meta.json").exists());
        assert!(!out.join("q1.part-02.meta.json").exists());
        for name in ["q1.qrels", "q1.json", "q1.meta.json", "q1.reasons.tsv"] {
            assert!(!out.join(name).exists(), "{name} 를 반쯤 쓰지 않는다");
        }
        let failed: FailedAttempt =
            serde_json::from_str(&fs::read_to_string(out.join("q1.failed-1.meta.json")).unwrap())
                .unwrap();
        assert_eq!(
            (failed.part.as_deref(), failed.max_packet_chars),
            (Some("q1.part-02.md"), 60)
        );
        // 다른 한도로 나눈 묶음, 나누지 않은 묶음으로는 이어 가지 않는다(부르기 전에 멈춘다).
        let pool_json = fs::read_to_string(packets.join("pool.json")).unwrap();
        fs::write(packets.join("pool.json"), pool_json.replace("60", "70")).unwrap();
        let error = format!("{:#}", run(&options).unwrap_err());
        assert!(
            error.contains("묶음 나누기 한도(max_packet_chars): 남은 판정 60 · 지금 70"),
            "{error}"
        );
        fs::write(
            packets.join("pool.json"),
            r#"{"snapshot":"s","excerpt":"v2"}"#,
        )
        .unwrap();
        fs::write(packets.join("q1.md"), "# q1\n\n## a\n\n## b\n\n## c\n").unwrap();
        let error = format!("{:#}", run(&options).unwrap_err());
        assert!(error.contains("남은 판정 60 · 지금 0"), "{error}");
        fs::write(packets.join("pool.json"), &pool_json).unwrap();
        // 끝난 조각의 묶음이 바뀌었으면 멈춘다.
        fs::write(
            packets.join("q1.part-01.md"),
            "# q1\n\n## a\n\n## b\n바뀜\n",
        )
        .unwrap();
        let error = format!("{:#}", run(&options).unwrap_err());
        assert!(
            error.contains("q1 조각 q1.part-01.md: 남은 조각 판정과 지금 조건이 다르다 — 묶음(판정자에게 준 글) 지문"),
            "{error}"
        );
        fs::write(packets.join("q1.part-01.md"), "# q1\n\n## a\n\n## b\n").unwrap();
        assert_eq!(calls(), "a b \nc \n", "멈춘 실행은 부르지 않았다");
        // 이어 하기: 끝난 첫 조각은 부르지 않는다.
        fs::remove_file(dir.join("fail-on")).unwrap();
        let summary = run(&options).unwrap();
        assert_eq!(calls(), "a b \nc \nc \nd \n");
        assert_eq!(
            (
                summary.judged_now,
                summary.judged,
                summary.pending,
                summary.pairs
            ),
            (2, 2, 0, 4)
        );
        assert_eq!(summary.max_packet_chars, 60);
        assert_eq!(
            fs::read_to_string(out.join("all.qrels")).unwrap(),
            "q1 0 a 2\nq1 0 b 0\nq1 0 c 1\nq2 0 d 1\n"
        );
        assert_eq!(
            fs::read_to_string(out.join("q1.reasons.tsv")).unwrap(),
            "a\t2\tr a\nb\t0\tr b\nc\t1\tr c\n"
        );
        let raws: Vec<serde_json::Value> =
            serde_json::from_str(&fs::read_to_string(out.join("q1.json")).unwrap()).unwrap();
        assert_eq!(raws.len(), 2, "조각 원래 출력의 배열");
        assert_eq!(raws[1]["result"], "q\tc\t1\tr c\n");
        // 질의 기록: 조각 호출의 합과 조각마다의 기록. 지문은 조각 지문을 이은 것의 sha256.
        let log: QueryLog =
            serde_json::from_str(&fs::read_to_string(out.join("q1.meta.json")).unwrap()).unwrap();
        let print = |file: &str| {
            let packet = fs::read_to_string(packets.join(file)).unwrap();
            packet_fingerprint(&format!("{RUBRIC}{packet}"), "v2")
        };
        let (p1, p2) = (print("q1.part-01.md"), print("q1.part-02.md"));
        assert_eq!(
            log.prompt,
            crate::pool::sha256_hex(format!("{p1}\n{p2}").as_bytes())
        );
        assert_eq!(
            log.parts
                .iter()
                .map(|part| (part.file.as_str(), part.prompt.as_str(), part.pairs))
                .collect::<Vec<_>>(),
            [
                ("q1.part-01.md", p1.as_str(), 2),
                ("q1.part-02.md", p2.as_str(), 1)
            ]
        );
        assert_eq!(
            (
                log.pairs,
                log.attempts,
                log.call.cost_usd,
                log.call.thinking_tokens
            ),
            (3, 2, 1.0, Some(2))
        );
        assert_eq!((log.call.input_tokens, log.call.duration_ms), (4, 20));
        assert_eq!(log.call.model, "fake-m");
        // 실패한 조각 시도는 그 조각 지문과 견주어 지금 조건으로 센다.
        assert_eq!(
            (summary.failed_attempts, summary.failed_other_conditions),
            (1, 0)
        );
        assert_eq!(summary.cost_usd, 1.75);
        // 나뉘지 않은 질의의 기록에는 새 칸이 있어도 질의 출력 꼴은 같다(조각 기록 없음).
        let q2: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(out.join("q2.meta.json")).unwrap()).unwrap();
        assert!(q2.get("parts").is_none() && q2.get("part").is_none());
        assert_eq!(q2["max_packet_chars"], 60);
        // 다시 돌리면 부르지 않는다. 질의 출력만 지워졌으면 조각 기록으로 다시 쓴다.
        let qrels = fs::read_to_string(out.join("q1.qrels")).unwrap();
        fs::remove_file(out.join("q1.qrels")).unwrap();
        let again = run(&options).unwrap();
        assert_eq!((again.judged_now, again.skipped), (1, 1));
        assert_eq!(calls(), "a b \nc \nc \nd \n");
        assert_eq!(fs::read_to_string(out.join("q1.qrels")).unwrap(), qrels);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// `hapax-eval disagree`·`median --judged` 는 나뉜 판정 폴더 둘(과 같은 한도의 셋째 묶음 판정)을 받고, 나뉜
    /// 판정과 안 나뉜 판정은 합치지 않는다.
    #[cfg(unix)]
    #[test]
    fn split_folders_feed_hapax_eval() {
        use hapax_eval::{judged, merge};
        let dir =
            std::env::temp_dir().join(format!("hapax-judge-split-eval-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let packets = dir.join("packets");
        split_packets(&packets, 60);
        let script = dir.join("fake-claude");
        write_fake_claude(&script, SPLIT_FAKE);
        let claude = script.to_string_lossy().into_owned();
        let judge = |packets: &Path, model: &str, name: &str| {
            let out = dir.join(name);
            run(&Options {
                packets,
                out: &out,
                model,
                claude: &claude,
                attempts: 1,
                qids: &[],
                env_pass: &PASS,
            })
            .unwrap();
            judged::read_folder(&out).unwrap()
        };
        let a = judge(&packets, "a", "out-a");
        let b = judge(&packets, "b", "out-b");
        judged::check_two_judges(&a, &b, ("A", "B")).unwrap();
        assert_eq!(
            judged::check_pending(&[a.clone(), b.clone()], false).unwrap(),
            None
        );
        let (ca, cb) = (a.condition.as_ref().unwrap(), b.condition.as_ref().unwrap());
        assert_eq!((ca.max_packet_chars, ca.pairs), (60, 4));
        judged::check_same_packets(ca, cb).unwrap();
        let found = merge::disagreements(&a.qrels, &b.qrels).unwrap();
        assert_eq!(found.split, [("q1".to_owned(), "b".to_owned())]);
        // 셋째 묶음(갈린 쌍만, 같은 한도라 이 크기에서는 나뉘지 않는다)은 like 로 처음 묶음을 가리킨다.
        let third = dir.join("packets-third");
        fs::create_dir_all(&third).unwrap();
        fs::write(third.join("pool.tsv"), "q1\tb\n").unwrap();
        fs::write(third.join("q1.md"), "# q1\n\n## b\n").unwrap();
        let sha = |name: &str| crate::pool::sha256_hex(&fs::read(packets.join(name)).unwrap());
        let like = serde_json::json!({
            "snapshot": "s", "excerpt": "v2", "max_packet_chars": 60,
            "like": {"pool_json_sha256": sha("pool.json"), "pool_tsv_sha256": sha("pool.tsv")},
        });
        fs::write(third.join("pool.json"), like.to_string()).unwrap();
        let c = judge(&third, "c", "out-c");
        judged::check_third(ca, c.condition.as_ref().unwrap()).unwrap();
        let merged = merge::median(&a.qrels, &b.qrels, Some(&c.qrels)).unwrap();
        assert_eq!((merged.agreed, merged.resolved), (3, 1));
        assert_eq!(merged.grades[&("q1".to_owned(), "b".to_owned())], 1);
        // 같은 풀을 나누지 않은 묶음으로 판정한 폴더와는 합치지 않는다.
        let whole = dir.join("packets-whole");
        fs::create_dir_all(&whole).unwrap();
        fs::copy(packets.join("pool.tsv"), whole.join("pool.tsv")).unwrap();
        fs::copy(packets.join("q2.md"), whole.join("q2.md")).unwrap();
        fs::write(whole.join("q1.md"), "# q1\n\n## a\n\n## b\n\n## c\n").unwrap();
        fs::write(
            whole.join("pool.json"),
            r#"{"snapshot":"s","excerpt":"v2"}"#,
        )
        .unwrap();
        let w = judge(&whole, "b", "out-whole");
        // 나누지 않은 묶음의 요약: 한도 칸(0)은 있고, 끝나지 않은 조각 칸은 없다.
        let text = fs::read_to_string(dir.join("out-whole/summary.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["max_packet_chars"], 0);
        assert!(!text.contains("pending_parts"), "{text}");
        let error = judged::check_same_packets(ca, w.condition.as_ref().unwrap())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("묶음 나누기 한도(max_packet_chars): A 60 · B 0"),
            "{error}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 조각 호출의 합: 토큰·비용·시간을 더하고, 생각 토큰은 하나라도 모르면 모른다. 실제 모델이 다르면 멈춘다.
    #[test]
    fn part_calls_are_summed_and_must_share_a_model() {
        let call = |model: &str, thinking: Option<u64>| Call {
            model: model.to_owned(),
            input_tokens: 2,
            output_tokens: 3,
            thinking_tokens: thinking,
            cost_usd: 0.5,
            duration_ms: 10,
            ..Call::default()
        };
        let (a, b) = (call("m", Some(1)), call("m", Some(2)));
        let sum = sum_calls(&[&a, &b]).unwrap();
        assert_eq!(
            (
                sum.model.as_str(),
                sum.input_tokens,
                sum.output_tokens,
                sum.thinking_tokens,
                sum.cost_usd,
                sum.duration_ms
            ),
            ("m", 4, 6, Some(3), 1.0, 20)
        );
        assert_eq!(
            sum_calls(&[&a, &call("m", None)]).unwrap().thinking_tokens,
            None
        );
        let error = sum_calls(&[&a, &call("other", Some(1))])
            .unwrap_err()
            .to_string();
        assert!(error.contains("실제 모델이 하나가 아니다"), "{error}");
    }

    /// `pool.json` 의 `parts` 는 `pool.tsv` 의 그 질의 문서를 순서대로 둘 이상의 빈 아닌 조각으로 나눈 것이어야 한다.
    #[test]
    fn split_record_must_cut_the_pool_in_order() {
        use serde_json::json;
        let pool = vec![
            ("q1".to_owned(), docs(&["a", "b", "c"])),
            ("q2".to_owned(), docs(&["d"])),
        ];
        let read = |meta: serde_json::Value| {
            read_split(Some(&meta), &pool).map_err(|error| format!("{error:#}"))
        };
        let with = |parts: serde_json::Value| json!({"max_packet_chars": 60, "parts": parts});
        let (limit, parts) = read(with(json!({"q1": [["a", "b"], ["c"]]}))).unwrap();
        assert_eq!((limit, parts["q1"].len()), (60, 2));
        for (bad, why) in [
            (json!({"q1": [["a", "b", "c"]]}), "조각 하나"),
            (json!({"q1": [["a", "b"], [], ["c"]]}), "빈 조각"),
            (json!({"q1": [["b", "a"], ["c"]]}), "순서가 다르다"),
            (json!({"q1": [["a"], ["c"]]}), "문서가 빠졌다"),
            (json!({"q1": [["a", "b"], ["c", "x"]]}), "풀 밖 문서"),
        ] {
            let error = read(with(bad)).unwrap_err();
            assert!(
                error
                    .contains("q1 조각이 pool.tsv 의 문서를 순서대로 둘 이상으로 나눈 것이 아니다"),
                "{why}: {error}"
            );
        }
        let error = read(with(json!({"q9": [["a"], ["b"]]}))).unwrap_err();
        assert!(error.contains("q9 가 pool.tsv 에 없다"), "{error}");
        let error = read(json!({"parts": {"q1": [["a", "b"], ["c"]]}})).unwrap_err();
        assert!(error.contains("max_packet_chars 가 없다"), "{error}");
        // 조각 이름이 다른 질의의 묶음 이름과 같다.
        let shadow = vec![
            ("q1".to_owned(), docs(&["a", "b"])),
            ("q1.part-01".to_owned(), docs(&["c"])),
        ];
        let error = read_split(Some(&with(json!({"q1": [["a"], ["b"]]}))), &shadow)
            .unwrap_err()
            .to_string();
        assert!(error.contains("묶음 이름과 같다"), "{error}");
        assert_eq!(read_split(None, &pool).unwrap(), (0, Parts::new()));
    }

    /// 조각 하나라도 생각 토큰을 알리지 않으면 질의와 요약의 생각 토큰도 모른다.
    #[cfg(unix)]
    #[test]
    fn split_thinking_is_unknown_if_one_part_does_not_say() {
        let (dir, packets, claude) = split_setup("split-thinking");
        let out = dir.join("out");
        fs::write(dir.join("no-thinking"), "c").unwrap();
        let summary = run(&Options {
            packets: &packets,
            out: &out,
            model: "m",
            claude: &claude,
            attempts: 1,
            qids: &[],
            env_pass: &PASS,
        })
        .unwrap();
        let log: QueryLog =
            serde_json::from_str(&fs::read_to_string(out.join("q1.meta.json")).unwrap()).unwrap();
        assert_eq!(
            log.parts
                .iter()
                .map(|part| part.call.thinking_tokens)
                .collect::<Vec<_>>(),
            [Some(1), None]
        );
        assert_eq!(log.call.thinking_tokens, None);
        assert_eq!(summary.thinking_tokens, None);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 끝난 조각 기록이 맞지 않으면 아무것도 부르기 전에 멈춘다: 원래 출력이 조각 문서와 다르다, 기록의 질의·조각이
    /// 다르다, 조각 묶음이 바뀌었다. 나뉘지 않은 질의(q0)가 풀 앞에 있어도 그 질의를 부르기 전에 멈춘다.
    #[cfg(unix)]
    #[test]
    fn tampered_done_parts_stop_before_any_call() {
        let (dir, packets, claude) = split_setup("split-tampered");
        let out = dir.join("out");
        let options = Options {
            packets: &packets,
            out: &out,
            model: "m",
            claude: &claude,
            attempts: 1,
            qids: &[],
            env_pass: &PASS,
        };
        fs::write(dir.join("fail-on"), "c").unwrap();
        run(&options).unwrap_err();
        fs::remove_file(dir.join("fail-on")).unwrap();
        fs::write(
            packets.join("pool.tsv"),
            "q0\te\nq1\ta\nq1\tb\nq1\tc\nq2\td\n",
        )
        .unwrap();
        fs::write(packets.join("q0.md"), "# q0\n\n## e\n").unwrap();
        let calls = || fs::read_to_string(dir.join("calls")).unwrap();
        let before = calls();
        assert_eq!(before, "a b \nc \n");
        let stops = |expected: &str| {
            let error = format!("{:#}", run(&options).unwrap_err());
            assert!(error.contains(expected), "{error}");
            assert_eq!(calls(), before, "부르기 전에 멈춘다: {expected}");
        };
        // 기록을 잠깐 바꿨다가 되돌린다.
        let tamper = |path: &Path, from: &str, to: &str, expected: &str| {
            let text = fs::read_to_string(path).unwrap();
            let changed = text.replace(from, to);
            assert_ne!(changed, text, "{from}");
            fs::write(path, changed).unwrap();
            stops(expected);
            fs::write(path, text).unwrap();
        };
        let raw = out.join("q1.part-01.json");
        let meta = out.join("q1.part-01.meta.json");
        tamper(
            &raw,
            "q\\tb\\t0\\tr b\\n",
            "",
            "q1 조각 q1.part-01.md: 남은 조각 판정이 맞지 않는다 — 풀과 다르다: 빠짐 1",
        );
        tamper(
            &meta,
            "\"q1.part-01.md\"",
            "\"q1.part-02.md\"",
            "기록의 질의·조각 q1·Some(\"q1.part-02.md\")",
        );
        tamper(
            &meta,
            "\"qid\": \"q1\"",
            "\"qid\": \"q2\"",
            "기록의 질의·조각 q2·",
        );
        tamper(
            &packets.join("q1.part-01.md"),
            "## b\n",
            "## b\n바뀜\n",
            "q1 조각 q1.part-01.md: 남은 조각 판정과 지금 조건이 다르다 — 묶음(판정자에게 준 글) 지문",
        );
        // 되돌리면 이어 간다: 끝난 첫 조각은 부르지 않는다.
        let summary = run(&options).unwrap();
        assert_eq!(calls(), format!("{before}e \nc \nd \n"));
        assert_eq!((summary.judged, summary.pending), (3, 0));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 끝나지 않은 나뉜 질의의 끝난 조각 비용은 `cost_usd` 가 아니라 `pending_parts`·`pending_parts_cost_usd` 에
    /// 센다. 질의가 끝나면 그 질의 비용으로 `cost_usd` 에 든다.
    #[cfg(unix)]
    #[test]
    fn pending_split_queries_report_the_cost_of_done_parts() {
        let (dir, packets, claude) = split_setup("split-pending");
        let out = dir.join("out");
        let options = Options {
            packets: &packets,
            out: &out,
            model: "m",
            claude: &claude,
            attempts: 1,
            qids: &[],
            env_pass: &PASS,
        };
        // q1 의 첫 조각(0.5)은 끝나고 둘째 조각은 실패(0.25)한다. 그다음 q2(0.5)만 끝낸다.
        fs::write(dir.join("fail-on"), "c").unwrap();
        run(&options).unwrap_err();
        let only = ["q2".to_owned()];
        let summary = run(&Options {
            qids: &only,
            ..options
        })
        .unwrap();
        assert_eq!((summary.judged, summary.pending), (1, 1));
        assert_eq!(
            (summary.failed_attempts, summary.failed_cost_usd),
            (1, 0.25)
        );
        assert_eq!(summary.cost_usd, 0.75, "끝난 조각은 cost_usd 밖");
        assert_eq!(
            (summary.pending_parts, summary.pending_parts_cost_usd),
            (Some(1), Some(0.5))
        );
        let written: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(out.join("summary.json")).unwrap()).unwrap();
        assert_eq!(
            (
                &written["pending_parts"],
                &written["pending_parts_cost_usd"]
            ),
            (&serde_json::json!(1), &serde_json::json!(0.5))
        );
        // q1 을 끝내면 끝난 조각 비용이 그 질의 비용으로 cost_usd 에 든다.
        fs::remove_file(dir.join("fail-on")).unwrap();
        let summary = run(&options).unwrap();
        assert_eq!(summary.pending, 0);
        assert_eq!(summary.cost_usd, 1.75);
        assert_eq!(
            (summary.pending_parts, summary.pending_parts_cost_usd),
            (Some(0), Some(0.0))
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 실패 기록의 조건에는 나누기 한도도 든다: 다른 한도에서 실패한 시도는 지금 조건의 실패로 세지 않는다.
    #[cfg(unix)]
    #[test]
    fn failures_under_another_split_limit_are_other_conditions() {
        let (dir, packets, claude) = split_setup("split-failed-limit");
        let out = dir.join("out");
        let only = ["q2".to_owned()];
        let options = Options {
            packets: &packets,
            out: &out,
            model: "m",
            claude: &claude,
            attempts: 1,
            qids: &only,
            env_pass: &PASS,
        };
        // 한도 60 에서 q2 만 부르다 실패한다(판정 기록은 없다). 같은 묶음 파일에 한도 70 으로 다시 돌린다.
        fs::write(dir.join("fail-on"), "d").unwrap();
        run(&options).unwrap_err();
        fs::remove_file(dir.join("fail-on")).unwrap();
        let pool_json = fs::read_to_string(packets.join("pool.json")).unwrap();
        fs::write(packets.join("pool.json"), pool_json.replace("60", "70")).unwrap();
        let summary = run(&options).unwrap();
        assert_eq!(
            (summary.failed_attempts, summary.failed_other_conditions),
            (0, 1)
        );
        assert_eq!(summary.cost_usd, 0.5);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn flags_turn_off_user_customizations() {
        assert!(CLAUDE_FLAGS.contains(&"--safe-mode"));
        assert!(flags_label().contains("--setting-sources \"\""));
        assert!(flags_label().contains("--effort high"));
        assert!(flags_label().contains("--tools \"\""));
    }

    #[test]
    fn rubric_states_the_output_contract() {
        assert!(RUBRIC.contains("0 관련 없음") || RUBRIC.contains("**0 관련 없음**"));
        assert!(RUBRIC.contains("<qid>\t<docid>\t<등급>"));
        assert_eq!(rubric_fingerprint().len(), 16);
    }
}
