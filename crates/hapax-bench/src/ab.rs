//! 에이전트 과제 A/B(결정 009, W2 사전 등록) — Claude Code 에이전트가 노트 사본 트리에서 정보 요구에 맞는
//! 노트를 찾게 하고, 도구 조건에 따른 차이를 잰다. A 는 Read·Grep·Glob, B 는 A 에 Bash 로 `vault-search` 하나를 더한다.
//!
//! - [`run`]: (과제, 반복, 조건)을 고정 시드로 섞어 한 번씩 돌린다. 실행마다 원래 stream-json(`<id>.stream.jsonl`)·
//!   stderr(`<id>.stderr.txt`)·조건(`<id>.meta.json`, 마지막에 쓴다)을 남긴다. 끊기면 조건 기록이 있는 실행을 건너뛰고
//!   이어 간다. 시간 제한을 넘긴 실행은 끝난 것으로 친다(에이전트 실패). 결과 줄이 없거나 오류 결과(API 오류·한도)인
//!   실행은 `<id>.failed-<n>.*` 로 옮겨 다시 돌고, 그래도 안 되면 전체를 멈춘다.
//! - 자식 `claude` 는 부모의 `CLAUDECODE`·`CLAUDE_*`·`HAPAX_*` 환경 변수를 지우고 띄운다(부모 세션의 플러그인 폴더·
//!   맥락 한도·세션 연결이 새지 않게). 자동 업데이트도 끈다. 실행마다 init 줄로 도구·MCP·권한 모드·작업 폴더·CLI 판을
//!   확인하고, 어긋나면 멈춘다.
//! - [`score`]: 실행 기록에서 실행별 지표(`runs.tsv`)와 과제별 반복 평균(`<지표>.<a|b>.tsv`, `hapax-eval paired`
//!   입력)을 낸다. ANSWER 경로가 판정 풀 밖이면 `unjudged.tsv`(`pool --extra` 입력)에 적고 그 지표는 쓰지 않는다.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use hapax_eval::stats::SplitMix64;
use hapax_eval::trec::Qrels;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::notes;

/// 도구 조건.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Tools {
    /// Read·Grep·Glob
    A,
    /// A + Bash 로 `vault-search` 하나
    B,
}

impl Tools {
    pub fn name(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
        }
    }

    /// 조건마다 다른 플래그.
    pub fn args(self) -> &'static [&'static str] {
        match self {
            Self::A => &["--tools", "Read,Grep,Glob"],
            Self::B => &[
                "--tools",
                "Read,Grep,Glob,Bash",
                "--allowedTools",
                "Bash(vault-search:*)",
            ],
        }
    }

    /// init 줄에 나와야 하는 도구(이름순).
    fn expected_tools(self) -> &'static [&'static str] {
        match self {
            Self::A => &["Glob", "Grep", "Read"],
            Self::B => &["Bash", "Glob", "Grep", "Read"],
        }
    }
}

/// 두 조건 공통 플래그. 판정자(011)처럼 사용자 설정·CLAUDE.md·스킬·훅·플러그인·MCP 를 끄고(`--safe-mode`,
/// `--setting-sources ""`, `--strict-mcp-config`) 생각 수준을 못 박는다. `--restricted` 는 파일 도구를 작업 폴더
/// 안으로 묶고, `--permission-mode dontAsk` 는 허용하지 않은 호출을 묻지 않고 거절한다. 출력은 턴마다 사용량과
/// 도구 호출이 남는 stream-json 이다.
pub const AGENT_FLAGS: [&str; 14] = [
    "-p",
    "--restricted",
    "--safe-mode",
    "--setting-sources",
    "",
    "--effort",
    "high",
    "--strict-mcp-config",
    "--no-session-persistence",
    "--output-format",
    "stream-json",
    "--verbose",
    "--permission-mode",
    "dontAsk",
];

/// 두 조건 공통 지시(사전 등록 문구 그대로).
pub const INSTRUCTION: &str = "이 폴더는 한 사람의 마크다운 노트다. 다음 질문에 답하는 노트를 찾아라. 가장 맞는 것부터 최대 3개를 골라, 마지막 줄에 `ANSWER: 경로 | 경로 | 경로` 로 적어라. 경로는 이 폴더 기준 상대 경로다.";
/// B 에만 붙는 한 줄(사전 등록 문구 그대로).
pub const SEARCH_NOTE: &str = "이 폴더를 색인한 검색 도구가 있다. Bash 로 `vault-search <질의>` 를 치면 상위 10개를 보여 준다(`-k 20` 으로 늘린다). Bash 로는 이 명령만 쓸 수 있다.";

pub fn prompt(tools: Tools, need: &str) -> String {
    let mut text = INSTRUCTION.to_owned();
    if tools == Tools::B {
        text.push('\n');
        text.push_str(SEARCH_NOTE);
    }
    text.push_str("\n\n질문: ");
    text.push_str(need.trim());
    text
}

/// 사람이 읽는 플래그 꼴(빈 인자는 `""`).
pub fn flags_label(tools: Tools) -> String {
    AGENT_FLAGS
        .iter()
        .chain(tools.args())
        .map(|arg| {
            if arg.is_empty() {
                "\"\"".to_owned()
            } else if arg.contains(['(', ')', '*', ' ']) {
                format!("\"{arg}\"")
            } else {
                (*arg).to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn short_sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))[..16].to_owned()
}

/// 계획한 실행 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub qid: String,
    pub rep: usize,
    pub tools: Tools,
}

impl Planned {
    pub fn id(&self) -> String {
        format!("{}.r{}.{}", self.qid, self.rep, self.tools.name())
    }
}

/// 모든 (과제, 반복 1..=reps, 조건)을 고정 시드로 섞는다(Fisher–Yates, SplitMix64).
pub fn plan(qids: &[String], reps: usize, arms: &[Tools], seed: u64) -> Vec<Planned> {
    let mut runs = Vec::with_capacity(qids.len() * reps * arms.len());
    for qid in qids {
        for rep in 1..=reps {
            for &tools in arms {
                runs.push(Planned {
                    qid: qid.clone(),
                    rep,
                    tools,
                });
            }
        }
    }
    let mut rng = SplitMix64::new(seed);
    for i in (1..runs.len()).rev() {
        let j = rng.below(i as u64 + 1) as usize;
        runs.swap(i, j);
    }
    runs
}

/// 실행 하나의 조건과 결과(`<id>.meta.json`). 실패한 시도는 `problem` 을 채워 `<id>.failed-<n>.meta.json` 으로 남는다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunLog {
    pub id: String,
    pub qid: String,
    pub rep: usize,
    pub tools: Tools,
    /// `--model` 값.
    pub model: String,
    pub flags: String,
    /// 프롬프트 sha256 앞 16자.
    pub prompt: String,
    pub cli_version: String,
    /// 작업 폴더 트리 지문.
    pub tree: String,
    /// B: 검색 도구 조건(실행 파일 sha256 과 색인 조건). A 는 빈 칸.
    #[serde(default)]
    pub search: String,
    /// 자식 환경에서 지운 변수 이름.
    pub env_removed: Vec<String>,
    /// init 줄의 실제 모델(init 이 없으면 빈 칸).
    pub actual_model: String,
    pub timed_out: bool,
    pub exit: Option<i32>,
    pub wall_secs: f64,
    pub started_unix: u64,
    #[serde(default)]
    pub problem: String,
}

impl RunLog {
    fn same_condition(&self, other: &Self) -> bool {
        (
            &self.model,
            &self.flags,
            &self.prompt,
            &self.cli_version,
            &self.tree,
            &self.search,
        ) == (
            &other.model,
            &other.flags,
            &other.prompt,
            &other.cli_version,
            &other.tree,
            &other.search,
        )
    }
}

/// B 조건의 검색 도구 준비물.
pub struct SearchSetup {
    /// `vault-search` 가 든 폴더(PATH 맨 앞에 둔다).
    pub bin_dir: PathBuf,
    /// 실행 파일 sha256 과 색인 조건.
    pub condition: String,
    /// 자식 환경에 넣을 변수.
    pub env: Vec<(String, String)>,
}

/// 지금 실행 파일을 `out/bin/vault-search` 로 복사한다(이미 있으면 그대로 쓴다 — 이어 가는 실행이 같은 도구를 쓰게).
/// 링크가 아니라 복사라서, 실험 중에 다시 빌드해도 도구가 바뀌지 않는다.
pub fn prepare_search(
    out: &Path,
    corpus: &Path,
    cache: &Path,
    index_condition: &str,
) -> Result<SearchSetup> {
    let bin_dir = out.join("bin");
    let tool = bin_dir.join(crate::query::VAULT_SEARCH);
    if !tool.exists() {
        fs::create_dir_all(&bin_dir)?;
        let exe = std::env::current_exe().context("지금 실행 파일을 찾지 못했다")?;
        let partial = bin_dir.join("vault-search.partial");
        fs::copy(&exe, &partial)
            .with_context(|| format!("{} 를 복사하지 못했다", exe.display()))?;
        fs::rename(&partial, &tool)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755))?;
    }
    let bytes = fs::read(&tool)?;
    let current = std::env::current_exe()
        .ok()
        .and_then(|exe| fs::read(exe).ok())
        .map(|exe| exe == bytes);
    if current == Some(false) {
        eprintln!(
            "참고: {} 는 지금 실행 파일과 다르다(먼저 복사한 도구를 그대로 쓴다)",
            tool.display()
        );
    }
    let absolute = |path: &Path| -> Result<String> {
        Ok(fs::canonicalize(path)
            .with_context(|| format!("{} 가 없다", path.display()))?
            .to_string_lossy()
            .into_owned())
    };
    Ok(SearchSetup {
        bin_dir: fs::canonicalize(&bin_dir)?,
        condition: format!("vault-search:{} index:{index_condition}", short_sha(&bytes)),
        env: vec![
            ("HAPAX_VAULT_CORPUS".to_owned(), absolute(corpus)?),
            ("HAPAX_CACHE".to_owned(), absolute(cache)?),
            ("HAPAX_VAULT_ARM".to_owned(), "ws".to_owned()),
        ],
    })
}

/// 자식 `claude` 환경에서 지울 변수인가: `CLAUDECODE`, `CLAUDE_*`(부모 세션의 플러그인 폴더·맥락 한도·세션 연결),
/// `HAPAX_*`(B 에서만 다시 넣는다).
pub fn removable_env(name: &str) -> bool {
    name == "CLAUDECODE" || name.starts_with("CLAUDE_") || name.starts_with("HAPAX_")
}

/// 지금 환경에서 [`removable_env`] 인 변수 이름(이름순).
pub fn inherited_env_to_remove() -> Vec<String> {
    let mut names: Vec<String> = std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .filter(|name| removable_env(name))
        .collect();
    names.sort();
    names
}

/// B 조건 환경으로 `vault-search` 를 한 번 불러 본다(실험 전에 도구가 도는지 확인).
pub fn preflight_search(
    search: &SearchSetup,
    env_removed: &[String],
    query: &str,
) -> Result<String> {
    let mut command = Command::new(search.bin_dir.join(crate::query::VAULT_SEARCH));
    command.arg(query);
    for name in env_removed {
        command.env_remove(name);
    }
    for (name, value) in &search.env {
        command.env(name, value);
    }
    let output = command
        .output()
        .context("vault-search 를 실행하지 못했다")?;
    ensure!(
        output.status.success(),
        "vault-search 시험 호출이 실패했다: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub struct RunOptions<'a> {
    /// 에이전트 작업 폴더(내보낸 트리).
    pub tree: &'a Path,
    /// 내보낼 때 잰 트리 지문.
    pub tree_fingerprint: &'a str,
    /// (과제 id, 정보 요구).
    pub tasks: &'a [(String, String)],
    pub reps: usize,
    pub arms: &'a [Tools],
    pub seed: u64,
    pub model: &'a str,
    pub claude: &'a str,
    pub timeout: Duration,
    pub jobs: usize,
    /// 결과 없는 실행을 몇 번까지 돌릴지.
    pub attempts: usize,
    pub out: &'a Path,
    /// B 를 돌리면 필요하다.
    pub search: Option<&'a SearchSetup>,
    /// 자식 환경에서 지울 변수 이름(보통 [`inherited_env_to_remove`]).
    pub env_remove: &'a [String],
}

#[derive(Debug, Serialize)]
pub struct RunSummary {
    pub planned: usize,
    pub skipped: usize,
    pub ran: usize,
    pub timed_out: usize,
    pub failed_attempts: usize,
    pub cli_version: String,
    pub actual_model: String,
    pub env_removed: Vec<String>,
}

/// stream-json 한 실행을 읽은 것.
#[derive(Debug, Default)]
pub struct Transcript {
    pub init: Option<Value>,
    pub result: Option<Value>,
    /// API 응답(메시지 id)마다 마지막으로 본 usage, 나온 순서.
    pub turns: Vec<(String, Value)>,
    /// tool_use 블록 (id, 이름, 입력). id 로 중복을 없앤다.
    pub tool_uses: Vec<(String, String, Value)>,
    /// tool_result 의 tool_use_id → 오류 여부.
    pub tool_results: HashMap<String, bool>,
}

/// stream-json 을 읽는다. JSON 이 아닌 줄(끊긴 마지막 줄 등)은 건너뛴다.
pub fn parse_stream(text: &str) -> Transcript {
    let mut transcript = Transcript::default();
    let mut turn_index: HashMap<String, usize> = HashMap::new();
    let mut seen_tools = HashSet::new();
    for line in text.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match event["type"].as_str() {
            Some("system") if event["subtype"] == "init" => {
                if transcript.init.is_none() {
                    transcript.init = Some(event);
                }
            }
            Some("assistant") => {
                let message = &event["message"];
                let id = message["id"].as_str().unwrap_or("").to_owned();
                if let Some(usage) = message.get("usage").filter(|u| u.is_object()) {
                    match turn_index.get(&id) {
                        Some(&i) if !id.is_empty() => transcript.turns[i].1 = usage.clone(),
                        _ => {
                            turn_index.insert(id.clone(), transcript.turns.len());
                            transcript.turns.push((id, usage.clone()));
                        }
                    }
                }
                for block in message["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_use" {
                        let tool_id = block["id"].as_str().unwrap_or("").to_owned();
                        if seen_tools.insert(tool_id.clone()) {
                            transcript.tool_uses.push((
                                tool_id,
                                block["name"].as_str().unwrap_or("").to_owned(),
                                block["input"].clone(),
                            ));
                        }
                    }
                }
            }
            Some("user") => {
                for block in event["message"]["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_result" {
                        transcript.tool_results.insert(
                            block["tool_use_id"].as_str().unwrap_or("").to_owned(),
                            block["is_error"].as_bool().unwrap_or(false),
                        );
                    }
                }
            }
            Some("result") => transcript.result = Some(event),
            _ => {}
        }
    }
    transcript
}

/// `claude --version` 의 판 번호(첫 낱말).
fn version_core(cli_version: &str) -> &str {
    cli_version.split_whitespace().next().unwrap_or("")
}

/// init 줄이 조건과 맞는지. 어긋난 것을 글로 돌려준다.
fn isolation_problems(init: &Value, tools: Tools, tree: &Path, cli_version: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let mut seen: Vec<&str> = init["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    seen.sort_unstable();
    if seen != tools.expected_tools() {
        problems.push(format!(
            "도구 {seen:?} 가 {:?} 와 다르다",
            tools.expected_tools()
        ));
    }
    if init["mcp_servers"].as_array().is_none_or(|s| !s.is_empty()) {
        problems.push(format!("MCP 서버가 있다: {}", init["mcp_servers"]));
    }
    if init["permissionMode"] != "dontAsk" {
        problems.push(format!("권한 모드가 {} 다", init["permissionMode"]));
    }
    if init["cwd"].as_str() != tree.to_str() {
        problems.push(format!("작업 폴더가 {} 다", init["cwd"]));
    }
    if init["claude_code_version"].as_str() != Some(version_core(cli_version)) {
        problems.push(format!(
            "CLI 판 {} 가 {cli_version} 와 다르다",
            init["claude_code_version"]
        ));
    }
    problems
}

fn write_json_atomic(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut name = path.as_os_str().to_owned();
    name.push(".partial");
    let partial = PathBuf::from(name);
    fs::write(&partial, serde_json::to_string_pretty(value)?)?;
    fs::rename(&partial, path)?;
    Ok(())
}

fn meta_path(out: &Path, id: &str) -> PathBuf {
    out.join(format!("{id}.meta.json"))
}

fn read_log(path: &Path) -> Result<RunLog> {
    serde_json::from_str(&fs::read_to_string(path)?)
        .with_context(|| format!("{} 를 읽지 못했다", path.display()))
}

/// 다음 실패 번호(이미 있는 `<id>.failed-<n>.meta.json` 의 최대 n + 1).
fn next_failure_number(out: &Path, id: &str) -> Result<usize> {
    let prefix = format!("{id}.failed-");
    let mut next = 1;
    for entry in fs::read_dir(out)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if let Some(n) = name
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(".meta.json"))
            .and_then(|n| n.parse::<usize>().ok())
        {
            next = next.max(n + 1);
        }
    }
    Ok(next)
}

/// 시도의 출력을 `<id>.failed-<n>.*` 로 옮기고 조건·사유를 남긴다.
fn record_failure(out: &Path, log: &RunLog, problem: &str) -> Result<String> {
    let n = next_failure_number(out, &log.id)?;
    let stem = format!("{}.failed-{n}", log.id);
    for ext in ["stream.jsonl", "stderr.txt"] {
        let from = out.join(format!("{}.{ext}", log.id));
        if from.exists() {
            fs::rename(&from, out.join(format!("{stem}.{ext}")))?;
        }
    }
    let mut failed = log.clone();
    failed.problem = problem.to_owned();
    write_json_atomic(&out.join(format!("{stem}.meta.json")), &failed)?;
    Ok(stem)
}

fn tail(path: &Path, bytes: usize) -> String {
    let text = fs::read(path).unwrap_or_default();
    let start = text.len().saturating_sub(bytes);
    String::from_utf8_lossy(&text[start..]).trim().to_owned()
}

struct Shared<'a> {
    queue: Mutex<VecDeque<(Planned, RunLog)>>,
    actual_model: Mutex<Option<String>>,
    stop: AtomicBool,
    errors: Mutex<Vec<anyhow::Error>>,
    done: Mutex<(usize, usize, usize)>, // (끝난 수, 시간 초과, 실패한 시도)
    total: usize,
    needs: HashMap<&'a str, &'a str>,
}

/// 실행 하나를 돌린다. 결과 없는 시도는 기록하고 다시 돈다.
fn run_one(
    options: &RunOptions<'_>,
    shared: &Shared<'_>,
    claude: &Path,
    planned: &Planned,
    expected: &RunLog,
) -> Result<RunLog> {
    let need = shared
        .needs
        .get(planned.qid.as_str())
        .context("과제가 없다")?;
    let text = prompt(planned.tools, need);
    let mut last_problem = String::new();
    for _ in 0..options.attempts {
        let (log, transcript) = execute(options, claude, planned, expected, &text)?;
        if let Some(init) = &transcript.init {
            let problems =
                isolation_problems(init, planned.tools, options.tree, &expected.cli_version);
            if !problems.is_empty() {
                let problem = format!("격리 확인 실패: {}", problems.join("; "));
                record_failure(options.out, &log, &problem)?;
                bail!("{}: {problem}", log.id);
            }
        }
        let problem = if log.timed_out {
            None
        } else {
            match &transcript.result {
                Some(result) if result["is_error"] == false => None,
                Some(result) => Some(format!(
                    "오류 결과: {}",
                    result["result"]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .take(300)
                        .collect::<String>()
                )),
                None => Some(format!(
                    "결과 줄이 없다(종료 {:?}): {}",
                    log.exit,
                    tail(&options.out.join(format!("{}.stderr.txt", log.id)), 400)
                )),
            }
        };
        if let Some(problem) = problem {
            record_failure(options.out, &log, &problem)?;
            shared.done.lock().expect("잠금").2 += 1;
            last_problem = problem;
            continue;
        }
        if !log.actual_model.is_empty() {
            let mut model = shared.actual_model.lock().expect("잠금");
            match model.as_deref() {
                None => *model = Some(log.actual_model.clone()),
                Some(existing) if existing != log.actual_model => {
                    let problem = format!(
                        "실제 모델 {} 가 이 폴더의 실행({existing})과 다르다 — 다른 --out 을 써라",
                        log.actual_model
                    );
                    drop(model);
                    record_failure(options.out, &log, &problem)?;
                    bail!("{}: {problem}", log.id);
                }
                Some(_) => {}
            }
        }
        write_json_atomic(&meta_path(options.out, &log.id), &log)?;
        return Ok(log);
    }
    bail!(
        "{}: {}번 돌려도 결과를 얻지 못했다 — {last_problem} (시도마다 {}.failed-<n>.* 에 남았다)",
        planned.id(),
        options.attempts,
        planned.id()
    )
}

fn execute(
    options: &RunOptions<'_>,
    claude: &Path,
    planned: &Planned,
    expected: &RunLog,
    text: &str,
) -> Result<(RunLog, Transcript)> {
    let id = planned.id();
    let stream_path = options.out.join(format!("{id}.stream.jsonl"));
    let stderr_path = options.out.join(format!("{id}.stderr.txt"));
    let mut command = Command::new(claude);
    command
        .args(AGENT_FLAGS)
        .args(["--model", options.model])
        .args(planned.tools.args())
        .current_dir(options.tree)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(fs::File::create(&stream_path)?))
        .stderr(Stdio::from(fs::File::create(&stderr_path)?));
    for name in &expected.env_removed {
        command.env_remove(name);
    }
    command.env("DISABLE_AUTOUPDATER", "1");
    if planned.tools == Tools::B {
        let search = options
            .search
            .context("B 조건에는 검색 도구 준비가 필요하다")?;
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![search.bin_dir.clone()];
        paths.extend(std::env::split_paths(&path));
        command.env("PATH", std::env::join_paths(paths)?);
        for (name, value) in &search.env {
            command.env(name, value);
        }
    }
    let started_unix = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let start = Instant::now();
    let mut child = command
        .spawn()
        .with_context(|| format!("{id}: {} 를 띄우지 못했다", claude.display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        // 프롬프트는 짧아 파이프 버퍼 안에 든다. 자식이 일찍 끝나 쓰기가 실패하면 결과 없음으로 드러난다.
        let _ = stdin.write_all(text.as_bytes());
    }
    let deadline = start + options.timeout;
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait()? {
            break (Some(status), false);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            break (child.wait().ok(), true);
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let wall_secs = start.elapsed().as_secs_f64();
    let output = String::from_utf8_lossy(&fs::read(&stream_path)?).into_owned();
    let transcript = parse_stream(&output);
    let actual_model = transcript
        .init
        .as_ref()
        .and_then(|init| init["model"].as_str())
        .unwrap_or("")
        .to_owned();
    let log = RunLog {
        actual_model,
        timed_out,
        exit: status.and_then(|s| s.code()),
        wall_secs,
        started_unix,
        ..expected.clone()
    };
    Ok((log, transcript))
}

/// 실행을 계획대로 돌린다. 이미 조건 기록이 있는 실행은 조건이 같으면 건너뛰고, 다르면 멈춘다.
pub fn run(options: &RunOptions<'_>) -> Result<RunSummary> {
    ensure!(options.reps >= 1, "--reps 는 1 이상이다");
    ensure!(options.jobs >= 1, "--jobs 는 1 이상이다");
    ensure!(options.attempts >= 1, "--attempts 는 1 이상이다");
    ensure!(!options.arms.is_empty(), "조건이 없다");
    ensure!(
        !options.arms.contains(&Tools::B) || options.search.is_some(),
        "B 조건에는 검색 도구 준비가 필요하다"
    );
    for (qid, need) in options.tasks {
        ensure!(
            !qid.is_empty()
                && qid
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "과제 id {qid:?} 는 영숫자·-·_ 만 쓴다"
        );
        ensure!(!need.trim().is_empty(), "과제 {qid} 의 정보 요구가 비었다");
    }
    // 작업 폴더가 git 작업 트리 안이면 Claude Code 가 저장소 상태를 맥락에 넣는다.
    ensure!(
        !options
            .tree
            .ancestors()
            .any(|dir| dir.join(".git").exists()),
        "{} 는 git 작업 트리 안이다 — 에이전트 맥락에 저장소 정보가 들어가지 않게 저장소 밖에 내보내라",
        options.tree.display()
    );
    let (tree_now, _, _) = notes::tree_fingerprint(options.tree)?;
    ensure!(
        tree_now == options.tree_fingerprint,
        "{} 가 내보낸 뒤 바뀌었다",
        options.tree.display()
    );
    fs::create_dir_all(options.out)?;
    let claude = crate::judge::resolve_claude(options.claude)?;
    let cli_version = crate::judge::claude_version(&claude);
    ensure!(
        cli_version != "?",
        "`{} --version` 이 실패했다 — claude 실행 파일을 확인하라",
        claude.display()
    );
    let env_removed = options.env_remove.to_vec();
    let qids: Vec<String> = options.tasks.iter().map(|(qid, _)| qid.clone()).collect();
    let planned = plan(&qids, options.reps, options.arms, options.seed);
    let needs: HashMap<&str, &str> = options
        .tasks
        .iter()
        .map(|(qid, need)| (qid.as_str(), need.as_str()))
        .collect();

    // 폴더에 이미 있는 실행(계획 밖 포함)의 실제 모델은 하나여야 한다.
    let mut models = BTreeSet::new();
    for entry in fs::read_dir(options.out)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.ends_with(".meta.json") && !name.contains(".failed-") {
            let log = read_log(&options.out.join(&name))?;
            if !log.actual_model.is_empty() {
                models.insert(log.actual_model);
            }
        }
    }
    ensure!(
        models.len() <= 1,
        "이 폴더의 실행에 실제 모델이 섞여 있다: {models:?}"
    );

    let mut queue = VecDeque::new();
    let mut skipped = 0;
    let mut failed_before = 0;
    for item in &planned {
        let id = item.id();
        let text = prompt(item.tools, needs[item.qid.as_str()]);
        let expected = RunLog {
            id: id.clone(),
            qid: item.qid.clone(),
            rep: item.rep,
            tools: item.tools,
            model: options.model.to_owned(),
            flags: flags_label(item.tools),
            prompt: short_sha(text.as_bytes()),
            cli_version: cli_version.clone(),
            tree: options.tree_fingerprint.to_owned(),
            search: match item.tools {
                Tools::A => String::new(),
                Tools::B => options
                    .search
                    .map(|s| s.condition.clone())
                    .unwrap_or_default(),
            },
            env_removed: env_removed.clone(),
            actual_model: String::new(),
            timed_out: false,
            exit: None,
            wall_secs: 0.0,
            started_unix: 0,
            problem: String::new(),
        };
        let meta = meta_path(options.out, &id);
        if meta.exists() {
            let log = read_log(&meta)?;
            if !log.same_condition(&expected) {
                bail!(
                    "{id} 가 다른 조건으로 이미 돌았다(모델·플래그·프롬프트·CLI 판·트리·검색 도구 중 하나가 다르다) — 다른 --out 을 써라"
                );
            }
            skipped += 1;
            continue;
        }
        // 조건 기록 없이 남은 출력은 끊긴 실행이다. 덮어쓰지 않고 실패 기록으로 옮긴다.
        if options.out.join(format!("{id}.stream.jsonl")).exists() {
            record_failure(options.out, &expected, "끊긴 실행(조건 기록 없음)")?;
            failed_before += 1;
        }
        queue.push_back((item.clone(), expected));
    }

    let total = queue.len();
    let shared = Shared {
        queue: Mutex::new(queue),
        actual_model: Mutex::new(models.into_iter().next()),
        stop: AtomicBool::new(false),
        errors: Mutex::new(Vec::new()),
        done: Mutex::new((0, 0, failed_before)),
        total,
        needs,
    };
    std::thread::scope(|scope| {
        for _ in 0..options.jobs.min(total.max(1)) {
            scope.spawn(|| {
                loop {
                    if shared.stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Some((item, expected)) = shared.queue.lock().expect("잠금").pop_front()
                    else {
                        break;
                    };
                    match run_one(options, &shared, &claude, &item, &expected) {
                        Ok(log) => {
                            let mut done = shared.done.lock().expect("잠금");
                            done.0 += 1;
                            done.1 += usize::from(log.timed_out);
                            eprintln!(
                                "[{}/{}] {} {:.0}초{}",
                                done.0,
                                shared.total,
                                log.id,
                                log.wall_secs,
                                if log.timed_out {
                                    " (시간 초과)"
                                } else {
                                    ""
                                }
                            );
                        }
                        Err(error) => {
                            shared.stop.store(true, Ordering::SeqCst);
                            shared.errors.lock().expect("잠금").push(error);
                            break;
                        }
                    }
                }
            });
        }
    });
    let errors = shared.errors.into_inner().expect("잠금");
    let (ran, timed_out, failed_attempts) = shared.done.into_inner().expect("잠금");
    if let Some(first) = errors.into_iter().next() {
        return Err(first.context(format!(
            "실행을 멈췄다({ran}개 끝남, {}개 남음) — 원인을 고친 뒤 같은 명령으로 이어 간다",
            total - ran
        )));
    }
    let (tree_after, _, _) = notes::tree_fingerprint(options.tree)?;
    ensure!(
        tree_after == options.tree_fingerprint,
        "실험 중에 {} 가 바뀌었다",
        options.tree.display()
    );
    Ok(RunSummary {
        planned: planned.len(),
        skipped,
        ran,
        timed_out,
        failed_attempts,
        cli_version,
        actual_model: shared
            .actual_model
            .into_inner()
            .expect("잠금")
            .unwrap_or_default(),
        env_removed,
    })
}

/// 결과 글 마지막 `ANSWER:` 줄의 경로(최대 3개). 줄이 없으면 None.
pub fn parse_answer(text: &str) -> Option<Vec<String>> {
    let decoration = |c: char| matches!(c, '*' | '`' | '>' | '-' | '#' | '_') || c.is_whitespace();
    for line in text.lines().rev() {
        let trimmed = line.trim_start_matches(decoration);
        let Some(head) = trimmed.get(..7) else {
            continue;
        };
        if !head.eq_ignore_ascii_case("ANSWER:") {
            continue;
        }
        let paths = trimmed[7..]
            .split('|')
            .map(|path| {
                path.trim_matches(|c: char| {
                    matches!(c, '*' | '`' | '"' | '\'' | '[' | ']') || c.is_whitespace()
                })
                .to_owned()
            })
            .filter(|path| !path.is_empty())
            .take(3)
            .collect();
        return Some(paths);
    }
    None
}

/// ANSWER 경로를 트리 기준 상대 경로로 맞춘다. 트리 절대 경로·`./` 를 떼고, 없으면 `.md` 를 붙여 본다.
/// 트리에 없는 경로는 None.
fn resolve_answer(raw: &str, tree: &str, files: &HashSet<String>) -> Option<String> {
    let mut path = raw
        .strip_prefix(tree)
        .unwrap_or(raw)
        .trim_start_matches('/');
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    if files.contains(path) {
        return Some(path.to_owned());
    }
    let with_ext = format!("{path}.md");
    files.contains(&with_ext).then_some(with_ext)
}

/// 실행 하나의 지표.
#[derive(Debug, Clone, Serialize)]
pub struct RunScore {
    pub id: String,
    pub qid: String,
    pub rep: usize,
    pub tools: Tools,
    pub timed_out: bool,
    /// ANSWER 줄이 있었나.
    pub answered: bool,
    /// ANSWER 원문 경로(최대 3).
    pub answer: Vec<String>,
    /// 경로마다 등급. 트리에 없는 경로는 0, 판정이 없는(풀 밖) 경로는 None.
    pub grades: Vec<Option<i32>>,
    /// 트리에 없는 경로 수.
    pub missing: usize,
    /// 첫 경로 등급 ≥ 1. 첫 경로가 풀 밖이면 None.
    pub reach: Option<f64>,
    /// 하나라도 ≥ 1.
    pub any: Option<f64>,
    /// 첫 경로 등급 = 2.
    pub top2: Option<f64>,
    /// 처리한 입력 토큰(입력 + 캐시 생성 + 캐시 읽기, 턴 합).
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: Option<u64>,
    /// 마지막 턴의 맥락 크기(입력 + 캐시 생성 + 캐시 읽기).
    pub last_context: u64,
    /// 턴마다 usage 를 더한 처리 입력 토큰(결과 줄 합계와 대조용).
    pub turn_input_tokens: u64,
    pub turns: usize,
    pub tool_calls: usize,
    pub tools_used: BTreeMap<String, usize>,
    pub tool_errors: usize,
    /// 오류 없이 끝난 `vault-search` 호출 수.
    pub search_calls: usize,
    pub wall_secs: f64,
    /// 명목 비용(결과 줄이 없으면 None).
    pub cost_usd: Option<f64>,
}

fn usage_input(usage: &Value) -> u64 {
    [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
    ]
    .iter()
    .map(|key| usage[*key].as_u64().unwrap_or(0))
    .sum()
}

/// 기록 하나에 점수를 매긴다. `grade` 는 (qid, 상대 경로) → 등급(판정 없으면 None)이다.
pub fn score_run(
    log: &RunLog,
    transcript: &Transcript,
    tree: &str,
    files: &HashSet<String>,
    grade: &dyn Fn(&str, &str) -> Option<i32>,
) -> RunScore {
    let result_text = transcript
        .result
        .as_ref()
        .and_then(|r| r["result"].as_str())
        .unwrap_or("");
    let answer = if log.timed_out {
        None
    } else {
        parse_answer(result_text)
    };
    let answered = answer.is_some();
    let answer = answer.unwrap_or_default();
    let mut missing = 0;
    let grades: Vec<Option<i32>> = answer
        .iter()
        .map(|raw| match resolve_answer(raw, tree, files) {
            Some(path) => grade(&log.qid, &path),
            None => {
                missing += 1;
                Some(0)
            }
        })
        .collect();
    let first = grades.first().copied();
    let reach = match first {
        None => Some(0.0),
        Some(None) => None,
        Some(Some(g)) => Some(f64::from(u8::from(g >= 1))),
    };
    let top2 = match first {
        None => Some(0.0),
        Some(None) => None,
        Some(Some(g)) => Some(f64::from(u8::from(g == 2))),
    };
    let any = if grades.iter().any(|g| g.is_some_and(|g| g >= 1)) {
        Some(1.0)
    } else if grades.iter().any(Option::is_none) {
        None
    } else {
        Some(0.0)
    };
    let turn_input_tokens: u64 = transcript.turns.iter().map(|(_, u)| usage_input(u)).sum();
    let turn_output: u64 = transcript
        .turns
        .iter()
        .map(|(_, u)| u["output_tokens"].as_u64().unwrap_or(0))
        .sum();
    let (input_tokens, output_tokens, thinking_tokens, cost_usd) = match &transcript.result {
        Some(result) => (
            usage_input(&result["usage"]),
            result["usage"]["output_tokens"].as_u64().unwrap_or(0),
            result["usage"]["output_tokens_details"]["thinking_tokens"].as_u64(),
            result["total_cost_usd"].as_f64(),
        ),
        None => (turn_input_tokens, turn_output, None, None),
    };
    let mut tools_used = BTreeMap::new();
    let mut search_calls = 0;
    for (tool_id, name, input) in &transcript.tool_uses {
        *tools_used.entry(name.clone()).or_insert(0) += 1;
        let failed = transcript
            .tool_results
            .get(tool_id)
            .copied()
            .unwrap_or(true);
        if name == "Bash"
            && !failed
            && input["command"]
                .as_str()
                .is_some_and(|c| c.trim_start().starts_with(crate::query::VAULT_SEARCH))
        {
            search_calls += 1;
        }
    }
    RunScore {
        id: log.id.clone(),
        qid: log.qid.clone(),
        rep: log.rep,
        tools: log.tools,
        timed_out: log.timed_out,
        answered,
        answer,
        grades,
        missing,
        reach,
        any,
        top2,
        input_tokens,
        output_tokens,
        thinking_tokens,
        last_context: transcript.turns.last().map_or(0, |(_, u)| usage_input(u)),
        turn_input_tokens,
        turns: transcript.turns.len(),
        tool_calls: transcript.tool_uses.len(),
        tools_used,
        tool_errors: transcript.tool_results.values().filter(|e| **e).count(),
        search_calls,
        wall_secs: log.wall_secs,
        cost_usd,
    }
}

pub struct ScoreOptions<'a> {
    /// `ab-run` 출력 폴더.
    pub runs: &'a Path,
    /// 판정(qrels). 여러 개면 합친다(같은 쌍의 등급이 다르면 오류).
    pub qrels: &'a [PathBuf],
    /// 내보낸 폴더의 트리(절대 경로)와 그 지문.
    pub tree: &'a Path,
    pub tree_fingerprint: &'a str,
    pub out: &'a Path,
}

#[derive(Debug, Default, Serialize)]
pub struct ArmSummary {
    pub runs: usize,
    pub timed_out: usize,
    pub unanswered: usize,
    pub missing_paths: usize,
    /// 지표별 실행 평균(판정 없는 실행 제외).
    pub means: BTreeMap<String, f64>,
    /// `vault-search` 를 한 번이라도 성공한 실행 비율.
    pub search_used: f64,
}

#[derive(Debug, Serialize)]
pub struct ScoreSummary {
    pub runs: usize,
    pub tasks: usize,
    /// 두 조건 모두 실행이 있는 과제 수(짝 비교 단위).
    pub paired_tasks: usize,
    /// 과제·조건별 반복 수의 최소·최대.
    pub reps_min: usize,
    pub reps_max: usize,
    pub unjudged_pairs: usize,
    /// 판정이 다 있어 지표 파일을 썼나.
    pub metrics_written: bool,
    pub arms: BTreeMap<String, ArmSummary>,
}

/// 지표 이름과 실행에서 값을 꺼내는 법(None = 아직 모름).
type Metric = (&'static str, fn(&RunScore) -> Option<f64>);

const METRICS: [Metric; 10] = [
    ("reach", |s| s.reach),
    ("any", |s| s.any),
    ("top2", |s| s.top2),
    ("input_tokens", |s| Some(s.input_tokens as f64)),
    ("output_tokens", |s| Some(s.output_tokens as f64)),
    ("last_context", |s| Some(s.last_context as f64)),
    ("tool_calls", |s| Some(s.tool_calls as f64)),
    ("turns", |s| Some(s.turns as f64)),
    ("wall_secs", |s| Some(s.wall_secs)),
    ("cost_usd", |s| s.cost_usd),
];

/// 실행 기록에 점수를 매겨 `runs.tsv`·`unjudged.tsv`·`<지표>.<a|b>.tsv`·`summary.json` 을 쓴다.
pub fn score(options: &ScoreOptions<'_>) -> Result<ScoreSummary> {
    let mut grades: HashMap<(String, String), i32> = HashMap::new();
    for path in options.qrels {
        let qrels = Qrels::from_path(path)?;
        for (qid, judgments) in qrels.iter() {
            for (docid, &grade) in judgments {
                let key = (qid.to_owned(), docid.clone());
                if let Some(previous) = grades.insert(key, grade) {
                    ensure!(
                        previous == grade,
                        "({qid}, {docid}) 의 등급이 판정 파일마다 다르다({previous}, {grade})"
                    );
                }
            }
        }
    }
    let files: HashSet<String> = notes::list_tree(options.tree)?.into_iter().collect();
    let tree = options
        .tree
        .to_str()
        .context("트리 경로가 UTF-8 이 아니다")?;
    let mut unjudged = BTreeSet::new();
    let grade = |qid: &str, relative: &str| -> Option<i32> {
        grades
            .get(&(qid.to_owned(), notes::docid(relative)))
            .copied()
    };
    let mut scores = Vec::new();
    let mut names: Vec<String> = fs::read_dir(options.runs)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_>>()?;
    names.sort();
    for name in names {
        if !name.ends_with(".meta.json") || name.contains(".failed-") {
            continue;
        }
        let log = read_log(&options.runs.join(&name))?;
        ensure!(
            log.tree == options.tree_fingerprint,
            "{} 는 다른 트리({})에서 돌았다",
            log.id,
            log.tree
        );
        let stream = options.runs.join(format!("{}.stream.jsonl", log.id));
        let text = String::from_utf8_lossy(
            &fs::read(&stream).with_context(|| format!("{} 가 없다", stream.display()))?,
        )
        .into_owned();
        let transcript = parse_stream(&text);
        let score = score_run(&log, &transcript, tree, &files, &grade);
        for (raw, g) in score.answer.iter().zip(&score.grades) {
            if g.is_none()
                && let Some(path) = resolve_answer(raw, tree, &files)
            {
                unjudged.insert((score.qid.clone(), path));
            }
        }
        scores.push(score);
    }
    ensure!(
        !scores.is_empty(),
        "{} 에 실행 기록이 없다",
        options.runs.display()
    );
    fs::create_dir_all(options.out)?;

    let mut table = String::from(
        "id\tqid\trep\ttools\ttimed_out\tanswered\tgrades\tmissing\treach\tany\ttop2\tinput_tokens\toutput_tokens\tthinking_tokens\tlast_context\tturn_input_tokens\tturns\ttool_calls\ttools_used\ttool_errors\tsearch_calls\twall_secs\tcost_usd\n",
    );
    let opt = |v: Option<f64>| v.map_or("?".to_owned(), |v| v.to_string());
    for s in &scores {
        writeln!(
            table,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            s.id,
            s.qid,
            s.rep,
            s.tools.name(),
            s.timed_out,
            s.answered,
            s.grades
                .iter()
                .map(|g| g.map_or("?".to_owned(), |g| g.to_string()))
                .collect::<Vec<_>>()
                .join(","),
            s.missing,
            opt(s.reach),
            opt(s.any),
            opt(s.top2),
            s.input_tokens,
            s.output_tokens,
            s.thinking_tokens.map_or("?".to_owned(), |t| t.to_string()),
            s.last_context,
            s.turn_input_tokens,
            s.turns,
            s.tool_calls,
            s.tools_used
                .iter()
                .map(|(k, v)| format!("{k}:{v}"))
                .collect::<Vec<_>>()
                .join(","),
            s.tool_errors,
            s.search_calls,
            s.wall_secs,
            opt(s.cost_usd)
        )?;
    }
    fs::write(options.out.join("runs.tsv"), table)?;

    let unjudged_path = options.out.join("unjudged.tsv");
    if unjudged.is_empty() {
        if unjudged_path.exists() {
            fs::remove_file(&unjudged_path)?;
        }
    } else {
        let mut text = String::new();
        for (qid, path) in &unjudged {
            writeln!(text, "{qid}\t{path}")?;
        }
        fs::write(&unjudged_path, text)?;
    }

    // 과제·조건별 실행 묶음.
    let mut groups: BTreeMap<(String, Tools), Vec<&RunScore>> = BTreeMap::new();
    for s in &scores {
        groups.entry((s.qid.clone(), s.tools)).or_default().push(s);
    }
    let tasks: BTreeSet<&str> = scores.iter().map(|s| s.qid.as_str()).collect();
    let paired: Vec<&str> = tasks
        .iter()
        .copied()
        .filter(|qid| {
            groups.contains_key(&((*qid).to_owned(), Tools::A))
                && groups.contains_key(&((*qid).to_owned(), Tools::B))
        })
        .collect();
    let reps: Vec<usize> = groups.values().map(Vec::len).collect();
    // 지난 채점의 지표 파일을 먼저 지운다. 이번에 못 쓰는 지표가 옛 값으로 남지 않게.
    for entry in fs::read_dir(options.out)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        let is_metric = METRICS.iter().any(|(metric, _)| {
            name == format!("{metric}.a.tsv") || name == format!("{metric}.b.tsv")
        }) || name == "search_used.b.tsv";
        if is_metric {
            fs::remove_file(options.out.join(&name))?;
        }
    }
    let metrics_written = unjudged.is_empty();
    if metrics_written {
        for (metric, value) in METRICS {
            for tools in [Tools::A, Tools::B] {
                let mut text = String::new();
                let mut complete = true;
                for qid in &paired {
                    let runs = &groups[&((*qid).to_owned(), tools)];
                    let values: Option<Vec<f64>> = runs.iter().map(|s| value(s)).collect();
                    let Some(values) = values else {
                        complete = false;
                        break;
                    };
                    writeln!(
                        text,
                        "{qid}\t{}",
                        values.iter().sum::<f64>() / values.len() as f64
                    )?;
                }
                if complete {
                    fs::write(
                        options.out.join(format!("{metric}.{}.tsv", tools.name())),
                        text,
                    )?;
                }
            }
        }
        let mut text = String::new();
        for qid in &paired {
            let runs = &groups[&((*qid).to_owned(), Tools::B)];
            let used = runs.iter().filter(|s| s.search_calls > 0).count();
            writeln!(text, "{qid}\t{}", used as f64 / runs.len() as f64)?;
        }
        fs::write(options.out.join("search_used.b.tsv"), text)?;
    }

    let mut arms = BTreeMap::new();
    for tools in [Tools::A, Tools::B] {
        let runs: Vec<&RunScore> = scores.iter().filter(|s| s.tools == tools).collect();
        if runs.is_empty() {
            continue;
        }
        let mut summary = ArmSummary {
            runs: runs.len(),
            timed_out: runs.iter().filter(|s| s.timed_out).count(),
            unanswered: runs.iter().filter(|s| !s.answered).count(),
            missing_paths: runs.iter().map(|s| s.missing).sum(),
            means: BTreeMap::new(),
            search_used: runs.iter().filter(|s| s.search_calls > 0).count() as f64
                / runs.len() as f64,
        };
        for (metric, value) in METRICS {
            let values: Vec<f64> = runs.iter().filter_map(|s| value(s)).collect();
            if !values.is_empty() {
                summary.means.insert(
                    metric.to_owned(),
                    values.iter().sum::<f64>() / values.len() as f64,
                );
            }
        }
        arms.insert(tools.name().to_owned(), summary);
    }
    let summary = ScoreSummary {
        runs: scores.len(),
        tasks: tasks.len(),
        paired_tasks: paired.len(),
        reps_min: reps.iter().copied().min().unwrap_or(0),
        reps_max: reps.iter().copied().max().unwrap_or(0),
        unjudged_pairs: unjudged.len(),
        metrics_written,
        arms,
    };
    fs::write(
        options.out.join("summary.json"),
        serde_json::to_string_pretty(&summary)?,
    )?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_claude_and_hapax_variables_are_removed() {
        for name in [
            "CLAUDECODE",
            "CLAUDE_EFFORT",
            "CLAUDE_CODE_PLUGIN_DIRS",
            "HAPAX_CACHE",
        ] {
            assert!(removable_env(name), "{name}");
        }
        for name in [
            "HOME",
            "PATH",
            "ANTHROPIC_MODEL",
            "CLAUDECODEX_",
            "XCLAUDE_A",
        ] {
            assert!(!removable_env(name), "{name}");
        }
    }

    /// 가짜 claude: `mode` 파일대로 정상·시간 초과·오류 결과·출력 없음·도구 어긋남을 흉내 내고, 받은 환경을 `env.log` 에 적는다.
    const FAKE_CLAUDE: &str = r##"#!/bin/sh
d=$(dirname "$0")
[ "$1" = "--version" ] && { cat "$d/version"; exit 0; }
tools=""; perm=""; prev=""
for a in "$@"; do
  case "$prev" in
    --tools) tools="$a" ;;
    --permission-mode) perm="$a" ;;
  esac
  prev="$a"
done
input=$(cat)
mode=$(cat "$d/mode")
if command -v vault-search >/dev/null 2>&1; then onpath=onpath; else onpath=offpath; fi
echo "$tools ${HOME:-unset} ${HAPAX_VAULT_CORPUS:-unset} ${DISABLE_AUTOUPDATER:-unset} $onpath $(printf '%s\n' "$input" | grep -c vault-search)" >> "$d/env.log"
[ "$mode" = crash ] && exit 1
[ "$mode" = badtools ] && tools="Read,Write"
list=$(printf '%s' "$tools" | sed 's/[^,][^,]*/"&"/g')
printf '{"type":"system","subtype":"init","cwd":"%s","tools":[%s],"mcp_servers":[],"model":"%s","permissionMode":"%s","claude_code_version":"9.9.9"}\n' "$(pwd -P)" "$list" "$(cat "$d/model")" "$perm"
[ "$mode" = sleep ] && { sleep 5; exit 0; }
[ "$mode" = error ] && { printf '{"type":"result","subtype":"success","is_error":true,"result":"API Error: 529"}\n'; exit 1; }
printf '{"type":"result","subtype":"success","is_error":false,"result":"ANSWER: a.md","total_cost_usd":0.5,"num_turns":1,"usage":{"input_tokens":1,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":4}}\n'
"##;

    #[cfg(unix)]
    #[test]
    fn run_resumes_retries_and_guards_conditions() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("hapax-ab-run-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tree")).unwrap();
        fs::write(dir.join("tree/a.md"), "가\n").unwrap();
        let tree = fs::canonicalize(dir.join("tree")).unwrap();
        let (fingerprint, _, _) = notes::tree_fingerprint(&tree).unwrap();
        let script = dir.join("fake-claude");
        fs::write(&script, FAKE_CLAUDE).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.join("version"), "9.9.9 (Claude Code)\n").unwrap();
        fs::write(dir.join("model"), "claude-fake").unwrap();
        let mode = |m: &str| fs::write(dir.join("mode"), m).unwrap();
        let calls = || {
            fs::read_to_string(dir.join("env.log"))
                .unwrap_or_default()
                .lines()
                .count()
        };
        mode("ok");
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("bin/vault-search"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(
            dir.join("bin/vault-search"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let search = SearchSetup {
            bin_dir: dir.join("bin"),
            condition: "s1".into(),
            env: vec![("HAPAX_VAULT_CORPUS".into(), "/c.json".into())],
        };
        let tasks = vec![
            ("p1".to_owned(), "첫 질문".to_owned()),
            ("p2".to_owned(), "둘째 질문".to_owned()),
        ];
        let claude = script.to_string_lossy().into_owned();
        let env_remove = vec!["HOME".to_owned()];
        let out = dir.join("out");
        let base = RunOptions {
            tree: &tree,
            tree_fingerprint: &fingerprint,
            tasks: &tasks,
            reps: 1,
            arms: &[Tools::A, Tools::B],
            seed: 1,
            model: "m",
            claude: &claude,
            timeout: Duration::from_secs(30),
            jobs: 2,
            attempts: 2,
            out: &out,
            search: Some(&search),
            env_remove: &env_remove,
        };
        let first = run(&base).unwrap();
        assert_eq!((first.ran, first.skipped, first.timed_out), (4, 0, 0));
        assert_eq!(first.actual_model, "claude-fake");
        let mut seen: Vec<String> = fs::read_to_string(dir.join("env.log"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        seen.sort();
        // 부모 환경의 HOME 은 지워졌고, 검색 도구는 B 의 PATH·환경·프롬프트에만 있다. 자동 업데이트는 꺼져 있다.
        assert_eq!(
            seen,
            [
                "Read,Grep,Glob unset unset 1 offpath 0",
                "Read,Grep,Glob unset unset 1 offpath 0",
                "Read,Grep,Glob,Bash unset /c.json 1 onpath 1",
                "Read,Grep,Glob,Bash unset /c.json 1 onpath 1",
            ]
        );
        let log = read_log(&out.join("p1.r1.b.meta.json")).unwrap();
        assert_eq!(
            (log.search.as_str(), log.env_removed.as_slice()),
            ("s1", &env_remove[..])
        );
        // 다시 돌리면 부르지 않고 건너뛴다.
        let again = run(&base).unwrap();
        assert_eq!((again.ran, again.skipped, calls()), (0, 4, 4));
        // 조건이 바뀌면 멈춘다.
        let error = run(&RunOptions {
            model: "other",
            ..base
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("다른 조건"), "{error:#}");
        // 실제 모델이 바뀌면 새 실행을 기록하지 않고 멈춘다.
        fs::write(dir.join("model"), "claude-other").unwrap();
        let error = run(&RunOptions { reps: 2, ..base }).unwrap_err();
        assert!(
            format!("{error:#}").contains("실제 모델 claude-other"),
            "{error:#}"
        );
        fs::write(dir.join("model"), "claude-fake").unwrap();

        // 시간 초과는 끝난 실행(실패)으로 친다.
        let slow = dir.join("slow");
        mode("sleep");
        let timed = run(&RunOptions {
            out: &slow,
            arms: &[Tools::A],
            tasks: &tasks[..1],
            timeout: Duration::from_secs(1),
            ..base
        })
        .unwrap();
        assert_eq!((timed.ran, timed.timed_out), (1, 1));
        assert!(read_log(&slow.join("p1.r1.a.meta.json")).unwrap().timed_out);

        // 오류 결과는 실패 기록으로 남기고 다시 돌다가 멈춘다. 고친 뒤 이으면 기록을 덮지 않는다.
        let flaky = dir.join("flaky");
        let one = RunOptions {
            out: &flaky,
            arms: &[Tools::A],
            tasks: &tasks[..1],
            ..base
        };
        mode("error");
        let error = run(&one).unwrap_err();
        assert!(format!("{error:#}").contains("2번 돌려도"), "{error:#}");
        let failed = read_log(&flaky.join("p1.r1.a.failed-2.meta.json")).unwrap();
        assert!(
            failed.problem.contains("API Error: 529"),
            "{}",
            failed.problem
        );
        assert!(!flaky.join("p1.r1.a.meta.json").exists());
        mode("crash");
        assert!(run(&RunOptions { attempts: 1, ..one }).is_err());
        assert!(
            read_log(&flaky.join("p1.r1.a.failed-3.meta.json"))
                .unwrap()
                .problem
                .contains("결과 줄이 없다")
        );
        mode("ok");
        let fixed = run(&one).unwrap();
        assert_eq!((fixed.ran, fixed.failed_attempts), (1, 0));
        assert!(flaky.join("p1.r1.a.failed-1.stream.jsonl").exists());

        // 조건 기록 없이 남은 출력은 끊긴 실행으로 옮기고 다시 돈다.
        let cut = dir.join("cut");
        fs::create_dir_all(&cut).unwrap();
        fs::write(cut.join("p1.r1.a.stream.jsonl"), "{}\n").unwrap();
        let resumed = run(&RunOptions { out: &cut, ..one }).unwrap();
        assert_eq!((resumed.ran, resumed.failed_attempts), (1, 1));
        assert!(
            read_log(&cut.join("p1.r1.a.failed-1.meta.json"))
                .unwrap()
                .problem
                .contains("끊긴 실행")
        );

        // init 의 도구가 조건과 다르면 멈춘다.
        mode("badtools");
        let error = run(&RunOptions {
            out: &dir.join("bad"),
            ..one
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("격리 확인 실패"), "{error:#}");
        fs::remove_dir_all(&dir).unwrap();
    }

    fn write_run(dir: &Path, id: &str, tools: Tools, answer: &str) {
        let mut log = log(id, tools);
        log.rep = id.split(".r").nth(1).unwrap()[..1].parse().unwrap();
        fs::write(
            dir.join(format!("{id}.meta.json")),
            serde_json::to_string(&log).unwrap(),
        )
        .unwrap();
        let result = serde_json::json!({
            "type": "result", "is_error": false, "result": format!("끝\nANSWER: {answer}"),
            "total_cost_usd": 0.5,
            "usage": {"input_tokens": 1, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 9, "output_tokens": 2}
        });
        fs::write(
            dir.join(format!("{id}.stream.jsonl")),
            format!("{result}\n"),
        )
        .unwrap();
    }

    #[test]
    fn score_writes_task_means_and_lists_unjudged_answers() {
        let dir = std::env::temp_dir().join(format!("hapax-ab-score-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (tree, runs, out) = (dir.join("tree"), dir.join("runs"), dir.join("score"));
        fs::create_dir_all(&tree).unwrap();
        fs::create_dir_all(&runs).unwrap();
        for name in ["a.md", "b.md", "c.md"] {
            fs::write(tree.join(name), "x\n").unwrap();
        }
        let qrels = dir.join("all.qrels");
        fs::write(
            &qrels,
            format!(
                "p1 0 {} 2\np1 0 {} 0\np2 0 {} 1\n",
                notes::docid("a.md"),
                notes::docid("b.md"),
                notes::docid("c.md")
            ),
        )
        .unwrap();
        write_run(&runs, "p1.r1.a", Tools::A, "a.md");
        write_run(&runs, "p1.r1.b", Tools::B, "b.md | ./a.md");
        write_run(&runs, "p2.r1.a", Tools::A, "zz.md");
        write_run(&runs, "p2.r1.b", Tools::B, "c");
        let options = ScoreOptions {
            runs: &runs,
            qrels: std::slice::from_ref(&qrels),
            tree: &tree,
            tree_fingerprint: "t",
            out: &out,
        };
        let summary = score(&options).unwrap();
        assert!(summary.metrics_written);
        assert_eq!(
            (summary.paired_tasks, summary.reps_min, summary.reps_max),
            (2, 1, 1)
        );
        let read = |name: &str| fs::read_to_string(out.join(name)).unwrap();
        assert_eq!(read("reach.a.tsv"), "p1\t1\np2\t0\n");
        assert_eq!(read("reach.b.tsv"), "p1\t0\np2\t1\n");
        assert_eq!(read("any.b.tsv"), "p1\t1\np2\t1\n");
        assert_eq!(read("top2.a.tsv"), "p1\t1\np2\t0\n");
        assert_eq!(read("input_tokens.a.tsv"), "p1\t10\np2\t10\n");
        assert_eq!(summary.arms["a"].missing_paths, 1);
        // 반복이 늘어 풀 밖 답(p2 의 b.md)이 생기면 그 쌍을 적고, 옛 지표 파일을 남기지 않는다.
        write_run(&runs, "p2.r2.b", Tools::B, "b.md");
        let summary = score(&options).unwrap();
        assert!(!summary.metrics_written);
        assert_eq!(summary.unjudged_pairs, 1);
        assert_eq!(read("unjudged.tsv"), "p2\tb.md\n");
        assert!(!out.join("reach.a.tsv").exists());
        // 그 쌍을 판정한 qrels 를 더하면 지표를 쓰고 unjudged.tsv 를 지운다.
        let extra = dir.join("extra.qrels");
        fs::write(&extra, format!("p2 0 {} 0\n", notes::docid("b.md"))).unwrap();
        let both = [qrels.clone(), extra];
        let summary = score(&ScoreOptions {
            qrels: &both,
            ..options
        })
        .unwrap();
        assert!(summary.metrics_written && !out.join("unjudged.tsv").exists());
        assert_eq!(read("reach.b.tsv"), "p1\t0\np2\t0.5\n");
        assert_eq!((summary.reps_min, summary.reps_max), (1, 2));
        // 다른 트리에서 돈 기록은 받지 않는다.
        assert!(
            score(&ScoreOptions {
                tree_fingerprint: "다른 트리",
                ..options
            })
            .is_err()
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn plan_is_complete_and_seeded() {
        let qids = vec!["p1".to_owned(), "p2".to_owned()];
        let first = plan(&qids, 3, &[Tools::A, Tools::B], 7);
        assert_eq!(first.len(), 12);
        let ids: BTreeSet<String> = first.iter().map(Planned::id).collect();
        assert_eq!(ids.len(), 12);
        assert!(ids.contains("p2.r3.b"));
        assert_eq!(first, plan(&qids, 3, &[Tools::A, Tools::B], 7));
        assert_ne!(first, plan(&qids, 3, &[Tools::A, Tools::B], 8));
    }

    #[test]
    fn only_b_hears_about_the_search_tool() {
        let a = prompt(Tools::A, " 질문 ");
        let b = prompt(Tools::B, "질문");
        assert!(a.starts_with(INSTRUCTION) && a.ends_with("\n\n질문: 질문"));
        assert!(!a.contains("vault-search"));
        assert!(b.contains(SEARCH_NOTE) && b.ends_with("\n\n질문: 질문"));
        assert!(flags_label(Tools::B).contains("--allowedTools \"Bash(vault-search:*)\""));
        assert!(flags_label(Tools::A).contains("--setting-sources \"\" --effort high"));
    }

    #[test]
    fn answers_are_parsed_from_the_last_answer_line() {
        let text = "생각\nANSWER: 옛 답\n설명\n**ANSWER:** `a/b.md` | ./c.md |  | d e.md | f.md";
        assert_eq!(
            parse_answer(text).unwrap(),
            vec!["a/b.md", "./c.md", "d e.md"]
        );
        assert_eq!(parse_answer("answer: x.md").unwrap(), vec!["x.md"]);
        assert!(parse_answer("답이 없다").is_none());
        assert_eq!(parse_answer("ANSWER:").unwrap(), Vec::<String>::new());
        let files: HashSet<String> = ["a/b.md", "c.md"].map(str::to_owned).into();
        assert_eq!(
            resolve_answer("/t/tree/a/b.md", "/t/tree", &files).as_deref(),
            Some("a/b.md")
        );
        assert_eq!(
            resolve_answer("./c", "/t/tree", &files).as_deref(),
            Some("c.md")
        );
        assert_eq!(resolve_answer("z.md", "/t/tree", &files), None);
    }

    fn stream() -> String {
        [
            r#"{"type":"system","subtype":"init","cwd":"/t/tree","tools":["Read","Bash","Grep","Glob"],"mcp_servers":[],"model":"claude-x","permissionMode":"dontAsk","claude_code_version":"9.9.9"}"#,
            r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":10,"cache_creation_input_tokens":100,"cache_read_input_tokens":0,"output_tokens":5},"content":[{"type":"thinking","thinking":"…"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":10,"cache_creation_input_tokens":100,"cache_read_input_tokens":0,"output_tokens":7},"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"vault-search 회의 메모"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"1. a/b.md"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m2","usage":{"input_tokens":3,"cache_creation_input_tokens":20,"cache_read_input_tokens":110,"output_tokens":9},"content":[{"type":"tool_use","id":"t2","name":"Bash","input":{"command":"ls"}},{"type":"tool_use","id":"t3","name":"Read","input":{"file_path":"a/b.md"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","is_error":true,"content":"denied"},{"type":"tool_result","tool_use_id":"t3","content":"…"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m3","usage":{"input_tokens":2,"cache_creation_input_tokens":5,"cache_read_input_tokens":130,"output_tokens":20},"content":[{"type":"text","text":"ANSWER: a/b.md | z.md"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"찾았다\nANSWER: a/b.md | z.md","total_cost_usd":0.25,"num_turns":3,"usage":{"input_tokens":15,"cache_creation_input_tokens":125,"cache_read_input_tokens":240,"output_tokens":36,"output_tokens_details":{"thinking_tokens":4}}}"#,
            "{\"type\":\"assistant\",\"message\":{\"id\":\"m4\"",
        ]
        .join("\n")
    }

    fn log(id: &str, tools: Tools) -> RunLog {
        RunLog {
            id: id.to_owned(),
            qid: id.split('.').next().unwrap().to_owned(),
            rep: 1,
            tools,
            model: "m".into(),
            flags: flags_label(tools),
            prompt: "p".into(),
            cli_version: "9.9.9 (Claude Code)".into(),
            tree: "t".into(),
            search: String::new(),
            env_removed: Vec::new(),
            actual_model: "claude-x".into(),
            timed_out: false,
            exit: Some(0),
            wall_secs: 12.5,
            started_unix: 0,
            problem: String::new(),
        }
    }

    #[test]
    fn transcripts_count_turns_tools_and_search_calls() {
        let transcript = parse_stream(&stream());
        assert_eq!(transcript.turns.len(), 3);
        assert_eq!(transcript.tool_uses.len(), 3);
        let init = transcript.init.as_ref().unwrap();
        assert!(
            isolation_problems(init, Tools::B, Path::new("/t/tree"), "9.9.9 (Claude Code)")
                .is_empty()
        );
        let problems = isolation_problems(
            init,
            Tools::A,
            Path::new("/elsewhere"),
            "1.0.0 (Claude Code)",
        );
        assert_eq!(problems.len(), 3, "{problems:?}");
        let files: HashSet<String> = ["a/b.md".to_owned()].into();
        let graded = |qid: &str, path: &str| (qid == "p1" && path == "a/b.md").then_some(2);
        let score = score_run(
            &log("p1.r1.b", Tools::B),
            &transcript,
            "/t/tree",
            &files,
            &graded,
        );
        assert_eq!(score.grades, vec![Some(2), Some(0)]);
        assert_eq!(
            (score.reach, score.any, score.top2, score.missing),
            (Some(1.0), Some(1.0), Some(1.0), 1)
        );
        // 결과 줄 합계를 쓴다. 턴 합(같은 메시지 id 는 마지막 usage)은 대조용으로 따로 둔다.
        assert_eq!((score.input_tokens, score.output_tokens), (380, 36));
        assert_eq!(score.turn_input_tokens, 110 + 133 + 137);
        assert_eq!(score.last_context, 137);
        assert_eq!(score.thinking_tokens, Some(4));
        assert_eq!(
            (score.tool_calls, score.tool_errors, score.search_calls),
            (3, 1, 1)
        );
        assert_eq!(
            score.tools_used,
            BTreeMap::from([("Bash".to_owned(), 2), ("Read".to_owned(), 1)])
        );
        assert_eq!(score.cost_usd, Some(0.25));
        // 풀 밖 경로가 첫째면 도달률은 아직 모른다. 시간 초과면 답이 없는 것으로 친다.
        let unjudged = |_: &str, _: &str| None;
        let score = score_run(
            &log("p1.r1.b", Tools::B),
            &transcript,
            "/t/tree",
            &files,
            &unjudged,
        );
        assert_eq!((score.reach, score.any), (None, None));
        let mut timed = log("p1.r1.b", Tools::B);
        timed.timed_out = true;
        let score = score_run(&timed, &transcript, "/t/tree", &files, &graded);
        assert_eq!(
            (score.answered, score.reach, score.any),
            (false, Some(0.0), Some(0.0))
        );
    }
}
