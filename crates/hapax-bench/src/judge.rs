//! LLM 판정(비공개 평가용).
//!
//! 판정 묶음(`pool` 이 만든 `<qid>.md`)마다 새 맥락의 `claude -p` 를 한 번 부르고, 답을 풀과 대조해
//! qrels 로 쓴다.
//!
//! - 판정자는 기준과 묶음만 본다. 사용자 설정·CLAUDE.md·훅·스킬·플러그인·MCP 를 끄고([`CLAUDE_FLAGS`]),
//!   도구를 주지 않는다. 작업 폴더는 빈 임시 폴더다.
//! - 판정 기준은 이 크레이트에 고정한 [`RUBRIC`] 이다.
//! - 답의 문서 집합이 풀과 다르거나 호출이 실패하면 다시 부른다. 정해진 횟수 안에 안 맞으면 오류로 멈춘다.
//!   판정을 못 얻은 시도는 하나도 빠짐없이 `<qid>.failed-<n>.meta.json`(사유·비용·시간)으로, 원래 출력이
//!   있으면 `<qid>.failed-<n>.json` 으로도 남는다. 번호는 실행을 넘어 이어 매기므로 앞 기록을 덮지 않는다.
//! - 질의마다 판정 조건(모델·기준 지문·판정자에게 준 글의 지문·플래그·CLI 판)을 `<qid>.meta.json` 에 남긴다.
//!   파일은 임시 이름으로 쓴 뒤 바꾸고, `<qid>.qrels` 를 마지막에 쓴다.
//! - 이미 qrels 가 있는 질의는 건너뛴다. 그래서 끊긴 판정을 같은 명령으로 이어 갈 수 있다. 부르기 전에 남은
//!   판정을 모두 지금 조건(모델 이름·기준·묶음·플래그·CLI 판)과 대조하고, qrels 가 풀과 같은 문서 집합인지
//!   확인한다. `--model` 별칭이 가리키는 실제 모델도 폴더 안에서 하나여야 한다. 다르면 오류로 멈춘다. 그래서
//!   한 출력 폴더의 `all.qrels` 는 늘 한 조건의 판정이다.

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

/// 새 맥락의 `claude -p` 를 빈 작업 폴더에서 한 번 부른다. 원래 출력과, 실행이 실패로 끝났으면 그 사유를
/// 돌려준다. 실패해도 출력을 버리지 않는다(비용이 남아 있을 수 있다).
fn call_claude(
    claude: &Path,
    model: &str,
    prompt: &str,
    workdir: &Path,
) -> Result<(String, Option<String>)> {
    use std::io::Write as _;
    let mut child = Command::new(claude)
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
    /// 출력에 적힌 실제 모델(출력을 못 읽었으면 빈 칸).
    #[serde(default)]
    pub actual_model: String,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub wall_secs: f64,
}

impl FailedAttempt {
    fn same_condition(&self, expected: &QueryLog) -> bool {
        (
            &self.model,
            &self.rubric,
            &self.prompt,
            &self.flags,
            &self.cli_version,
        ) == (
            &expected.model,
            &expected.rubric,
            &expected.prompt,
            &expected.flags,
            &expected.cli_version,
        )
    }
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

/// 질의 하나의 판정 조건과 결과(`<qid>.meta.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryLog {
    pub qid: String,
    /// `--model` 로 준 이름. 실제 모델은 `call.model` 이다.
    pub model: String,
    /// 판정 기준 지문.
    pub rubric: String,
    /// 판정자에게 준 글(기준 + 묶음)의 지문. 말뭉치·풀·본문 자르기가 바뀌면 달라진다.
    pub prompt: String,
    /// claude 호출 플래그([`flags_label`]).
    pub flags: String,
    /// `claude --version` 출력.
    pub cli_version: String,
    pub pairs: usize,
    /// 판정을 얻은 실행에서 부른 횟수(앞 시도들은 `<qid>.failed-<n>.meta.json` 에 있다).
    pub attempts: usize,
    /// 판정을 얻은 시도의 벽시계 시간.
    pub wall_secs: f64,
    pub call: Call,
}

/// 출력 폴더 전체의 요약(`summary.json`). 이번 실행분이 아니라 폴더에 있는 판정 전부를 모은다.
#[derive(Debug, Serialize)]
pub struct Summary {
    pub model: String,
    pub rubric: String,
    pub flags: String,
    /// 판정에 쓰인 CLI 판. 이어 가기가 판이 다른 판정을 막으므로 하나다.
    pub cli_versions: BTreeSet<String>,
    /// 판정에 쓰인 실제 모델(`--model` 별칭이 가리킨 것). 하나여야 한다.
    pub models: BTreeSet<String>,
    /// 묶음을 만든 노트 사본의 sha256(`pool.json` 이 있으면).
    pub snapshot: Option<String>,
    pub judged_now: usize,
    pub skipped: usize,
    /// 판정이 끝난 질의 수와 아직 안 한 질의 수.
    pub judged: usize,
    pub pending: usize,
    pub pairs: usize,
    /// 판정을 얻은 시도의 시간 합. 실패한 시도의 시간은 `failed_wall_secs` 에 따로 있다.
    pub wall_secs: f64,
    /// 판정을 얻은 시도와 실패한 시도의 비용 합.
    pub cost_usd: f64,
    /// 생각 토큰 합. 모르는 판정이 하나라도 있으면 비어 있다.
    pub thinking_tokens: Option<u64>,
    /// 폴더에 남은 실패 기록(앞선 실행 것 포함) 가운데 지금 조건과 같은 것의 수·비용·시간.
    pub failed_attempts: usize,
    pub failed_cost_usd: f64,
    pub failed_wall_secs: f64,
    /// 다른 조건(또는 풀에 없는 질의)의 실패 기록 수. 비용에 넣지 않는다.
    pub failed_other_conditions: usize,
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

/// 남은 판정 기록이 지금 조건과 같은지 본다. 다르면 무엇이 다른지 말한다.
fn same_condition(log: &QueryLog, expected: &QueryLog) -> std::result::Result<(), String> {
    let fields = [
        ("모델", &log.model, &expected.model),
        ("기준 지문", &log.rubric, &expected.rubric),
        ("묶음(판정자에게 준 글) 지문", &log.prompt, &expected.prompt),
        ("플래그", &log.flags, &expected.flags),
        ("CLI 판", &log.cli_version, &expected.cli_version),
    ];
    for (name, had, now) in fields {
        if had != now {
            return Err(format!("{name}: 남은 판정 {had} · 지금 {now}"));
        }
    }
    Ok(())
}

pub(crate) fn claude_version(claude: &Path) -> String {
    Command::new(claude)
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

fn temp_workdir() -> Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("hapax-judge-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// 묶음을 판정해 `out/<qid>.qrels`·`<qid>.reasons.tsv`·`<qid>.json`(원래 출력)·`<qid>.meta.json`(조건),
/// 끝에 폴더 전체의 `all.qrels`·`summary.json` 을 쓴다.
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
    let cli_version = claude_version(&claude);
    // 판을 못 읽으면 실행 파일부터 잘못됐다. 판정 실패로 세지 않고 바로 멈춘다.
    ensure!(
        cli_version != "?",
        "`{} --version` 이 실패했다 — claude 실행 파일을 확인하라",
        claude.display()
    );
    let expected = |qid: &str| -> Result<(String, QueryLog)> {
        let packet_path = options.packets.join(format!("{qid}.md"));
        let packet = fs::read_to_string(&packet_path)
            .with_context(|| format!("{} 를 읽지 못했다", packet_path.display()))?;
        let prompt = format!("{RUBRIC}{packet}");
        let log = QueryLog {
            qid: qid.to_owned(),
            model: options.model.to_owned(),
            rubric: rubric_fingerprint(),
            prompt: fingerprint(&prompt),
            flags: flags_label(),
            cli_version: cli_version.clone(),
            pairs: 0,
            attempts: 0,
            wall_secs: 0.0,
            call: Call::default(),
        };
        Ok((prompt, log))
    };
    // 남은 판정을 읽고 지금 조건·풀과 대조한다. 맞으면 그 기록을 돌려준다.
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
    // 부르기 전에 남은 판정을 모두 대조한다. 조건이 다른 판정이 있으면 돈을 쓰기 전에 멈춘다.
    let mut models = BTreeSet::new();
    for (qid, docs) in &pool {
        let (_, expected) = expected(qid)?;
        if let Some(log) = existing(qid, docs, &expected)? {
            models.insert(log.call.model);
        }
    }
    ensure!(
        models.len() <= 1,
        "이 폴더의 판정에 실제 모델이 섞여 있다: {models:?}"
    );
    let failure =
        |expected: &QueryLog, call: Option<&Call>, problem: String, wall_secs: f64| FailedAttempt {
            qid: expected.qid.clone(),
            problem,
            model: expected.model.clone(),
            rubric: expected.rubric.clone(),
            prompt: expected.prompt.clone(),
            flags: expected.flags.clone(),
            cli_version: expected.cli_version.clone(),
            actual_model: call.map(|call| call.model.clone()).unwrap_or_default(),
            cost_usd: call.map_or(0.0, |call| call.cost_usd),
            wall_secs,
        };
    let workdir = temp_workdir()?;
    let mut judged_now = 0usize;
    let mut skipped = 0usize;
    let result = (|| -> Result<()> {
        for (qid, docs) in &chosen {
            let (prompt, expected) = expected(qid)?;
            if existing(qid, docs, &expected)?.is_some() {
                skipped += 1;
                continue;
            }
            let mut last_problem = String::new();
            let mut done = None;
            for attempt in 1..=options.attempts {
                let started = Instant::now();
                // 띄우지도 못했으면(실행 파일·입출력 문제) 판정 실패가 아니라 환경 문제라 바로 멈춘다.
                let (raw, run_problem) = call_claude(&claude, options.model, &prompt, &workdir)
                    .with_context(|| format!("{qid}: claude 를 띄우지 못했다"))?;
                let wall = started.elapsed().as_secs_f64();
                let (call, problem) = match read_attempt(&raw, run_problem, docs) {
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
                                failure(&expected, Some(&call), problem.clone(), wall),
                            )?;
                            bail!("{qid}: {problem}");
                        }
                        _ => {
                            done = Some((raw, wall, call, judgments, attempt));
                            break;
                        }
                    },
                    Outcome::Failed(call, problem) => (call, problem),
                };
                last_problem = record_failure(
                    options.out,
                    &raw,
                    failure(&expected, call.as_ref(), problem, wall),
                )?;
            }
            let Some((raw, wall, call, judgments, attempts)) = done else {
                bail!(
                    "{qid}: {}번 불러도 판정을 얻지 못했다 — {last_problem} (시도마다 {qid}.failed-<n>.meta.json 에 남았다)",
                    options.attempts
                );
            };
            models.insert(call.model.clone());
            write_atomic(&options.out.join(format!("{qid}.json")), &raw)?;
            let reasons: String = judgments
                .iter()
                .map(|j| format!("{}\t{}\t{}\n", j.docid, j.grade, j.reason))
                .collect();
            write_atomic(&options.out.join(format!("{qid}.reasons.tsv")), &reasons)?;
            let log = QueryLog {
                pairs: judgments.len(),
                attempts,
                wall_secs: wall,
                call: Call {
                    result: String::new(),
                    ..call
                },
                ..expected
            };
            write_atomic(
                &options.out.join(format!("{qid}.meta.json")),
                &serde_json::to_string_pretty(&log)?,
            )?;
            let qrels: String = judgments
                .iter()
                .map(|j| format!("{qid} 0 {} {}\n", j.docid, j.grade))
                .collect();
            // 마지막에 쓴다. qrels 가 있으면 그 질의의 판정이 다 쓰였다는 뜻이다.
            write_atomic(&options.out.join(format!("{qid}.qrels")), &qrels)?;
            judged_now += 1;
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&workdir);
    result?;
    // 폴더 전체를 다시 대조하며 모은다. 다른 조건의 판정이 섞여 있으면 여기서 멈춘다.
    let snapshot = fs::read_to_string(options.packets.join("pool.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|meta| meta["snapshot"].as_str().map(str::to_owned));
    let mut summary = Summary {
        model: options.model.to_owned(),
        rubric: rubric_fingerprint(),
        flags: flags_label(),
        cli_versions: BTreeSet::new(),
        models: BTreeSet::new(),
        snapshot,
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
        queries: Vec::new(),
    };
    let mut all = String::new();
    let mut conditions = std::collections::HashMap::new();
    for (qid, docs) in &pool {
        let (_, expected) = expected(qid)?;
        let found = existing(qid, docs, &expected)?;
        conditions.insert(qid.clone(), expected);
        let Some(log) = found else {
            summary.pending += 1;
            continue;
        };
        all.push_str(&fs::read_to_string(
            options.out.join(format!("{qid}.qrels")),
        )?);
        summary.judged += 1;
        summary.pairs += docs.len();
        summary.wall_secs += log.wall_secs;
        summary.cost_usd += log.call.cost_usd;
        // 이 칸이 생기기 전 판정이면 원래 출력에서 읽는다.
        let thinking = log.call.thinking_tokens.or_else(|| {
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
        summary.queries.push(log);
    }
    ensure!(
        summary.models.len() <= 1,
        "이 폴더의 판정에 실제 모델이 섞여 있다: {:?}",
        summary.models
    );
    // 지금 조건과 같은 실패만 센다. 판정을 지우고 다른 조건으로 폴더를 다시 쓴 경우의 앞 실패는 따로 센다.
    for failed in read_failures(options.out)? {
        match conditions.get(&failed.qid) {
            Some(expected) if failed.same_condition(expected) => {
                summary.failed_attempts += 1;
                summary.failed_cost_usd += failed.cost_usd;
                summary.failed_wall_secs += failed.wall_secs;
            }
            _ => summary.failed_other_conditions += 1,
        }
    }
    summary.cost_usd += summary.failed_cost_usd;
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
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("hapax-judge-run-{}", std::process::id()));
        let packets = dir.join("packets");
        fs::create_dir_all(&packets).unwrap();
        fs::write(packets.join("pool.tsv"), "q1\ta\nq1\tb\nq2\tc\n").unwrap();
        fs::write(packets.join("q1.md"), "# q1\n").unwrap();
        fs::write(packets.join("q2.md"), "# q2\n").unwrap();
        // 질의 번호를 보고 그 풀대로 답한다. CLI 판과 실제 모델은 옆 파일에서 읽는다.
        let script = dir.join("fake-claude");
        fs::write(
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
        )
        .unwrap();
        fs::write(dir.join("version"), "fake 1.0\n").unwrap();
        fs::write(dir.join("model"), "fake-a").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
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
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("hapax-judge-retry-{}", std::process::id()));
        let packets = dir.join("packets");
        fs::create_dir_all(&packets).unwrap();
        fs::write(packets.join("pool.tsv"), "q1\ta\n").unwrap();
        fs::write(packets.join("q1.md"), "# q1\n").unwrap();
        // 처음 세 번은 표 형식으로 답해 실패하고, 네 번째부터 맞게 답한다.
        let script = dir.join("fake-claude");
        fs::write(
            &script,
            r##"#!/bin/sh
d=$(dirname "$0")
[ "$1" = "--version" ] && { echo "fake 1.0"; exit 0; }
cat > /dev/null
n=$(( $(cat "$d/calls" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$d/calls"
if [ "$n" -le 3 ]; then answer="| q1 | a | call $n |"; else answer='q1\ta\t2\tx'; fi
printf '{"type":"result","is_error":false,"result":"%s","total_cost_usd":0.5,"usage":{},"modelUsage":{"fake":{}}}' "$answer"
"##,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let out = dir.join("out");
        let claude = script.to_string_lossy().into_owned();
        let options = Options {
            packets: &packets,
            out: &out,
            model: "m",
            claude: &claude,
            attempts: 2,
            qids: &[],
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
