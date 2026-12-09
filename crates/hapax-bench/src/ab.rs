//! 에이전트 과제 A/B(결정 009, W2 사전 등록) — Claude Code 에이전트가 노트 사본 트리에서 정보 요구에 맞는
//! 노트를 찾게 하고, 도구 조건에 따른 차이를 잰다. A 는 Read·Grep·Glob, B 는 A 에 Bash 로 `vault-search` 하나를 더한다.
//!
//! - [`run`]: (과제, 반복, 조건)을 고정 시드로 섞어 한 번씩 돌린다. 실행마다 원래 stream-json(`<id>.stream.jsonl`)·
//!   stderr(`<id>.stderr.txt`)·조건(`<id>.meta.json`, 마지막에 쓴다)을 남긴다. 끊기면 조건 기록이 있는 실행을 건너뛰고
//!   이어 간다. 한 출력 폴더에는 `ab-run` 하나만 돈다(`ab-run.lock`).
//!   - 에이전트가 응답을 한 번 이상 받은 뒤 시간 제한을 넘긴 실행은 끝난 것으로 친다(에이전트 실패).
//!   - 응답이 한 번도 없거나(시간 초과 포함) 결과 줄이 없거나 오류 결과(API 오류·한도)인 시도는 `<id>.failed-<n>.*`
//!     로 옮겨 다시 돌고, 그래도 안 되면 전체를 멈춘다.
//! - 자식 `claude` 는 환경을 비우고 허용 목록([`ENV_PASS`]·`LC_*`)만 넘겨 띄운다(부모 세션의 `CLAUDE_*`, 비밀 토큰,
//!   다른 에이전트로 가는 소켓이 새지 않게). 자동 업데이트를 끄고, 실행 파일은 판 파일 경로로 못 박는다.
//!   - 허용 목록은 `claude` 프로세스까지만 막는다. Bash 도구는 `$SHELL -c` 로 명령을 돌리고, zsh 는 어떻게 떠도
//!     `$ZDOTDIR/.zshenv`(없으면 `~/.zshenv`)를 읽는다. 홈의 시작 파일이 비밀 변수를 싣는 장비에서는 그 변수가 B 의
//!     셸 명령에 다시 들어온다(W2 파일럿 뒤 진짜 `claude` 로 잼: 비밀 꼴 이름 11개). 그래서 `ZDOTDIR` 을 출력 폴더의
//!     빈 폴더([`EMPTY_ZDOTDIR`])로 준다(같은 측정에서 0개).
//!   - 실행마다 init 줄로 도구·MCP·권한 모드·작업 폴더·CLI 판·플러그인을 확인하고, 어긋나면 멈춘다. 실행이 끝날 때마다
//!     작업 폴더 지문을 다시 잰다.
//!   - 멈춤 신호(SIGINT·SIGTERM·SIGHUP, [`install_stop_signals`])를 받으면 도는 실행을 프로세스 그룹째 끝내고 멈춘다.
//!     Linux 에서는 `ab-run` 이 어떻게 끝나든(`kill -9` 포함) 자식 `claude` 도 SIGKILL 을 받는다(`PR_SET_PDEATHSIG`).
//! - B 의 Bash 는 `vault-search` 하나로 묶이지 않는다. Claude Code 는 허용 규칙과 따로 작업 폴더 안의 읽기 전용
//!   명령(`ls`, 파이프 뒤 `grep` 등)을 통과시킨다(W2 파일럿 실측). [`score`] 가 그런 명령 조각을 `other_bash` 로 센다.
//! - [`score`]: 실행 기록에서 실행별 지표(`runs.tsv`)와 과제별 반복 평균(`<지표>.<a|b>.tsv`, `hapax-eval paired`
//!   입력)을 낸다. ANSWER 경로가 판정 풀 밖이면 `unjudged.tsv`(`pool --extra` 입력)에 적고 그 지표는 쓰지 않는다.
//!   계획(과제 × 반복 × 두 조건)이 다 차지 않았거나 조건이 섞였어도 지표 파일을 쓰지 않는다.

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
use unicode_normalization::UnicodeNormalization as _;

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
/// 안으로 묶고, `--permission-mode dontAsk` 는 허용하지 않은 호출을 묻지 않고 거절한다. 단 작업 폴더 안의 읽기 전용
/// 셸 명령은 허용 규칙과 따로 통과한다(모듈 설명). 출력은 턴마다 사용량과 도구 호출이 남는 stream-json 이다.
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
    /// 자식 환경에서 지운 변수 이름(첫 파일럿 기록. 그 뒤로는 [`RunLog::env_passed`] 만 쓴다).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_removed: Vec<String>,
    /// 부모 환경에서 넘긴 변수 이름(이 밖은 다 지웠다).
    #[serde(default)]
    pub env_passed: Vec<String>,
    /// 셸 시작 파일을 어떻게 다뤘나. 빈 칸 = 홈의 시작 파일을 그대로 읽었다(W2 파일럿),
    /// [`EMPTY_ZDOTDIR`] = 빈 `ZDOTDIR` 을 줬다.
    #[serde(default)]
    pub shell_startup: String,
    /// 실행 하나의 제한 시간(초). 첫 파일럿 기록에는 없다(0).
    #[serde(default)]
    pub timeout_secs: u64,
    /// 띄운 claude 실행 파일(판 파일 경로).
    #[serde(default)]
    pub claude_path: String,
    /// init 줄의 실제 모델(init 이 없으면 빈 칸).
    pub actual_model: String,
    /// init 줄 구성(도구·MCP·플러그인·스킬·슬래시 명령·에이전트·출력 형식 등)의 sha256 앞 16자. 조건 대조에는
    /// 넣지 않는다 — Claude Code 쪽 설정으로 실행마다 달라질 수 있어서 채점 때 갈래 수를 센다.
    #[serde(default)]
    pub init_profile: String,
    /// init 줄의 플러그인 이름.
    #[serde(default)]
    pub plugins: Vec<String>,
    pub timed_out: bool,
    pub exit: Option<i32>,
    pub wall_secs: f64,
    pub started_unix: u64,
    #[serde(default)]
    pub problem: String,
}

impl RunLog {
    /// 조건 칸 가운데 `other` 와 다른 것의 이름(같으면 빈 목록).
    fn condition_differences(&self, other: &Self) -> Vec<&'static str> {
        [
            ("모델", self.model == other.model),
            ("플래그", self.flags == other.flags),
            ("프롬프트", self.prompt == other.prompt),
            ("CLI 판", self.cli_version == other.cli_version),
            ("트리", self.tree == other.tree),
            ("검색 도구", self.search == other.search),
            ("넘긴 환경", self.env_passed == other.env_passed),
            ("셸 시작 파일", self.shell_startup == other.shell_startup),
            ("제한 시간", self.timeout_secs == other.timeout_secs),
        ]
        .into_iter()
        .filter_map(|(name, same)| (!same).then_some(name))
        .collect()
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
/// 링크가 아니라 복사라서, 실험 중에 다시 빌드해도 도구가 바뀌지 않는다. 사본 지문(`snapshot`)을 환경으로 넘겨,
/// 실험 중에 캐시의 사본이 바뀌면 `vault-search` 가 검색하지 않고 오류를 낸다.
pub fn prepare_search(
    out: &Path,
    corpus: &Path,
    cache: &Path,
    index_condition: &str,
    snapshot: &str,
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
            ("HAPAX_VAULT_SNAPSHOT".to_owned(), snapshot.to_owned()),
        ],
    })
}

/// 자식 `claude` 에 부모 환경에서 그대로 넘기는 변수. 이 밖(과 `LC_*` 밖)은 모두 지운다 — 부모 세션의 `CLAUDE_*`
/// (플러그인 폴더·맥락 한도·세션 연결), 셸의 비밀 토큰, 다른 에이전트로 가는 소켓이 `claude` 프로세스에 닿지 않게.
/// 셸 시작 파일이 셸 명령에 다시 싣는 변수는 [`EMPTY_ZDOTDIR`] 로 막는다(zsh. bash 는 `-c` 로 뜰 때 시작 파일을
/// 읽지 않고, `BASH_ENV` 는 넘기지 않는다). 인증은 `HOME` 아래 구독 로그인을 쓴다 — `ANTHROPIC_API_KEY`·
/// `CLAUDE_CONFIG_DIR`·프록시·사설 인증서 변수는 넘기지 않으므로, 그것에 기대는 환경에서는 실행이 "응답 없음"으로 멈춘다.
pub const ENV_PASS: [&str; 10] = [
    "HOME", "PATH", "USER", "LOGNAME", "SHELL", "LANG", "LANGUAGE", "TERM", "TMPDIR", "TZ",
];

pub fn passable_env(name: &str) -> bool {
    ENV_PASS.contains(&name) || name.starts_with("LC_")
}

/// 지금 환경에서 [`passable_env`] 인 변수(이름순).
pub fn inherited_env_to_pass() -> Vec<(String, String)> {
    let mut vars: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| passable_env(name))
        .collect();
    vars.sort();
    vars
}

/// 출력 폴더 안의 시작 파일 없는 폴더. 자식의 `ZDOTDIR` 로 줘서 zsh 가 홈의 시작 파일(`.zshenv`·`.zshrc` 등)을
/// 읽지 않게 한다. 시스템 시작 파일(`/etc/zsh/*`)은 그대로 읽는다 — Ubuntu 의 `/etc/zsh/zshrc` 는 Claude Code 가
/// 셸 스냅숏을 뜰 때 `compinit` 을 돌려 이 폴더에 `.zcompdump` 를 쓴다(실측). 이름이 곧 조건 기록의
/// [`RunLog::shell_startup`] 값이다.
pub const EMPTY_ZDOTDIR: &str = "empty-zdotdir";

/// zsh 가 `ZDOTDIR` 에서 읽는 시작 파일. [`EMPTY_ZDOTDIR`] 에 있으면 안 된다.
const ZSH_STARTUP_FILES: [&str; 5] = [".zshenv", ".zprofile", ".zshrc", ".zlogin", ".zlogout"];

/// 자식 환경을 비우고 넘길 변수만 넣는다. 자동 업데이트는 끈다. `zdotdir` 가 있으면 `ZDOTDIR` 로 준다.
/// B 는 PATH 맨 앞에 검색 도구 폴더를 두고 검색 환경을 더한다.
pub(crate) fn set_child_env(
    command: &mut Command,
    pass: &[(String, String)],
    search: Option<&SearchSetup>,
    zdotdir: Option<&Path>,
) -> Result<()> {
    command.env_clear();
    for (name, value) in pass {
        command.env(name, value);
    }
    command.env("DISABLE_AUTOUPDATER", "1");
    if let Some(dir) = zdotdir {
        command.env("ZDOTDIR", dir);
    }
    if let Some(search) = search {
        let path = pass
            .iter()
            .find(|(name, _)| name == "PATH")
            .map_or("", |(_, value)| value.as_str());
        let mut paths = vec![search.bin_dir.clone()];
        // 빈 항목은 "지금 폴더"로 읽히므로 넣지 않는다.
        paths.extend(std::env::split_paths(path).filter(|dir| !dir.as_os_str().is_empty()));
        command.env("PATH", std::env::join_paths(paths)?);
        for (name, value) in &search.env {
            command.env(name, value);
        }
    }
    Ok(())
}

/// B 조건 환경으로 `vault-search` 를 한 번 불러 본다(실험 앞뒤로 도구가 도는지 확인).
pub fn preflight_search(
    search: &SearchSetup,
    env_pass: &[(String, String)],
    query: &str,
) -> Result<String> {
    let mut command = Command::new(search.bin_dir.join(crate::query::VAULT_SEARCH));
    command.arg(query);
    set_child_env(&mut command, env_pass, Some(search), None)?;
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

/// `claude` 실행 파일을 판 파일 경로로 못 박는다. `/` 가 없으면 PATH 에서 찾는다. 심볼릭 링크(판 폴더를 가리키는
/// `~/.local/bin/claude` 등)를 끝까지 풀어서, 실험 중에 다른 세션의 자동 업데이트가 링크를 바꿔도 같은 판을 쓴다.
pub fn pin_claude(claude: &str) -> Result<PathBuf> {
    let found = if claude.contains('/') {
        PathBuf::from(claude)
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path)
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| dir.join(claude))
            .find(|candidate| is_executable(candidate))
            .with_context(|| format!("PATH 에서 {claude} 를 찾지 못했다"))?
    };
    fs::canonicalize(&found).with_context(|| format!("{} 가 없다", found.display()))
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// 한 출력 폴더에 `ab-run` 하나만 돌게 하는 잠금(`<out>/ab-run.lock`, 내용은 pid). 놓을 때 지운다.
/// 둘이 같은 폴더에 돌면 서로의 도는 실행을 "끊긴 실행"으로 옮겨 기록이 엉킨다(리뷰 재현).
struct OutLock(PathBuf);

impl OutLock {
    fn acquire(out: &Path) -> Result<Self> {
        let path = out.join("ab-run.lock");
        for _ in 0..2 {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    writeln!(file, "{}", std::process::id())?;
                    return Ok(Self(path));
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let holder = fs::read_to_string(&path).unwrap_or_default();
                    let holder = holder.trim();
                    if holder.parse::<i32>().is_ok_and(process_alive) {
                        bail!(
                            "다른 ab-run(pid {holder}) 이 {} 에서 돌고 있다 — 끝난 뒤 다시 띄워라",
                            out.display()
                        );
                    }
                    eprintln!("참고: 끝난 ab-run(pid {holder:?}) 의 잠금을 치운다");
                    fs::remove_file(&path)?;
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("{} 를 만들지 못했다", path.display()));
                }
            }
        }
        bail!("{} 를 잡지 못했다", path.display())
    }
}

impl Drop for OutLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(unix)]
fn process_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: 신호 0 은 아무것도 보내지 않고 프로세스가 있는지만 확인한다.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn process_alive(_pid: i32) -> bool {
    true
}

/// 자식과 그 아래 프로세스(ripgrep·`vault-search` 등)를 함께 끝낸다. 자식은 자기 프로세스 그룹의 우두머리로 띄웠다.
fn kill_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: 이 실행이 띄운 프로세스 그룹(-pid)에만 SIGKILL 을 보낸다.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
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
    /// 실행 하나의 총 시도 수(결과 없는 시도를 포함해서. 2 면 다시 한 번 돈다).
    pub attempts: usize,
    pub out: &'a Path,
    /// B 를 돌리면 필요하다.
    pub search: Option<&'a SearchSetup>,
    /// 자식에 넘길 부모 환경(보통 [`inherited_env_to_pass`]). 이 밖은 지운다.
    pub env_pass: &'a [(String, String)],
    /// 멈춤 신호를 받았는지(보통 [`STOP_SIGNAL`]). 서면 도는 실행을 그룹째 끝내고 새 실행을 띄우지 않는다.
    pub signal: Option<&'a AtomicBool>,
}

impl RunOptions<'_> {
    fn signalled(&self) -> bool {
        self.signal.is_some_and(|flag| flag.load(Ordering::SeqCst))
    }
}

/// `ab-run` 이 멈춤 신호(SIGINT·SIGTERM·SIGHUP)를 받았는지. [`install_stop_signals`] 의 처리기가 세운다.
pub static STOP_SIGNAL: AtomicBool = AtomicBool::new(false);

/// SIGINT·SIGTERM·SIGHUP 에 [`STOP_SIGNAL`] 만 세우는 처리기를 건다. 대기 루프가 그것을 보고 도는 실행을 그룹째
/// 끝낸 뒤 멈추므로, 터미널 Ctrl-C 나 창 닫기에 자식 `claude` 가 고아로 남지 않는다(자식은 시간 초과 때 그룹째
/// 끝내려고 따로 프로세스 그룹에 띄워서 터미널 신호를 직접 받지 않는다). 두 번째 같은 신호는 기본 동작(바로 끝남)이다.
#[cfg(unix)]
pub fn install_stop_signals() -> Result<()> {
    extern "C" fn on_signal(_: libc::c_int) {
        STOP_SIGNAL.store(true, Ordering::SeqCst);
    }
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: 처리기는 원자 변수 하나만 바꾼다(신호 처리기 안에서 해도 되는 일). 구조체는 0 으로 채운 뒤 필요한
        // 칸만 넣는다.
        let rc = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            action.sa_flags = libc::SA_RESETHAND;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut())
        };
        ensure!(
            rc == 0,
            "신호 처리기를 걸지 못했다: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn install_stop_signals() -> Result<()> {
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct RunSummary {
    pub planned: usize,
    pub skipped: usize,
    pub ran: usize,
    pub timed_out: usize,
    pub failed_attempts: usize,
    pub cli_version: String,
    pub claude_path: String,
    pub actual_model: String,
    pub env_passed: Vec<String>,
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

/// init 줄에서 구성 지문에 넣는 칸.
const INIT_PROFILE_KEYS: [&str; 12] = [
    "tools",
    "mcp_servers",
    "model",
    "permissionMode",
    "apiKeySource",
    "output_style",
    "plugins",
    "skills",
    "slash_commands",
    "agents",
    "additional_directories",
    "claude_code_version",
];

/// init 줄 구성의 지문(sha256 앞 16자).
fn init_profile(init: &Value) -> String {
    let picked: serde_json::Map<String, Value> = INIT_PROFILE_KEYS
        .iter()
        .map(|key| ((*key).to_owned(), init[*key].clone()))
        .collect();
    short_sha(Value::Object(picked).to_string().as_bytes())
}

fn plugin_names(init: &Value) -> Vec<String> {
    init["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|plugin| plugin["name"].as_str().map(str::to_owned))
        .collect()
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
    // `--safe-mode` 는 설치한 플러그인을 끈다. 남는 것은 Claude Code 내장(`…@builtin`)뿐이어야 한다.
    let outside: Vec<&str> = init["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|plugin| {
            !plugin["source"]
                .as_str()
                .is_some_and(|source| source.ends_with("@builtin"))
        })
        .map(|plugin| plugin["name"].as_str().unwrap_or("?"))
        .collect();
    if !outside.is_empty() {
        problems.push(format!("내장이 아닌 플러그인이 있다: {outside:?}"));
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

/// 다음 실패 번호(이미 있는 `<id>.failed-<n>.*` 파일 어느 것이든 그 최대 n + 1). 출력을 옮긴 뒤 조건 기록을 쓰기
/// 전에 끊겨 기록 없는 출력만 남아도, 그 번호를 다시 쓰지 않는다.
fn next_failure_number(out: &Path, id: &str) -> Result<usize> {
    let prefix = format!("{id}.failed-");
    let mut next = 1;
    for entry in fs::read_dir(out)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if let Some(n) = name
            .strip_prefix(&prefix)
            .and_then(|rest| rest.split('.').next())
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
///
/// - 응답(assistant 턴)을 한 번 이상 받은 뒤 시간 제한을 넘기면 끝난 실행이다(에이전트 실패로 센다).
/// - 응답이 한 번도 없으면(시간 초과 포함, init 이 없어도) 기반 실패로 보고 다시 돈다. 에이전트가 시도한 적이
///   없는 실행을 도달 0·토큰 0 으로 세지 않으려는 것이다.
/// - 결과 줄이 없거나, 오류 결과(`is_error`·`api_error_status`)면 다시 돈다.
/// - init 줄 없이 결과 줄이 오거나 init 이 조건과 어긋나면 격리를 확인할 수 없으므로 멈춘다.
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
        let (mut log, transcript) = execute(options, claude, planned, expected, &text)?;
        match &transcript.init {
            Some(init) => {
                let problems =
                    isolation_problems(init, planned.tools, options.tree, &expected.cli_version);
                if !problems.is_empty() {
                    let problem = format!("격리 확인 실패: {}", problems.join("; "));
                    record_failure(options.out, &log, &problem)?;
                    bail!("{}: {problem}", log.id);
                }
                log.init_profile = init_profile(init);
                log.plugins = plugin_names(init);
            }
            None if transcript.result.is_some() => {
                let problem = "격리 확인 실패: init 줄 없이 결과 줄이 왔다";
                record_failure(options.out, &log, problem)?;
                bail!("{}: {problem}", log.id);
            }
            None => {}
        }
        let stderr_tail = || tail(&options.out.join(format!("{}.stderr.txt", log.id)), 400);
        let problem = if transcript.init.is_none() || transcript.turns.is_empty() {
            Some(format!(
                "응답 없음({}, 종료 {:?}): {}",
                if log.timed_out {
                    "시간 초과"
                } else {
                    "끝남"
                },
                log.exit,
                stderr_tail()
            ))
        } else if log.timed_out {
            None
        } else {
            match &transcript.result {
                Some(result)
                    if result["is_error"] == false && result["api_error_status"].is_null() =>
                {
                    None
                }
                Some(result) => Some(format!(
                    "오류 결과(api_error_status {}): {}",
                    result["api_error_status"],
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
                    stderr_tail()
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
    #[cfg(unix)]
    {
        // 시간 초과·멈춤 신호 때 자식이 띄운 프로세스까지 그룹째 끝내려고 새 프로세스 그룹으로 띄운다.
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    #[cfg(target_os = "linux")]
    {
        // ab-run 이 처리기 없이 끝나도(`kill -9` 등) 자식이 고아로 남지 않게 한다. 이 신호는 자식을 띄운 스레드가
        // 끝날 때 오는데, 그 스레드는 자식을 기다리므로 자식보다 먼저 끝나지 않는다.
        use std::os::unix::process::CommandExt as _;
        let parent = libc::pid_t::try_from(std::process::id())?;
        // SAFETY: fork 뒤 exec 전에 신호 안전한 시스템 호출(prctl·getppid)만 부르고 메모리를 잡지 않는다.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // prctl 전에 부모가 이미 끝났으면 신호가 오지 않으므로 띄우지 않는다.
                if libc::getppid() != parent {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
    }
    let search = match planned.tools {
        Tools::A => None,
        Tools::B => Some(
            options
                .search
                .context("B 조건에는 검색 도구 준비가 필요하다")?,
        ),
    };
    set_child_env(
        &mut command,
        options.env_pass,
        search,
        Some(&options.out.join(EMPTY_ZDOTDIR)),
    )?;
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
        if options.signalled() {
            // 조건 기록 없이 남은 출력은 이어 갈 때 "끊긴 실행"으로 옮겨진다.
            kill_group(&mut child);
            let _ = child.wait();
            bail!("{id}: 멈춤 신호를 받아 실행을 끝냈다");
        }
        if Instant::now() >= deadline {
            kill_group(&mut child);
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
    let _lock = OutLock::acquire(options.out)?;
    let zdotdir = options.out.join(EMPTY_ZDOTDIR);
    fs::create_dir_all(&zdotdir)?;
    for name in ZSH_STARTUP_FILES {
        ensure!(
            !zdotdir.join(name).exists(),
            "{} 에 {name} 가 있다 — 셸 시작 파일을 막으려는 폴더다",
            zdotdir.display()
        );
    }
    let claude = pin_claude(options.claude)?;
    // 판 확인도 실험 호출(A 조건)과 같은 비운 환경으로 부른다(부모 환경이 claude 실행 파일에 가지 않게).
    let mut version = Command::new(&claude);
    set_child_env(&mut version, options.env_pass, None, Some(&zdotdir))?;
    let cli_version = crate::judge::version_of(version);
    ensure!(
        cli_version != "?",
        "`{} --version` 이 실패했다 — claude 실행 파일을 확인하라",
        claude.display()
    );
    let env_passed: Vec<String> = options
        .env_pass
        .iter()
        .map(|(name, _)| name.clone())
        .collect();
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
            env_removed: Vec::new(),
            env_passed: env_passed.clone(),
            shell_startup: EMPTY_ZDOTDIR.to_owned(),
            timeout_secs: options.timeout.as_secs(),
            claude_path: claude.to_string_lossy().into_owned(),
            actual_model: String::new(),
            init_profile: String::new(),
            plugins: Vec::new(),
            timed_out: false,
            exit: None,
            wall_secs: 0.0,
            started_unix: 0,
            problem: String::new(),
        };
        let meta = meta_path(options.out, &id);
        if meta.exists() {
            let log = read_log(&meta)?;
            let differences = log.condition_differences(&expected);
            if !differences.is_empty() {
                let hint = if differences.contains(&"CLI 판") {
                    format!(
                        " 이 폴더는 {} 로 돌았다 — 같은 판으로 이으려면 --claude 로 그 파일을 준다",
                        log.claude_path
                    )
                } else {
                    String::new()
                };
                bail!(
                    "{id} 가 다른 조건으로 이미 돌았다(다른 칸: {}) — 다른 --out 을 써라.{hint}",
                    differences.join("·")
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
                    if shared.stop.load(Ordering::SeqCst) || options.signalled() {
                        break;
                    }
                    let Some((item, expected)) = shared.queue.lock().expect("잠금").pop_front()
                    else {
                        break;
                    };
                    // 실행이 끝날 때마다 작업 폴더가 그대로인지 본다(B 의 셸 명령이 쓰기를 했으면 바로 멈춘다).
                    let checked = run_one(options, &shared, &claude, &item, &expected).and_then(|log| {
                        let (tree_now, _, _) = notes::tree_fingerprint(options.tree)?;
                        ensure!(
                            tree_now == options.tree_fingerprint,
                            "{} 가 끝난 뒤 작업 폴더 {} 가 바뀌었다(--jobs 가 2 이상이면 함께 돈 실행일 수도 있다)",
                            log.id,
                            options.tree.display()
                        );
                        Ok(log)
                    });
                    match checked {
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
    if options.signalled() {
        bail!(
            "멈춤 신호를 받아 멈췄다({ran}개 끝남, {}개 남음) — 같은 명령으로 이어 간다. 끊긴 실행의 출력은 그때 <id>.failed-<n>.* 로 옮겨진다",
            total - ran
        );
    }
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
    // 검색 도구가 끝까지 같은 사본·색인을 보았는지(사본이 바뀌었으면 `vault-search` 가 오류를 낸다).
    if options.arms.contains(&Tools::B)
        && let Some(search) = options.search
    {
        preflight_search(search, options.env_pass, "노트").context(
            "실험 끝의 vault-search 확인이 실패했다 — 실험 중에 사본이나 색인이 바뀌었을 수 있다",
        )?;
    }
    Ok(RunSummary {
        planned: planned.len(),
        skipped,
        ran,
        timed_out,
        failed_attempts,
        cli_version,
        claude_path: claude.to_string_lossy().into_owned(),
        actual_model: shared
            .actual_model
            .into_inner()
            .expect("잠금")
            .unwrap_or_default(),
        env_passed,
    })
}

/// 결과 글 마지막 ANSWER 줄의 경로 조각(최대 3개, 앞뒤 공백만 뗀 원문). 줄이 없으면 None.
///
/// 줄 앞 꾸밈(`*`·`` ` ``·`>`·`-`·`#`·`_`·`|`·공백)을 넘기고, `ANSWER:` 외에 `**ANSWER**:`·`ANSWER :`·전각 쌍점도
/// 받는다(리뷰가 찾은 꼴. 첫 파일럿 채점에서는 0건이었다 — [`RunScore::answer_format`]).
pub fn parse_answer(text: &str) -> Option<Vec<String>> {
    let lead = |c: char| matches!(c, '*' | '`' | '>' | '-' | '#' | '_' | '|') || c.is_whitespace();
    let decoration_only = |s: &str| {
        s.chars()
            .all(|c| matches!(c, '*' | '`' | '"' | '\'' | '_') || c.is_whitespace())
    };
    for line in text.lines().rev() {
        let trimmed = line.trim_start_matches(lead);
        let Some(head) = trimmed.get(..6) else {
            continue;
        };
        if !head.eq_ignore_ascii_case("ANSWER") {
            continue;
        }
        let rest =
            trimmed[6..].trim_start_matches(|c: char| matches!(c, '*' | '_') || c.is_whitespace());
        let Some(rest) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('：')) else {
            continue;
        };
        let paths = rest
            .trim_start_matches(['*', '_'])
            .split('|')
            .map(|path| path.trim().to_owned())
            .filter(|path| !decoration_only(path))
            .take(3)
            .collect();
        return Some(paths);
    }
    None
}

/// 트리의 파일 경로. NFC 로 맞춘 경로 → 원래 경로로도 찾는다.
pub struct TreeFiles {
    exact: HashSet<String>,
    nfc: HashMap<String, String>,
}

impl TreeFiles {
    pub fn new(paths: Vec<String>) -> Self {
        let nfc = paths
            .iter()
            .map(|path| (path.nfc().collect::<String>(), path.clone()))
            .collect();
        Self {
            exact: paths.into_iter().collect(),
            nfc,
        }
    }

    fn find(&self, path: &str) -> Option<String> {
        let nfc: String = path.nfc().collect();
        self.nfc
            .get(&nfc)
            .or_else(|| self.nfc.get(&format!("{nfc}.md")))
            .cloned()
    }
}

/// `[글](경로)` 의 경로.
fn markdown_link_target(raw: &str) -> Option<&str> {
    let start = raw.find("](")? + 2;
    let end = raw[start..].find(')')? + start;
    Some(raw[start..end].trim())
}

/// ANSWER 경로 조각을 트리 기준 상대 경로로 맞춘다. 원문 그대로 → 꾸밈(`*`·`` ` ``·따옴표·대괄호·홑화살괄호)을 뗀
/// 것 → 마크다운 링크의 경로 순으로 후보를 만든다. 후보마다 트리 절대 경로·`./` 를 떼고 NFC 로 맞춰, 그대로 또는
/// `.md` 를 붙여 찾는다. 트리에 없으면 None.
fn resolve_answer(raw: &str, tree: &str, files: &TreeFiles) -> Option<String> {
    let stripped = raw.trim_matches(|c: char| {
        matches!(c, '*' | '`' | '"' | '\'' | '[' | ']' | '<' | '>') || c.is_whitespace()
    });
    [Some(raw), Some(stripped), markdown_link_target(raw)]
        .into_iter()
        .flatten()
        .find_map(|candidate| {
            let mut path = candidate
                .strip_prefix(tree)
                .unwrap_or(candidate)
                .trim_start_matches('/');
            while let Some(rest) = path.strip_prefix("./") {
                path = rest;
            }
            files.find(path)
        })
}

/// 첫 파일럿 채점 규칙(PR #5 첫 커밋). 넓힌 규칙과 결과가 같은지 대조하는 데만 쓴다.
fn parse_answer_v1(text: &str) -> Option<Vec<String>> {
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

/// 첫 파일럿 채점 규칙의 경로 맞추기(대조용).
fn resolve_answer_v1(raw: &str, tree: &str, files: &TreeFiles) -> Option<String> {
    let mut path = raw
        .strip_prefix(tree)
        .unwrap_or(raw)
        .trim_start_matches('/');
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    if files.exact.contains(path) {
        return Some(path.to_owned());
    }
    let with_ext = format!("{path}.md");
    files.exact.contains(&with_ext).then_some(with_ext)
}

/// Bash 명령의 한 조각: 원문과, 따옴표로 묶인 부분·백슬래시로 막은 글자를 `_` 하나로 바꾼 꼴(`bare`).
/// 연산자·리다이렉트는 `bare` 에서 본다(따옴표 안의 `>` 는 리다이렉트가 아니다).
#[derive(Debug, PartialEq)]
struct Segment {
    text: String,
    bare: String,
}

/// Bash 명령을 따옴표 밖의 `|`·`;`·`&&`·`&`·줄바꿈으로 나눈 조각(앞뒤 공백을 떼고, 빈 조각은 뺀다).
/// - 백슬래시 뒤 글자는 작은따옴표 밖에서 한 글자로 본다(`foo\'s` 는 따옴표를 열지 않는다).
/// - 리다이렉트 속 `&`(`2>&1`·`>&2`·`&>`)에서는 나누지 않는다.
fn command_segments(command: &str) -> Vec<Segment> {
    let chars: Vec<char> = command.chars().collect();
    let mut segments = Vec::new();
    let (mut text, mut bare) = (String::new(), String::new());
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match quote {
            Some(q) => {
                text.push(c);
                if c == '\\' && q == '"' && i + 1 < chars.len() {
                    text.push(chars[i + 1]);
                    i += 1;
                } else if c == q {
                    quote = None;
                    bare.push('_');
                }
            }
            None => match c {
                '\\' => {
                    text.push(c);
                    bare.push('_');
                    if let Some(&next) = chars.get(i + 1) {
                        text.push(next);
                        i += 1;
                    }
                }
                '\'' | '"' => {
                    quote = Some(c);
                    text.push(c);
                }
                '&' if bare.ends_with(['>', '<']) || chars.get(i + 1) == Some(&'>') => {
                    text.push(c);
                    bare.push(c);
                }
                '|' | ';' | '&' | '\n' => {
                    segments.push(Segment {
                        text: std::mem::take(&mut text),
                        bare: std::mem::take(&mut bare),
                    });
                }
                _ => {
                    text.push(c);
                    bare.push(c);
                }
            },
        }
        i += 1;
    }
    segments.push(Segment { text, bare });
    segments
        .into_iter()
        .map(|s| Segment {
            text: s.text.trim().to_owned(),
            bare: s.bare.trim().to_owned(),
        })
        .filter(|s| !s.text.is_empty())
        .collect()
}

/// 리다이렉트 낱말에서 앞의 fd 번호나 `&>` 의 `&` 를 뗀 나머지(`2>&1` → `>&1`, `&>x` → `>x`).
fn after_fd(word: &str) -> &str {
    word.strip_prefix('&')
        .filter(|rest| rest.starts_with('>'))
        .unwrap_or_else(|| word.trim_start_matches(|c: char| c.is_ascii_digit()))
}

/// 출력을 버리거나 합치기만 하는 리다이렉트 낱말: `2>&1`·`>&2`·`2>&-`·`2>/dev/null`·`&>/dev/null`·`2>>/dev/null`.
fn is_harmless_redirect(word: &str) -> bool {
    let rest = after_fd(word);
    if let Some(target) = rest.strip_prefix(">&") {
        return !word.starts_with('&')
            && (target == "-"
                || (!target.is_empty() && target.bytes().all(|b| b.is_ascii_digit())));
    }
    matches!(
        rest.strip_prefix(">>").or_else(|| rest.strip_prefix('>')),
        Some("/dev/null")
    )
}

/// 대상이 다음 낱말로 오는 리다이렉트 연산자(`>`·`2>`·`&>`·`>>`).
fn is_redirect_operator(word: &str) -> bool {
    matches!(after_fd(word), ">" | ">>")
}

/// `vault-search` 검색 조각인가: 첫 낱말이 `vault-search`(경로가 붙어도 된다)이고, 명령 치환(큰따옴표 안 포함)이
/// 없고, 리다이렉트는 출력을 버리거나 합치는 것(`2>&1`·`2>/dev/null`)뿐이다.
fn is_search_segment(segment: &Segment) -> bool {
    let mut words = segment.bare.split_whitespace();
    let first = words.next().unwrap_or("");
    let name = first.rsplit('/').next().unwrap_or(first);
    if name != crate::query::VAULT_SEARCH
        || segment.text.contains('`')
        || segment.text.contains("$(")
    {
        return false;
    }
    let rest: Vec<&str> = words.collect();
    let mut i = 0;
    while i < rest.len() {
        if rest[i].contains(['<', '>']) {
            if is_redirect_operator(rest[i]) && rest.get(i + 1) == Some(&"/dev/null") {
                i += 1;
            } else if !is_harmless_redirect(rest[i]) {
                return false;
            }
        }
        i += 1;
    }
    true
}

/// 실행 하나의 지표.
#[derive(Debug, Clone, Serialize)]
pub struct RunScore {
    pub id: String,
    pub qid: String,
    pub rep: usize,
    pub tools: Tools,
    pub timed_out: bool,
    /// 시간 초과인데 결과 줄은 있었나(답을 낸 뒤 늦게 끝난 실행. 사전 등록대로 실패로 센다).
    pub result_before_timeout: bool,
    /// ANSWER 줄이 있었나.
    pub answered: bool,
    /// ANSWER 를 읽은 규칙: `strict`(첫 파일럿 규칙과 같은 결과), `lenient`(넓힌 규칙에서만 이 결과), `none`(답 없음).
    pub answer_format: &'static str,
    /// ANSWER 원문 경로 조각(최대 3).
    pub answer: Vec<String>,
    /// 조각마다 맞춘 트리 경로(트리에 없으면 None).
    pub paths: Vec<Option<String>>,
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
    /// 처리한 입력 토큰(입력 + 캐시 생성 + 캐시 읽기). 결과 줄 합계, 결과 줄이 없으면 턴 합(입력 쪽은 둘이 같다).
    pub input_tokens: u64,
    /// 결과 줄의 출력 토큰. 결과 줄이 없으면 None — 턴마다 보이는 값은 응답 시작 때의 자리표시라 합해도 틀린 수다.
    pub output_tokens: Option<u64>,
    pub thinking_tokens: Option<u64>,
    /// 첫 턴의 맥락 크기(지시·도구 설명이 든 고정비를 가늠한다).
    pub first_context: u64,
    /// 마지막 턴의 맥락 크기(입력 + 캐시 생성 + 캐시 읽기).
    pub last_context: u64,
    /// 턴마다 usage 를 더한 처리 입력 토큰(결과 줄 합계와 대조용).
    pub turn_input_tokens: u64,
    pub turns: usize,
    pub tool_calls: usize,
    pub tools_used: BTreeMap<String, usize>,
    pub tool_errors: usize,
    /// 결과 줄의 권한 거절 수.
    pub permission_denials: usize,
    /// `vault-search` 조각이 든 Bash 호출 중 오류 없이 끝난 수와, 거절되거나 오류 난 수.
    pub search_calls: usize,
    pub search_failures: usize,
    /// 거절되지 않은 Bash 호출에서 `vault-search` 가 아닌 명령 조각 수(등록한 B 밖의 셸 사용).
    pub other_bash: usize,
    pub wall_secs: f64,
    /// 명목 비용(결과 줄이 없으면 None).
    pub cost_usd: Option<f64>,
    /// 출력의 init 줄 구성 지문(init 이 없으면 빈 문자열). 조건 기록에 없는 옛 실행도 출력에서 다시 잰다.
    pub init_profile: String,
    /// init 줄의 플러그인 이름.
    pub plugins: Vec<String>,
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
    files: &TreeFiles,
    grade: &dyn Fn(&str, &str) -> Option<i32>,
) -> RunScore {
    let result_text = transcript
        .result
        .as_ref()
        .and_then(|r| r["result"].as_str())
        .unwrap_or("");
    let (answer, strict) = if log.timed_out {
        (None, None)
    } else {
        (parse_answer(result_text), parse_answer_v1(result_text))
    };
    let answered = answer.is_some();
    let answer = answer.unwrap_or_default();
    let paths: Vec<Option<String>> = answer
        .iter()
        .map(|raw| resolve_answer(raw, tree, files))
        .collect();
    let strict_paths: Option<Vec<Option<String>>> = strict.map(|raws| {
        raws.iter()
            .map(|raw| resolve_answer_v1(raw, tree, files))
            .collect()
    });
    let answer_format = if !answered {
        "none"
    } else if strict_paths.as_ref() == Some(&paths) {
        "strict"
    } else {
        "lenient"
    };
    let mut missing = 0;
    let grades: Vec<Option<i32>> = paths
        .iter()
        .map(|path| match path {
            Some(path) => grade(&log.qid, path),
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
    let (input_tokens, output_tokens, thinking_tokens, cost_usd) = match &transcript.result {
        Some(result) => (
            usage_input(&result["usage"]),
            result["usage"]["output_tokens"].as_u64(),
            result["usage"]["output_tokens_details"]["thinking_tokens"].as_u64(),
            result["total_cost_usd"].as_f64(),
        ),
        None => (turn_input_tokens, None, None, None),
    };
    let denied: HashSet<&str> = transcript
        .result
        .as_ref()
        .and_then(|r| r["permission_denials"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|d| d["tool_use_id"].as_str())
        .collect();
    let mut tools_used = BTreeMap::new();
    let (mut search_calls, mut search_failures, mut other_bash) = (0, 0, 0);
    for (tool_id, name, input) in &transcript.tool_uses {
        *tools_used.entry(name.clone()).or_insert(0) += 1;
        if name != "Bash" {
            continue;
        }
        let errored = transcript
            .tool_results
            .get(tool_id)
            .copied()
            .unwrap_or(true);
        // 결과 줄이 있으면 거절 목록으로 가른다. 없으면(시간 초과) 오류 난 호출을 거절로 본다.
        let ran = if transcript.result.is_some() {
            !denied.contains(tool_id.as_str())
        } else {
            !errored
        };
        let segments = command_segments(input["command"].as_str().unwrap_or(""));
        let searches = segments.iter().filter(|s| is_search_segment(s)).count();
        if searches > 0 {
            if ran && !errored {
                search_calls += 1;
            } else {
                search_failures += 1;
            }
        }
        if ran {
            other_bash += segments.len() - searches;
        }
    }
    RunScore {
        id: log.id.clone(),
        qid: log.qid.clone(),
        rep: log.rep,
        tools: log.tools,
        timed_out: log.timed_out,
        result_before_timeout: log.timed_out && transcript.result.is_some(),
        answered,
        answer_format,
        answer,
        paths,
        grades,
        missing,
        reach,
        any,
        top2,
        input_tokens,
        output_tokens,
        thinking_tokens,
        first_context: transcript.turns.first().map_or(0, |(_, u)| usage_input(u)),
        last_context: transcript.turns.last().map_or(0, |(_, u)| usage_input(u)),
        turn_input_tokens,
        turns: transcript.turns.len(),
        tool_calls: transcript.tool_uses.len(),
        tools_used,
        tool_errors: transcript.tool_results.values().filter(|e| **e).count(),
        permission_denials: transcript
            .result
            .as_ref()
            .and_then(|r| r["permission_denials"].as_array())
            .map_or(0, Vec::len),
        search_calls,
        search_failures,
        other_bash,
        wall_secs: log.wall_secs,
        cost_usd,
        init_profile: transcript
            .init
            .as_ref()
            .map(init_profile)
            .unwrap_or_default(),
        plugins: transcript
            .init
            .as_ref()
            .map(plugin_names)
            .unwrap_or_default(),
    }
}

pub struct ScoreOptions<'a> {
    /// `ab-run` 출력 폴더.
    pub runs: &'a Path,
    /// 판정(qrels). 여러 개면 합친다(같은 쌍의 등급이 다르면 오류).
    pub qrels: &'a [PathBuf],
    /// 내보낸 폴더의 트리(절대 경로)와 내보낼 때 잰 지문. 채점할 때 다시 재서 대조한다.
    pub tree: &'a Path,
    pub tree_fingerprint: &'a str,
    /// 계획한 과제 id 와 반복 수. 과제 × 반복 × 두 조건이 다 차야 지표 파일을 쓴다.
    pub tasks: &'a [String],
    pub reps: usize,
    /// 계획이 다 차지 않아도 지표 파일을 쓴다(중간 점검용).
    pub allow_partial: bool,
    pub out: &'a Path,
}

#[derive(Debug, Default, Serialize)]
pub struct ArmSummary {
    pub runs: usize,
    pub timed_out: usize,
    /// 시간 초과인데 결과 줄이 있던 실행 수.
    pub result_before_timeout: usize,
    pub unanswered: usize,
    /// 넓힌 ANSWER 규칙에서만 지금 결과로 읽힌 실행 수.
    pub lenient_answers: usize,
    pub missing_paths: usize,
    /// 다시 돈 시도(`<id>.failed-<n>.meta.json`) 수.
    pub failed_attempts: usize,
    /// 지표별 실행 평균(값이 없는 실행 제외).
    pub means: BTreeMap<String, f64>,
    /// `vault-search` 를 한 번이라도 성공한 실행 비율.
    pub search_used: f64,
    /// `vault-search` 를 시도라도 한 실행 비율.
    pub search_attempted: f64,
    pub search_failures: usize,
    /// `vault-search` 가 아닌 Bash 명령 조각이 하나라도 실행된 실행 수와, 그 조각 수.
    pub other_bash_runs: usize,
    pub other_bash: usize,
    pub permission_denials: usize,
    /// init 구성 지문별 실행 수.
    pub init_profiles: BTreeMap<String, usize>,
    /// 플러그인 이름 묶음별 실행 수.
    pub plugin_sets: BTreeMap<String, usize>,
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
    /// 계획(과제 × 반복 × 두 조건)이 다 찼나. 어긋난 곳은 `incomplete`.
    pub complete: bool,
    pub incomplete: Vec<String>,
    pub unjudged_pairs: usize,
    /// 지표 파일을 썼나(판정이 다 있고, 계획이 다 찼거나 `allow_partial`).
    pub metrics_written: bool,
    /// 값이 없는 실행이 있어 두 조건 모두 쓰지 않은 지표와 사유.
    pub skipped_metrics: BTreeMap<String, String>,
    /// B 가 API 응답마다 더 싣는 고정 맥락: 과제마다 첫 턴 맥락의 (B 평균 − A 평균), 그 중앙값.
    /// `input_tokens_net.b.tsv`(B 처리 입력 − 이 값 × 턴 수)를 낸다. 사후 보조 분석용이다.
    pub b_fixed_overhead: Option<f64>,
    pub arms: BTreeMap<String, ArmSummary>,
}

/// 지표 이름과 실행에서 값을 꺼내는 법(None = 아직 모름).
type Metric = (&'static str, fn(&RunScore) -> Option<f64>);

const METRICS: [Metric; 11] = [
    ("reach", |s| s.reach),
    ("any", |s| s.any),
    ("top2", |s| s.top2),
    ("input_tokens", |s| Some(s.input_tokens as f64)),
    ("output_tokens", |s| s.output_tokens.map(|v| v as f64)),
    ("first_context", |s| Some(s.first_context as f64)),
    ("last_context", |s| Some(s.last_context as f64)),
    ("tool_calls", |s| Some(s.tool_calls as f64)),
    ("turns", |s| Some(s.turns as f64)),
    ("wall_secs", |s| Some(s.wall_secs)),
    ("cost_usd", |s| s.cost_usd),
];

/// 지표 파일이 아닌 덧붙인 출력(지난 채점의 것을 지울 때 함께 지운다).
const EXTRA_OUTPUTS: [&str; 2] = ["search_used.b.tsv", "input_tokens_net.b.tsv"];

fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len() as f64
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    Some(if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    })
}

/// 한 폴더의 실행이 한 조건에서 돌았는지 본다: 모델·실제 모델·CLI 판·트리·자식 환경·제한 시간이 하나이고,
/// 조건마다 플래그·검색 도구도 하나다. 섞여 있으면 과제 평균이 다른 조건을 섞으므로 오류다.
fn check_single_condition(logs: &[RunLog]) -> Result<()> {
    let mut seen: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for log in logs {
        let arm = log.tools.name();
        for (key, value) in [
            ("모델".to_owned(), log.model.clone()),
            ("실제 모델".to_owned(), log.actual_model.clone()),
            ("CLI 판".to_owned(), log.cli_version.clone()),
            ("트리".to_owned(), log.tree.clone()),
            ("넘긴 환경".to_owned(), log.env_passed.join(",")),
            ("지운 환경".to_owned(), log.env_removed.join(",")),
            ("셸 시작 파일".to_owned(), log.shell_startup.clone()),
            ("제한 시간".to_owned(), log.timeout_secs.to_string()),
            (format!("{arm} 플래그"), log.flags.clone()),
            (format!("{arm} 검색 도구"), log.search.clone()),
        ] {
            seen.entry(key).or_default().insert(value);
        }
    }
    let mixed: Vec<String> = seen
        .iter()
        .filter(|(_, values)| values.len() > 1)
        .map(|(key, values)| format!("{key} {values:?}"))
        .collect();
    ensure!(
        mixed.is_empty(),
        "이 폴더의 실행에 조건이 섞여 있다: {}",
        mixed.join("; ")
    );
    Ok(())
}

/// 실행 기록에 점수를 매겨 `runs.tsv`·`unjudged.tsv`·`missing.tsv`·`<지표>.<a|b>.tsv`·`summary.json` 을 쓴다.
pub fn score(options: &ScoreOptions<'_>) -> Result<ScoreSummary> {
    ensure!(options.reps >= 1, "--reps 는 1 이상이다");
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
    let (tree_now, _, _) = notes::tree_fingerprint(options.tree)?;
    ensure!(
        tree_now == options.tree_fingerprint,
        "{} 가 내보낸 뒤 바뀌었다(지금 지문 {tree_now})",
        options.tree.display()
    );
    let files = TreeFiles::new(notes::list_tree(options.tree)?);
    let tree = options
        .tree
        .to_str()
        .context("트리 경로가 UTF-8 이 아니다")?;
    let grade = |qid: &str, relative: &str| -> Option<i32> {
        grades
            .get(&(qid.to_owned(), notes::docid(relative)))
            .copied()
    };
    let mut names: Vec<String> = fs::read_dir(options.runs)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_>>()?;
    names.sort();
    let mut logs = Vec::new();
    let mut failed_attempts: BTreeMap<Tools, usize> = BTreeMap::new();
    for name in &names {
        if !name.ends_with(".meta.json") {
            continue;
        }
        let log = read_log(&options.runs.join(name))?;
        if name.contains(".failed-") {
            *failed_attempts.entry(log.tools).or_insert(0) += 1;
            continue;
        }
        ensure!(
            log.tree == options.tree_fingerprint,
            "{} 는 다른 트리({})에서 돌았다",
            log.id,
            log.tree
        );
        logs.push(log);
    }
    ensure!(
        !logs.is_empty(),
        "{} 에 실행 기록이 없다",
        options.runs.display()
    );
    check_single_condition(&logs)?;
    let mut scores = Vec::new();
    let mut unjudged = BTreeSet::new();
    for log in &logs {
        let stream = options.runs.join(format!("{}.stream.jsonl", log.id));
        let text = String::from_utf8_lossy(
            &fs::read(&stream).with_context(|| format!("{} 가 없다", stream.display()))?,
        )
        .into_owned();
        let transcript = parse_stream(&text);
        let score = score_run(log, &transcript, tree, &files, &grade);
        for (path, g) in score.paths.iter().zip(&score.grades) {
            if let (Some(path), None) = (path, g) {
                unjudged.insert((score.qid.clone(), path.clone()));
            }
        }
        scores.push((score, transcript));
    }
    fs::create_dir_all(options.out)?;

    let mut table = String::from(
        "id\tqid\trep\ttools\ttimed_out\tresult_before_timeout\tanswered\tanswer_format\tgrades\tmissing\treach\tany\ttop2\tinput_tokens\toutput_tokens\tthinking_tokens\tfirst_context\tlast_context\tturn_input_tokens\tturns\ttool_calls\ttools_used\ttool_errors\tpermission_denials\tsearch_calls\tsearch_failures\tother_bash\twall_secs\tcost_usd\tinit_profile\n",
    );
    let opt = |v: Option<f64>| v.map_or("?".to_owned(), |v| v.to_string());
    let opt_u = |v: Option<u64>| v.map_or("?".to_owned(), |v| v.to_string());
    let mut missing_text = String::new();
    let flat = |text: &str| text.replace(['\t', '\n', '\r'], " ");
    for (s, transcript) in &scores {
        writeln!(
            table,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            s.id,
            s.qid,
            s.rep,
            s.tools.name(),
            s.timed_out,
            s.result_before_timeout,
            s.answered,
            s.answer_format,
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
            opt_u(s.output_tokens),
            opt_u(s.thinking_tokens),
            s.first_context,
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
            s.permission_denials,
            s.search_calls,
            s.search_failures,
            s.other_bash,
            s.wall_secs,
            opt(s.cost_usd),
            s.init_profile
        )?;
        // 답이 없거나 트리에 없는 경로는 원문을 남겨 형식 탓인지 눈으로 볼 수 있게 한다(비공개 출력).
        if !s.answered {
            let text = transcript
                .result
                .as_ref()
                .and_then(|r| r["result"].as_str())
                .unwrap_or("");
            let start = text.char_indices().rev().nth(199).map_or(0, |(i, _)| i);
            writeln!(missing_text, "{}\tnone\t{}", s.id, flat(&text[start..]))?;
        }
        for (raw, path) in s.answer.iter().zip(&s.paths) {
            if path.is_none() {
                writeln!(missing_text, "{}\tmissing\t{}", s.id, flat(raw))?;
            }
        }
    }
    fs::write(options.out.join("runs.tsv"), table)?;
    let missing_path = options.out.join("missing.tsv");
    if missing_text.is_empty() {
        if missing_path.exists() {
            fs::remove_file(&missing_path)?;
        }
    } else {
        fs::write(&missing_path, &missing_text)?;
    }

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

    // 과제·조건별 실행 묶음과 계획 대조.
    let scores: Vec<RunScore> = scores.into_iter().map(|(s, _)| s).collect();
    let mut groups: BTreeMap<(String, Tools), Vec<&RunScore>> = BTreeMap::new();
    for s in &scores {
        groups.entry((s.qid.clone(), s.tools)).or_default().push(s);
    }
    let mut incomplete = Vec::new();
    let planned: BTreeSet<&str> = options.tasks.iter().map(String::as_str).collect();
    for qid in options.tasks {
        for tools in [Tools::A, Tools::B] {
            let n = groups.get(&(qid.clone(), tools)).map_or(0, Vec::len);
            if n != options.reps {
                incomplete.push(format!("{qid} {}: {n}/{}", tools.name(), options.reps));
            }
        }
    }
    for s in &scores {
        if !planned.contains(s.qid.as_str()) {
            incomplete.push(format!("{}: 계획 밖 과제", s.id));
        } else if s.rep > options.reps {
            incomplete.push(format!("{}: 계획 밖 반복", s.id));
        }
    }
    let complete = incomplete.is_empty();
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
        }) || EXTRA_OUTPUTS.contains(&name.as_str());
        if is_metric {
            fs::remove_file(options.out.join(&name))?;
        }
    }
    let metrics_written = unjudged.is_empty() && (complete || options.allow_partial);
    let mut skipped_metrics = BTreeMap::new();
    let mut b_fixed_overhead = None;
    if metrics_written {
        for (metric, value) in METRICS {
            let mut texts = [String::new(), String::new()];
            let mut without_value = 0;
            for qid in &paired {
                for (slot, tools) in [Tools::A, Tools::B].into_iter().enumerate() {
                    let runs = &groups[&((*qid).to_owned(), tools)];
                    let values: Vec<f64> = runs.iter().filter_map(|s| value(s)).collect();
                    without_value += runs.len() - values.len();
                    if !values.is_empty() {
                        writeln!(texts[slot], "{qid}\t{}", mean(&values))?;
                    }
                }
            }
            // 값이 없는 실행이 하나라도 있으면 두 조건 모두 쓰지 않는다(한쪽만 빠져 쌍대 비교가 조용히 깨지지 않게).
            if without_value > 0 {
                skipped_metrics.insert(
                    metric.to_owned(),
                    format!("값이 없는 실행 {without_value}개(결과 줄 없음 등)"),
                );
                continue;
            }
            for (slot, tools) in [Tools::A, Tools::B].into_iter().enumerate() {
                fs::write(
                    options.out.join(format!("{metric}.{}.tsv", tools.name())),
                    &texts[slot],
                )?;
            }
        }
        let mut text = String::new();
        for qid in &paired {
            let runs = &groups[&((*qid).to_owned(), Tools::B)];
            let used = runs.iter().filter(|s| s.search_calls > 0).count();
            writeln!(text, "{qid}\t{}", used as f64 / runs.len() as f64)?;
        }
        fs::write(options.out.join("search_used.b.tsv"), text)?;
        // 사후 보조 분석: B 의 고정 맥락(Bash 도구 설명·안내 한 줄)을 응답마다 뺀 처리 입력.
        let task_mean = |qid: &str, tools: Tools, f: fn(&RunScore) -> f64| {
            mean(
                &groups[&(qid.to_owned(), tools)]
                    .iter()
                    .map(|s| f(s))
                    .collect::<Vec<_>>(),
            )
        };
        b_fixed_overhead = median(
            paired
                .iter()
                .map(|qid| {
                    task_mean(qid, Tools::B, |s| s.first_context as f64)
                        - task_mean(qid, Tools::A, |s| s.first_context as f64)
                })
                .collect(),
        );
        if let Some(overhead) = b_fixed_overhead {
            let mut text = String::new();
            for qid in &paired {
                let net: Vec<f64> = groups[&((*qid).to_owned(), Tools::B)]
                    .iter()
                    .map(|s| s.input_tokens as f64 - overhead * s.turns as f64)
                    .collect();
                writeln!(text, "{qid}\t{}", mean(&net))?;
            }
            fs::write(options.out.join("input_tokens_net.b.tsv"), text)?;
        }
    }

    let mut arms = BTreeMap::new();
    for tools in [Tools::A, Tools::B] {
        let runs: Vec<&RunScore> = scores.iter().filter(|s| s.tools == tools).collect();
        if runs.is_empty() {
            continue;
        }
        let fraction = |n: usize| n as f64 / runs.len() as f64;
        let mut summary = ArmSummary {
            runs: runs.len(),
            timed_out: runs.iter().filter(|s| s.timed_out).count(),
            result_before_timeout: runs.iter().filter(|s| s.result_before_timeout).count(),
            unanswered: runs.iter().filter(|s| !s.answered).count(),
            lenient_answers: runs.iter().filter(|s| s.answer_format == "lenient").count(),
            missing_paths: runs.iter().map(|s| s.missing).sum(),
            failed_attempts: failed_attempts.get(&tools).copied().unwrap_or(0),
            means: BTreeMap::new(),
            search_used: fraction(runs.iter().filter(|s| s.search_calls > 0).count()),
            search_attempted: fraction(
                runs.iter()
                    .filter(|s| s.search_calls + s.search_failures > 0)
                    .count(),
            ),
            search_failures: runs.iter().map(|s| s.search_failures).sum(),
            other_bash_runs: runs.iter().filter(|s| s.other_bash > 0).count(),
            other_bash: runs.iter().map(|s| s.other_bash).sum(),
            permission_denials: runs.iter().map(|s| s.permission_denials).sum(),
            init_profiles: BTreeMap::new(),
            plugin_sets: BTreeMap::new(),
        };
        for (metric, value) in METRICS {
            let values: Vec<f64> = runs.iter().filter_map(|s| value(s)).collect();
            if !values.is_empty() {
                summary.means.insert(metric.to_owned(), mean(&values));
            }
        }
        for s in &runs {
            *summary
                .init_profiles
                .entry(s.init_profile.clone())
                .or_insert(0) += 1;
        }
        for s in &runs {
            *summary.plugin_sets.entry(s.plugins.join(",")).or_insert(0) += 1;
        }
        arms.insert(tools.name().to_owned(), summary);
    }
    let summary = ScoreSummary {
        runs: scores.len(),
        tasks: tasks.len(),
        paired_tasks: paired.len(),
        reps_min: reps.iter().copied().min().unwrap_or(0),
        reps_max: reps.iter().copied().max().unwrap_or(0),
        complete,
        incomplete,
        unjudged_pairs: unjudged.len(),
        metrics_written,
        skipped_metrics,
        b_fixed_overhead,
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
    fn only_listed_variables_are_passed() {
        for name in ["HOME", "PATH", "LANG", "LC_ALL", "TMPDIR"] {
            assert!(passable_env(name), "{name}");
        }
        for name in [
            "CLAUDECODE",
            "CLAUDE_EFFORT",
            "CLAUDE_CODE_PLUGIN_DIRS",
            "HAPAX_CACHE",
            "ANTHROPIC_MODEL",
            "SSH_AUTH_SOCK",
            "DB_PASSWORD",
            "XLANG",
        ] {
            assert!(!passable_env(name), "{name}");
        }
        assert!(
            inherited_env_to_pass()
                .iter()
                .all(|(name, _)| passable_env(name))
        );
    }

    /// 가짜 claude: `mode` 파일대로 정상·응답 없음·일하다 시간 초과·오류 결과·출력 없음·init 어긋남·오래 머묾(`sleep`,
    /// 자기와 자식의 pid 를 `pids` 에 적는다)을 흉내 내고, 받은 환경을 `env.log` 에 적는다.
    const FAKE_CLAUDE: &str = r##"#!/bin/sh
d=$(dirname "$0")
[ "$1" = "--version" ] && { echo "${HOME:-unset} ${DISABLE_AUTOUPDATER:-unset} ${ZDOTDIR:+zdot}" >> "$d/version.env"; cat "$d/version"; exit 0; }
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
if [ -d "${ZDOTDIR:-/nonexistent}" ]; then zdot=zdot; else zdot=nozdot; fi
echo "$tools ${HOME:-unset} ${HAPAX_VAULT_CORPUS:-unset} ${DISABLE_AUTOUPDATER:-unset} $onpath $(printf '%s\n' "$input" | grep -c vault-search) $zdot" >> "$d/env.log"
[ "$mode" = crash ] && exit 1
[ "$mode" = hang ] && { sleep 5; exit 0; }
[ "$mode" = sleep ] && { sleep 30 & echo "$$ $!" > "$d/pids"; wait; exit 0; }
[ "$mode" = badtools ] && tools="Read,Write"
plugins='[]'
[ "$mode" = plugin ] && plugins='[{"name":"x","source":"x@local"}]'
list=$(printf '%s' "$tools" | sed 's/[^,][^,]*/"&"/g')
result='{"type":"result","subtype":"success","is_error":false,"api_error_status":null,"result":"ANSWER: a.md","total_cost_usd":0.5,"num_turns":1,"usage":{"input_tokens":1,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":4}}'
[ "$mode" = noinit ] && { echo "$result"; exit 0; }
printf '{"type":"system","subtype":"init","cwd":"%s","tools":[%s],"mcp_servers":[],"model":"%s","permissionMode":"%s","claude_code_version":"9.9.9","plugins":%s}\n' "$(pwd -P)" "$list" "$(cat "$d/model")" "$perm" "$plugins"
[ "$mode" = noturn ] && { echo "$result"; exit 0; }
echo '{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":1,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":1},"content":[{"type":"text","text":"ANSWER: a.md"}]}}'
[ "$mode" = slowturn ] && { sleep 5; exit 0; }
[ "$mode" = error ] && { printf '{"type":"result","subtype":"success","is_error":true,"api_error_status":529,"result":"API Error: 529"}\n'; exit 1; }
echo "$result"
"##;

    #[cfg(unix)]
    #[test]
    fn run_resumes_retries_and_guards_conditions() {
        use crate::testutil::write_executable;
        let dir = std::env::temp_dir().join(format!("hapax-ab-run-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tree")).unwrap();
        fs::write(dir.join("tree/a.md"), "가\n").unwrap();
        let tree = fs::canonicalize(dir.join("tree")).unwrap();
        let (fingerprint, _, _) = notes::tree_fingerprint(&tree).unwrap();
        // 실행 파일 둘은 다른 프로세스가 쓴다(이 프로세스가 쓰기 fd 를 열면 병렬 시험에서 ETXTBSY 가 날 수 있다).
        let script = dir.join("fake-claude");
        write_executable(&script, FAKE_CLAUDE);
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
        write_executable(&dir.join("bin/vault-search"), "#!/bin/sh\n");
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
        // 부모 환경에서 PATH 만 넘긴다. HOME 은 부모에 있어도 자식에 가지 않아야 한다.
        let env_pass = vec![("PATH".to_owned(), std::env::var("PATH").unwrap())];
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
            env_pass: &env_pass,
            signal: None,
        };
        let first = run(&base).unwrap();
        assert_eq!((first.ran, first.skipped, first.timed_out), (4, 0, 0));
        assert_eq!(first.actual_model, "claude-fake");
        assert_eq!(first.env_passed, ["PATH"]);
        let mut seen: Vec<String> = fs::read_to_string(dir.join("env.log"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        seen.sort();
        // 넘기지 않은 HOME 은 없고, 검색 도구는 B 의 PATH·환경·프롬프트에만 있다. 자동 업데이트는 꺼져 있다.
        assert_eq!(
            seen,
            [
                "Read,Grep,Glob unset unset 1 offpath 0 zdot",
                "Read,Grep,Glob unset unset 1 offpath 0 zdot",
                "Read,Grep,Glob,Bash unset /c.json 1 onpath 1 zdot",
                "Read,Grep,Glob,Bash unset /c.json 1 onpath 1 zdot",
            ]
        );
        // 판 확인(`--version`)도 A 조건과 같은 비운 환경으로 부른다(PR #10 재확인).
        assert_eq!(
            fs::read_to_string(dir.join("version.env")).unwrap(),
            "unset 1 zdot\n"
        );
        let log = read_log(&out.join("p1.r1.b.meta.json")).unwrap();
        assert_eq!(
            (
                log.search.as_str(),
                log.env_passed.as_slice(),
                log.timeout_secs
            ),
            ("s1", &["PATH".to_owned()][..], 30)
        );
        assert_eq!(log.shell_startup, EMPTY_ZDOTDIR);
        assert!(out.join(EMPTY_ZDOTDIR).is_dir());
        assert_eq!(
            log.claude_path,
            fs::canonicalize(&script).unwrap().to_string_lossy()
        );
        assert_eq!(log.init_profile.len(), 16);
        assert!(!out.join("ab-run.lock").exists());
        // 다시 돌리면 부르지 않고 건너뛴다.
        let again = run(&base).unwrap();
        assert_eq!((again.ran, again.skipped, calls()), (0, 4, 4));
        // ZDOTDIR 폴더에 셸 시작 파일이 생겼으면 돌지 않는다(시작 파일이 아닌 `.zcompdump` 는 괜찮다).
        fs::write(out.join(EMPTY_ZDOTDIR).join(".zcompdump"), "").unwrap();
        assert_eq!(run(&base).unwrap().skipped, 4);
        fs::write(out.join(EMPTY_ZDOTDIR).join(".zshenv"), "").unwrap();
        let error = run(&base).unwrap_err();
        assert!(
            format!("{error:#}").contains(".zshenv 가 있다"),
            "{error:#}"
        );
        fs::remove_file(out.join(EMPTY_ZDOTDIR).join(".zshenv")).unwrap();
        // 조건(모델·제한 시간)이 바뀌면 멈춘다.
        let error = run(&RunOptions {
            model: "other",
            ..base
        })
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("다른 조건으로 이미 돌았다(다른 칸: 모델)"),
            "{error:#}"
        );
        let error = run(&RunOptions {
            timeout: Duration::from_secs(31),
            ..base
        })
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("다른 칸: 제한 시간"),
            "{error:#}"
        );
        // 셸 시작 파일을 막기 전(W2 파일럿)의 기록에는 이어 붙이지 않는다.
        let meta = out.join("p1.r1.a.meta.json");
        let mut old = read_log(&meta).unwrap();
        old.shell_startup.clear();
        write_json_atomic(&meta, &old).unwrap();
        let error = run(&base).unwrap_err();
        assert!(
            format!("{error:#}").contains("다른 칸: 셸 시작 파일"),
            "{error:#}"
        );
        old.shell_startup = EMPTY_ZDOTDIR.to_owned();
        write_json_atomic(&meta, &old).unwrap();
        // 실제 모델이 바뀌면 새 실행을 기록하지 않고 멈춘다.
        fs::write(dir.join("model"), "claude-other").unwrap();
        let error = run(&RunOptions { reps: 2, ..base }).unwrap_err();
        assert!(
            format!("{error:#}").contains("실제 모델 claude-other"),
            "{error:#}"
        );
        fs::write(dir.join("model"), "claude-fake").unwrap();

        // 다른 ab-run 이 잡은 폴더에는 들어가지 않는다. 끝난 프로세스의 잠금은 치우고 들어간다.
        fs::write(out.join("ab-run.lock"), format!("{}\n", std::process::id())).unwrap();
        let error = run(&base).unwrap_err();
        assert!(format!("{error:#}").contains("다른 ab-run"), "{error:#}");
        let mut gone = Command::new("true").spawn().unwrap();
        let gone_pid = gone.id();
        gone.wait().unwrap();
        fs::write(out.join("ab-run.lock"), format!("{gone_pid}\n")).unwrap();
        assert_eq!(run(&base).unwrap().skipped, 4);
        assert!(!out.join("ab-run.lock").exists());

        let one = |out: &'static str| RunOptions {
            out: Box::leak(dir.join(out).into_boxed_path()),
            arms: &[Tools::A],
            tasks: &tasks[..1],
            ..base
        };
        // 응답을 받은 뒤 시간을 넘긴 실행은 끝난 실행(실패)으로 친다.
        mode("slowturn");
        let timed = run(&RunOptions {
            timeout: Duration::from_secs(1),
            ..one("slow")
        })
        .unwrap();
        assert_eq!((timed.ran, timed.timed_out), (1, 1));
        assert!(
            read_log(&dir.join("slow/p1.r1.a.meta.json"))
                .unwrap()
                .timed_out
        );
        // 응답이 한 번도 없는 시간 초과는 기반 실패로 다시 돌다가 멈춘다.
        mode("hang");
        let error = run(&RunOptions {
            timeout: Duration::from_secs(1),
            ..one("hang")
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("2번 돌려도"), "{error:#}");
        let failed = read_log(&dir.join("hang/p1.r1.a.failed-2.meta.json")).unwrap();
        assert!(
            failed.problem.contains("응답 없음(시간 초과"),
            "{}",
            failed.problem
        );
        assert!(!dir.join("hang/p1.r1.a.meta.json").exists());

        // 오류 결과는 실패 기록으로 남기고 다시 돌다가 멈춘다. 고친 뒤 이으면 기록을 덮지 않는다.
        let flaky = dir.join("flaky");
        mode("error");
        let error = run(&one("flaky")).unwrap_err();
        assert!(format!("{error:#}").contains("2번 돌려도"), "{error:#}");
        let failed = read_log(&flaky.join("p1.r1.a.failed-2.meta.json")).unwrap();
        assert!(
            failed.problem.contains("API Error: 529"),
            "{}",
            failed.problem
        );
        assert!(!flaky.join("p1.r1.a.meta.json").exists());
        // 조건 기록 없이 출력만 남은 실패 번호(5)도 다시 쓰지 않는다.
        fs::write(flaky.join("p1.r1.a.failed-5.stream.jsonl"), "옛 출력\n").unwrap();
        mode("crash");
        assert!(
            run(&RunOptions {
                attempts: 1,
                ..one("flaky")
            })
            .is_err()
        );
        assert!(
            read_log(&flaky.join("p1.r1.a.failed-6.meta.json"))
                .unwrap()
                .problem
                .contains("응답 없음(끝남")
        );
        assert_eq!(
            fs::read_to_string(flaky.join("p1.r1.a.failed-5.stream.jsonl")).unwrap(),
            "옛 출력\n"
        );
        mode("noturn");
        assert!(
            run(&RunOptions {
                attempts: 1,
                ..one("flaky")
            })
            .is_err()
        );
        assert!(
            read_log(&flaky.join("p1.r1.a.failed-7.meta.json"))
                .unwrap()
                .problem
                .contains("응답 없음")
        );
        mode("ok");
        let fixed = run(&one("flaky")).unwrap();
        assert_eq!((fixed.ran, fixed.failed_attempts), (1, 0));
        assert!(flaky.join("p1.r1.a.failed-1.stream.jsonl").exists());

        // 조건 기록 없이 남은 출력은 끊긴 실행으로 옮기고 다시 돈다.
        let cut = dir.join("cut");
        fs::create_dir_all(&cut).unwrap();
        fs::write(cut.join("p1.r1.a.stream.jsonl"), "{}\n").unwrap();
        let resumed = run(&one("cut")).unwrap();
        assert_eq!((resumed.ran, resumed.failed_attempts), (1, 1));
        assert!(
            read_log(&cut.join("p1.r1.a.failed-1.meta.json"))
                .unwrap()
                .problem
                .contains("끊긴 실행")
        );

        // 멈춤 신호를 받으면 도는 실행을 그룹째(가짜 claude 와 그 자식) 끝내고 새 실행 없이 멈춘다. 잠금은 풀린다.
        // 이어 가면 끊긴 실행의 출력을 실패 기록으로 옮기고 다시 돈다.
        mode("sleep");
        let signal = AtomicBool::new(false);
        let error = std::thread::scope(|scope| {
            scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(20);
                while !dir.join("pids").exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(50));
                }
                std::thread::sleep(Duration::from_millis(200));
                signal.store(true, Ordering::SeqCst);
            });
            run(&RunOptions {
                signal: Some(&signal),
                tasks: &tasks,
                jobs: 1,
                ..one("sig")
            })
            .unwrap_err()
        });
        assert!(format!("{error:#}").contains("멈춤 신호"), "{error:#}");
        let pids: Vec<i32> = fs::read_to_string(dir.join("pids"))
            .unwrap()
            .split_whitespace()
            .map(|pid| pid.parse().unwrap())
            .collect();
        assert_eq!(pids.len(), 2);
        // 손자는 init 이 거둘 때까지 잠깐 좀비로 남을 수 있다.
        let gone = |pid: i32| match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat
                .rsplit(')')
                .next()
                .is_some_and(|rest| rest.trim_start().starts_with('Z')),
            Err(_) => !process_alive(pid),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pids.iter().all(|&pid| gone(pid)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(pids.iter().all(|&pid| gone(pid)), "{pids:?}");
        let sig = dir.join("sig");
        assert!(!sig.join("ab-run.lock").exists());
        let started: Vec<String> = fs::read_dir(&sig)
            .unwrap()
            .filter_map(|entry| {
                let name = entry.unwrap().file_name().to_string_lossy().into_owned();
                name.ends_with(".stream.jsonl").then_some(name)
            })
            .collect();
        // 신호 뒤에는 새 실행을 띄우지 않았다(과제 둘 가운데 하나만 시작했다).
        assert_eq!(started.len(), 1, "{started:?}");
        assert!(!fs::read_dir(&sig).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".meta.json")
        }));
        mode("ok");
        let resumed = run(&RunOptions {
            tasks: &tasks,
            ..one("sig")
        })
        .unwrap();
        assert_eq!((resumed.ran, resumed.failed_attempts), (2, 1));

        // init 이 조건과 다르거나(도구·플러그인) 없으면 멈춘다.
        for (m, out, expected) in [
            ("badtools", "bad1", "격리 확인 실패: 도구"),
            ("plugin", "bad2", "내장이 아닌 플러그인"),
            ("noinit", "bad3", "init 줄 없이"),
        ] {
            mode(m);
            let error = run(&one(out)).unwrap_err();
            assert!(format!("{error:#}").contains(expected), "{m}: {error:#}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn claude_is_pinned_to_the_real_file() {
        let sh = pin_claude("sh").unwrap();
        assert!(sh.is_absolute() && sh.is_file(), "{}", sh.display());
        assert_eq!(sh, fs::canonicalize(&sh).unwrap());
        assert!(pin_claude("hapax-no-such-command").is_err());
    }

    fn write_run(dir: &Path, id: &str, tools: Tools, answer: &str, tree: &str) {
        let mut log = log(id, tools);
        log.rep = id.split(".r").nth(1).unwrap()[..1].parse().unwrap();
        log.tree = tree.to_owned();
        fs::write(
            dir.join(format!("{id}.meta.json")),
            serde_json::to_string(&log).unwrap(),
        )
        .unwrap();
        let first = if tools == Tools::B { 700 } else { 500 };
        let turn = serde_json::json!({
            "type": "assistant",
            "message": {"id": "m1", "usage": {"input_tokens": first, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0, "output_tokens": 1}, "content": []}
        });
        let result = serde_json::json!({
            "type": "result", "is_error": false, "result": format!("끝\nANSWER: {answer}"),
            "total_cost_usd": 0.5,
            "usage": {"input_tokens": 1, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 9, "output_tokens": 2}
        });
        let result = if answer == "<시간 초과>" {
            String::new()
        } else {
            format!("{result}\n")
        };
        fs::write(
            dir.join(format!("{id}.stream.jsonl")),
            format!("{turn}\n{result}"),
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
        let (fp, _, _) = notes::tree_fingerprint(&tree).unwrap();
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
        write_run(&runs, "p1.r1.a", Tools::A, "a.md", &fp);
        write_run(&runs, "p1.r1.b", Tools::B, "b.md | ./a.md", &fp);
        write_run(&runs, "p2.r1.a", Tools::A, "zz.md", &fp);
        write_run(&runs, "p2.r1.b", Tools::B, "c", &fp);
        let tasks = vec!["p1".to_owned(), "p2".to_owned()];
        let options = ScoreOptions {
            runs: &runs,
            qrels: std::slice::from_ref(&qrels),
            tree: &tree,
            tree_fingerprint: &fp,
            tasks: &tasks,
            reps: 1,
            allow_partial: false,
            out: &out,
        };
        let summary = score(&options).unwrap();
        assert!(summary.metrics_written && summary.complete);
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
        assert_eq!(read("missing.tsv"), "p2.r1.a\tmissing\tzz.md\n");
        assert_eq!(summary.arms["a"].missing_paths, 1);
        // 첫 턴 맥락 차이(700 − 500)를 B 의 고정비로 보고, 처리 입력에서 턴마다 뺀다(사후 보조).
        assert_eq!(summary.b_fixed_overhead, Some(200.0));
        assert_eq!(read("input_tokens_net.b.tsv"), "p1\t-190\np2\t-190\n");
        // 반복이 늘어 풀 밖 답(p2 의 b.md)이 생기면 그 쌍을 적고, 옛 지표 파일을 남기지 않는다.
        write_run(&runs, "p2.r2.b", Tools::B, "b.md", &fp);
        let summary = score(&options).unwrap();
        assert!(!summary.metrics_written && !summary.complete);
        assert_eq!(summary.unjudged_pairs, 1);
        assert_eq!(read("unjudged.tsv"), "p2\tb.md\n");
        assert!(!out.join("reach.a.tsv").exists() && !out.join("input_tokens_net.b.tsv").exists());
        // 그 쌍을 판정해 더해도 계획(반복 1)과 맞지 않으면 쓰지 않는다. 중간 점검으로 허락하면 쓴다.
        let extra = dir.join("extra.qrels");
        fs::write(&extra, format!("p2 0 {} 0\n", notes::docid("b.md"))).unwrap();
        let both = [qrels.clone(), extra];
        let with_extra = ScoreOptions {
            qrels: &both,
            ..options
        };
        let summary = score(&with_extra).unwrap();
        assert!(!summary.metrics_written && !out.join("unjudged.tsv").exists());
        assert_eq!(summary.incomplete, ["p2 b: 2/1", "p2.r2.b: 계획 밖 반복"]);
        let summary = score(&ScoreOptions {
            allow_partial: true,
            ..with_extra
        })
        .unwrap();
        assert!(summary.metrics_written);
        assert_eq!(read("reach.b.tsv"), "p1\t0\np2\t0.5\n");
        assert_eq!((summary.reps_min, summary.reps_max), (1, 2));
        // 결과 줄이 없는 실행이 있으면 그 지표(출력 토큰·비용)는 두 조건 모두 쓰지 않는다.
        write_run(&runs, "p1.r2.a", Tools::A, "<시간 초과>", &fp);
        let summary = score(&ScoreOptions {
            allow_partial: true,
            ..with_extra
        })
        .unwrap();
        assert!(summary.skipped_metrics.contains_key("output_tokens"));
        assert!(summary.skipped_metrics.contains_key("cost_usd"));
        assert!(
            !out.join("output_tokens.a.tsv").exists() && !out.join("output_tokens.b.tsv").exists()
        );
        assert!(out.join("input_tokens.a.tsv").exists());
        assert!(read("missing.tsv").contains("p1.r2.a\tnone\t"));
        fs::remove_file(runs.join("p1.r2.a.meta.json")).unwrap();
        // 트리가 내보낸 뒤 바뀌었거나, 조건이 섞인 기록은 받지 않는다.
        assert!(
            score(&ScoreOptions {
                tree_fingerprint: "다른 트리",
                ..options
            })
            .is_err()
        );
        let mut other = log("p1.r1.a", Tools::A);
        other.tree = fp.clone();
        other.model = "다른 모델".into();
        fs::write(
            runs.join("p1.r1.a.meta.json"),
            serde_json::to_string(&other).unwrap(),
        )
        .unwrap();
        let error = score(&options).unwrap_err();
        assert!(format!("{error:#}").contains("섞여"), "{error:#}");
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
            vec!["`a/b.md`", "./c.md", "d e.md"]
        );
        assert_eq!(parse_answer("answer: x.md").unwrap(), vec!["x.md"]);
        for line in [
            "**ANSWER**: x.md",
            "ANSWER : x.md",
            "ANSWER：x.md",
            "| ANSWER: x.md |",
        ] {
            assert_eq!(parse_answer(line).unwrap(), vec!["x.md"], "{line}");
        }
        assert!(parse_answer("답이 없다\nANSWERS: x.md").is_none());
        assert_eq!(parse_answer("ANSWER:").unwrap(), Vec::<String>::new());
        let nfd_name: String = "한.md".nfd().collect();
        let files = TreeFiles::new(
            ["a/b.md", "c.md", "[회의] 기록.md", "한.md"]
                .map(str::to_owned)
                .to_vec(),
        );
        for (raw, expected) in [
            ("/t/tree/a/b.md", Some("a/b.md")),
            ("./c", Some("c.md")),
            ("`a/b.md`", Some("a/b.md")),
            ("[회의] 기록.md", Some("[회의] 기록.md")),
            ("[b](a/b.md)", Some("a/b.md")),
            (nfd_name.as_str(), Some("한.md")),
            ("z.md", None),
        ] {
            assert_eq!(
                resolve_answer(raw, "/t/tree", &files).as_deref(),
                expected,
                "{raw}"
            );
        }
        // 첫 파일럿 규칙은 대괄호를 떼어 이 경로를 놓친다(넓힌 규칙과의 차이를 `answer_format` 으로 센다).
        assert_eq!(
            resolve_answer_v1(
                &parse_answer_v1("ANSWER: [회의] 기록.md").unwrap()[0],
                "/t/tree",
                &files
            ),
            None
        );
    }

    #[test]
    fn bash_commands_are_split_outside_quotes() {
        let texts = |command: &str| -> Vec<String> {
            command_segments(command)
                .into_iter()
                .map(|s| s.text)
                .collect()
        };
        assert_eq!(
            texts("vault-search 'a|b' -k 20 | grep -i \"x;y\" && ls\nwc"),
            ["vault-search 'a|b' -k 20", "grep -i \"x;y\"", "ls", "wc"]
        );
        // 리다이렉트 속 `&` 에서는 나누지 않고, 뒤에 붙는 `&`(백그라운드)에서는 나눈다.
        assert_eq!(
            texts("vault-search 회의 메모 2>&1 | head -5"),
            ["vault-search 회의 메모 2>&1", "head -5"]
        );
        assert_eq!(
            texts("vault-search a &>/dev/null & ls"),
            ["vault-search a &>/dev/null", "ls"]
        );
        // 백슬래시 뒤 따옴표는 따옴표를 열거나 닫지 않는다.
        assert_eq!(
            texts("vault-search foo\\'s bar | wc -l"),
            ["vault-search foo\\'s bar", "wc -l"]
        );
        assert_eq!(
            texts("vault-search \"a \\\" | b\" | wc"),
            ["vault-search \"a \\\" | b\"", "wc"]
        );
        let searches = |command: &str| -> Vec<bool> {
            command_segments(command)
                .iter()
                .map(is_search_segment)
                .collect()
        };
        assert_eq!(searches("vault-search 회의 메모"), [true]);
        assert_eq!(searches("/x/bin/vault-search -k 20 회의"), [true]);
        assert_eq!(
            searches("vault-search \"a > b\" 2>&1 | head -5"),
            [true, false]
        );
        assert_eq!(searches("vault-search q 2>/dev/null"), [true]);
        assert_eq!(
            searches(
                "vault-search q 2> /dev/null; vault-search r >&2 && vault-search s &>/dev/null"
            ),
            [true, true, true]
        );
        assert_eq!(searches("vault-search x > out.md"), [false]);
        assert_eq!(searches("vault-search x 2>err.txt"), [false]);
        assert_eq!(searches("vault-search x >> /tmp/a"), [false]);
        assert_eq!(searches("vault-search A -> B"), [false]);
        assert_eq!(searches("vault-search < q.txt"), [false]);
        assert_eq!(searches("vault-search $(cat a.md)"), [false]);
        assert_eq!(searches("vault-search \"$(cat a.md)\""), [false]);
        assert_eq!(searches("vault-search `cat a.md`"), [false]);
        assert_eq!(searches("ls"), [false]);
    }

    fn stream(with_result: bool) -> String {
        let mut lines = vec![
            r#"{"type":"system","subtype":"init","cwd":"/t/tree","tools":["Read","Bash","Grep","Glob"],"mcp_servers":[],"model":"claude-x","permissionMode":"dontAsk","claude_code_version":"9.9.9","plugins":[{"name":"p","source":"p@builtin"}]}"#,
            // 같은 응답(메시지 id)의 블록마다 같은 usage 가 실린다. 출력 토큰은 응답 시작 때의 자리표시다.
            r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":10,"cache_creation_input_tokens":100,"cache_read_input_tokens":0,"output_tokens":5},"content":[{"type":"thinking","thinking":"…"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":10,"cache_creation_input_tokens":100,"cache_read_input_tokens":0,"output_tokens":5},"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"vault-search 회의 메모"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"1. a/b.md"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m2","usage":{"input_tokens":3,"cache_creation_input_tokens":20,"cache_read_input_tokens":110,"output_tokens":9},"content":[{"type":"tool_use","id":"t2","name":"Bash","input":{"command":"ls /"}},{"type":"tool_use","id":"t3","name":"Read","input":{"file_path":"a/b.md"}},{"type":"tool_use","id":"t4","name":"Bash","input":{"command":"vault-search 'a|b' -k 20 | grep -i 회의"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","is_error":true,"content":"denied"},{"type":"tool_result","tool_use_id":"t3","content":"…"},{"type":"tool_result","tool_use_id":"t4","content":"…"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m3","usage":{"input_tokens":2,"cache_creation_input_tokens":5,"cache_read_input_tokens":130,"output_tokens":20},"content":[{"type":"text","text":"ANSWER: a/b.md | z.md"}]}}"#,
        ];
        if with_result {
            lines.push(r#"{"type":"result","subtype":"success","is_error":false,"api_error_status":null,"result":"찾았다\nANSWER: a/b.md | z.md","total_cost_usd":0.25,"num_turns":3,"permission_denials":[{"tool_name":"Bash","tool_use_id":"t2","tool_input":{"command":"ls /"}}],"usage":{"input_tokens":15,"cache_creation_input_tokens":125,"cache_read_input_tokens":240,"output_tokens":36,"output_tokens_details":{"thinking_tokens":4}}}"#);
        }
        lines.push("{\"type\":\"assistant\",\"message\":{\"id\":\"m4\"");
        lines.join("\n")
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
            env_passed: vec!["PATH".into()],
            shell_startup: EMPTY_ZDOTDIR.into(),
            timeout_secs: 600,
            claude_path: "/x/claude".into(),
            actual_model: "claude-x".into(),
            init_profile: "i".into(),
            plugins: Vec::new(),
            timed_out: false,
            exit: Some(0),
            wall_secs: 12.5,
            started_unix: 0,
            problem: String::new(),
        }
    }

    #[test]
    fn transcripts_count_turns_tools_and_search_calls() {
        let transcript = parse_stream(&stream(true));
        assert_eq!(transcript.turns.len(), 3);
        assert_eq!(transcript.tool_uses.len(), 4);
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
        assert_eq!(plugin_names(init), ["p"]);
        let files = TreeFiles::new(vec!["a/b.md".to_owned()]);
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
        assert_eq!(score.answer_format, "strict");
        // 조건 기록("i")이 아니라 출력의 init 줄에서 잰다.
        assert_eq!(score.init_profile, init_profile(init));
        assert_eq!(score.plugins, ["p"]);
        // 결과 줄 합계를 쓴다. 턴 합(같은 메시지 id 는 한 번)은 대조용으로 따로 둔다.
        assert_eq!((score.input_tokens, score.output_tokens), (380, Some(36)));
        assert_eq!(score.turn_input_tokens, 110 + 133 + 137);
        assert_eq!((score.first_context, score.last_context), (110, 137));
        assert_eq!(score.thinking_tokens, Some(4));
        // 거절된 `ls /` 는 셸 사용으로 세지 않는다. 파이프 뒤 `grep` 은 센다.
        assert_eq!(
            (
                score.tool_calls,
                score.tool_errors,
                score.permission_denials,
                score.search_calls,
                score.search_failures,
                score.other_bash
            ),
            (4, 1, 1, 2, 0, 1)
        );
        assert_eq!(
            score.tools_used,
            BTreeMap::from([("Bash".to_owned(), 3), ("Read".to_owned(), 1)])
        );
        assert_eq!(score.cost_usd, Some(0.25));
        // 풀 밖 경로가 첫째면 도달률은 아직 모른다.
        let unjudged = |_: &str, _: &str| None;
        let score = score_run(
            &log("p1.r1.b", Tools::B),
            &transcript,
            "/t/tree",
            &files,
            &unjudged,
        );
        assert_eq!((score.reach, score.any), (None, None));
        // 시간 초과면 결과 줄이 있어도 답이 없는 것으로 친다(사전 등록).
        let mut timed = log("p1.r1.b", Tools::B);
        timed.timed_out = true;
        let score = score_run(&timed, &transcript, "/t/tree", &files, &graded);
        assert_eq!(
            (score.answered, score.reach, score.result_before_timeout),
            (false, Some(0.0), true)
        );
        // 결과 줄이 없으면 출력 토큰·비용은 모른다. 입력은 턴 합을 쓰고, 오류 난 호출은 거절로 본다.
        let cut = parse_stream(&stream(false));
        let score = score_run(&timed, &cut, "/t/tree", &files, &graded);
        assert_eq!(
            (score.input_tokens, score.output_tokens, score.cost_usd),
            (380, None, None)
        );
        assert_eq!((score.other_bash, score.result_before_timeout), (1, false));
    }
}
