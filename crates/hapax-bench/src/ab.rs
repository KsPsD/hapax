//! 에이전트 과제 A/B(결정 009·021) — Claude Code 에이전트가 노트 사본 트리에서 정보 요구에 맞는 노트를 찾게 하고,
//! 도구 조건에 따른 차이를 잰다. 조건은 넷이다([`Tools`]).
//! - `a`: Read·Grep·Glob.
//! - `b-mcp`(본실험 B, 결정 021): A + `hapax mcp` 의 `search` 도구 하나(`mcp__hapax__search`). 서버는 출력 폴더에 복사한
//!   `hapax` 바이너리가 실행 전용 설정·캐시 폴더로 내보낸 트리를 색인한 것을 쓴다([`crate::ab_mcp`]). 상한 없이
//!   `--max-k 50` 으로 띄운다(`hapax mcp` 의 기본 상한이 10 이 된 뒤에도 본실험 B 의 서버 그대로, 결정 027).
//! - `b-mcp-k10`(W4 결과 크기 팔, 결정 025): b-mcp 와 같고 서버를 `--max-k 10` 으로 띄운다(검색 hit 수 상한 10).
//!   `--mcp-config` 파일(`mcp.b-mcp-k10.json`)과 프롬프트의 검색 안내 한 줄([`mcp_search_note`])만 다르다.
//! - `b-bash`(W2 파일럿 B): A + Bash 로 `vault-search` 하나. 파일럿을 다시 돌릴 수 있게 남겼다. 옛 기록의 `b` 가 이것이다.
//!
//! - [`run`]: (과제, 반복, 조건)을 고정 시드로 섞어 한 번씩 돌린다. 실행마다 원래 stream-json(`<id>.stream.jsonl`)·
//!   stderr(`<id>.stderr.txt`)·조건(`<id>.meta.json`, 마지막에 쓴다)을 남긴다. 끊기면 조건 기록이 있는 실행을 건너뛰고
//!   이어 간다. 한 출력 폴더에는 `ab-run` 하나만 돈다(`ab-run.lock` 에 `flock`).
//!   - 에이전트가 응답을 한 번 이상 받은 뒤 시간 제한을 넘긴 실행은 끝난 것으로 친다(에이전트 실패).
//!   - 응답이 한 번도 없거나(시간 초과 포함) 결과 줄이 없거나 서버 쪽 오류 결과(5xx·529, 상태 없는 오류)인 시도는
//!     `<id>.failed-<n>.*` 로 옮겨 다시 돌고, 그래도 안 되면 전체를 멈춘다. 한도(429)·요청 오류(그 밖 4xx)는 다시 돌아도
//!     같으므로 기록하고 바로 멈춘다([`FailureKind`]).
//! - 공통 격리(결정 021): `--settings '{"autoMemoryEnabled":false,"enabledPlugins":{"cc-plugin-easel@builtin":false}}'
//!   --setting-sources "" --strict-mcp-config`.
//!   `--safe-mode` 는 `--mcp-config` 로 준 서버까지 끄므로 쓰지 않는다. 사용자 설정·CLAUDE.md·자동 메모리가 실리지
//!   않는 것은 init 줄(`memory_paths` 없음)과 맥락 크기(safe-mode 4,087 대 이 조합 4,088 토큰, 2026-12-10 실측. 실제
//!   과제 프롬프트·Haiku 로 다시 재면 5,832 대 5,832)로 봤다.
//! - 자식 `claude` 는 환경을 비우고 허용 목록([`ENV_PASS`]·`LC_*`)과 고정 값([`AGENT_ENV`])만 넘겨 띄운다(부모 세션의
//!   `CLAUDE_*`, 비밀 토큰, 다른 에이전트로 가는 소켓이 새지 않게). 실행 파일은 판 파일 경로로 못 박는다.
//!   - 허용 목록은 `claude` 프로세스까지만 막는다. Bash 도구는 `$SHELL -c` 로 명령을 돌리고, zsh 는 어떻게 떠도
//!     `$ZDOTDIR/.zshenv`(없으면 `~/.zshenv`)를 읽는다. 홈의 시작 파일이 비밀 변수를 싣는 장비에서는 그 변수가 셸
//!     명령에 다시 들어온다(W2 파일럿 뒤 진짜 `claude` 로 잼: 비밀 꼴 이름 11개). 그래서 `ZDOTDIR` 을 출력 폴더의
//!     빈 폴더([`EMPTY_ZDOTDIR`])로 준다(같은 측정에서 0개). b-mcp 에는 셸이 없지만 조건을 맞추려고 같이 준다.
//!   - 실행마다 init 줄로 도구(정확히)·MCP 서버·`memory_paths`·권한 모드·작업 폴더·CLI 판·플러그인을 확인하고,
//!     어긋나면 그 시도를 실패로 기록하고 멈춘다. 조건 기록을 쓰기 전에 작업 폴더 지문(과 MCP 검색 색인 파일)을 다시 잰다.
//!   - 멈춤 신호(SIGINT·SIGTERM·SIGHUP, [`install_stop_signals`])를 받으면 도는 실행을 프로세스 그룹째 끝내고
//!     (SIGTERM → [`STOP_GRACE`] → SIGKILL) 멈춘다. 물려받은 무시(`nohup` 의 SIGHUP)는 그대로 둔다. Linux 에서는
//!     `ab-run` 이 어떻게 끝나든(`kill -9` 포함) 자식 `claude` 도 SIGKILL 을 받는다(`PR_SET_PDEATHSIG`).
//! - b-bash 의 Bash 는 `vault-search` 하나로 묶이지 않는다. Claude Code 는 허용 규칙과 따로 작업 폴더 안의 읽기 전용
//!   명령(`ls`, 파이프 뒤 `grep` 등)을 통과시킨다(W2 파일럿 실측). [`score`] 가 그런 명령 조각을 `other_bash` 로 센다.
//! - [`score`]: 실행 기록에서 실행별 지표(`runs.tsv`)와 과제별 반복 평균(`<지표>.<조건>.tsv`, `hapax-eval paired`
//!   입력)을 낸다. ANSWER 경로가 판정 풀 밖이면 `unjudged.tsv`(`pool --extra` 입력)에 적고 그 지표는 쓰지 않는다.
//!   계획(과제 × 반복 × 두 조건)이 다 차지 않았거나 조건이 섞였어도 지표 파일을 쓰지 않는다. b-mcp 의 검색 질의는
//!   `queries.tsv` 와 집계(호출 수·낱말 수·문장형 비율, [`sentence_form`])로 낸다. 도구 결과 글의 크기(도구별
//!   바이트)와 b-mcp 검색 결과 안에서 관련 노트가 나온 순위([`search_hit_paths`])도 실행마다 잰다.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use hapax_cli::query::MAX_K;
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
pub enum Tools {
    /// Read·Grep·Glob
    #[serde(rename = "a")]
    A,
    /// W2 파일럿 B: A + Bash 로 `vault-search` 하나. 파일럿 기록의 `"b"` 도 이것으로 읽는다(그때 B 는 이것 하나였다).
    #[serde(rename = "b-bash", alias = "b")]
    #[value(name = "b-bash")]
    BBash,
    /// 본실험 B(결정 021): A + `hapax mcp` 의 `search` 하나(`mcp__hapax__search`)
    #[serde(rename = "b-mcp")]
    #[value(name = "b-mcp")]
    BMcp,
    /// W4 결과 크기 팔(결정 025): b-mcp 와 같고 서버의 hit 수 상한이 [`MCP_K10_MAX_K`] 다(`hapax mcp --max-k`).
    /// 상한이 다른 팔(예: `b-mcp-k5`)은 변형 하나를 더하고 [`Tools::name`]·[`Tools::mcp_max_k`] 에 한 줄씩 넣는다
    /// (나머지 MCP 갈래는 컴파일러가 짚는다).
    #[serde(rename = "b-mcp-k10")]
    #[value(name = "b-mcp-k10")]
    BMcpK10,
}

impl Tools {
    /// 조건 이름. 실행 id(`<qid>.r<n>.<이름>`)·지표 파일(`<지표>.<이름>.tsv`)·요약에 그대로 남는다.
    pub fn name(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::BBash => "b-bash",
            Self::BMcp => "b-mcp",
            Self::BMcpK10 => "b-mcp-k10",
        }
    }

    /// 조건마다 다른 플래그. MCP 조건은 여기에 `--mcp-config <출력 폴더>/<`[`Tools::mcp_config_file`]`>` 이 붙는다.
    pub fn args(self) -> &'static [&'static str] {
        match self {
            Self::A => &["--tools", "Read,Grep,Glob"],
            Self::BBash => &[
                "--tools",
                "Read,Grep,Glob,Bash",
                "--allowedTools",
                "Bash(vault-search:*)",
            ],
            Self::BMcp | Self::BMcpK10 => {
                &["--tools", "Read,Grep,Glob", "--allowedTools", MCP_TOOL]
            }
        }
    }

    /// `hapax mcp` 검색 서버를 쓰는 조건(b-mcp 와 그 결과 크기 팔).
    pub fn uses_mcp(self) -> bool {
        match self {
            Self::A | Self::BBash => false,
            Self::BMcp | Self::BMcpK10 => true,
        }
    }

    /// MCP 조건의 서버 hit 수 상한(`hapax mcp --max-k`). b-mcp 와 MCP 가 아닌 조건은 None(상한 없음 — b-mcp 서버는
    /// `--max-k 50` 으로 띄운다).
    pub fn mcp_max_k(self) -> Option<usize> {
        match self {
            Self::A | Self::BBash | Self::BMcp => None,
            Self::BMcpK10 => Some(MCP_K10_MAX_K),
        }
    }

    /// MCP 조건의 `--mcp-config` 파일 이름(출력 폴더 안). b-mcp 는 처음부터 쓰던 [`MCP_CONFIG_FILE`], 다른 MCP 조건은
    /// `mcp.<조건>.json` 이다(한 출력 폴더에서 두 MCP 조건을 돌려도 겹치지 않게). MCP 가 아니면 None.
    pub fn mcp_config_file(self) -> Option<String> {
        match self {
            Self::A | Self::BBash => None,
            Self::BMcp => Some(MCP_CONFIG_FILE.to_owned()),
            Self::BMcpK10 => Some(format!("mcp.{}.json", self.name())),
        }
    }

    /// init 줄의 도구 목록이 정확히 이것이어야 한다(이름순). 하나라도 더 있거나(예: 도구를 미뤄 두는 `ToolSearch`)
    /// 모자라면 격리 확인 실패다.
    pub fn expected_tools(self) -> &'static [&'static str] {
        match self {
            Self::A => &["Glob", "Grep", "Read"],
            Self::BBash => &["Bash", "Glob", "Grep", "Read"],
            Self::BMcp | Self::BMcpK10 => &["Glob", "Grep", "Read", MCP_TOOL],
        }
    }
}

/// b-mcp 의 MCP 서버 이름(`--mcp-config` 의 `mcpServers` 키). init 줄의 `mcp_servers` 에 이 이름 하나만 `connected`
/// 여야 한다.
pub const MCP_SERVER: &str = "hapax";
/// Claude Code 에서 보이는 b-mcp 검색 도구 이름(`mcp__<서버>__<도구>`).
pub const MCP_TOOL: &str = "mcp__hapax__search";
/// b-mcp 의 `--mcp-config` 파일 이름(출력 폴더 안). 조건 기록의 플래그에는 이 이름으로 적는다. 다른 MCP 조건의
/// 이름은 [`Tools::mcp_config_file`].
pub const MCP_CONFIG_FILE: &str = "mcp.json";
/// b-mcp-k10 의 서버 hit 수 상한(`hapax mcp --max-k`, 결정 025).
pub const MCP_K10_MAX_K: usize = 10;

/// 두 조건 공통 `--settings` 값.
/// - 설정 파일을 하나도 읽지 않아도(`--setting-sources ""`) 자동 메모리는 켜져 `memory_paths.auto` 가 init 에 나오고
///   맥락이 약 800 토큰 는다. `autoMemoryEnabled` 로 끈다(결정 021 실측).
/// - 내장 플러그인 `cc-plugin-easel` 은 실행마다 켜지기도 하고 안 켜지기도 했다(2.1.341 스모크 4회 중 2회, 켜지면 첫
///   맥락 +40 토큰). `enabledPlugins` 로 끈다. 2.1.340 에서 이 칸을 `true` 로 주면 init 플러그인에 나오고(1/1) `false`
///   로 주면 안 나왔다(2/2). 도구·스킬·에이전트 목록은 셋 다 같았다(PR #16 리뷰 반영 실측, 2026-12-10).
pub const AGENT_SETTINGS: &str =
    r#"{"autoMemoryEnabled":false,"enabledPlugins":{"cc-plugin-easel@builtin":false}}"#;

/// 조건 공통 플래그(결정 021). 사용자·프로젝트 설정 파일을 읽지 않고(`--setting-sources ""`), 자동 메모리를 끄고
/// (`--settings`), `--mcp-config` 로 준 서버만 띄운다(`--strict-mcp-config` — a·b-bash 는 서버 없이 뜬다). 생각 수준을
/// 못 박는다. `--restricted` 는 파일 도구를 작업 폴더 안으로 묶고, `--permission-mode dontAsk` 는 허용하지 않은 호출을
/// 묻지 않고 거절한다. 단 b-bash 에서 작업 폴더 안의 읽기 전용 셸 명령은 허용 규칙과 따로 통과한다(모듈 설명).
/// 출력은 턴마다 사용량과 도구 호출이 남는 stream-json 이다.
///
/// `--safe-mode` 는 빼었다: `--mcp-config` 서버까지 꺼서 init 의 `mcp_servers` 가 `[]` 였다(2026-12-10,
/// Claude Code 2.1.340). 이 조합의 맥락 크기는 safe-mode 와 같았다(4,088 대 4,087 토큰. 실제 과제 프롬프트·Haiku 로
/// 다시 재면 5,832 대 5,832 토큰, init 차이는 `agents` 의 `statusline-setup` 하나 — PR #16 리뷰 반영).
pub const AGENT_FLAGS: [&str; 15] = [
    "-p",
    "--restricted",
    "--settings",
    AGENT_SETTINGS,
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

/// 자식 `claude` 에 늘 넣는 환경 값(부모 환경과 무관). `DISABLE_AUTOUPDATER` 는 [`set_child_env`] 가 판정자에게도
/// 넣는다. `ENABLE_TOOL_SEARCH=false` 는 MCP 도구를 `ToolSearch` 뒤로 미루지 않게 한다 — `--tools` 로 좁히면
/// 2.1.340 은 이것 없이도 미루지 않았지만, 판이 바뀌어도 같은 조건이게 명시한다(결정 021 "실제 연결 확인").
/// `CLAUDE_CODE_DISABLE_CLAUDE_MDS=1` 은 트리 안 `CLAUDE.md` 를 Claude Code 가 지시로 싣지 않게 한다. 내보낸 트리에도
/// 하위 폴더 `CLAUDE.md` 가 있다. 2.1.340 합성 트리 카나리에서는 이것 없이도 그 폴더 노트를 읽을 때 싣지 않았고,
/// 넣어도 init·첫 맥락이 같았다(5,947 대 5,947 토큰) — 판이 바뀌어도 같은 조건이게 명시한다(PR #16 리뷰 반영 실측).
pub const AGENT_ENV: [(&str, &str); 3] = [
    ("DISABLE_AUTOUPDATER", "1"),
    ("ENABLE_TOOL_SEARCH", "false"),
    ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"),
];

/// 조건 기록의 [`RunLog::env_set`] 값(`이름=값`).
pub fn agent_env_label() -> Vec<String> {
    AGENT_ENV
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect()
}

/// 두 조건 공통 지시(사전 등록 문구 그대로).
pub const INSTRUCTION: &str = "이 폴더는 한 사람의 마크다운 노트다. 다음 질문에 답하는 노트를 찾아라. 가장 맞는 것부터 최대 3개를 골라, 마지막 줄에 `ANSWER: 경로 | 경로 | 경로` 로 적어라. 경로는 이 폴더 기준 상대 경로다.";
/// b-bash 에만 붙는 한 줄(W2 파일럿 사전 등록 문구 그대로).
pub const SEARCH_NOTE: &str = "이 폴더를 색인한 검색 도구가 있다. Bash 로 `vault-search <질의>` 를 치면 상위 10개를 보여 준다(`-k 20` 으로 늘린다). Bash 로는 이 명령만 쓸 수 있다.";
/// b-mcp 에만 붙는 한 줄. 파일럿 B 의 안내와 같은 꼴로 도구가 있다는 것과 기본 개수만 알린다(개수는 상한 없는
/// `--max-k 50` 서버의 기본 k `hapax_cli::query::DEFAULT_K`, 시험이 대조한다. 인자 없이 띄운 `hapax mcp` 의 기본은
/// `hapax_cli::mcp::DEFAULT_MAX_K`(10)다). 도구 설명은 서버가 낸다(hapax-cli README).
pub const MCP_SEARCH_NOTE: &str = "이 폴더를 색인한 검색 도구가 있다. `mcp__hapax__search` 도구에 질의를 주면 상위 20개를 보여 준다(`k` 로 바꾼다).";

/// MCP 조건의 검색 안내 한 줄. 상한이 없으면(b-mcp) [`MCP_SEARCH_NOTE`] 그대로다. 상한 N 이 있으면 같은 꼴에 보이는
/// 기본 개수를 서버와 같은 min(`DEFAULT_K`, N)으로 하고 "최대 N" 을 더한다.
pub fn mcp_search_note(max_k: Option<usize>) -> String {
    match max_k {
        None => MCP_SEARCH_NOTE.to_owned(),
        Some(max_k) => format!(
            "이 폴더를 색인한 검색 도구가 있다. `{MCP_TOOL}` 도구에 질의를 주면 상위 {}개를 보여 준다(`k` 로 바꾼다, 최대 {max_k}).",
            hapax_cli::query::DEFAULT_K.min(max_k)
        ),
    }
}

pub fn prompt(tools: Tools, need: &str) -> String {
    let mut text = INSTRUCTION.to_owned();
    match tools {
        Tools::A => {}
        Tools::BBash => {
            text.push('\n');
            text.push_str(SEARCH_NOTE);
        }
        Tools::BMcp | Tools::BMcpK10 => {
            text.push('\n');
            text.push_str(&mcp_search_note(tools.mcp_max_k()));
        }
    }
    text.push_str("\n\n질문: ");
    text.push_str(need.trim());
    text
}

/// 사람이 읽는 플래그 꼴(빈 인자는 `""`, JSON 은 작은따옴표로 감싼다). MCP 조건의 `--mcp-config` 는 출력 폴더 안의
/// 파일 이름([`Tools::mcp_config_file`])으로 적는다 — 실제로는 절대 경로를 넘긴다.
pub fn flags_label(tools: Tools) -> String {
    let config = tools.mcp_config_file();
    let mcp = config
        .as_deref()
        .into_iter()
        .flat_map(|file| ["--mcp-config", file]);
    AGENT_FLAGS
        .iter()
        .chain(tools.args())
        .copied()
        .chain(mcp)
        .map(|arg| {
            if arg.is_empty() {
                "\"\"".to_owned()
            } else if arg.contains(['"', '{']) {
                format!("'{arg}'")
            } else if arg.contains(['(', ')', '*', ' ']) {
                format!("\"{arg}\"")
            } else {
                arg.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn short_sha(bytes: &[u8]) -> String {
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

/// 실행 하나의 조건과 결과(`<id>.meta.json`). 실패한 시도는 `problem`·`failure_kind` 를 채워
/// `<id>.failed-<n>.meta.json` 으로 남는다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunLog {
    pub id: String,
    pub qid: String,
    pub rep: usize,
    pub tools: Tools,
    /// `--model` 값(별칭). 실제 모델 ID 는 [`RunLog::actual_model`]·[`RunLog::result_models`] 다.
    pub model: String,
    pub flags: String,
    /// 프롬프트 sha256 앞 16자.
    pub prompt: String,
    pub cli_version: String,
    /// 작업 폴더 트리 지문.
    pub tree: String,
    /// 검색 도구 조건. b-bash 는 `vault-search` 실행 파일 sha256 과 색인 조건, b-mcp 는 `hapax` 바이너리·팔·분석
    /// fingerprint·색인 파일·`--mcp-config` 의 지문([`crate::ab_mcp::McpSetup::condition`]). a 는 빈 칸.
    #[serde(default)]
    pub search: String,
    /// 자식 환경에서 지운 변수 이름(첫 파일럿 기록. 그 뒤로는 [`RunLog::env_passed`] 만 쓴다).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_removed: Vec<String>,
    /// 부모 환경에서 넘긴 변수 이름(이 밖은 다 지웠다).
    #[serde(default)]
    pub env_passed: Vec<String>,
    /// 넘긴 변수의 값(기록만 한다 — PATH 같은 값은 셸마다 달라 조건 대조에는 넣지 않는다). 옛 기록에는 없다.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env_values: BTreeMap<String, String>,
    /// 늘 넣은 환경 값([`AGENT_ENV`], `이름=값`). 옛 기록에는 없다(그때는 `DISABLE_AUTOUPDATER=1` 하나였다).
    #[serde(default)]
    pub env_set: Vec<String>,
    /// 셸 시작 파일을 어떻게 다뤘나. 빈 칸 = 홈의 시작 파일을 그대로 읽었다(W2 파일럿),
    /// [`EMPTY_ZDOTDIR`] = 빈 `ZDOTDIR` 을 줬다.
    #[serde(default)]
    pub shell_startup: String,
    /// 실행 하나의 제한 시간(초). 첫 파일럿 기록에는 없다(0).
    #[serde(default)]
    pub timeout_secs: u64,
    /// 동시 실행 수와 순서 시드(기록만 한다). 옛 기록에는 없다(0).
    #[serde(default)]
    pub jobs: usize,
    #[serde(default)]
    pub seed: u64,
    /// 띄운 claude 실행 파일. 지금은 출력 폴더에 복사한 `bin/claude`([`copy_claude`]), 옛 기록은 판 파일 경로다.
    #[serde(default)]
    pub claude_path: String,
    /// 띄운 claude 실행 파일의 sha256. 이어 갈 때 다르면 멈춘다. 옛 기록에는 없다(빈 칸).
    #[serde(default)]
    pub claude_sha256: String,
    /// 복사해 온 원래 판 파일(기록만 한다).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub claude_source: String,
    /// init 줄의 실제 모델(init 이 없으면 빈 칸).
    pub actual_model: String,
    /// 결과 줄 `modelUsage` 의 모델 ID(이름순). 결과 줄이 없으면 비어 있다.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub result_models: Vec<String>,
    /// init 줄 구성(도구·MCP·플러그인·스킬·슬래시 명령·에이전트·출력 형식 등)의 sha256 앞 16자. 조건 대조에는
    /// 넣지 않는다 — Claude Code 쪽 설정으로 실행마다 달라질 수 있어서 채점 때 갈래 수를 센다.
    #[serde(default)]
    pub init_profile: String,
    /// init 줄의 플러그인 이름.
    #[serde(default)]
    pub plugins: Vec<String>,
    /// init 줄의 `agents`(기록만 한다. 결정 021: safe-mode 와 남는 차이는 `statusline-setup` 하나이고, Agent
    /// 도구가 없어 쓸 수 없다).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    /// b-mcp 검색 서버의 기록(바이너리 경로·sha256·팔·분석 fingerprint·색인 지문).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpRecord>,
    pub timed_out: bool,
    pub exit: Option<i32>,
    pub wall_secs: f64,
    pub started_unix: u64,
    #[serde(default)]
    pub problem: String,
    /// 실패한 시도의 원인 갈래([`FailureKind::as_str`]). 이 칸이 없던 옛 실패 기록은 [`failure_kind`] 가 `problem`
    /// 문구로 가른다.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub failure_kind: String,
}

impl RunLog {
    /// 조건 칸 가운데 `other` 와 다른 것의 이름(같으면 빈 목록).
    fn condition_differences(&self, other: &Self) -> Vec<&'static str> {
        [
            ("모델", self.model == other.model),
            ("플래그", self.flags == other.flags),
            ("프롬프트", self.prompt == other.prompt),
            ("CLI 판", self.cli_version == other.cli_version),
            (
                "claude 실행 파일",
                self.claude_sha256 == other.claude_sha256,
            ),
            ("트리", self.tree == other.tree),
            ("검색 도구", self.search == other.search),
            ("넘긴 환경", self.env_passed == other.env_passed),
            ("고정 환경", self.env_set == other.env_set),
            ("셸 시작 파일", self.shell_startup == other.shell_startup),
            ("제한 시간", self.timeout_secs == other.timeout_secs),
        ]
        .into_iter()
        .filter_map(|(name, same)| (!same).then_some(name))
        .collect()
    }
}

/// b-mcp 검색 서버의 기록([`RunLog::mcp`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRecord {
    /// 띄운 서버 실행 파일(출력 폴더 `bin/hapax` 로 복사한 것)과 그 sha256.
    pub binary: String,
    pub binary_sha256: String,
    /// 복사해 온 원래 파일.
    pub source: String,
    /// `hapax mcp --arm` 값(CLI 기본값 m-mixed 를 명시한다).
    pub arm: String,
    /// 색인 manifest 의 분석 fingerprint.
    pub analysis: String,
    /// `hapax mcp --refresh` 값. 색인은 실행 전에 한 번 만들고 실행 중에는 고치지 않는다(`never`).
    pub refresh: String,
    /// 서버가 쓰는 말뭉치 이름(실행 전용 설정 폴더 안).
    pub corpus: String,
    pub docs: u64,
    pub index_sha256: String,
    pub manifest_sha256: String,
    /// `--mcp-config` 파일의 sha256.
    pub config_sha256: String,
    /// `hapax mcp --max-k` 값(서버의 hit 수 상한, [`Tools::mcp_max_k`]). 상한 없이(`--max-k 50`) 띄운 b-mcp 와 옛
    /// 기록에는 없다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_k: Option<usize>,
    /// 실행 전 사전 확인에서 본 자르기([`CutCheck`]). 상한 없는 조건과 옛 기록에는 없다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut_check: Option<CutCheck>,
}

/// 상한 조건의 사전 확인에서 본 자르기([`crate::ab_mcp::McpSetup::preflight`]): 같은 질의를 `k` =
/// `hapax_cli::query::MAX_K` 로 상한 없이(`--max-k 50`) 띄운 서버와 상한 서버에 물은 hit 수.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutCheck {
    pub query: String,
    pub uncapped_hits: usize,
    pub capped_hits: usize,
    /// 상한 없는 hit 가 상한을 넘어 자르기를 실제로 시험했나. false 면 "자르기를 시험하지 못했다"(실행은 멈추지
    /// 않는다).
    pub tested: bool,
}

/// 실패한 시도의 원인 갈래. 다시 돌지(`retry`) 바로 멈출지가 갈래로 정해진다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// 멈춤 신호로 끊었거나, 조건 기록 없이 출력만 남은 시도(`kill -9` 등). 에이전트·API 의 실패가 아니다.
    Interrupted,
    /// 응답(assistant 턴)이 한 번도 없었다(시간 초과 포함).
    NoResponse,
    /// 결과 줄이 없다.
    NoResult,
    /// 오류 결과인데 서버 쪽(5xx·529)이거나 상태가 없다.
    ErrorResult,
    /// 한도(429). 다시 돌아도 같다.
    RateLimit,
    /// 그 밖의 4xx(인증·잘못된 요청·없는 모델). 다시 돌아도 같다.
    ClientError,
    /// init 줄이 조건과 다르다.
    Isolation,
    /// 실제 모델이 이 폴더의 실행과 다르다.
    ModelMismatch,
    /// 실행 뒤 작업 폴더나 MCP 검색 색인이 바뀌었다.
    Changed,
}

impl FailureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interrupted => "interrupted",
            Self::NoResponse => "no_response",
            Self::NoResult => "no_result",
            Self::ErrorResult => "error_result",
            Self::RateLimit => "rate_limit",
            Self::ClientError => "client_error",
            Self::Isolation => "isolation",
            Self::ModelMismatch => "model_mismatch",
            Self::Changed => "changed",
        }
    }

    /// 다시 돌 만한가(일시적인 기반 실패).
    pub fn retry(self) -> bool {
        matches!(self, Self::NoResponse | Self::NoResult | Self::ErrorResult)
    }
}

/// 실패 기록의 원인 갈래. 칸이 없던 옛 기록은 `problem` 문구의 머리로 가른다(모르면 `other`).
pub fn failure_kind(log: &RunLog) -> &str {
    if !log.failure_kind.is_empty() {
        return &log.failure_kind;
    }
    let problem = log.problem.as_str();
    [
        ("끊긴 실행", FailureKind::Interrupted),
        ("멈춤 신호", FailureKind::Interrupted),
        ("응답 없음", FailureKind::NoResponse),
        ("결과 줄이 없다", FailureKind::NoResult),
        ("오류 결과", FailureKind::ErrorResult),
        ("격리 확인 실패", FailureKind::Isolation),
        ("실제 모델", FailureKind::ModelMismatch),
    ]
    .into_iter()
    .find(|(head, _)| problem.starts_with(head))
    .map_or("other", |(_, kind)| kind.as_str())
}

/// 결과 줄의 `api_error_status` 로 오류 결과를 가른다.
fn error_result_kind(status: &Value) -> FailureKind {
    match status.as_u64() {
        Some(429) => FailureKind::RateLimit,
        Some(code) if (400..500).contains(&code) => FailureKind::ClientError,
        _ => FailureKind::ErrorResult,
    }
}

/// b-bash 조건의 검색 도구(`vault-search`) 준비물.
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
/// b-bash 는 PATH 맨 앞에 검색 도구 폴더를 두고 검색 환경을 더한다. 판정자도 이것을 쓴다(에이전트 실행은
/// [`set_agent_env`]).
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

/// 에이전트 실행(과 그 판 확인)의 자식 환경: [`set_child_env`] 에 [`AGENT_ENV`] 를 더한다.
pub(crate) fn set_agent_env(
    command: &mut Command,
    pass: &[(String, String)],
    search: Option<&SearchSetup>,
    zdotdir: Option<&Path>,
) -> Result<()> {
    set_child_env(command, pass, search, zdotdir)?;
    for (name, value) in AGENT_ENV {
        command.env(name, value);
    }
    Ok(())
}

/// b-bash 조건 환경으로 `vault-search` 를 한 번 불러 본다(실험 앞뒤로 도구가 도는지 확인).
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

/// `claude` 판 파일을 출력 폴더 `bin/claude` 로 복사해 그 경로와 sha256 을 돌려준다(`source` 는 [`pin_claude`] 로 푼
/// 판 파일). 판 폴더는 최근 몇 판만 남으므로(다른 세션의 업데이트가 옛 판을 지운다), 며칠 걸리는 실험을 같은 바이트로
/// 이으려고 복사본을 쓴다(PR #16 리뷰). 이미 있으면 바이트가 같아야 한다 — 다르면 멈춘다. 그 폴더를 잇는 길은
/// `--claude <out>/bin/claude` 다.
pub fn copy_claude(out: &Path, source: &Path) -> Result<(PathBuf, String)> {
    let bin_dir = out.join("bin");
    fs::create_dir_all(&bin_dir)?;
    let target = bin_dir.join("claude");
    let source_sha = crate::ab_mcp::sha256_file(source)?;
    if target.exists() {
        // 복사본 그 자체를 받았으면(`--claude <out>/bin/claude`) 이미 같다.
        if fs::canonicalize(&target)? != fs::canonicalize(source)? {
            let existing = crate::ab_mcp::sha256_file(&target)?;
            ensure!(
                existing == source_sha,
                "{} (sha256 {}) 가 --claude {} (sha256 {}) 와 다르다 — 이 폴더를 이어 가려면 --claude {} 를 준다",
                target.display(),
                &existing[..16],
                source.display(),
                &source_sha[..16],
                target.display()
            );
        }
    } else {
        // 다른 프로세스(`cp`)가 쓴다: 이 프로세스가 쓰기 fd 를 여는 동안 다른 스레드가 자식을 띄우면 그 자식이 fd 를
        // 물려받아, 곧바로 이 파일을 띄울 때 ETXTBSY 가 날 수 있다.
        let partial = bin_dir.join("claude.partial");
        let status = Command::new("cp")
            .arg("--")
            .arg(source)
            .arg(&partial)
            .stdin(Stdio::null())
            .status()
            .context("cp 를 띄우지 못했다")?;
        ensure!(
            status.success(),
            "{} 를 복사하지 못했다({status})",
            source.display()
        );
        ensure!(
            crate::ab_mcp::sha256_file(&partial)? == source_sha,
            "{} 복사본의 sha256 이 원본과 다르다(복사 중에 바뀌었다)",
            source.display()
        );
        fs::rename(&partial, &target)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&target)?.permissions().mode();
        if mode & 0o755 != 0o755 {
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok((fs::canonicalize(&target)?, source_sha))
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

/// 한 출력 폴더에 `ab-run` 하나만 돌게 하는 잠금: `<out>/ab-run.lock` 에 배타 `flock`(내용은 잡은 pid, 안내용).
/// 프로세스가 어떻게 끝나든 커널이 풀어 주므로 남은 잠금을 치우거나 pid 재사용을 따질 일이 없다. 파일은 지우지
/// 않는다(지우면 열어 둔 다른 프로세스가 지운 파일을 잠그는 경쟁이 생긴다). 둘이 같은 폴더에 돌면 서로의 도는
/// 실행을 "끊긴 실행"으로 옮겨 기록이 엉킨다(리뷰 재현).
pub struct OutLock {
    file: fs::File,
    out: PathBuf,
}

impl OutLock {
    /// 잡는다. `out` 은 있는 폴더여야 한다.
    pub fn acquire(out: &Path) -> Result<Self> {
        let path = out.join("ab-run.lock");
        let mut file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("{} 를 열지 못했다", path.display()))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                let holder = fs::read_to_string(&path).unwrap_or_default();
                bail!(
                    "다른 ab-run(pid {}) 이 {} 에서 돌고 있다 — 끝난 뒤 다시 띄워라",
                    holder.trim(),
                    out.display()
                );
            }
            Err(fs::TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("{} 를 잠그지 못했다", path.display()));
            }
        }
        file.set_len(0)?;
        writeln!(file, "{}", std::process::id())?;
        Ok(Self {
            file,
            out: fs::canonicalize(out)?,
        })
    }
}

/// 놓을 때 잠금을 명시적으로 푼다. 닫기만 하면 다른 스레드가 fork 해 아직 exec 하지 않은 자식이 쥔 fd 사본 때문에
/// 잠금이 잠깐 남아, 같은 프로세스가 곧바로 다시 잡지 못한다(병렬 시험에서 관측). `flock` 의 `LOCK_UN` 은 사본이 있어도
/// 푼다. 실제 `ab-run` 은 잠금을 한 번 잡고 끝날 때 놓으므로 동작이 바뀌지 않는다.
impl Drop for OutLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// 멈춤 신호·시간 초과 때 자식 그룹에 SIGTERM 을 보낸 뒤 SIGKILL 까지 기다리는 시간. Claude Code 는 Bash 명령을 따로
/// 세션에 띄우므로(2.1.340, PR #5 리뷰 관측) 그룹 SIGKILL 이 그 명령에 닿지 않는다. SIGTERM 을 먼저 보내 `claude` 가
/// 제 자식을 정리할 틈을 준다.
pub const STOP_GRACE: Duration = Duration::from_millis(1500);

/// 자식과 그 프로세스 그룹(ripgrep·`vault-search`·MCP 서버 등)을 끝내고 거둔다: 그룹에 SIGTERM → 우두머리가 끝나기를
/// [`STOP_GRACE`] 까지 기다림 → 그룹에 SIGKILL(남은 것) → 거두기. 자식은 자기 프로세스 그룹의 우두머리로 띄웠다.
fn stop_group(child: &mut std::process::Child) -> Option<std::process::ExitStatus> {
    #[cfg(unix)]
    {
        let pid = i32::try_from(child.id()).ok();
        if let Some(pid) = pid {
            // SAFETY: 이 실행이 띄운 프로세스 그룹(-pid)에만 신호를 보낸다.
            unsafe {
                libc::kill(-pid, libc::SIGTERM);
            }
        }
        let deadline = Instant::now() + STOP_GRACE;
        let mut status = None;
        while Instant::now() < deadline {
            if let Ok(Some(done)) = child.try_wait() {
                status = Some(done);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if let Some(pid) = pid {
            // 그룹에 남은 것이 있으면 pgid 가 살아 있어 그 번호는 다시 쓰이지 않는다. 없으면 ESRCH 로 끝난다.
            // SAFETY: 위와 같다.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        if status.is_some() {
            return status;
        }
    }
    let _ = child.kill();
    child.wait().ok()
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
    /// `--model` 값(haiku·sonnet·opus 별칭).
    pub model: &'a str,
    pub claude: &'a str,
    pub timeout: Duration,
    pub jobs: usize,
    /// 실행 하나의 총 시도 수(결과 없는 시도를 포함해서. 2 면 다시 한 번 돈다).
    pub attempts: usize,
    /// 출력 폴더. 상대 경로면 만든 뒤 절대 경로로 바꿔 쓴다(자식의 `ZDOTDIR` 이 트리 기준으로 풀리지 않게).
    pub out: &'a Path,
    /// b-bash 를 돌리면 필요하다.
    pub search: Option<&'a SearchSetup>,
    /// MCP 조건(b-mcp·b-mcp-k10)마다 하나씩 준비한 서버([`crate::ab_mcp::McpSetup::tools`] 로 고른다). 그 조건을
    /// 돌리면 필요하다.
    pub mcp: &'a [crate::ab_mcp::McpSetup],
    /// 자식에 넘길 부모 환경(보통 [`inherited_env_to_pass`]). 이 밖은 지운다.
    pub env_pass: &'a [(String, String)],
    /// 멈춤 신호를 받았는지(보통 [`STOP_SIGNAL`]). 서면 도는 실행을 그룹째 끝내고 새 실행·새 시도를 띄우지 않는다.
    pub signal: Option<&'a AtomicBool>,
    /// 부르는 쪽이 이미 잡은 출력 폴더 잠금(검색 도구 준비 전에 잡으려고). 없으면 [`run`] 이 잡는다.
    pub lock: Option<&'a OutLock>,
}

impl<'a> RunOptions<'a> {
    fn signalled(&self) -> bool {
        self.signal.is_some_and(|flag| flag.load(Ordering::SeqCst))
    }

    /// 이 MCP 조건의 서버 준비.
    fn mcp_for(&self, tools: Tools) -> Option<&'a crate::ab_mcp::McpSetup> {
        self.mcp.iter().find(|setup| setup.tools == tools)
    }
}

/// `ab-run` 이 멈춤 신호(SIGINT·SIGTERM·SIGHUP)를 받았는지. [`install_stop_signals`] 의 처리기가 세운다.
pub static STOP_SIGNAL: AtomicBool = AtomicBool::new(false);
/// 받은 멈춤 신호 번호(없으면 0).
static STOP_SIGNAL_NUMBER: AtomicI32 = AtomicI32::new(0);

/// 받은 멈춤 신호 번호. `ab-run` 은 이 신호로 멈췄으면 종료 코드 128 + 번호(SIGINT 130·SIGTERM 143·SIGHUP 129)로 끝난다.
pub fn stop_signal() -> Option<i32> {
    Some(STOP_SIGNAL_NUMBER.load(Ordering::SeqCst)).filter(|&n| n != 0)
}

/// 멈춤 신호로 끊었다는 표지. 일꾼은 이것을 오류로 세지 않는다(그 시도는 [`FailureKind::Interrupted`] 로 남는다).
#[derive(Debug)]
pub struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("멈춤 신호를 받았다")
    }
}

impl std::error::Error for Stopped {}

fn is_stopped(error: &anyhow::Error) -> bool {
    error.downcast_ref::<Stopped>().is_some()
}

/// 다른 일꾼이 멈춰서(그 오류는 그 일꾼이 남겼다) 새 시도를 띄우지 않고 물러났다는 표지. 오류로 세지 않는다.
#[derive(Debug)]
pub struct Halted;

impl std::fmt::Display for Halted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("다른 일꾼이 멈춰 새 시도를 띄우지 않았다")
    }
}

impl std::error::Error for Halted {}

fn is_halted(error: &anyhow::Error) -> bool {
    error.downcast_ref::<Halted>().is_some()
}

fn signal_label() -> String {
    match stop_signal() {
        #[cfg(unix)]
        Some(libc::SIGINT) => "멈춤 신호(SIGINT)".to_owned(),
        #[cfg(unix)]
        Some(libc::SIGTERM) => "멈춤 신호(SIGTERM)".to_owned(),
        #[cfg(unix)]
        Some(libc::SIGHUP) => "멈춤 신호(SIGHUP)".to_owned(),
        Some(n) => format!("멈춤 신호({n})"),
        None => "멈춤 신호".to_owned(),
    }
}

/// SIGINT·SIGTERM·SIGHUP 에 [`STOP_SIGNAL`] 을 세우는 처리기를 건다. 대기 루프가 그것을 보고 도는 실행을 그룹째
/// 끝낸 뒤 멈추므로, 터미널 Ctrl-C 나 창 닫기에 자식 `claude` 가 고아로 남지 않는다(자식은 시간 초과 때 그룹째
/// 끝내려고 따로 프로세스 그룹에 띄워서 터미널 신호를 직접 받지 않는다). 두 번째 같은 신호는 기본 동작(바로 끝남)이다.
///
/// 물려받은 무시(SIG_IGN — `nohup` 의 SIGHUP 등)는 덮지 않고 그대로 둔다. 그대로 둔 신호를 돌려준다.
#[cfg(unix)]
pub fn install_stop_signals() -> Result<Vec<i32>> {
    extern "C" fn on_signal(signal: libc::c_int) {
        STOP_SIGNAL_NUMBER.store(signal, Ordering::SeqCst);
        STOP_SIGNAL.store(true, Ordering::SeqCst);
    }
    let mut ignored = Vec::new();
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: 지금 처리를 읽기만 한다. 구조체는 0 으로 채운다.
        let previous = unsafe {
            let mut previous: libc::sigaction = std::mem::zeroed();
            let rc = libc::sigaction(signal, std::ptr::null(), &mut previous);
            ensure!(
                rc == 0,
                "신호 처리를 읽지 못했다: {}",
                std::io::Error::last_os_error()
            );
            previous
        };
        if previous.sa_sigaction == libc::SIG_IGN {
            ignored.push(signal);
            continue;
        }
        // SAFETY: 처리기는 원자 변수 둘만 바꾼다(신호 처리기 안에서 해도 되는 일). 구조체는 0 으로 채운 뒤 필요한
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
    Ok(ignored)
}

#[cfg(not(unix))]
pub fn install_stop_signals() -> Result<Vec<i32>> {
    Ok(Vec::new())
}

#[derive(Debug, Serialize)]
pub struct RunSummary {
    pub planned: usize,
    pub skipped: usize,
    pub ran: usize,
    pub timed_out: usize,
    /// 다시 돈(또는 멈춘) 실패 시도 수. 끊긴 시도(`interrupted`)는 따로 센다.
    pub failed_attempts: usize,
    /// 멈춤 신호나 `kill -9` 로 끊긴 시도 수(이번 실행에서 옮긴 것).
    pub interrupted: usize,
    pub cli_version: String,
    /// 띄운 claude(출력 폴더 `bin/claude`)와 그 sha256, 복사해 온 판 파일.
    pub claude_path: String,
    pub claude_sha256: String,
    pub claude_source: String,
    pub actual_model: String,
    pub env_passed: Vec<String>,
    pub env_set: Vec<String>,
}

/// stream-json 한 실행을 읽은 것.
#[derive(Debug, Default)]
pub struct Transcript {
    pub init: Option<Value>,
    pub result: Option<Value>,
    /// API 응답(메시지 id)마다 마지막으로 본 usage, 나온 순서. 합성 메시지는 넣지 않는다.
    pub turns: Vec<(String, Value)>,
    /// Claude Code 가 API 응답 없이 만든 합성 assistant 메시지(`model: "<synthetic>"`, 한도·API 오류 안내 등)의 수.
    /// 응답으로 세지 않는다(PR #5 리뷰: 합성 메시지 하나로 "응답 있음"이 되어 다시 돌지 않았다).
    pub synthetic: usize,
    /// tool_use 블록 (id, 이름, 입력). id 로 중복을 없앤다.
    pub tool_uses: Vec<(String, String, Value)>,
    /// tool_result 의 tool_use_id → 오류 여부.
    pub tool_results: HashMap<String, bool>,
    /// tool_result 의 tool_use_id → 도구 이름·결과 글 크기·검색 hit([`ToolOutput`]).
    pub tool_outputs: HashMap<String, ToolOutput>,
}

/// 도구 결과 하나.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ToolOutput {
    /// 결과를 낳은 tool_use 의 도구 이름(그보다 앞서 본 tool_use 가 없으면 빈 글).
    pub name: String,
    /// 결과 글(`content`)의 UTF-8 바이트 수([`content_bytes`]). 오류 결과도 센다.
    pub bytes: usize,
    /// 검색 도구([`MCP_TOOL`]) 결과의 hit 경로(나온 순서, [`search_hit_paths`]). 검색이 아니거나 오류 결과면 비어 있다.
    pub hits: Vec<String>,
}

/// tool_result `content` 의 text 블록 글. 문자열이면 그 글 하나, 블록 목록이면 `{"type":"text"}` 블록마다 하나다
/// (이미지 등 다른 블록은 넣지 않는다).
fn content_texts(content: &Value) -> Vec<&str> {
    match content {
        Value::String(text) => vec![text.as_str()],
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect(),
        _ => Vec::new(),
    }
}

/// tool_result `content` 의 UTF-8 바이트 수: text 블록 글의 합. text 가 아닌 블록은 0 이다.
pub fn content_bytes(content: &Value) -> usize {
    content_texts(content).iter().map(|text| text.len()).sum()
}

/// 검색 결과 글(hapax-cli `Response::to_human`)에서 hit 머리 줄의 경로를 나온 순서대로 뽑는다. 머리 줄은 들여 쓰지
/// 않은 `{점수:.2}  {경로}[:{시작}-{끝}][  [{헤딩 경로}]][  ⚠ …]` 다. 줄 범위·헤딩·경고를 뗀 경로를 낸다.
/// 들여 쓴 snippet·explain 줄, 낡은 색인 경고 줄(`⚠ …`), `결과 없음` 은 머리 줄이 아니다.
pub fn search_hit_paths(text: &str) -> Vec<String> {
    text.lines().filter_map(hit_header_path).collect()
}

/// [`search_hit_paths`] 의 한 줄. 머리 줄이 아니면 None.
fn hit_header_path(line: &str) -> Option<String> {
    let (score, rest) = line.split_once("  ")?;
    let numeric = !score.is_empty()
        && score.contains('.')
        && score
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.' || b == b'-');
    if !numeric || score.parse::<f64>().is_err() {
        return None;
    }
    // 줄 범위 `:<시작>-<끝>` 뒤는 줄 끝이거나 두 칸 띄운 헤딩·경고다. 그런 첫 자리에서 경로가 끝난다.
    let digits = |text: &str| -> usize { text.bytes().take_while(u8::is_ascii_digit).count() };
    let ranged = rest.match_indices(':').find_map(|(at, _)| {
        let tail = &rest[at + 1..];
        let start = digits(tail);
        let tail = tail[start..].strip_prefix('-')?;
        let end = digits(tail);
        let after = &tail[end..];
        (start > 0 && end > 0 && (after.is_empty() || after.starts_with("  "))).then_some(at)
    });
    // snippet 이 빈 hit 는 줄 범위가 없다. 그때는 헤딩(`  [`)·경고(`  ⚠`) 앞에서 끝난다.
    let end = ranged.unwrap_or_else(|| {
        ["  [", "  ⚠"]
            .iter()
            .filter_map(|mark| rest.find(mark))
            .min()
            .unwrap_or(rest.len())
    });
    let path = &rest[..end];
    (!path.is_empty()).then(|| path.to_owned())
}

/// 합성 assistant 메시지의 모델 이름.
const SYNTHETIC_MODEL: &str = "<synthetic>";

/// stream-json 을 읽는다. JSON 이 아닌 줄(끊긴 마지막 줄 등)은 건너뛴다.
pub fn parse_stream(text: &str) -> Transcript {
    let mut transcript = Transcript::default();
    let mut turn_index: HashMap<String, usize> = HashMap::new();
    let mut seen_tools = HashSet::new();
    let mut tool_names: HashMap<String, String> = HashMap::new();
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
                if message["model"] == SYNTHETIC_MODEL {
                    transcript.synthetic += 1;
                    continue;
                }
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
                            let name = block["name"].as_str().unwrap_or("").to_owned();
                            tool_names.insert(tool_id.clone(), name.clone());
                            transcript
                                .tool_uses
                                .push((tool_id, name, block["input"].clone()));
                        }
                    }
                }
            }
            Some("user") => {
                for block in event["message"]["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_result" {
                        let tool_id = block["tool_use_id"].as_str().unwrap_or("").to_owned();
                        let is_error = block["is_error"].as_bool().unwrap_or(false);
                        let name = tool_names.get(&tool_id).cloned().unwrap_or_default();
                        let content = &block["content"];
                        let hits = if name == MCP_TOOL && !is_error {
                            content_texts(content)
                                .into_iter()
                                .flat_map(search_hit_paths)
                                .collect()
                        } else {
                            Vec::new()
                        };
                        transcript.tool_outputs.insert(
                            tool_id.clone(),
                            ToolOutput {
                                name,
                                bytes: content_bytes(content),
                                hits,
                            },
                        );
                        transcript.tool_results.insert(tool_id, is_error);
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

/// 조건마다 원래 다른 init 칸. [`init_core`] 는 이것을 빼고 잰다.
const INIT_CONDITION_KEYS: [&str; 2] = ["tools", "mcp_servers"];

/// [`init_profile`] 에서 도구·MCP 서버 칸을 뺀 지문. a 와 B 가 그 두 칸 말고 같은 구성으로 떴는지 채점 요약에서 본다.
fn init_core(init: &Value) -> String {
    let picked: serde_json::Map<String, Value> = INIT_PROFILE_KEYS
        .iter()
        .filter(|key| !INIT_CONDITION_KEYS.contains(key))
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

/// init 줄의 `agents` 이름.
fn agent_names(init: &Value) -> Vec<String> {
    init["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|agent| {
            agent
                .as_str()
                .or_else(|| agent["name"].as_str())
                .map(str::to_owned)
        })
        .collect()
}

/// 결과 줄 `modelUsage` 의 모델 ID(이름순).
fn result_models(transcript: &Transcript) -> Vec<String> {
    let mut models: Vec<String> = transcript
        .result
        .as_ref()
        .and_then(|result| result["modelUsage"].as_object())
        .map(|usage| usage.keys().cloned().collect())
        .unwrap_or_default();
    models.sort();
    models
}

/// init 줄이 조건과 맞는지. 어긋난 것을 글로 돌려준다.
///
/// - 도구 목록이 정확히 [`Tools::expected_tools`] 다(`ToolSearch` 같은 것이 끼면 어긋난다).
/// - MCP 서버: a·b-bash 는 없고, b-mcp 는 정확히 [`MCP_SERVER`] 하나가 `connected` 다.
/// - `memory_paths` 가 없다(자동 메모리·CLAUDE.md 경로가 맥락에 실리지 않는다. 결정 021).
/// - 권한 모드 `dontAsk`, 작업 폴더, CLI 판, 내장(`…@builtin`)이 아닌 플러그인 없음.
///
/// 그 밖의 칸(`agents`·`skills` 등)은 [`init_profile`] 지문과 [`RunLog::agents`] 로 기록만 한다.
pub fn isolation_problems(
    init: &Value,
    tools: Tools,
    tree: &Path,
    cli_version: &str,
) -> Vec<String> {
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
    let servers = init["mcp_servers"].as_array();
    let servers_ok = match (tools.uses_mcp(), servers) {
        (_, None) => false,
        (false, Some(servers)) => servers.is_empty(),
        (true, Some(servers)) => {
            servers.len() == 1
                && servers[0]["name"] == MCP_SERVER
                && servers[0]["status"] == "connected"
        }
    };
    if !servers_ok {
        problems.push(if tools.uses_mcp() {
            format!(
                "MCP 서버가 {MCP_SERVER}(connected) 하나가 아니다: {}",
                init["mcp_servers"]
            )
        } else {
            format!("MCP 서버가 있다: {}", init["mcp_servers"])
        });
    }
    if init
        .get("memory_paths")
        .is_some_and(|paths| !paths.is_null())
    {
        problems.push(format!(
            "memory_paths 가 있다(자동 메모리·메모리 파일이 실린다): {}",
            init["memory_paths"]
        ));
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
    // 사용자 설정을 읽지 않으므로(`--setting-sources ""`) 설치한 플러그인은 켜지지 않는다. 남는 것은 Claude Code
    // 내장(`…@builtin`)뿐이어야 한다.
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

/// 시도의 출력을 `<id>.failed-<n>.*` 로 옮기고 조건·사유·원인 갈래를 남긴다.
fn record_failure(out: &Path, log: &RunLog, problem: &str, kind: FailureKind) -> Result<String> {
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
    failed.failure_kind = kind.as_str().to_owned();
    write_json_atomic(&out.join(format!("{stem}.meta.json")), &failed)?;
    Ok(stem)
}

fn tail(path: &Path, bytes: usize) -> String {
    let text = fs::read(path).unwrap_or_default();
    let start = text.len().saturating_sub(bytes);
    String::from_utf8_lossy(&text[start..]).trim().to_owned()
}

/// 이번 실행의 셈.
#[derive(Default)]
struct Counts {
    ran: usize,
    timed_out: usize,
    failed: usize,
    interrupted: usize,
}

struct Shared<'a> {
    queue: Mutex<VecDeque<(Planned, RunLog)>>,
    actual_model: Mutex<Option<String>>,
    stop: AtomicBool,
    errors: Mutex<Vec<anyhow::Error>>,
    counts: Mutex<Counts>,
    total: usize,
    needs: HashMap<&'a str, &'a str>,
}

/// 실패 기록을 남기고 셈에 넣는다. 다시 돌 갈래가 아니면 오류로 멈춘다.
fn fail(
    options: &RunOptions<'_>,
    shared: &Shared<'_>,
    log: &RunLog,
    problem: &str,
    kind: FailureKind,
) -> Result<()> {
    record_failure(options.out, log, problem, kind)?;
    // 끊긴 시도는 여기로 오지 않는다(신호는 [`execute`], 남은 출력은 [`run`] 이 따로 센다).
    shared.counts.lock().expect("잠금").failed += 1;
    ensure!(
        kind.retry(),
        "{}: {problem} — 다시 돌아도 같을 갈래({})라 멈춘다",
        log.id,
        kind.as_str()
    );
    Ok(())
}

/// 실행 하나를 돌린다. 결과 없는 시도는 기록하고 다시 돈다.
///
/// - 응답(합성이 아닌 assistant 턴)을 한 번 이상 받은 뒤 시간 제한을 넘기면 끝난 실행이다(에이전트 실패로 센다).
/// - 응답이 한 번도 없으면(시간 초과 포함, init 이 없어도) 기반 실패로 보고 다시 돈다. 에이전트가 시도한 적이
///   없는 실행을 도달 0·토큰 0 으로 세지 않으려는 것이다.
/// - 오류 결과 줄(`is_error` 이거나 `api_error_status` 가 있다)은 응답 수·시간 초과보다 먼저 그 상태로 가른다. 서버 쪽
///   (5xx·529·상태 없음)이면 다시 돌고, 429·그 밖 4xx 는 기록하고 멈춘다([`FailureKind`]). 결과 줄이 없으면 다시 돈다.
/// - init 줄 없이 (오류가 아닌) 결과 줄이 오거나 init 이 조건과 어긋나면 격리를 확인할 수 없으므로 멈춘다.
/// - 조건 기록을 쓰기 전에 작업 폴더 지문(과 MCP 검색 색인 파일)을 다시 잰다. 바뀌었으면 그 실행을 실패로 남기고 멈춘다
///   (기록을 먼저 쓰면 바뀐 트리에서 돈 실행이 이어 갈 때 끝난 것으로 건너뛰어진다 — PR #5 리뷰 재현).
/// - 시도 사이에 멈춤 신호가 서 있으면([`Stopped`]) 또는 다른 일꾼이 멈췄으면([`Halted`]) 새 시도를 띄우지 않는다.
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
        if options.signalled() {
            return Err(Stopped.into());
        }
        // 다른 일꾼이 멈췄으면(격리 위반·한도 등) 새 시도를 띄우지 않는다 — 버려질 실행에 과금하지 않게(PR #16 리뷰).
        if shared.stop.load(Ordering::SeqCst) {
            return Err(Halted.into());
        }
        let (mut log, transcript) = match execute(options, claude, planned, expected, &text) {
            Err(error) if is_stopped(&error) => {
                // execute 가 끊긴 시도를 이미 실패 기록(끊김)으로 옮겼다.
                shared.counts.lock().expect("잠금").interrupted += 1;
                return Err(error);
            }
            done => done?,
        };
        log.result_models = result_models(&transcript);
        // 오류 결과 줄(`is_error` 이거나 `api_error_status` 가 있다). 응답이 없어도 이 상태로 먼저 가른다 — 한도에 걸리면
        // 첫 요청이 바로 429 를 받아 응답 없이 끝나는 일이 가장 흔하다(PR #16 리뷰: 그것이 `no_response` 로 다시 돌았다).
        let error_result = transcript.result.as_ref().filter(|result| {
            !(result["is_error"] == false && result["api_error_status"].is_null())
        });
        match &transcript.init {
            Some(init) => {
                log.init_profile = init_profile(init);
                log.plugins = plugin_names(init);
                log.agents = agent_names(init);
                let problems =
                    isolation_problems(init, planned.tools, options.tree, &expected.cli_version);
                if !problems.is_empty() {
                    let problem = format!("격리 확인 실패: {}", problems.join("; "));
                    fail(options, shared, &log, &problem, FailureKind::Isolation)?;
                }
            }
            // 오류 결과뿐이면 에이전트가 돈 적이 없으니 그 상태로 가른다(아래).
            None if transcript.result.is_some() && error_result.is_none() => {
                let problem = "격리 확인 실패: init 줄 없이 결과 줄이 왔다";
                fail(options, shared, &log, problem, FailureKind::Isolation)?;
            }
            None => {}
        }
        let stderr_tail = || tail(&options.out.join(format!("{}.stderr.txt", log.id)), 400);
        let failure = if let Some(result) = error_result {
            Some((
                format!(
                    "오류 결과(api_error_status {}, 응답 {}, 합성 메시지 {}): {}",
                    result["api_error_status"],
                    transcript.turns.len(),
                    transcript.synthetic,
                    result["result"]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .take(300)
                        .collect::<String>()
                ),
                error_result_kind(&result["api_error_status"]),
            ))
        } else if transcript.init.is_none() || transcript.turns.is_empty() {
            Some((
                format!(
                    "응답 없음({}, 종료 {:?}, 합성 메시지 {}): {}",
                    if log.timed_out {
                        "시간 초과"
                    } else {
                        "끝남"
                    },
                    log.exit,
                    transcript.synthetic,
                    stderr_tail()
                ),
                FailureKind::NoResponse,
            ))
        } else if log.timed_out || transcript.result.is_some() {
            // 결과 줄이 있으면 위에서 오류가 아님을 봤다.
            None
        } else {
            Some((
                format!("결과 줄이 없다(종료 {:?}): {}", log.exit, stderr_tail()),
                FailureKind::NoResult,
            ))
        };
        if let Some((problem, kind)) = failure {
            fail(options, shared, &log, &problem, kind)?;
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
                    fail(options, shared, &log, &problem, FailureKind::ModelMismatch)?;
                }
                Some(_) => {}
            }
        }
        let (tree_now, _, _) = notes::tree_fingerprint(options.tree)?;
        if tree_now != options.tree_fingerprint {
            let problem = format!(
                "작업 폴더 {} 가 바뀌었다(--jobs 가 2 이상이면 함께 돈 실행일 수도 있다)",
                options.tree.display()
            );
            fail(options, shared, &log, &problem, FailureKind::Changed)?;
        }
        if planned.tools.uses_mcp()
            && let Some(mcp) = options.mcp_for(planned.tools)
            && let Some(changed) = mcp.changed_files()?
        {
            let problem = format!("{} 색인 파일이 바뀌었다: {changed}", planned.tools.name());
            fail(options, shared, &log, &problem, FailureKind::Changed)?;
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
    if planned.tools.uses_mcp() {
        let mcp = options.mcp_for(planned.tools).with_context(|| {
            format!("{} 조건에는 MCP 서버 준비가 필요하다", planned.tools.name())
        })?;
        command.arg("--mcp-config").arg(&mcp.config_file);
    }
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
        Tools::BBash => Some(
            options
                .search
                .context("b-bash 조건에는 검색 도구 준비가 필요하다")?,
        ),
        Tools::A | Tools::BMcp | Tools::BMcpK10 => None,
    };
    set_agent_env(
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
            // 끊긴 시도는 바로 실패 기록(끊김)으로 옮긴다. 이어 갈 때 다시 돈다.
            let status = stop_group(&mut child);
            let log = RunLog {
                exit: status.and_then(|s| s.code()),
                wall_secs: start.elapsed().as_secs_f64(),
                started_unix,
                ..expected.clone()
            };
            record_failure(
                options.out,
                &log,
                &format!("{}로 끊겼다", signal_label()),
                FailureKind::Interrupted,
            )?;
            return Err(Stopped.into());
        }
        if Instant::now() >= deadline {
            break (stop_group(&mut child), true);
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
        !options.arms.contains(&Tools::BBash) || options.search.is_some(),
        "b-bash 조건에는 검색 도구 준비가 필요하다"
    );
    for &tools in options.arms {
        ensure!(
            !tools.uses_mcp() || options.mcp_for(tools).is_some(),
            "{} 조건에는 MCP 서버 준비가 필요하다",
            tools.name()
        );
    }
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
    // 상대 경로면 `ZDOTDIR` 이 자식의 작업 폴더(트리) 기준으로 풀려 없는 폴더가 된다(PR #5 재확인). 만든 뒤 절대 경로로.
    fs::create_dir_all(options.out)?;
    let out = fs::canonicalize(options.out)
        .with_context(|| format!("{} 를 풀지 못했다", options.out.display()))?;
    let options = &RunOptions {
        out: &out,
        ..*options
    };
    let _lock = match options.lock {
        Some(lock) => {
            ensure!(
                lock.out == out,
                "받은 잠금({})이 출력 폴더 {} 의 것이 아니다",
                lock.out.display(),
                out.display()
            );
            None
        }
        None => Some(OutLock::acquire(&out)?),
    };
    let zdotdir = out.join(EMPTY_ZDOTDIR);
    fs::create_dir_all(&zdotdir)?;
    for name in ZSH_STARTUP_FILES {
        ensure!(
            !zdotdir.join(name).exists(),
            "{} 에 {name} 가 있다 — 셸 시작 파일을 막으려는 폴더다",
            zdotdir.display()
        );
    }
    let claude_source = pin_claude(options.claude)?;
    let (claude, claude_sha256) = copy_claude(&out, &claude_source)?;
    // 판 확인도 실험 호출(a 조건)과 같은 비운 환경으로 부른다(부모 환경이 claude 실행 파일에 가지 않게).
    let mut version = Command::new(&claude);
    set_agent_env(&mut version, options.env_pass, None, Some(&zdotdir))?;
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
    let env_values: BTreeMap<String, String> = options.env_pass.iter().cloned().collect();
    let env_set = agent_env_label();
    let qids: Vec<String> = options.tasks.iter().map(|(qid, _)| qid.clone()).collect();
    let planned = plan(&qids, options.reps, options.arms, options.seed);
    let needs: HashMap<&str, &str> = options
        .tasks
        .iter()
        .map(|(qid, need)| (qid.as_str(), need.as_str()))
        .collect();

    // 폴더에 이미 있는 실행(계획 밖 포함)의 실제 모델은 하나여야 한다.
    let mut models = BTreeSet::new();
    for entry in fs::read_dir(&out)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.ends_with(".meta.json") && !name.contains(".failed-") {
            let log = read_log(&out.join(&name))?;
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
    let mut interrupted_before = 0;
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
                Tools::BBash => options
                    .search
                    .map(|s| s.condition.clone())
                    .unwrap_or_default(),
                Tools::BMcp | Tools::BMcpK10 => options
                    .mcp_for(item.tools)
                    .map(|m| m.condition.clone())
                    .unwrap_or_default(),
            },
            env_removed: Vec::new(),
            env_passed: env_passed.clone(),
            env_values: env_values.clone(),
            env_set: env_set.clone(),
            shell_startup: EMPTY_ZDOTDIR.to_owned(),
            timeout_secs: options.timeout.as_secs(),
            jobs: options.jobs,
            seed: options.seed,
            claude_path: claude.to_string_lossy().into_owned(),
            claude_sha256: claude_sha256.clone(),
            claude_source: claude_source.to_string_lossy().into_owned(),
            actual_model: String::new(),
            result_models: Vec::new(),
            init_profile: String::new(),
            plugins: Vec::new(),
            agents: Vec::new(),
            mcp: match item.tools {
                Tools::BMcp | Tools::BMcpK10 => {
                    options.mcp_for(item.tools).map(|m| m.record.clone())
                }
                Tools::A | Tools::BBash => None,
            },
            timed_out: false,
            exit: None,
            wall_secs: 0.0,
            started_unix: 0,
            problem: String::new(),
            failure_kind: String::new(),
        };
        let meta = meta_path(&out, &id);
        if meta.exists() {
            let log = read_log(&meta)?;
            let differences = log.condition_differences(&expected);
            if !differences.is_empty() {
                let mut hint = if !differences.contains(&"CLI 판")
                    && !differences.contains(&"claude 실행 파일")
                {
                    String::new()
                } else if log.claude_path.is_empty() {
                    format!(
                        " 이 폴더의 기록에는 claude 실행 파일 경로가 없다(옛 기록) — 그 판({})의 파일을 --claude 로 준다",
                        log.cli_version
                    )
                } else if log.claude_sha256.is_empty() {
                    " 이 폴더의 기록에는 claude 실행 파일 sha256 이 없다(옛 기록) — 이어 갈 수 없다"
                        .to_owned()
                } else {
                    format!(
                        " 이 폴더는 {} 로 돌았다 — 같은 판으로 이으려면 --claude 로 그 파일을 준다",
                        log.claude_path
                    )
                };
                if differences.contains(&"넘긴 환경") {
                    // 값은 적지 않는다(PATH 같은 값에 사적 경로가 든다).
                    let before: BTreeSet<&String> = log.env_passed.iter().collect();
                    let now: BTreeSet<&String> = expected.env_passed.iter().collect();
                    let names = |set: BTreeSet<&&String>| {
                        set.into_iter()
                            .map(|name| name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    let _ = write!(
                        hint,
                        " 넘긴 환경 이름 — 이번에만 있다: [{}], 폴더 기록에만 있다: [{}] (같은 이름 집합의 셸에서 이어 간다).",
                        names(now.difference(&before).collect()),
                        names(before.difference(&now).collect())
                    );
                }
                bail!(
                    "{id} 가 다른 조건으로 이미 돌았다(다른 칸: {}) — 다른 --out 을 써라.{hint}",
                    differences.join("·")
                );
            }
            skipped += 1;
            continue;
        }
        // 조건 기록 없이 남은 출력은 끊긴 실행(`kill -9` 등)이다. 덮어쓰지 않고 실패 기록으로 옮긴다.
        if out.join(format!("{id}.stream.jsonl")).exists() {
            record_failure(
                &out,
                &expected,
                "끊긴 실행(조건 기록 없음)",
                FailureKind::Interrupted,
            )?;
            interrupted_before += 1;
        }
        queue.push_back((item.clone(), expected));
    }

    let total = queue.len();
    let shared = Shared {
        queue: Mutex::new(queue),
        actual_model: Mutex::new(models.into_iter().next()),
        stop: AtomicBool::new(false),
        errors: Mutex::new(Vec::new()),
        counts: Mutex::new(Counts {
            interrupted: interrupted_before,
            ..Counts::default()
        }),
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
                    match run_one(options, &shared, &claude, &item, &expected) {
                        Ok(log) => {
                            let mut counts = shared.counts.lock().expect("잠금");
                            counts.ran += 1;
                            counts.timed_out += usize::from(log.timed_out);
                            eprintln!(
                                "[{}/{}] {} {:.0}초{}",
                                counts.ran,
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
                        // 끊긴 시도는 실패 기록(끊김)으로 남았다. 다른 일꾼이 멈춰 물러난 것도 오류로 세지 않는다.
                        Err(error) if is_stopped(&error) || is_halted(&error) => break,
                        Err(error) => {
                            // 다른 일꾼이 끝날 때까지 기다리지 않고 바로 알린다.
                            eprintln!("오류: {}", format!("{error:#}").replace(['\n', '\r'], " "));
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
    let counts = shared.counts.into_inner().expect("잠금");
    if options.signalled() {
        // 신호 전후로 다른 일꾼이 진짜 오류로 멈췄으면 그것도 알린다(신호에 묻히지 않게).
        let first_error = errors
            .first()
            .map(|error| format!(" 다른 일꾼의 첫 오류: {error:#}"))
            .unwrap_or_default();
        return Err(anyhow::Error::new(Stopped).context(format!(
            "{}를 받아 멈췄다({}개 끝남, {}개 남음, 끊긴 시도 {}) — 같은 명령으로 이어 간다. 끊긴 시도는 <id>.failed-<n>.* 에 남았다.{first_error}",
            signal_label(),
            counts.ran,
            total - counts.ran,
            counts.interrupted
        )));
    }
    if let Some(first) = errors.into_iter().next() {
        return Err(first.context(format!(
            "실행을 멈췄다({}개 끝남, {}개 남음) — 원인을 고친 뒤 같은 명령으로 이어 간다",
            counts.ran,
            total - counts.ran
        )));
    }
    let (tree_after, _, _) = notes::tree_fingerprint(options.tree)?;
    ensure!(
        tree_after == options.tree_fingerprint,
        "실험 중에 {} 가 바뀌었다",
        options.tree.display()
    );
    // 검색 도구가 끝까지 같은 사본·색인을 보았는지(사본이 바뀌었으면 `vault-search` 가 오류를 낸다).
    if options.arms.contains(&Tools::BBash)
        && let Some(search) = options.search
    {
        preflight_search(search, options.env_pass, "노트").context(
            "실험 끝의 vault-search 확인이 실패했다 — 실험 중에 사본이나 색인이 바뀌었을 수 있다",
        )?;
    }
    for &tools in options.arms.iter().filter(|tools| tools.uses_mcp()) {
        let Some(mcp) = options.mcp_for(tools) else {
            continue;
        };
        if let Some(changed) = mcp.changed_files()? {
            bail!("실험 중에 {} 색인 파일이 바뀌었다: {changed}", tools.name());
        }
        mcp.preflight(options.env_pass, "노트")
            .with_context(|| format!("실험 끝의 hapax mcp 확인({})이 실패했다", tools.name()))?;
    }
    Ok(RunSummary {
        planned: planned.len(),
        skipped,
        ran: counts.ran,
        timed_out: counts.timed_out,
        failed_attempts: counts.failed,
        interrupted: counts.interrupted,
        cli_version,
        claude_path: claude.to_string_lossy().into_owned(),
        claude_sha256,
        claude_source: claude_source.to_string_lossy().into_owned(),
        actual_model: shared
            .actual_model
            .into_inner()
            .expect("잠금")
            .unwrap_or_default(),
        env_passed,
        env_set,
    })
}

/// 결과 글 마지막 ANSWER 줄의 경로 조각(최대 3개, 앞뒤 공백만 뗀 원문). 줄이 없으면 None, 줄은 있는데 경로가
/// 없으면 빈 목록(채점은 답 없음 `empty` 로 센다).
///
/// 줄 앞 꾸밈(`*`·`` ` ``·`>`·`-`·`#`·`_`·`|`·공백)을 넘기고, `ANSWER:` 외에 `**ANSWER**:`·`ANSWER :`·전각 쌍점도
/// 받는다(리뷰가 찾은 꼴. 첫 파일럿 채점에서는 0건이었다 — [`RunScore::answer_format`]). 쌍점 바로 뒤의 `**`(굵게
/// 닫기)는 떼지만 `_` 는 떼지 않는다 — `ANSWER:_inbox/a.md` 의 `_` 는 경로일 수 있다. 조각의 꾸밈은 [`resolve_answer`]
/// 가 원문으로 못 찾을 때만 뗀다.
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
        // `**ANSWER:** …` 의 닫는 `**` 는 뗀다. `_` 는 떼지 않는다.
        let rest = rest.trim_start_matches(|c: char| c == '*' || c.is_whitespace());
        let paths = rest
            .split('|')
            .map(|path| path.trim().to_owned())
            .filter(|path| !decoration_only(path))
            .take(3)
            .collect();
        return Some(paths);
    }
    None
}

/// 트리의 파일 경로. 원래 경로 그대로 → NFC 로 맞춘 경로 순으로 찾는다.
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

    /// 그대로 → `.md` 를 붙여 → NFC 로 → NFC 에 `.md` 를 붙여 찾는다. 원문을 먼저 보므로, 트리에 NFC·NFD 이름이 함께
    /// 있어도 적힌 그대로의 파일이 맞는다.
    fn find(&self, path: &str) -> Option<String> {
        let with_ext = format!("{path}.md");
        if self.exact.contains(path) {
            return Some(path.to_owned());
        }
        if self.exact.contains(&with_ext) {
            return Some(with_ext);
        }
        let nfc: String = path.nfc().collect();
        self.nfc
            .get(&nfc)
            .or_else(|| self.nfc.get(&format!("{nfc}.md")))
            .cloned()
    }
}

/// `[글](경로)` 의 경로. 경로 안의 괄호는 짝을 맞춰 읽고(`a (1).md`), `<…>` 로 감싼 경로는 벗긴다.
fn markdown_link_target(raw: &str) -> Option<&str> {
    let start = raw.find("](")? + 2;
    let mut depth = 1usize;
    for (offset, c) in raw[start..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    let target = raw[start..start + offset].trim();
                    return Some(
                        target
                            .strip_prefix('<')
                            .and_then(|t| t.strip_suffix('>'))
                            .unwrap_or(target),
                    );
                }
            }
            _ => {}
        }
    }
    None
}

/// `%XX` 를 풀어 쓴 글(`%20` → 공백). `%` 가 없거나, 풀다 틀린 꼴을 만나거나, 푼 것이 UTF-8 이 아니면 None.
fn percent_decode(text: &str) -> Option<String> {
    if !text.contains('%') {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// ANSWER 경로 조각을 트리 기준 상대 경로로 맞춘다. 후보는 원문 그대로 → 꾸밈(`*`·`` ` ``·따옴표·대괄호·홑화살괄호)을
/// 뗀 것 → 거기에 `_` 까지 뗀 것 → 마크다운 링크의 경로 순이고, `%` 가 든 후보는 풀어 쓴 것도 뒤에 붙인다. 후보마다
/// 트리 절대 경로·`./` 를 떼고 그대로·`.md` 를 붙여·NFC 로 찾는다([`TreeFiles::find`]). 트리에 없으면 None.
fn resolve_answer(raw: &str, tree: &str, files: &TreeFiles) -> Option<String> {
    find_answer(
        answer_candidates(raw).iter().map(String::as_str),
        tree,
        files,
    )
}

/// [`resolve_answer`] 의 후보 열(원문 → 꾸밈 뗌 → `_` 도 뗌 → 링크 경로, 그 뒤에 `%` 를 풀어 쓴 것).
fn answer_candidates(raw: &str) -> Vec<String> {
    let decoration =
        |c: char| matches!(c, '*' | '`' | '"' | '\'' | '[' | ']' | '<' | '>') || c.is_whitespace();
    let stripped = raw.trim_matches(decoration);
    let underscored = raw.trim_matches(|c: char| decoration(c) || c == '_');
    let candidates: Vec<String> = [
        Some(raw),
        Some(stripped),
        Some(underscored),
        markdown_link_target(raw),
    ]
    .into_iter()
    .flatten()
    .map(str::to_owned)
    .collect();
    let decoded: Vec<String> = candidates
        .iter()
        .filter_map(|c| percent_decode(c))
        .collect();
    candidates.into_iter().chain(decoded).collect()
}

/// 후보마다 트리 절대 경로·`./` 를 떼고 [`TreeFiles::find`] 로 찾는다. 처음 맞은 것.
fn find_answer<'a>(
    mut candidates: impl Iterator<Item = &'a str>,
    tree: &str,
    files: &TreeFiles,
) -> Option<String> {
    candidates.find_map(|candidate| {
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

/// 경로 끝의 줄 범위(`:12`·`:47-53`)를 뗀 것. 그런 꼬리가 없으면 None. b-mcp 검색 결과는 hit 마다 머리가
/// `<경로>:<시작>-<끝>` 이라(hapax-cli 출력) 그대로 옮겨 적은 답이 나올 수 있다(PR #16 리뷰).
fn strip_line_suffix(path: &str) -> Option<&str> {
    let (head, tail) = path.rsplit_once(':')?;
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let lines_ok = match tail.split_once('-') {
        Some((start, end)) => digits(start) && digits(end),
        None => digits(tail),
    };
    (lines_ok && !head.is_empty()).then_some(head)
}

/// [`resolve_answer`] 로 못 찾은 조각만: 후보마다 끝의 줄 범위([`strip_line_suffix`])를 떼고 찾는다. 두 조건에
/// 공통이다. 이렇게 맞은 실행은 `lenient` 로 세고 [`RunScore::line_suffix`] 로 따로 센다.
fn resolve_answer_without_lines(raw: &str, tree: &str, files: &TreeFiles) -> Option<String> {
    let candidates = answer_candidates(raw);
    find_answer(
        candidates
            .iter()
            .filter_map(|c| strip_line_suffix(c.trim())),
        tree,
        files,
    )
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

/// b-mcp 검색 도구 호출 하나의 입력.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SearchQuery {
    /// `query` 인자(문자열이 아니면 JSON 글).
    pub query: String,
    /// `k` 인자(없으면 None — 서버 기본값 min(20, 상한): b-mcp 20, b-mcp-k10 10).
    pub k: Option<String>,
    /// 거절·오류 없이 결과를 받았나.
    pub ok: bool,
    /// 결과 hit 집계(성공한 호출만, 실패하면 None).
    pub hits: Option<CallHits>,
}

/// 성공한 b-mcp 검색 호출 하나의 결과 hit 집계([`score_run`]). 판정 없는 hit 는 관련 아님으로 센다(순위는 하한).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct CallHits {
    /// hit 수.
    pub hits: usize,
    /// 판정이 없는 hit 수(트리 밖 hit 포함 — 트리 밖 hit 는 판정을 찾지 않는다).
    pub unjudged: usize,
    /// 트리 밖 hit 수: 경로가 트리 뿌리 아래가 아니거나 트리에 없는 파일([`tree_relative`]).
    pub offtree: usize,
    /// 등급 ≥ 1 인 첫 hit 의 순위(1부터), 등급 2 인 첫 hit 의 순위. 없으면 None.
    pub rel_rank: Option<usize>,
    pub rel2_rank: Option<usize>,
}

/// b-mcp hit 절대 경로의 트리 상대 경로. 트리 뿌리(`root`, 끝 `/` 없음) 바로 아래가 아니거나 트리에 그대로의
/// 이름으로 없는 파일이면 None(트리 밖). 색인은 이 트리에서 만들었으므로 이름을 맞추지 않고(NFC·`.md`) 그대로 본다.
fn tree_relative<'a>(hit: &'a str, root: &str, files: &TreeFiles) -> Option<&'a str> {
    hit.strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|relative| files.exact.contains(*relative))
}

/// 두 순위 가운데 높은(작은) 것. 한쪽만 있으면 그것.
fn best_rank(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// 질의 표면의 의문 꼴(기술 통계만 낸다 — 문장형은 분석기로 재는 규칙 `f` 하나다, [`crate::ab_query`]).
/// - `question_mark`(`q`): 물음표(`?`·`？`)가 있다.
/// - `ending`(`e`): 끝(뒤쪽 공백·문장부호·닫는 따옴표·괄호를 뗀 뒤, NFC)이 [`QUESTION_ENDINGS`] 가운데 하나로 끝난다.
///
/// 낱말 수는 문장형 정의에 넣지 않는다(키워드 나열도 길 수 있다 — PR #16 스모크에서 7–8 낱말 키워드 나열 4/6).
/// 분포로만 낸다([`QueryStats::words`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SentenceForm {
    pub question_mark: bool,
    pub ending: bool,
}

/// `queries.tsv` 칸: 맞은 규칙 글자(`f` 문장형·`q`·`e`)를 이은 것, 하나도 없으면 `-`.
fn query_label(sentence: bool, form: SentenceForm) -> String {
    let mut label = String::new();
    for (hit, letter) in [
        (sentence, 'f'),
        (form.question_mark, 'q'),
        (form.ending, 'e'),
    ] {
        if hit {
            label.push(letter);
        }
    }
    if label.is_empty() {
        label.push('-');
    }
    label
}

/// 표면 의문 어미(`e`). `까` 는 `ㅂ니까`(`합니까`·`있습니까`)와 `ㄹ까`(`할까`)를 덮는다. 명사와 겹치는 것(`가요`(歌謠)·
/// `인지`(認知)·`인가`(認可))과 `죠`·`니` 처럼 평서·명사 끝에도 흔한 것은 넣지 않았다 — 그래서 `인가요` 를 놓친다.
/// 그 꼴은 품사로 가르는 규칙 `f` 가 잡는다.
pub const QUESTION_ENDINGS: [&str; 6] = ["까", "까요", "나요", "는지", "는가", "냐"];

/// 질의의 낱말 수(공백 구분).
pub fn query_words(query: &str) -> usize {
    query.split_whitespace().count()
}

/// 질의 표면의 의문 꼴([`SentenceForm`]).
pub fn sentence_form(query: &str) -> SentenceForm {
    let nfc: String = query.nfc().collect();
    let tail = nfc.trim_end_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '?' | '？'
                    | '.'
                    | '。'
                    | '!'
                    | '！'
                    | '~'
                    | '…'
                    | '"'
                    | '\''
                    | ')'
                    | '」'
                    | '』'
                    | '”'
                    | '’'
            )
    });
    SentenceForm {
        question_mark: nfc.contains(['?', '？']),
        ending: QUESTION_ENDINGS.iter().any(|ending| tail.ends_with(ending)),
    }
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
    /// 경로가 하나 이상 든 ANSWER 줄이 있었나.
    pub answered: bool,
    /// ANSWER 를 읽은 규칙: `strict`(첫 파일럿 규칙과 같은 결과), `lenient`(넓힌 규칙에서만 이 결과), `empty`(줄은
    /// 있는데 경로가 없다), `none`(줄이 없다).
    pub answer_format: &'static str,
    /// ANSWER 원문 경로 조각(최대 3).
    pub answer: Vec<String>,
    /// 조각마다 맞춘 트리 경로(트리에 없으면 None).
    pub paths: Vec<Option<String>>,
    /// 경로마다 등급. 트리에 없는 경로는 0, 판정이 없는(풀 밖) 경로는 None.
    pub grades: Vec<Option<i32>>,
    /// 트리에 없는 경로 수.
    pub missing: usize,
    /// 끝의 줄 범위(`:12`·`:47-53`)를 떼어야 트리에서 찾은 경로 수([`resolve_answer_without_lines`]). 하나라도 있으면
    /// `answer_format` 은 `lenient` 다.
    pub line_suffix: usize,
    /// 첫 경로 등급이 어디서 왔나: 판정 파일 번호(`--qrels` 순서, 1부터), `missing`(트리에 없어 0), `unjudged`(판정
    /// 없음), `none`(답 없음). [`score`] 가 채운다([`score_run`] 은 빈 칸).
    pub first_grade_source: String,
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
    /// 턴으로 세지 않은 합성 메시지 수.
    pub synthetic: usize,
    pub tool_calls: usize,
    pub tools_used: BTreeMap<String, usize>,
    /// Read·Grep·Glob 호출 수([`RunScore::tools_used`] 의 그 이름 수). `tool_calls` 처럼 거절·오류 난 호출도 센다.
    pub read_calls: usize,
    pub grep_calls: usize,
    pub glob_calls: usize,
    pub tool_errors: usize,
    /// 결과 줄의 권한 거절 수.
    pub permission_denials: usize,
    /// 검색 호출(b-bash: `vault-search` 조각이 든 Bash 호출, b-mcp: [`MCP_TOOL`] 호출) 가운데 오류 없이 끝난 수와,
    /// 거절되거나 오류 난 수.
    pub search_calls: usize,
    pub search_failures: usize,
    /// 거절되지 않은 Bash 호출에서 `vault-search` 가 아닌 명령 조각 수(등록한 B 밖의 셸 사용).
    pub other_bash: usize,
    /// b-mcp 검색 호출의 입력(나온 순서).
    pub queries: Vec<SearchQuery>,
    /// 이 실행의 MCP 검색 서버 hit 수 상한: 조건 기록의 `mcp.max_k`, 그 칸이나 서버 기록이 없으면(b-mcp·옛 기록)
    /// `hapax_cli::query::MAX_K`(50). 검색 hit 가 이보다 많은 호출이 있으면 채점이 미완이다([`score`]).
    pub search_max_k: usize,
    /// 조건 기록의 실행 시작 시각(유닉스 초).
    pub started_unix: u64,
    /// 모든 도구 결과 글의 UTF-8 바이트 합([`ToolOutput::bytes`], 오류 결과 포함)과 도구별 몫. 검색은 [`MCP_TOOL`],
    /// 그 밖(`other`)은 Bash(b-bash 의 `vault-search` 결과도 여기다)·이름 모를 결과 등이다.
    pub result_bytes: u64,
    pub search_result_bytes: u64,
    pub read_result_bytes: u64,
    pub grep_result_bytes: u64,
    pub glob_result_bytes: u64,
    pub other_result_bytes: u64,
    /// 성공한 b-mcp 검색 결과의 hit 수 합, 그 가운데 판정이 없는 hit 수(트리 밖 hit 포함), 트리 밖 hit 수
    /// ([`CallHits`]). 트리 밖 ⊆ 판정 없음이다.
    pub search_hits: usize,
    pub search_unjudged_hits: usize,
    pub search_offtree_hits: usize,
    /// 성공한 b-mcp 검색 결과 모두에서 등급 ≥ 1 노트가 나온 가장 높은(작은) 순위(1부터). 검색이 없거나 관련 hit 가
    /// 없으면 None. 판정 없는 hit 는 관련 아님으로 센다 — 실제로는 관련일 수 있으니 참값은 이 순위와 같거나 더
    /// 위(작은 수)다.
    pub search_rel_rank: Option<usize>,
    /// 첫 성공한 b-mcp 검색 결과만 본 같은 값(그 검색에 관련 hit 가 없으면 뒤 검색에 있어도 None).
    pub first_search_rel_rank: Option<usize>,
    /// 성공한 b-mcp 검색 결과 모두에서 등급 2 노트가 나온 가장 높은 순위.
    pub search_rel2_rank: Option<usize>,
    pub wall_secs: f64,
    /// 명목 비용(결과 줄이 없으면 None).
    pub cost_usd: Option<f64>,
    /// 출력의 init 줄 구성 지문(init 이 없으면 빈 문자열). 조건 기록에 없는 옛 실행도 출력에서 다시 잰다.
    pub init_profile: String,
    /// 도구·MCP 서버 칸을 뺀 init 구성 지문([`init_core`]). 조건이 달라도 같아야 한다.
    pub init_core: String,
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
    let answer_line = answer.is_some();
    let answer = answer.unwrap_or_default();
    let answered = !answer.is_empty();
    let mut line_suffix = 0;
    let paths: Vec<Option<String>> = answer
        .iter()
        .map(|raw| {
            resolve_answer(raw, tree, files).or_else(|| {
                let path = resolve_answer_without_lines(raw, tree, files)?;
                line_suffix += 1;
                Some(path)
            })
        })
        .collect();
    let strict_paths: Option<Vec<Option<String>>> = strict.map(|raws| {
        raws.iter()
            .map(|raw| resolve_answer_v1(raw, tree, files))
            .collect()
    });
    let answer_format = if !answer_line {
        "none"
    } else if !answered {
        "empty"
    } else if strict_paths.as_ref() == Some(&paths) && line_suffix == 0 {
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
    let mut queries = Vec::new();
    // b-mcp hit: 트리 절대 경로를 떼어 상대 경로로 판정을 찾는다. 트리 밖 hit 는 판정 없음이다.
    let tree_root = tree.trim_end_matches('/');
    let (mut search_hits, mut search_unjudged_hits, mut search_offtree_hits) = (0, 0, 0);
    let (mut search_rel_rank, mut search_rel2_rank) = (None, None);
    let mut first_search_rel_rank: Option<Option<usize>> = None;
    for (tool_id, name, input) in &transcript.tool_uses {
        *tools_used.entry(name.clone()).or_insert(0) += 1;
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
        if name == MCP_TOOL {
            let ok = ran && !errored;
            let mut call_hits = None;
            if ok {
                search_calls += 1;
                let hits = transcript
                    .tool_outputs
                    .get(tool_id)
                    .map_or(&[][..], |output| output.hits.as_slice());
                let mut call = CallHits {
                    hits: hits.len(),
                    ..CallHits::default()
                };
                for (index, hit) in hits.iter().enumerate() {
                    let found = match tree_relative(hit, tree_root, files) {
                        Some(relative) => grade(&log.qid, relative),
                        None => {
                            call.offtree += 1;
                            None
                        }
                    };
                    match found {
                        None => call.unjudged += 1,
                        Some(g) => {
                            if g >= 1 && call.rel_rank.is_none() {
                                call.rel_rank = Some(index + 1);
                            }
                            if g == 2 && call.rel2_rank.is_none() {
                                call.rel2_rank = Some(index + 1);
                            }
                        }
                    }
                }
                search_hits += call.hits;
                search_unjudged_hits += call.unjudged;
                search_offtree_hits += call.offtree;
                first_search_rel_rank.get_or_insert(call.rel_rank);
                search_rel_rank = best_rank(search_rel_rank, call.rel_rank);
                search_rel2_rank = best_rank(search_rel2_rank, call.rel2_rank);
                call_hits = Some(call);
            } else {
                search_failures += 1;
            }
            let text = |value: &Value| match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            queries.push(SearchQuery {
                query: text(&input["query"]),
                k: input.get("k").filter(|k| !k.is_null()).map(text),
                ok,
                hits: call_hits,
            });
            continue;
        }
        if name != "Bash" {
            continue;
        }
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
    // 도구별 결과 바이트: 검색·Read·Grep·Glob·그 밖.
    let mut bytes = [0u64; 5];
    for output in transcript.tool_outputs.values() {
        let slot = match output.name.as_str() {
            MCP_TOOL => 0,
            "Read" => 1,
            "Grep" => 2,
            "Glob" => 3,
            _ => 4,
        };
        bytes[slot] += output.bytes as u64;
    }
    let calls_named = |name: &str| tools_used.get(name).copied().unwrap_or(0);
    let (read_calls, grep_calls, glob_calls) = (
        calls_named("Read"),
        calls_named("Grep"),
        calls_named("Glob"),
    );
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
        line_suffix,
        first_grade_source: String::new(),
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
        synthetic: transcript.synthetic,
        tool_calls: transcript.tool_uses.len(),
        tools_used,
        read_calls,
        grep_calls,
        glob_calls,
        tool_errors: transcript.tool_results.values().filter(|e| **e).count(),
        permission_denials: transcript
            .result
            .as_ref()
            .and_then(|r| r["permission_denials"].as_array())
            .map_or(0, Vec::len),
        search_calls,
        search_failures,
        other_bash,
        queries,
        search_max_k: log.mcp.as_ref().and_then(|m| m.max_k).unwrap_or(MAX_K),
        started_unix: log.started_unix,
        result_bytes: bytes.iter().sum(),
        search_result_bytes: bytes[0],
        read_result_bytes: bytes[1],
        grep_result_bytes: bytes[2],
        glob_result_bytes: bytes[3],
        other_result_bytes: bytes[4],
        search_hits,
        search_unjudged_hits,
        search_offtree_hits,
        search_rel_rank,
        first_search_rel_rank: first_search_rel_rank.flatten(),
        search_rel2_rank,
        wall_secs: log.wall_secs,
        cost_usd,
        init_profile: transcript
            .init
            .as_ref()
            .map(init_profile)
            .unwrap_or_default(),
        init_core: transcript.init.as_ref().map(init_core).unwrap_or_default(),
        plugins: transcript
            .init
            .as_ref()
            .map(plugin_names)
            .unwrap_or_default(),
    }
}

pub struct ScoreOptions<'a> {
    /// `ab-run` 출력 폴더(모델 하나 — 모델마다 다른 폴더로 돌리고 따로 채점한다).
    pub runs: &'a Path,
    /// 판정(qrels). 여러 개면 합친다. 같은 (qid, docid) 쌍이 두 파일에 있으면 오류다(개발·잠금 판정과 풀 밖 판정은
    /// 쌍이 겹치지 않아야 한다).
    pub qrels: &'a [PathBuf],
    /// 내보낸 폴더의 트리(절대 경로)와 내보낼 때 잰 지문. 채점할 때 다시 재서 대조한다.
    pub tree: &'a Path,
    pub tree_fingerprint: &'a str,
    /// 계획한 과제 id 와 반복 수. 과제 × 반복 × 두 조건이 다 차야 지표 파일을 쓴다.
    pub tasks: &'a [String],
    pub reps: usize,
    /// 견줄 서로 다른 두 조건. 첫째가 기준이다(a 와 B, 또는 b-mcp 와 b-mcp-k10 처럼 두 B). [`score_pair`] 로 정한다.
    pub arms: [Tools; 2],
    /// 계획이 다 차지 않아도 지표 파일을 쓴다(중간 점검용).
    pub allow_partial: bool,
    /// 폴더에 실행이 있어도 이 채점에서는 읽지 않는 조건(`--skip-arm`). 셋 이상 조건을 한 폴더에서 돌리고 쌍마다
    /// 채점할 때 쓴다. 그 조건의 실행(실패 시도 포함)은 채점 전에 빼서 어느 출력·대조에도 들어가지 않고, 계획 밖
    /// 조건으로 세지 않는다. 뺀 실행 수는 [`ScoreSummary::skipped_arm_runs`]. `arms` 와 겹치면 오류다.
    pub skip_arms: &'a [Tools],
    pub out: &'a Path,
}

/// `ab-score` 의 `--arm`·`--skip-arm` 으로 견줄 두 조건을 정한다. `--arm` 을 안 주면 a·b-mcp 다. 준 조건은 이름
/// ([`Tools::name`]) 글자순(a < b-bash < b-mcp < b-mcp-k10)으로 정렬해 중복을 없앤 뒤 정확히 둘이어야 하고 앞이
/// 기준이다. enum 선언 순서가 아니라 이름으로 정렬하므로 조건을 더해도(예: b-mcp-k5 는 b-mcp-k10 뒤) 문서와 같다.
/// `--skip-arm` 과 겹치면 오류다.
pub fn score_pair(arms: &[Tools], skip_arms: &[Tools]) -> Result<[Tools; 2]> {
    let defaulted = arms.is_empty();
    let mut arms = if defaulted {
        vec![Tools::A, Tools::BMcp]
    } else {
        arms.to_vec()
    };
    arms.sort_by_key(|tools| tools.name());
    arms.dedup();
    let pair = match arms[..] {
        [first, second] => [first, second],
        _ => bail!("--arm 은 서로 다른 조건 둘이다(예: a 와 b-mcp, b-mcp 와 b-mcp-k10): {arms:?}"),
    };
    if let Some(both) = pair.iter().find(|tools| skip_arms.contains(tools)) {
        bail!(
            "{} 를 --arm 과 --skip-arm 에 함께 줬다{} — 견줄 조건은 뺄 수 없다",
            both.name(),
            if defaulted {
                "(--arm 생략 시 a·b-mcp)"
            } else {
                ""
            }
        );
    }
    Ok(pair)
}

#[derive(Debug, Default, Serialize)]
pub struct ArmSummary {
    pub runs: usize,
    pub timed_out: usize,
    /// 시간 초과인데 결과 줄이 있던 실행 수.
    pub result_before_timeout: usize,
    /// 경로 없는 실행 수(ANSWER 줄이 없거나 비었다). 빈 줄은 `empty_answers` 에도 센다.
    pub unanswered: usize,
    pub empty_answers: usize,
    /// 넓힌 ANSWER 규칙에서만 지금 결과로 읽힌 실행 수.
    pub lenient_answers: usize,
    /// 그 가운데 경로 끝의 줄 범위를 떼어야 찾은 경로가 있는 실행 수([`RunScore::line_suffix`]).
    pub line_suffix_answers: usize,
    pub missing_paths: usize,
    /// 첫 경로 등급의 출처별 실행 수([`RunScore::first_grade_source`]: 판정 파일 번호·`missing`·`unjudged`·`none`).
    /// 판정 파일마다 판정자가 다르면 조건마다 등급이 어느 판정자에게서 왔는지 본다.
    pub first_grade_sources: BTreeMap<String, usize>,
    /// 다시 돈(또는 멈춘) 실패 시도(`<id>.failed-<n>.meta.json`) 수. 끊긴 시도는 `interrupted_attempts` 에 따로 센다.
    pub failed_attempts: usize,
    pub interrupted_attempts: usize,
    /// 실패 시도의 원인 갈래별 수([`failure_kind`], 끊긴 시도 포함).
    pub failed_by_kind: BTreeMap<String, usize>,
    /// 지표별 실행 평균(값이 없는 실행 제외). 지표 파일을 쓴 채점에서, 쓴 지표만 낸다 — 판정이 덜 됐거나 계획이 덜 찬
    /// 채점의 평균이 결과처럼 읽히지 않게. 지표 파일이 없는 [`MEAN_ONLY`](`search_hits`)도 같은 때에 낸다.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub means: BTreeMap<String, f64>,
    /// 검색 도구를 한 번이라도 성공한 실행 비율.
    pub search_used: f64,
    /// 검색 도구를 시도라도 한 실행 비율.
    pub search_attempted: f64,
    pub search_failures: usize,
    /// `vault-search` 가 아닌 Bash 명령 조각이 하나라도 실행된 실행 수와, 그 조각 수(b-bash).
    pub other_bash_runs: usize,
    pub other_bash: usize,
    pub permission_denials: usize,
    /// 합성 메시지가 있던 실행 수(턴으로 세지 않았다).
    pub synthetic_runs: usize,
    /// b-mcp 검색 질의 집계(질의가 하나도 없으면 비어 있다).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queries: Option<QueryStats>,
    /// init 구성 지문별 실행 수.
    pub init_profiles: BTreeMap<String, usize>,
    /// 도구·MCP 서버 칸을 뺀 init 구성 지문([`init_core`])별 실행 수.
    pub init_core_profiles: BTreeMap<String, usize>,
    /// 플러그인 이름 묶음별 실행 수.
    pub plugin_sets: BTreeMap<String, usize>,
    /// 이 조건 실행의 시작 시각 범위(조건 기록 `started_unix`). 채점에 든 실행만 본다 — 실패 시도
    /// (`<id>.failed-<n>.meta.json`)는 id 가 본 실행과 같아 넣으면 두 번 센다.
    pub started: StartedRange,
}

/// 조건별 실행 시작 시각 범위([`ArmSummary::started`]): 가장 이른·늦은 `started_unix`(유닉스 초)와 그 실행 수.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct StartedRange {
    pub first_unix: u64,
    pub last_unix: u64,
    pub runs: usize,
}

/// 채점에 쓴 판정 파일(`--qrels` 순서, 번호는 1부터).
#[derive(Debug, Serialize)]
pub struct QrelsFile {
    pub n: usize,
    pub path: String,
    /// 이 파일에서 온 (qid, 문서) 쌍 수.
    pub pairs: usize,
}

/// b-mcp 검색 질의 집계(결정 022 의 입력). 거절·오류 난 호출의 질의도 넣는다(에이전트가 쓴 질의 꼴을 본다).
///
/// 문장형은 분석기 규칙 `f` 하나다([`crate::ab_query`]). 비율은 세 단위로 낸다 — 022 문턱에 어느 단위를 쓸지는 사전
/// 등록에서 정한다: 호출(문장형 질의 / 질의), 실행(문장형 질의가 하나라도 있는 실행 / 질의가 하나라도 있는 실행),
/// 과제(같은 꼴, 과제의 반복을 묶어서). 호출 단위는 검색을 많이 부르는 실행에 끌려간다.
#[derive(Debug, Default, Serialize)]
pub struct QueryStats {
    /// 검색 호출 수와 실행당 평균(이 조건의 모든 실행으로 나눈다).
    pub calls: usize,
    pub calls_per_run: f64,
    /// 질의 낱말 수(공백 구분)의 평균·중앙값·분포(낱말 수 → 질의 수).
    pub words_mean: f64,
    pub words_median: f64,
    pub words: BTreeMap<usize, usize>,
    /// 호출 단위: 문장형(규칙 `f`) 질의 수와 비율.
    pub sentence: usize,
    pub sentence_ratio: f64,
    /// 문장형 질의를 갈래별로(`ef`·`ec_question`, [`crate::ab_query::SentenceBranch`]).
    pub sentence_branches: BTreeMap<String, usize>,
    /// 실행 단위: 질의가 하나라도 있는 실행, 그 가운데 문장형 질의가 하나라도 있는 실행과 비율.
    pub query_runs: usize,
    pub sentence_runs: usize,
    pub sentence_run_ratio: f64,
    /// 과제 단위: 질의가 하나라도 있는 과제, 그 가운데 문장형 질의가 하나라도 있는 과제와 비율.
    pub query_tasks: usize,
    pub sentence_tasks: usize,
    pub sentence_task_ratio: f64,
    /// M-mixed 가 더한 원형이 하나라도 있는 질의 수(문장형이 아닌 것 포함 — 어간 + 선어말·체언 + 조사·복합 명사).
    pub added_originals: usize,
    /// 기술 통계(문장형 정의 밖): 물음표가 있는 질의(`q`), 표면이 의문 어미로 끝나는 질의(`e`, [`QUESTION_ENDINGS`]).
    pub question_mark: usize,
    pub ending: usize,
    /// `k` 를 준 호출 수.
    pub with_k: usize,
    /// 규칙 `f` 를 잰 분석기(이 채점기의 hapax-core)의 M·M-mixed 분석 fingerprint. 분석기가 바뀐 채점기로 다시 매기면
    /// 여기서 보인다. MCP 검색 서버 색인의 분석 fingerprint 는 M-mixed 값과 같아야 채점이 돈다([`score`]).
    pub analysis_m: String,
    pub analysis_m_mixed: String,
    /// 에이전트가 준 `k`(`queries.tsv` 의 `k` 칸 글, 주지 않았으면 `-`) → 호출 수. 거절·오류 난 호출도 센다. 수
    /// 차례로 적는다([`KArg`]).
    pub k_values: BTreeMap<KArg, usize>,
    /// `k_values` 가운데 거절·오류 난 호출(`ok` 거짓)만 센 것. 같은 열쇠·차례이고, 그런 호출이 없으면 쓰지 않는다.
    /// "상한보다 크고 서버 최대(50) 이하인 `k` 의 실패" 같은 구간을 열쇠로 바로 더한다(결정 026 의 클라이언트 차단 확인).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub k_failed_values: BTreeMap<KArg, usize>,
    /// 그 실행의 서버 상한([`RunScore::search_max_k`])보다 큰 `k` 를 준 호출 수와, 그 가운데 거절·오류 난 호출 수(`ok`
    /// 거짓). `k` 를 주지 않은 호출과 수로 읽히지 않는 `k` 는 세지 않는다. 문자열 `"30"` 은 `queries.tsv` 처럼 30 으로
    /// 읽는다.
    pub k_over_cap_calls: usize,
    pub k_over_cap_failed: usize,
    /// 성공한 호출 하나의 hit 수 최댓값. 성공한 호출이 없으면 쓰지 않는다.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_hits: Option<usize>,
    /// 검색 결과 안 관련 노트 순위의 구간(호출·실행 단위).
    pub rel_ranks: SearchRanks,
}

/// [`QueryStats::k_values`] 의 열쇠: `queries.tsv` 의 `k` 칸 글. 생략(`-`), 수로 읽히는 글(값 차례, 같은 값이면 글자
/// 차례), 그 밖의 글(글자 차례) 순으로 놓는다 — 글자 차례면 `5` 가 `30` 뒤에 온다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KArg(pub String);

impl KArg {
    /// 수로 읽은 값(유한한 것만).
    fn number(&self) -> Option<f64> {
        self.0.parse::<f64>().ok().filter(|v| v.is_finite())
    }

    fn class(&self) -> u8 {
        if self.0 == "-" {
            0
        } else if self.number().is_some() {
            1
        } else {
            2
        }
    }
}

impl Ord for KArg {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.class()
            .cmp(&other.class())
            .then_with(|| match (self.number(), other.number()) {
                (Some(a), Some(b)) => a.total_cmp(&b),
                _ => std::cmp::Ordering::Equal,
            })
            .then_with(|| self.0.cmp(&other.0))
    }
}

impl PartialOrd for KArg {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Serialize for KArg {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

/// 관련 노트 순위(1부터)의 구간별 수: 1–5, 6–10, 11–20, 21 이상, 없음(`-`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct RankBands {
    #[serde(rename = "1-5")]
    pub top5: usize,
    #[serde(rename = "6-10")]
    pub top10: usize,
    #[serde(rename = "11-20")]
    pub top20: usize,
    #[serde(rename = "21-")]
    pub beyond: usize,
    pub none: usize,
}

impl RankBands {
    fn add(&mut self, rank: Option<usize>) {
        match rank {
            None => self.none += 1,
            Some(..=5) => self.top5 += 1,
            Some(6..=10) => self.top10 += 1,
            Some(11..=20) => self.top20 += 1,
            Some(_) => self.beyond += 1,
        }
    }
}

/// MCP 검색 결과 안 관련 노트 순위의 구간([`QueryStats::rel_ranks`]). 판정 없는 hit 는 관련 아님으로 세므로 순위는
/// 하한이고, `none` 은 "판정된 관련 노트가 없었다"다([`RunScore::search_rel_rank`]).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct SearchRanks {
    /// 호출 단위의 분모: 성공한 검색 호출 수(거절·오류 난 호출은 순위가 없어 어느 구간에도 들지 않는다).
    pub calls: usize,
    /// 호출마다 등급 ≥ 1·등급 2 첫 순위(`queries.tsv` 의 `rel_rank`·`rel2_rank`)의 구간.
    pub call_rel: RankBands,
    pub call_rel2: RankBands,
    /// 실행 단위의 분모: 성공한 검색이 하나라도 있는 실행 수(검색이 없는 실행의 `-` 는 "관련 노트가 없었다"가 아니다).
    pub runs: usize,
    /// 실행마다 `search_rel_rank`·`first_search_rel_rank`·`search_rel2_rank` 의 구간.
    pub run_rel: RankBands,
    pub run_first_rel: RankBands,
    pub run_rel2: RankBands,
}

fn ratio(n: usize, of: usize) -> f64 {
    if of == 0 { 0.0 } else { n as f64 / of as f64 }
}

/// `analyses` 는 질의 글 → 분석([`crate::ab_query::QueryAnalyzer::analyze`]). 모든 질의가 들어 있어야 한다.
/// `fingerprints` 는 그 분석기의 fingerprint 다.
fn query_stats(
    runs: &[&RunScore],
    analyses: &HashMap<String, crate::ab_query::QueryAnalysis>,
    fingerprints: &crate::ab_query::AnalysisFingerprints,
) -> Result<Option<QueryStats>> {
    let queries: Vec<&SearchQuery> = runs.iter().flat_map(|s| &s.queries).collect();
    if queries.is_empty() {
        return Ok(None);
    }
    let analysis = |query: &str| {
        analyses
            .get(query)
            .with_context(|| format!("질의 분석이 없다: {query:?}"))
    };
    let mut words_hist = BTreeMap::new();
    let mut words = Vec::with_capacity(queries.len());
    let (mut sentence, mut added_originals, mut question_mark, mut ending) = (0, 0, 0, 0);
    let mut branches = BTreeMap::new();
    for q in &queries {
        let n = query_words(&q.query);
        words.push(n as f64);
        *words_hist.entry(n).or_insert(0) += 1;
        let found = analysis(&q.query)?;
        if let Some(branch) = found.sentence {
            sentence += 1;
            *branches.entry(branch.as_str().to_owned()).or_insert(0) += 1;
        }
        added_originals += usize::from(!found.added.is_empty());
        let form = sentence_form(&q.query);
        question_mark += usize::from(form.question_mark);
        ending += usize::from(form.ending);
    }
    let (mut query_runs, mut sentence_runs) = (0, 0);
    let mut tasks: BTreeMap<&str, (bool, bool)> = BTreeMap::new();
    for run in runs {
        if run.queries.is_empty() {
            continue;
        }
        let mut any = false;
        for q in &run.queries {
            any |= analysis(&q.query)?.sentence.is_some();
        }
        query_runs += 1;
        sentence_runs += usize::from(any);
        let task = tasks.entry(run.qid.as_str()).or_default();
        task.0 = true;
        task.1 |= any;
    }
    let sentence_tasks = tasks.values().filter(|(_, any)| *any).count();
    // 준 `k`·상한 초과·hit 최댓값·관련 순위 구간(결정 026). 상한은 실행마다 조건 기록에서 온다.
    let mut k_values: BTreeMap<KArg, usize> = BTreeMap::new();
    let mut k_failed_values: BTreeMap<KArg, usize> = BTreeMap::new();
    let (mut k_over_cap_calls, mut k_over_cap_failed) = (0, 0);
    let mut max_hits = None;
    let mut rel_ranks = SearchRanks::default();
    for run in runs {
        for q in &run.queries {
            let k = KArg(q.k.clone().unwrap_or_else(|| "-".to_owned()));
            if q.k.is_some() && k.number().is_some_and(|k| k > run.search_max_k as f64) {
                k_over_cap_calls += 1;
                k_over_cap_failed += usize::from(!q.ok);
            }
            if !q.ok {
                *k_failed_values.entry(k.clone()).or_insert(0) += 1;
            }
            *k_values.entry(k).or_insert(0) += 1;
            if let Some(h) = &q.hits {
                max_hits = max_hits.max(Some(h.hits));
                rel_ranks.calls += 1;
                rel_ranks.call_rel.add(h.rel_rank);
                rel_ranks.call_rel2.add(h.rel2_rank);
            }
        }
        if run.search_calls > 0 {
            rel_ranks.runs += 1;
            rel_ranks.run_rel.add(run.search_rel_rank);
            rel_ranks.run_first_rel.add(run.first_search_rel_rank);
            rel_ranks.run_rel2.add(run.search_rel2_rank);
        }
    }
    Ok(Some(QueryStats {
        calls: queries.len(),
        calls_per_run: queries.len() as f64 / runs.len() as f64,
        words_mean: mean(&words),
        words_median: median(words).unwrap_or(0.0),
        words: words_hist,
        sentence,
        sentence_ratio: ratio(sentence, queries.len()),
        sentence_branches: branches,
        query_runs,
        sentence_runs,
        sentence_run_ratio: ratio(sentence_runs, query_runs),
        query_tasks: tasks.len(),
        sentence_tasks,
        sentence_task_ratio: ratio(sentence_tasks, tasks.len()),
        added_originals,
        question_mark,
        ending,
        with_k: queries.iter().filter(|q| q.k.is_some()).count(),
        analysis_m: fingerprints.m.clone(),
        analysis_m_mixed: fingerprints.m_mixed.clone(),
        k_values,
        k_failed_values,
        k_over_cap_calls,
        k_over_cap_failed,
        max_hits,
        rel_ranks,
    }))
}

#[derive(Debug, Serialize)]
pub struct ScoreSummary {
    /// 견준 두 조건(기준, 견줄 것 — 보통 a, B).
    pub conditions: [String; 2],
    /// 이 폴더 실행의 `--model` 값과 실제 모델 ID(init 줄), 결과 줄 `modelUsage` 에 나온 모델 ID.
    pub model: String,
    pub actual_model: String,
    pub result_models: BTreeSet<String>,
    /// 실행에 쓴 claude 실행 파일의 sha256(조건 기록. 옛 기록에는 없어 빈 칸).
    pub claude_sha256: String,
    /// 판정 파일과 번호([`ArmSummary::first_grade_sources`] 의 번호).
    pub qrels: Vec<QrelsFile>,
    /// 도구·MCP 서버 칸을 뺀 init 구성 지문의 집합이 견준 두 조건에서 같은가(두 칸 말고는 같은 구성으로 떴는가).
    pub init_core_shared: bool,
    pub runs: usize,
    pub tasks: usize,
    /// 두 조건 모두 실행이 있는 과제 수(짝 비교 단위).
    pub paired_tasks: usize,
    /// 과제·조건별 반복 수의 최소·최대.
    pub reps_min: usize,
    pub reps_max: usize,
    /// 계획(과제 × 반복 × 두 조건)이 다 찼고 서버가 상한을 지켰나. 어긋난 곳은 `incomplete`(검색 hit 가 그 실행의
    /// 상한을 넘은 실행 포함).
    pub complete: bool,
    pub incomplete: Vec<String>,
    /// `--skip-arm` 으로 채점 전에 뺀 실행 수(조건별, 실패 시도는 세지 않는다). 뺀 것이 없으면 쓰지 않는다.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub skipped_arm_runs: BTreeMap<String, usize>,
    pub unjudged_pairs: usize,
    /// 지표 파일을 썼나(판정이 다 있고, 검색 hit 가 상한을 넘은 실행이 없고, 계획이 다 찼거나 `allow_partial`).
    pub metrics_written: bool,
    /// 값이 없는 실행이 있어 두 조건 모두 쓰지 않은 지표와 사유. 한쪽이 b-bash 면 [`B_MCP_ONLY`]
    /// (`search_result_bytes`·`search_hits`)도 뺀다.
    pub skipped_metrics: BTreeMap<String, String>,
    /// 둘째 조건(B)이 API 응답마다 더 싣는 고정 맥락: 과제마다 첫 턴 맥락의 (둘째 평균 − 첫째 평균), 그 중앙값.
    /// `input_tokens_net.<둘째>.tsv`(둘째 처리 입력 − 이 값 × 턴 수)를 낸다. 사후 보조 분석용이다. 두 B 를 견주면
    /// 도구 설명·안내 한 줄의 차이만큼이다.
    pub b_fixed_overhead: Option<f64>,
    pub arms: BTreeMap<String, ArmSummary>,
}

/// 지표 이름과 실행에서 값을 꺼내는 법(None = 아직 모름).
type Metric = (&'static str, fn(&RunScore) -> Option<f64>);

const METRICS: [Metric; 17] = [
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
    ("result_bytes", |s| Some(s.result_bytes as f64)),
    ("search_result_bytes", |s| {
        Some(s.search_result_bytes as f64)
    }),
    // 결정 026: 성공한 검색 호출 수(`runs.tsv` 의 `search_calls` 칸과 같은 뜻)와 종류별 도구 호출 수(`tool_calls`
    // 처럼 거절·오류 난 호출도 센다).
    ("search_calls", |s| Some(s.search_calls as f64)),
    ("read_calls", |s| Some(s.read_calls as f64)),
    ("grep_calls", |s| Some(s.grep_calls as f64)),
    ("glob_calls", |s| Some(s.glob_calls as f64)),
];

/// 지표 파일은 쓰지 않고 요약의 조건별 평균(`means`)에만 내는 값.
const MEAN_ONLY: [Metric; 1] = [("search_hits", |s| Some(s.search_hits as f64))];

/// MCP 검색(b-mcp·b-mcp-k10)에서만 재는 값과, 한쪽이 b-bash 일 때 빼는 사유. 한쪽이 b-bash 면 지표 파일·평균을 내지
/// 않고 `skipped_metrics` 에 사유를 적는다.
/// - 결과 바이트·hit: b-bash 의 검색(`vault-search`)은 Bash 결과라 검색 바이트·hit 로 가르지 못한다(0 이 "검색 결과
///   0 B·hit 0"으로 읽히지 않게).
/// - 검색 호출 수: b-bash 는 `vault-search` 조각이 든 Bash 호출 수라(`vault-search a; vault-search b` 가 1) MCP 검색
///   호출과 단위가 다르다.
const B_MCP_ONLY: [(&str, &str); 3] = [
    ("search_result_bytes", B_MCP_ONLY_REASON),
    ("search_hits", B_MCP_ONLY_REASON),
    ("search_calls", B_BASH_CALLS_REASON),
];
const B_MCP_ONLY_REASON: &str = "b-bash 의 검색 결과는 Bash 결과(other_result_bytes)에 든다";
const B_BASH_CALLS_REASON: &str =
    "b-bash 의 검색 호출은 vault-search 조각이 든 Bash 호출 수라 MCP 검색 호출과 단위가 다르다";

/// 반복이 둘 이상인 채점에서 반복마다 따로도 쓰는 지표(`<지표>.<조건>.r<n>.tsv`, 과제별 그 반복의 값). 같은 조건의
/// 반복끼리 견주는 보정(A/A)용이다(결정 026).
const PER_REP: [&str; 2] = ["reach", "input_tokens"];

/// 지표 파일이 아닌 덧붙인 출력의 이름 머리(`<머리>.<조건>.tsv`). 지난 채점의 것을 지울 때 함께 지운다.
const EXTRA_OUTPUTS: [&str; 2] = ["search_used", "input_tokens_net"];
/// 모든 조건(enum 선언 순서). 새 조건도 여기 저절로 든다.
fn all_tools() -> &'static [Tools] {
    <Tools as clap::ValueEnum>::value_variants()
}

/// 조건 이름이 붙은 지난 채점 출력인가(모든 조건 이름을 본다 — 조건을 바꿔 다시 채점해도 옛 파일이 남지 않게).
/// 반복별 파일([`PER_REP`])은 반복 번호와 상관없이 지운다(반복 수를 줄여 다시 채점해도 남지 않게).
fn is_metric_output(name: &str) -> bool {
    let all = all_tools();
    METRICS
        .iter()
        .map(|(metric, _)| *metric)
        .chain(EXTRA_OUTPUTS)
        .any(|head| {
            all.iter()
                .any(|tools| name == format!("{head}.{}.tsv", tools.name()))
        })
        // 조건 이름이 `b` 하나이던 옛 채점의 출력.
        || METRICS
            .iter()
            .map(|(metric, _)| *metric)
            .chain(EXTRA_OUTPUTS)
            .any(|head| name == format!("{head}.b.tsv"))
        || PER_REP.iter().any(|head| {
            all.iter().any(|tools| {
                name.strip_prefix(&format!("{head}.{}.r", tools.name()))
                    .and_then(|rest| rest.strip_suffix(".tsv"))
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
        })
}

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
            ("claude sha256".to_owned(), log.claude_sha256.clone()),
            ("트리".to_owned(), log.tree.clone()),
            ("넘긴 환경".to_owned(), log.env_passed.join(",")),
            ("지운 환경".to_owned(), log.env_removed.join(",")),
            ("고정 환경".to_owned(), log.env_set.join(",")),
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

/// 판정 파일들을 합친다: (qid, docid) → (등급, 파일 번호 0부터). 같은 쌍이 두 파일에 있으면(등급이 같아도) 오류다.
fn merge_qrels(paths: &[PathBuf]) -> Result<HashMap<(String, String), (i32, usize)>> {
    let mut grades: HashMap<(String, String), (i32, usize)> = HashMap::new();
    for (index, path) in paths.iter().enumerate() {
        let qrels = Qrels::from_path(path)?;
        for (qid, judgments) in qrels.iter() {
            for (docid, &grade) in judgments {
                let key = (qid.to_owned(), docid.clone());
                if let Some((_, first)) = grades.insert(key, (grade, index)) {
                    bail!(
                        "({qid}, {docid}) 가 판정 파일 {} 와 {} 에 모두 있다 — 판정 파일끼리 쌍이 겹치면 어느 판정을 쓸지 정할 수 없다",
                        paths[first].display(),
                        path.display()
                    );
                }
            }
        }
    }
    Ok(grades)
}

/// 실행 기록에 점수를 매겨 `runs.tsv`·`unjudged.tsv`·`missing.tsv`·`queries.tsv`·`<지표>.<조건>.tsv`·`summary.json`
/// 을 쓴다.
pub fn score(options: &ScoreOptions<'_>) -> Result<ScoreSummary> {
    ensure!(options.reps >= 1, "--reps 는 1 이상이다");
    let [arm_a, arm_b] = options.arms;
    ensure!(
        arm_a != arm_b,
        "채점은 서로 다른 두 조건을 견준다(받은 것: {} 둘)",
        arm_a.name()
    );
    if let Some(both) = options
        .arms
        .iter()
        .find(|tools| options.skip_arms.contains(tools))
    {
        bail!("{} 를 견줄 조건과 뺄 조건에 함께 줬다", both.name());
    }
    let grades = merge_qrels(options.qrels)?;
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
    let graded = |qid: &str, relative: &str| -> Option<(i32, usize)> {
        grades
            .get(&(qid.to_owned(), notes::docid(relative)))
            .copied()
    };
    let grade = |qid: &str, relative: &str| graded(qid, relative).map(|(grade, _)| grade);
    let mut names: Vec<String> = fs::read_dir(options.runs)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_>>()?;
    names.sort();
    let mut logs = Vec::new();
    let mut failures: BTreeMap<Tools, Vec<RunLog>> = BTreeMap::new();
    let mut skipped_arm_runs: BTreeMap<String, usize> = BTreeMap::new();
    for name in &names {
        if !name.ends_with(".meta.json") {
            continue;
        }
        let log = read_log(&options.runs.join(name))?;
        // 뺄 조건의 실행은 어떤 대조·출력보다 먼저 뺀다(실패 시도는 세지 않고 뺀다).
        if options.skip_arms.contains(&log.tools) {
            if !name.contains(".failed-") {
                *skipped_arm_runs
                    .entry(log.tools.name().to_owned())
                    .or_insert(0) += 1;
            }
            continue;
        }
        if name.contains(".failed-") {
            failures.entry(log.tools).or_default().push(log);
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
        let mut score = score_run(log, &transcript, tree, &files, &grade);
        score.first_grade_source = match score.paths.first() {
            None => "none".to_owned(),
            Some(None) => "missing".to_owned(),
            Some(Some(path)) => graded(&score.qid, path)
                .map_or("unjudged".to_owned(), |(_, file)| (file + 1).to_string()),
        };
        for (path, g) in score.paths.iter().zip(&score.grades) {
            if let (Some(path), None) = (path, g) {
                unjudged.insert((score.qid.clone(), path.clone()));
            }
        }
        scores.push((score, transcript));
    }
    fs::create_dir_all(options.out)?;
    // b-mcp 질의 꼴(규칙 `f`): 질의나 서버 기록이 있을 때만 분석기(ko-dic 사전)를 싣는다. 규칙 `f` 는 서버와 같은
    // 분석으로 재야 하므로, 서버 색인의 분석 fingerprint 가 이 채점기의 M-mixed 와 다르면 매기지 않는다.
    let mut analyses: HashMap<String, crate::ab_query::QueryAnalysis> = HashMap::new();
    let mut fingerprints = crate::ab_query::AnalysisFingerprints::default();
    if scores.iter().any(|(s, _)| !s.queries.is_empty()) || logs.iter().any(|l| l.mcp.is_some()) {
        let analyzer = crate::ab_query::QueryAnalyzer::new()?;
        fingerprints = analyzer.fingerprints()?;
        for log in &logs {
            if let Some(mcp) = &log.mcp {
                ensure!(
                    mcp.analysis == fingerprints.m_mixed,
                    "{} 의 검색 서버 색인 분석 fingerprint {} 가 이 채점기의 M-mixed 분석 fingerprint {} 와 다르다 — 규칙 f(문장형)는 서버와 같은 분석기로 재야 한다. 그 색인을 만든 hapax 와 같은 hapax-core 로 빌드한 hapax-bench 로 채점한다",
                    log.id,
                    mcp.analysis,
                    fingerprints.m_mixed
                );
            }
        }
        for (s, _) in &scores {
            for q in &s.queries {
                if !analyses.contains_key(&q.query) {
                    analyses.insert(q.query.clone(), analyzer.analyze(&q.query)?);
                }
            }
        }
    }

    // 새 칸(`line_suffix`·`first_grade_source`·`init_core`, 도구 결과 크기·검색 hit 칸, 종류별 도구 호출 수)은 끝에
    // 붙인다(앞 칸의 자리는 그대로).
    let mut table = String::from(
        "id\tqid\trep\ttools\ttimed_out\tresult_before_timeout\tanswered\tanswer_format\tgrades\tmissing\treach\tany\ttop2\tinput_tokens\toutput_tokens\tthinking_tokens\tfirst_context\tlast_context\tturn_input_tokens\tturns\ttool_calls\ttools_used\ttool_errors\tpermission_denials\tsearch_calls\tsearch_failures\tother_bash\twall_secs\tcost_usd\tinit_profile\tline_suffix\tfirst_grade_source\tinit_core\tresult_bytes\tsearch_result_bytes\tread_result_bytes\tgrep_result_bytes\tglob_result_bytes\tother_result_bytes\tsearch_hits\tsearch_unjudged_hits\tsearch_offtree_hits\tsearch_rel_rank\tfirst_search_rel_rank\tsearch_rel2_rank\tread_calls\tgrep_calls\tglob_calls\n",
    );
    // 순위가 없으면 `-`(queries.tsv 와 같다).
    let rank = |r: Option<usize>| r.map_or("-".to_owned(), |r| r.to_string());
    let opt = |v: Option<f64>| v.map_or("?".to_owned(), |v| v.to_string());
    let opt_u = |v: Option<u64>| v.map_or("?".to_owned(), |v| v.to_string());
    let mut missing_text = String::new();
    let mut queries_text = String::new();
    let flat = |text: &str| text.replace(['\t', '\n', '\r'], " ");
    for (s, transcript) in &scores {
        write!(
            table,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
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
            s.init_profile,
            s.line_suffix,
            s.first_grade_source,
            s.init_core
        )?;
        writeln!(
            table,
            "\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            s.result_bytes,
            s.search_result_bytes,
            s.read_result_bytes,
            s.grep_result_bytes,
            s.glob_result_bytes,
            s.other_result_bytes,
            s.search_hits,
            s.search_unjudged_hits,
            s.search_offtree_hits,
            rank(s.search_rel_rank),
            rank(s.first_search_rel_rank),
            rank(s.search_rel2_rank),
            s.read_calls,
            s.grep_calls,
            s.glob_calls
        )?;
        // 답이 없거나 트리에 없는 경로는 원문을 남겨 형식 탓인지 눈으로 볼 수 있게 한다(비공개 출력).
        if !s.answered {
            let text = transcript
                .result
                .as_ref()
                .and_then(|r| r["result"].as_str())
                .unwrap_or("");
            let start = text.char_indices().rev().nth(199).map_or(0, |(i, _)| i);
            writeln!(
                missing_text,
                "{}\t{}\t{}",
                s.id,
                s.answer_format,
                flat(&text[start..])
            )?;
        }
        for (raw, path) in s.answer.iter().zip(&s.paths) {
            if path.is_none() {
                writeln!(missing_text, "{}\tmissing\t{}", s.id, flat(raw))?;
            }
        }
        // b-mcp 검색 질의(비공개 출력 — 질의 글은 과제에서 나온다). `added` 는 M-mixed 가 더한 원형과 품사 태그다.
        for (n, q) in s.queries.iter().enumerate() {
            let analysis = &analyses[&q.query];
            let added: Vec<String> = analysis.added.iter().map(|a| a.label()).collect();
            write!(
                queries_text,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                s.id,
                s.qid,
                s.rep,
                n + 1,
                q.k.as_deref().unwrap_or("-"),
                q.ok,
                query_words(&q.query),
                query_label(analysis.sentence.is_some(), sentence_form(&q.query)),
                if added.is_empty() {
                    "-".to_owned()
                } else {
                    flat(&added.join(","))
                },
                flat(&q.query)
            )?;
            // 새 칸(hit 집계)은 끝에 붙인다. 실패한 호출은 모두 `-`.
            match &q.hits {
                Some(h) => writeln!(
                    queries_text,
                    "\t{}\t{}\t{}\t{}",
                    h.hits,
                    h.unjudged,
                    rank(h.rel_rank),
                    rank(h.rel2_rank)
                )?,
                None => writeln!(queries_text, "\t-\t-\t-\t-")?,
            }
        }
    }
    fs::write(options.out.join("runs.tsv"), table)?;
    let write_or_remove = |name: &str, text: &str, header: &str| -> Result<()> {
        let path = options.out.join(name);
        if text.is_empty() {
            if path.exists() {
                fs::remove_file(&path)?;
            }
        } else {
            fs::write(&path, format!("{header}{text}"))?;
        }
        Ok(())
    };
    write_or_remove("missing.tsv", &missing_text, "")?;
    write_or_remove(
        "queries.tsv",
        &queries_text,
        "id\tqid\trep\tn\tk\tok\twords\tsentence\tadded\tquery\thits\tunjudged_hits\trel_rank\trel2_rank\n",
    )?;
    let mut unjudged_text = String::new();
    for (qid, path) in &unjudged {
        writeln!(unjudged_text, "{qid}\t{path}")?;
    }
    write_or_remove("unjudged.tsv", &unjudged_text, "")?;

    // 과제·조건별 실행 묶음과 계획 대조.
    let scores: Vec<RunScore> = scores.into_iter().map(|(s, _)| s).collect();
    let mut groups: BTreeMap<(String, Tools), Vec<&RunScore>> = BTreeMap::new();
    for s in &scores {
        groups.entry((s.qid.clone(), s.tools)).or_default().push(s);
    }
    let mut incomplete = Vec::new();
    let planned: BTreeSet<&str> = options.tasks.iter().map(String::as_str).collect();
    for qid in options.tasks {
        for tools in options.arms {
            let n = groups.get(&(qid.clone(), tools)).map_or(0, Vec::len);
            if n != options.reps {
                incomplete.push(format!("{qid} {}: {n}/{}", tools.name(), options.reps));
            }
        }
    }
    for s in &scores {
        if !options.arms.contains(&s.tools) {
            incomplete.push(format!("{}: 계획 밖 조건 {}", s.id, s.tools.name()));
        } else if !planned.contains(s.qid.as_str()) {
            incomplete.push(format!("{}: 계획 밖 과제", s.id));
        } else if s.rep > options.reps {
            incomplete.push(format!("{}: 계획 밖 반복", s.id));
        }
    }
    // 검색 hit 가 그 실행의 서버 상한을 넘는 호출이 있으면 상한 조건이 선 것이 아니다(결정 026). 실행마다 한 줄,
    // N 은 그 실행 호출의 hit 최댓값이다. `incomplete` 에도 적고, 판정 없는 경로처럼 `--allow-partial` 이어도 지표를
    // 막는다(과제를 뺄 때 쓰는 `--allow-partial` 이 상한 확인까지 면제하지 않게).
    let over_cap: Vec<String> = scores
        .iter()
        .filter_map(|s| {
            let most = s
                .queries
                .iter()
                .filter_map(|q| q.hits.map(|h| h.hits))
                .max()?;
            (most > s.search_max_k).then(|| {
                format!(
                    "{}: 검색 hit {most} 이 상한 {} 을 넘는다",
                    s.id, s.search_max_k
                )
            })
        })
        .collect();
    incomplete.extend(over_cap.iter().cloned());
    let complete = incomplete.is_empty();
    let tasks: BTreeSet<&str> = scores.iter().map(|s| s.qid.as_str()).collect();
    let paired: Vec<&str> = tasks
        .iter()
        .copied()
        .filter(|qid| {
            groups.contains_key(&((*qid).to_owned(), arm_a))
                && groups.contains_key(&((*qid).to_owned(), arm_b))
        })
        .collect();
    let reps: Vec<usize> = groups.values().map(Vec::len).collect();
    // 지난 채점의 지표 파일을 먼저 지운다. 이번에 못 쓰는 지표가 옛 값으로 남지 않게.
    for entry in fs::read_dir(options.out)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if is_metric_output(&name) {
            fs::remove_file(options.out.join(&name))?;
        }
    }
    let metrics_written =
        unjudged.is_empty() && over_cap.is_empty() && (complete || options.allow_partial);
    let mut skipped_metrics = BTreeMap::new();
    let mut b_fixed_overhead = None;
    if metrics_written {
        if options.arms.contains(&Tools::BBash) {
            for (metric, reason) in B_MCP_ONLY {
                skipped_metrics.insert(metric.to_owned(), reason.to_owned());
            }
        }
        for (metric, value) in METRICS {
            if skipped_metrics.contains_key(metric) {
                continue;
            }
            let mut texts = [String::new(), String::new()];
            let mut without_value = 0;
            for qid in &paired {
                for (slot, tools) in options.arms.into_iter().enumerate() {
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
            for (slot, tools) in options.arms.into_iter().enumerate() {
                fs::write(
                    options.out.join(format!("{metric}.{}.tsv", tools.name())),
                    &texts[slot],
                )?;
            }
        }
        // 반복별 파일(보정용 A/A, 결정 026): 반복이 둘 이상이면 과제마다 그 반복 실행 하나의 값. 과제 평균 파일을
        // 쓴 지표만 쓴다(값이 빠진 실행이 있으면 위에서 빠졌다). 그 반복이 없는 과제(`--allow-partial`)는 줄이 없다.
        if options.reps >= 2 {
            for (metric, value) in METRICS
                .into_iter()
                .filter(|(metric, _)| PER_REP.contains(metric))
            {
                if skipped_metrics.contains_key(metric) {
                    continue;
                }
                for tools in options.arms {
                    for rep in 1..=options.reps {
                        let mut text = String::new();
                        for qid in &paired {
                            let run = groups[&((*qid).to_owned(), tools)]
                                .iter()
                                .find(|s| s.rep == rep);
                            if let Some(v) = run.and_then(|s| value(s)) {
                                writeln!(text, "{qid}\t{v}")?;
                            }
                        }
                        fs::write(
                            options
                                .out
                                .join(format!("{metric}.{}.r{rep}.tsv", tools.name())),
                            text,
                        )?;
                    }
                }
            }
        }
        // 검색 도구가 있는 조건마다(a 는 없다).
        for tools in options.arms.into_iter().filter(|tools| *tools != Tools::A) {
            let mut text = String::new();
            for qid in &paired {
                let runs = &groups[&((*qid).to_owned(), tools)];
                let used = runs.iter().filter(|s| s.search_calls > 0).count();
                writeln!(text, "{qid}\t{}", used as f64 / runs.len() as f64)?;
            }
            fs::write(
                options
                    .out
                    .join(format!("search_used.{}.tsv", tools.name())),
                text,
            )?;
        }
        // 사후 보조 분석: 둘째 조건의 고정 맥락(도구 설명·안내 한 줄)을 응답마다 뺀 처리 입력.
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
                    task_mean(qid, arm_b, |s| s.first_context as f64)
                        - task_mean(qid, arm_a, |s| s.first_context as f64)
                })
                .collect(),
        );
        if let Some(overhead) = b_fixed_overhead {
            let mut text = String::new();
            for qid in &paired {
                let net: Vec<f64> = groups[&((*qid).to_owned(), arm_b)]
                    .iter()
                    .map(|s| s.input_tokens as f64 - overhead * s.turns as f64)
                    .collect();
                writeln!(text, "{qid}\t{}", mean(&net))?;
            }
            fs::write(
                options
                    .out
                    .join(format!("input_tokens_net.{}.tsv", arm_b.name())),
                text,
            )?;
        }
    }

    let mut arms = BTreeMap::new();
    for &tools in all_tools() {
        let runs: Vec<&RunScore> = scores.iter().filter(|s| s.tools == tools).collect();
        if runs.is_empty() {
            continue;
        }
        let fraction = |n: usize| n as f64 / runs.len() as f64;
        let arm_failures = failures.get(&tools).map_or(&[][..], Vec::as_slice);
        let mut failed_by_kind = BTreeMap::new();
        for log in arm_failures {
            *failed_by_kind
                .entry(failure_kind(log).to_owned())
                .or_insert(0) += 1;
        }
        let interrupted_attempts = failed_by_kind
            .get(FailureKind::Interrupted.as_str())
            .copied()
            .unwrap_or(0);
        let mut summary = ArmSummary {
            runs: runs.len(),
            timed_out: runs.iter().filter(|s| s.timed_out).count(),
            result_before_timeout: runs.iter().filter(|s| s.result_before_timeout).count(),
            unanswered: runs.iter().filter(|s| !s.answered).count(),
            empty_answers: runs.iter().filter(|s| s.answer_format == "empty").count(),
            lenient_answers: runs.iter().filter(|s| s.answer_format == "lenient").count(),
            line_suffix_answers: runs.iter().filter(|s| s.line_suffix > 0).count(),
            missing_paths: runs.iter().map(|s| s.missing).sum(),
            first_grade_sources: BTreeMap::new(),
            failed_attempts: arm_failures.len() - interrupted_attempts,
            interrupted_attempts,
            failed_by_kind,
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
            synthetic_runs: runs.iter().filter(|s| s.synthetic > 0).count(),
            queries: query_stats(&runs, &analyses, &fingerprints)?,
            init_profiles: BTreeMap::new(),
            init_core_profiles: BTreeMap::new(),
            plugin_sets: BTreeMap::new(),
            started: StartedRange {
                first_unix: runs.iter().map(|s| s.started_unix).min().unwrap_or(0),
                last_unix: runs.iter().map(|s| s.started_unix).max().unwrap_or(0),
                runs: runs.len(),
            },
        };
        if metrics_written {
            for (metric, value) in METRICS.into_iter().chain(MEAN_ONLY) {
                if skipped_metrics.contains_key(metric) {
                    continue;
                }
                let values: Vec<f64> = runs.iter().filter_map(|s| value(s)).collect();
                if !values.is_empty() {
                    summary.means.insert(metric.to_owned(), mean(&values));
                }
            }
        }
        for s in &runs {
            *summary
                .init_profiles
                .entry(s.init_profile.clone())
                .or_insert(0) += 1;
            *summary
                .init_core_profiles
                .entry(s.init_core.clone())
                .or_insert(0) += 1;
            *summary
                .first_grade_sources
                .entry(s.first_grade_source.clone())
                .or_insert(0) += 1;
        }
        for s in &runs {
            *summary.plugin_sets.entry(s.plugins.join(",")).or_insert(0) += 1;
        }
        arms.insert(tools.name().to_owned(), summary);
    }
    let cores = |tools: Tools| -> BTreeSet<&String> {
        arms.get(tools.name())
            .map(|arm| arm.init_core_profiles.keys().collect())
            .unwrap_or_default()
    };
    let init_core_shared = cores(arm_a) == cores(arm_b);
    let mut qrels_files: Vec<QrelsFile> = options
        .qrels
        .iter()
        .enumerate()
        .map(|(i, path)| QrelsFile {
            n: i + 1,
            path: path.display().to_string(),
            pairs: 0,
        })
        .collect();
    for (_, file) in grades.values() {
        qrels_files[*file].pairs += 1;
    }
    let summary = ScoreSummary {
        conditions: [arm_a.name().to_owned(), arm_b.name().to_owned()],
        model: logs[0].model.clone(),
        actual_model: logs[0].actual_model.clone(),
        result_models: logs
            .iter()
            .flat_map(|log| log.result_models.iter().cloned())
            .collect(),
        claude_sha256: logs[0].claude_sha256.clone(),
        qrels: qrels_files,
        init_core_shared,
        runs: scores.len(),
        tasks: tasks.len(),
        paired_tasks: paired.len(),
        reps_min: reps.iter().copied().min().unwrap_or(0),
        reps_max: reps.iter().copied().max().unwrap_or(0),
        complete,
        incomplete,
        skipped_arm_runs,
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
            "HAPAX_CONFIG_DIR",
            "ENABLE_TOOL_SEARCH",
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

    #[cfg(unix)]
    fn process_alive(pid: i32) -> bool {
        // SAFETY: 신호 0 은 보내지 않고 있는지만 본다.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// 프로세스가 없거나 좀비다(손자는 init 이 거둘 때까지 잠깐 좀비로 남을 수 있다).
    #[cfg(unix)]
    fn gone(pid: i32) -> bool {
        match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat
                .rsplit(')')
                .next()
                .is_some_and(|rest| rest.trim_start().starts_with('Z')),
            Err(_) => !process_alive(pid),
        }
    }

    /// 가짜 claude: `mode` 파일대로 정상·응답 없음·일하다 시간 초과·오류 결과(529·429)·출력 없음·init 어긋남(도구·
    /// 플러그인·메모리·MCP)·합성 메시지만·트리나 색인 고치기·오래 머묾(`sleep`, SIGTERM 을 무시하는 `stubborn`; 자기와
    /// 자식의 pid 를 `pids` 에 적는다)을 흉내 내고, 받은 플래그·환경을 `env.log` 에 적는다. `--mcp-config` 파일이 있으면
    /// MCP 서버 `hapax` 와 그 도구를 init 에 싣는다(진짜 claude 처럼).
    /// `@DIR@` 는 시험 폴더로 바꾼다(실행기는 이 파일을 출력 폴더 `bin/claude` 로 복사해 띄우므로 `$0` 의 폴더가 아니다).
    const FAKE_CLAUDE: &str = r##"#!/bin/sh
d='@DIR@'
[ "$1" = "--version" ] && { echo "${HOME:-unset} ${DISABLE_AUTOUPDATER:-unset} ${ENABLE_TOOL_SEARCH:-unset} ${ZDOTDIR:+zdot}" >> "$d/version.env"; cat "$d/version"; exit 0; }
tools=""; perm=""; mcp=""; settings=""; safe=nosafe; prev=""
for a in "$@"; do
  case "$prev" in
    --tools) tools="$a" ;;
    --permission-mode) perm="$a" ;;
    --mcp-config) mcp="$a" ;;
    --settings) settings="$a" ;;
  esac
  [ "$a" = "--safe-mode" ] && safe=safe
  prev="$a"
done
input=$(cat)
mode=$(cat "$d/mode")
if command -v vault-search >/dev/null 2>&1; then onpath=onpath; else onpath=offpath; fi
if [ -d "${ZDOTDIR:-/nonexistent}" ]; then zdot=zdot; else zdot=nozdot; fi
if [ -n "$mcp" ] && [ -f "$mcp" ]; then mcpcfg=mcp; else mcpcfg=nomcp; fi
# 받은 --mcp-config 파일 이름과, 프롬프트 안내에 상한("최대 10")이 있었는지.
[ -n "$mcp" ] && echo "$(basename "$mcp") $(printf '%s\n' "$input" | grep -c '최대 10')" >> "$d/mcp.log"
echo "$tools ${HOME:-unset} ${HAPAX_VAULT_CORPUS:-unset} ${DISABLE_AUTOUPDATER:-unset} ${ENABLE_TOOL_SEARCH:-unset} ${CLAUDE_CODE_DISABLE_CLAUDE_MDS:-unset} $onpath $(printf '%s\n' "$input" | grep -c vault-search) $(printf '%s\n' "$input" | grep -c mcp__hapax__search) $zdot $mcpcfg $safe $settings" >> "$d/env.log"
[ "$mode" = crash ] && exit 1
[ "$mode" = hang ] && { sleep 5; exit 0; }
[ "$mode" = sleep ] && { sleep 30 & echo "$$ $!" > "$d/pids"; wait; exit 0; }
[ "$mode" = stubborn ] && { trap '' TERM; sleep 30 & echo "$$ $!" > "$d/pids"; wait; exit 0; }
[ "$mode" = touch ] && echo x >> a.md
[ "$mode" = touchindex ] && echo x >> "$(dirname "$mcp")/index.idx"
[ "$mode" = badtools ] && tools="Read,Write"
# halt: 첫 과제는 도구가 어긋나(바로 멈춤), 다른 과제는 2초 뒤 529 를 받는다(다시 돌 수 있는 실패).
if [ "$mode" = halt ]; then
  case "$input" in *첫*) tools="Read,Write" ;; *) sleep 2 ;; esac
fi
[ "$mode" = toolsearch ] && tools="$tools,ToolSearch"
plugins='[]'
[ "$mode" = plugin ] && plugins='[{"name":"x","source":"x@local"}]'
memory=''
[ "$mode" = memory ] && memory=',"memory_paths":{"auto":"/x/memory"}'
list=$(printf '%s' "$tools" | sed 's/[^,][^,]*/"&"/g')
servers='[]'
if [ "$mcpcfg" = mcp ]; then
  list="$list,\"mcp__hapax__search\""
  servers='[{"name":"hapax","status":"connected"}]'
  [ "$mode" = mcpfail ] && servers='[{"name":"hapax","status":"failed"}]'
fi
result='{"type":"result","subtype":"success","is_error":false,"api_error_status":null,"result":"ANSWER: a.md","total_cost_usd":0.5,"num_turns":1,"modelUsage":{"claude-fake-1":{}},"usage":{"input_tokens":1,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":4}}'
[ "$mode" = noinit ] && { echo "$result"; exit 0; }
[ "$mode" = auth0 ] && { printf '{"type":"result","subtype":"success","is_error":true,"api_error_status":401,"result":"Invalid API key"}\n'; exit 1; }
printf '{"type":"system","subtype":"init","cwd":"%s","tools":[%s],"mcp_servers":%s,"model":"%s","permissionMode":"%s","claude_code_version":"9.9.9","plugins":%s,"agents":["statusline-setup"]%s}\n' "$(pwd -P)" "$list" "$servers" "$(cat "$d/model")" "$perm" "$plugins" "$memory"
[ "$mode" = noturn ] && { echo "$result"; exit 0; }
[ "$mode" = ratelimit0 ] && { echo '{"type":"assistant","message":{"id":"s1","model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0},"content":[{"type":"text","text":"API Error: 429"}]}}'; printf '{"type":"result","subtype":"success","is_error":true,"api_error_status":429,"result":"API Error: 429 rate limited"}\n'; exit 1; }
[ "$mode" = synthetic ] && { echo '{"type":"assistant","message":{"id":"s1","model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0},"content":[{"type":"text","text":"API Error"}]}}'; sleep 5; exit 0; }
echo '{"type":"assistant","message":{"id":"m1","model":"claude-fake-1","usage":{"input_tokens":1,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":1},"content":[{"type":"text","text":"ANSWER: a.md"}]}}'
[ "$mode" = slowturn ] && { sleep 5; exit 0; }
[ "$mode" = error ] || [ "$mode" = halt ] && { printf '{"type":"result","subtype":"success","is_error":true,"api_error_status":529,"result":"API Error: 529"}\n'; exit 1; }
[ "$mode" = ratelimit ] && { printf '{"type":"result","subtype":"success","is_error":true,"api_error_status":429,"result":"API Error: 429"}\n'; exit 1; }
echo "$result"
"##;

    fn fake_claude(dir: &Path) -> String {
        FAKE_CLAUDE.replace("@DIR@", &dir.to_string_lossy())
    }

    /// 가짜 claude·검색 도구·MCP 서버와 작은 트리.
    struct Fixture {
        dir: PathBuf,
        tree: PathBuf,
        fingerprint: String,
        claude: String,
        search: SearchSetup,
        /// b-mcp·b-mcp-k10 의 가짜 서버(폴더 `mcp`·`mcp-k10`).
        mcp: Vec<crate::ab_mcp::McpSetup>,
        tasks: Vec<(String, String)>,
        env_pass: Vec<(String, String)>,
    }

    #[cfg(unix)]
    fn fixture(name: &str) -> Fixture {
        use crate::testutil::write_executable;
        let dir = std::env::temp_dir().join(format!("hapax-ab-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tree")).unwrap();
        fs::write(dir.join("tree/a.md"), "가\n").unwrap();
        let tree = fs::canonicalize(dir.join("tree")).unwrap();
        let (fingerprint, _, _) = notes::tree_fingerprint(&tree).unwrap();
        // 실행 파일들은 다른 프로세스가 쓴다(이 프로세스가 쓰기 fd 를 열면 병렬 시험에서 ETXTBSY 가 날 수 있다).
        let script = dir.join("fake-claude");
        write_executable(&script, &fake_claude(&dir));
        fs::write(dir.join("version"), "9.9.9 (Claude Code)\n").unwrap();
        fs::write(dir.join("model"), "claude-fake").unwrap();
        fs::write(dir.join("mode"), "ok").unwrap();
        fs::create_dir_all(dir.join("bin")).unwrap();
        write_executable(&dir.join("bin/vault-search"), "#!/bin/sh\n");
        let search = SearchSetup {
            bin_dir: dir.join("bin"),
            condition: "s1".into(),
            env: vec![("HAPAX_VAULT_CORPUS".into(), "/c.json".into())],
        };
        let mcp = vec![
            crate::ab_mcp::McpSetup::fake(&dir.join("mcp"), Tools::BMcp),
            crate::ab_mcp::McpSetup::fake(&dir.join("mcp-k10"), Tools::BMcpK10),
        ];
        Fixture {
            claude: script.to_string_lossy().into_owned(),
            dir,
            tree,
            fingerprint,
            search,
            mcp,
            tasks: vec![
                ("p1".to_owned(), "첫 질문".to_owned()),
                ("p2".to_owned(), "둘째 질문".to_owned()),
            ],
            // 부모 환경에서 PATH 만 넘긴다. HOME 은 부모에 있어도 자식에 가지 않아야 한다.
            env_pass: vec![("PATH".to_owned(), std::env::var("PATH").unwrap())],
        }
    }

    impl Fixture {
        fn mode(&self, mode: &str) {
            fs::write(self.dir.join("mode"), mode).unwrap();
        }

        fn calls(&self) -> Vec<String> {
            fs::read_to_string(self.dir.join("env.log"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }

        fn options<'a>(&'a self, out: &'a Path, arms: &'a [Tools]) -> RunOptions<'a> {
            RunOptions {
                tree: &self.tree,
                tree_fingerprint: &self.fingerprint,
                tasks: &self.tasks,
                reps: 1,
                arms,
                seed: 1,
                model: "m",
                claude: &self.claude,
                timeout: Duration::from_secs(30),
                jobs: 2,
                attempts: 2,
                out,
                search: Some(&self.search),
                mcp: &self.mcp,
                env_pass: &self.env_pass,
                signal: None,
                lock: None,
            }
        }
    }

    const ALL: [Tools; 3] = [Tools::A, Tools::BBash, Tools::BMcp];

    /// a·b-mcp·b-mcp-k10 을 한 폴더에서 돌린다(결정 026 의 꼴). a 는 MCP 없이, 두 MCP 조건은 각자의
    /// `--mcp-config`·안내 한 줄·서버 기록으로 돌고, 나머지 조건 칸은 같다. 상한 조건의 서버 준비가 없으면 띄우기 전에
    /// 멈춘다.
    #[cfg(unix)]
    #[test]
    fn run_keeps_each_mcp_condition_on_its_own_server() {
        let fx = fixture("k10");
        let out = fx.dir.join("out");
        let arms = [Tools::A, Tools::BMcp, Tools::BMcpK10];
        let first = run(&fx.options(&out, &arms)).unwrap();
        assert_eq!((first.ran, first.skipped), (6, 0));
        let mut ids: Vec<String> = fs::read_dir(&out)
            .unwrap()
            .filter_map(|e| {
                let name = e.unwrap().file_name().to_string_lossy().into_owned();
                name.strip_suffix(".meta.json").map(str::to_owned)
            })
            .collect();
        ids.sort();
        assert_eq!(
            ids,
            [
                "p1.r1.a",
                "p1.r1.b-mcp",
                "p1.r1.b-mcp-k10",
                "p2.r1.a",
                "p2.r1.b-mcp",
                "p2.r1.b-mcp-k10"
            ]
        );
        // a 는 MCP 설정·안내 없이, 두 MCP 조건은 둘 다 받는다(셸·vault-search 는 셋 다 없다).
        let mut seen = fx.calls();
        seen.sort();
        let a_line = "Read,Grep,Glob unset unset 1 false 1 offpath 0 0 zdot nomcp ";
        let mcp_line = "Read,Grep,Glob unset unset 1 false 1 offpath 0 1 zdot mcp ";
        assert_eq!(seen.len(), 6, "{seen:?}");
        assert_eq!(
            seen.iter().filter(|l| l.starts_with(a_line)).count(),
            2,
            "{seen:?}"
        );
        assert_eq!(
            seen.iter().filter(|l| l.starts_with(mcp_line)).count(),
            4,
            "{seen:?}"
        );
        // 실행마다 제 조건의 설정 파일과 안내를 받았다: b-mcp 는 mcp.json·상한 없음, k10 은 제 파일·"최대 10".
        let mut configs: Vec<String> = fs::read_to_string(fx.dir.join("mcp.log"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        configs.sort();
        assert_eq!(
            configs,
            [
                "mcp.b-mcp-k10.json 1",
                "mcp.b-mcp-k10.json 1",
                "mcp.json 0",
                "mcp.json 0"
            ]
        );
        let b_mcp = read_log(&out.join("p1.r1.b-mcp.meta.json")).unwrap();
        let k10 = read_log(&out.join("p1.r1.b-mcp-k10.meta.json")).unwrap();
        assert_eq!(b_mcp.flags, flags_label(Tools::BMcp));
        assert_eq!(k10.flags, flags_label(Tools::BMcpK10));
        assert!(
            k10.flags.ends_with("--mcp-config mcp.b-mcp-k10.json"),
            "{}",
            k10.flags
        );
        assert_eq!(
            (b_mcp.prompt.as_str(), k10.prompt.as_str()),
            (
                short_sha(prompt(Tools::BMcp, "첫 질문").as_bytes()).as_str(),
                short_sha(prompt(Tools::BMcpK10, "첫 질문").as_bytes()).as_str()
            )
        );
        assert_eq!(
            (b_mcp.search.as_str(), k10.search.as_str()),
            (fx.mcp[0].condition.as_str(), fx.mcp[1].condition.as_str())
        );
        assert_eq!(b_mcp.mcp.as_ref(), Some(&fx.mcp[0].record));
        assert_eq!(k10.mcp.as_ref(), Some(&fx.mcp[1].record));
        assert_eq!(
            (
                b_mcp.mcp.as_ref().unwrap().max_k,
                k10.mcp.as_ref().unwrap().max_k
            ),
            (None, Some(10))
        );
        // 조건 기록 파일: 상한 없는 b-mcp 에는 `max_k` 칸이 없다.
        let raw = |id: &str| -> Value {
            serde_json::from_slice(&fs::read(out.join(format!("{id}.meta.json"))).unwrap()).unwrap()
        };
        assert!(raw("p1.r1.b-mcp")["mcp"].get("max_k").is_none());
        assert_eq!(raw("p1.r1.b-mcp-k10")["mcp"]["max_k"], 10);
        // 사전 확인에서 본 자르기(`cut_check`)도 상한 조건의 기록에만 실린다(준비물의 것 그대로, 두 실행 모두).
        for id in ["p1.r1.b-mcp-k10", "p2.r1.b-mcp-k10"] {
            assert_eq!(
                raw(id)["mcp"]["cut_check"],
                serde_json::json!({"query": "노트", "uncapped_hits": 20, "capped_hits": 10, "tested": true}),
                "{id}"
            );
        }
        for id in ["p1.r1.b-mcp", "p2.r1.b-mcp"] {
            assert!(raw(id)["mcp"].get("cut_check").is_none(), "{id}");
        }
        assert_eq!(
            k10.mcp
                .as_ref()
                .unwrap()
                .cut_check
                .as_ref()
                .map(|c| c.capped_hits),
            Some(10)
        );
        // 조건 대조에서 두 조건은 플래그·프롬프트·검색 도구만 다르다.
        assert_eq!(
            k10.condition_differences(&b_mcp),
            ["플래그", "프롬프트", "검색 도구"]
        );
        let a = read_log(&out.join("p1.r1.a.meta.json")).unwrap();
        assert!(a.mcp.is_none() && a.search.is_empty());
        assert!(!a.flags.contains("--mcp-config"), "{}", a.flags);
        // 다시 돌리면 모두 건너뛴다.
        let again = run(&fx.options(&out, &arms)).unwrap();
        assert_eq!((again.ran, again.skipped), (0, 6));
        // 상한 조건의 서버 준비가 없으면 claude 를 띄우기 전에 멈춘다.
        let calls = fx.calls().len();
        let error = run(&RunOptions {
            mcp: &fx.mcp[..1],
            ..fx.options(&fx.dir.join("no-k10"), &arms)
        })
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("b-mcp-k10 조건에는 MCP 서버 준비가 필요하다"),
            "{error:#}"
        );
        assert_eq!(fx.calls().len(), calls);
        fs::remove_dir_all(&fx.dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_resumes_and_guards_conditions() {
        let fx = fixture("run");
        let out = fx.dir.join("out");
        let base = fx.options(&out, &ALL);
        let first = run(&base).unwrap();
        assert_eq!((first.ran, first.skipped, first.timed_out), (6, 0, 0));
        assert_eq!(first.actual_model, "claude-fake");
        assert_eq!(first.env_passed, ["PATH"]);
        assert_eq!(
            first.env_set,
            [
                "DISABLE_AUTOUPDATER=1",
                "ENABLE_TOOL_SEARCH=false",
                "CLAUDE_CODE_DISABLE_CLAUDE_MDS=1"
            ]
        );
        let mut seen = fx.calls();
        seen.sort();
        // 넘기지 않은 HOME 은 없다. 자동 업데이트·도구 미루기·트리 CLAUDE.md 는 꺼져 있다. 셸 시작 파일 폴더는 셋 다 받는다.
        // `vault-search` 는 b-bash 의 PATH·환경·프롬프트에만, MCP 서버 설정과 그 안내는 b-mcp 에만 있다.
        // `--safe-mode` 는 없고 자동 메모리를 끈다.
        let line = |tools: &str, corpus: &str, path: &str, bash: u8, mcp: u8, cfg: &str| {
            format!(
                "{tools} unset {corpus} 1 false 1 {path} {bash} {mcp} zdot {cfg} nosafe {AGENT_SETTINGS}"
            )
        };
        let a = line("Read,Grep,Glob", "unset", "offpath", 0, 0, "nomcp");
        let bmcp = line("Read,Grep,Glob", "unset", "offpath", 0, 1, "mcp");
        let bbash = line("Read,Grep,Glob,Bash", "/c.json", "onpath", 1, 0, "nomcp");
        assert_eq!(
            seen,
            [&a, &a, &bmcp, &bmcp, &bbash, &bbash].map(String::clone)
        );
        // 판 확인(`--version`)도 실험과 같은 비운 환경으로 부른다(PR #10 재확인).
        assert_eq!(
            fs::read_to_string(fx.dir.join("version.env")).unwrap(),
            "unset 1 false zdot\n"
        );
        let log = read_log(&out.join("p1.r1.b-bash.meta.json")).unwrap();
        assert_eq!(
            (
                log.search.as_str(),
                log.env_passed.as_slice(),
                log.timeout_secs
            ),
            ("s1", &["PATH".to_owned()][..], 30)
        );
        assert!(log.mcp.is_none());
        let log = read_log(&out.join("p1.r1.b-mcp.meta.json")).unwrap();
        assert_eq!(log.search, fx.mcp[0].condition);
        assert_eq!(log.mcp.as_ref(), Some(&fx.mcp[0].record));
        assert!(
            log.flags.ends_with("--mcp-config mcp.json"),
            "{}",
            log.flags
        );
        assert_eq!(log.result_models, ["claude-fake-1"]);
        assert_eq!(log.agents, ["statusline-setup"]);
        assert_eq!((log.jobs, log.seed), (2, 1));
        assert_eq!(
            log.env_values.get("PATH").map(String::as_str),
            std::env::var("PATH").ok().as_deref()
        );
        assert_eq!(log.env_set, agent_env_label());
        assert_eq!(log.shell_startup, EMPTY_ZDOTDIR);
        assert!(out.join(EMPTY_ZDOTDIR).is_dir());
        // claude 는 출력 폴더 `bin/claude` 로 복사해 띄운다(판 폴더가 지워져도 같은 바이트로 잇는다).
        let copied = fs::canonicalize(out.join("bin/claude")).unwrap();
        assert_eq!(log.claude_path, copied.to_string_lossy());
        let source_sha = crate::ab_mcp::sha256_file(Path::new(&fx.claude)).unwrap();
        assert_eq!(log.claude_sha256, source_sha);
        assert_eq!(crate::ab_mcp::sha256_file(&copied).unwrap(), source_sha);
        assert_eq!(
            log.claude_source,
            fs::canonicalize(&fx.claude).unwrap().to_string_lossy()
        );
        assert_eq!(
            (first.claude_sha256.as_str(), first.claude_path.as_str()),
            (source_sha.as_str(), log.claude_path.as_str())
        );
        assert_eq!(log.init_profile.len(), 16);
        // 잠금 파일은 지우지 않는다(flock 은 프로세스가 끝나면 풀린다).
        assert!(out.join("ab-run.lock").exists());
        // 다시 돌리면 부르지 않고 건너뛴다.
        let again = run(&base).unwrap();
        assert_eq!((again.ran, again.skipped, fx.calls().len()), (0, 6, 6));

        // 다른 ab-run 이 잡은 폴더에는 들어가지 않는다. 잡은 쪽이 잠금을 넘기면 들어간다. 놓으면 다시 잡을 수 있다.
        let held = OutLock::acquire(&out).unwrap();
        let error = run(&base).unwrap_err();
        assert!(format!("{error:#}").contains("다른 ab-run"), "{error:#}");
        let other = fx.dir.join("elsewhere");
        fs::create_dir_all(&other).unwrap();
        assert!(
            run(&RunOptions {
                lock: Some(&held),
                ..fx.options(&other, &ALL)
            })
            .is_err()
        );
        assert_eq!(
            run(&RunOptions {
                lock: Some(&held),
                ..base
            })
            .unwrap()
            .skipped,
            6
        );
        drop(held);
        assert_eq!(run(&base).unwrap().skipped, 6);

        // 다른 바이트의 --claude 로는 잇지 않는다(복사본과 다르다). 복사본을 주면 잇는다.
        let other_claude = fx.dir.join("fake-claude-2");
        crate::testutil::write_executable(
            &other_claude,
            &format!("{}# 다른 판\n", fake_claude(&fx.dir)),
        );
        let other_claude = other_claude.to_string_lossy().into_owned();
        let error = run(&RunOptions {
            claude: &other_claude,
            ..base
        })
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("이 폴더를 이어 가려면 --claude"),
            "{error:#}"
        );
        let copied = copied.to_string_lossy().into_owned();
        assert_eq!(
            run(&RunOptions {
                claude: &copied,
                ..base
            })
            .unwrap()
            .skipped,
            6
        );

        // ZDOTDIR 폴더에 셸 시작 파일이 생겼으면 돌지 않는다(시작 파일이 아닌 `.zcompdump` 는 괜찮다).
        fs::write(out.join(EMPTY_ZDOTDIR).join(".zcompdump"), "").unwrap();
        assert_eq!(run(&base).unwrap().skipped, 6);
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
        // 셸 시작 파일을 막기 전(W2 파일럿)·도구 미루기를 끄기 전의 기록에는 이어 붙이지 않는다.
        let meta = out.join("p1.r1.a.meta.json");
        let saved = read_log(&meta).unwrap();
        let mut old = saved.clone();
        old.shell_startup.clear();
        old.env_set = vec!["DISABLE_AUTOUPDATER=1".into()];
        write_json_atomic(&meta, &old).unwrap();
        let error = run(&base).unwrap_err();
        assert!(
            format!("{error:#}").contains("다른 칸: 고정 환경·셸 시작 파일"),
            "{error:#}"
        );
        // 판이 다르고 실행 파일 경로가 없는 옛 기록이면 그렇다고 알린다.
        let mut old = saved.clone();
        old.cli_version = "1.0.0 (Claude Code)".into();
        old.claude_path.clear();
        write_json_atomic(&meta, &old).unwrap();
        let error = format!("{:#}", run(&base).unwrap_err());
        assert!(
            error.contains("경로가 없다(옛 기록)") && error.contains("1.0.0"),
            "{error}"
        );
        // 기록의 claude sha256 이 다르면(복사본을 바꿔 넣었다) 멈춘다. sha256 이 없는 옛 기록이면 그렇다고 알린다.
        let mut old = saved.clone();
        old.claude_sha256 = "0".repeat(64);
        write_json_atomic(&meta, &old).unwrap();
        let error = format!("{:#}", run(&base).unwrap_err());
        assert!(error.contains("다른 칸: claude 실행 파일"), "{error}");
        old.claude_sha256.clear();
        write_json_atomic(&meta, &old).unwrap();
        let error = format!("{:#}", run(&base).unwrap_err());
        assert!(error.contains("sha256 이 없다(옛 기록)"), "{error}");
        // 넘긴 환경이 다르면 어느 이름이 다른지 적는다(값은 적지 않는다).
        let mut old = saved.clone();
        old.env_passed = vec!["LANG".into(), "PATH".into()];
        old.env_values.insert("LANG".into(), "비밀-값-ko_KR".into());
        write_json_atomic(&meta, &old).unwrap();
        let error = format!("{:#}", run(&base).unwrap_err());
        assert!(
            error.contains("다른 칸: 넘긴 환경")
                && error.contains("이번에만 있다: []")
                && error.contains("폴더 기록에만 있다: [LANG]")
                && !error.contains("비밀-값"),
            "{error}"
        );
        write_json_atomic(&meta, &saved).unwrap();
        // 실제 모델이 바뀌면 새 실행을 기록하지 않고 멈춘다.
        fs::write(fx.dir.join("model"), "claude-other").unwrap();
        let error = run(&RunOptions { reps: 2, ..base }).unwrap_err();
        assert!(
            format!("{error:#}").contains("실제 모델 claude-other"),
            "{error:#}"
        );
        fs::write(fx.dir.join("model"), "claude-fake").unwrap();

        // 상대 경로 --out 도 절대 경로로 풀어 자식에 준다(풀지 않으면 ZDOTDIR 이 트리 기준으로 풀려 없는 폴더가 된다).
        // 시험의 작업 폴더는 패키지 폴더다. 루트까지 오르지 않는 상대 경로(작업 공간 target 아래)를 써야 트리에서
        // 풀었을 때 다른 곳이 된다.
        let target = Path::new("../../target");
        if target.is_dir() {
            let relative = target.join(format!("hapax-ab-rel-{}", std::process::id()));
            let _ = fs::remove_dir_all(&relative);
            let before = fx.calls().len();
            let ran = run(&fx.options(&relative, &[Tools::A])).unwrap();
            assert_eq!(ran.ran, 2);
            assert!(relative.join("p1.r1.a.meta.json").exists());
            assert!(
                fx.calls()[before..]
                    .iter()
                    .all(|line| line.contains(" zdot ")),
                "{:?}",
                &fx.calls()[before..]
            );
            fs::remove_dir_all(&relative).unwrap();
        }
        fs::remove_dir_all(&fx.dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn failures_are_classified_and_retried_by_kind() {
        let fx = fixture("fail");
        let one = |out: &str| RunOptions {
            out: Box::leak(fx.dir.join(out).into_boxed_path()),
            tasks: &fx.tasks[..1],
            ..fx.options(Path::new(""), &[Tools::A])
        };
        let failed = |out: &str, n: usize| {
            read_log(&fx.dir.join(format!("{out}/p1.r1.a.failed-{n}.meta.json"))).unwrap()
        };
        // 응답을 받은 뒤 시간을 넘긴 실행은 끝난 실행(실패)으로 친다.
        fx.mode("slowturn");
        let timed = run(&RunOptions {
            timeout: Duration::from_secs(1),
            ..one("slow")
        })
        .unwrap();
        assert_eq!((timed.ran, timed.timed_out), (1, 1));
        assert!(
            read_log(&fx.dir.join("slow/p1.r1.a.meta.json"))
                .unwrap()
                .timed_out
        );
        // 응답이 한 번도 없는 시간 초과는 기반 실패로 다시 돌다가 멈춘다.
        fx.mode("hang");
        let error = run(&RunOptions {
            timeout: Duration::from_secs(1),
            ..one("hang")
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("2번 돌려도"), "{error:#}");
        let log = failed("hang", 2);
        assert!(
            log.problem.contains("응답 없음(시간 초과"),
            "{}",
            log.problem
        );
        assert_eq!(failure_kind(&log), "no_response");
        assert!(!fx.dir.join("hang/p1.r1.a.meta.json").exists());
        // 합성 메시지(한도·API 오류 안내)는 응답이 아니다 — 그것뿐인 시간 초과는 끝난 실행이 아니라 다시 돈다.
        fx.mode("synthetic");
        let error = run(&RunOptions {
            timeout: Duration::from_secs(1),
            ..one("synthetic")
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("2번 돌려도"), "{error:#}");
        let log = failed("synthetic", 1);
        assert!(log.problem.contains("합성 메시지 1"), "{}", log.problem);
        assert!(!fx.dir.join("synthetic/p1.r1.a.meta.json").exists());

        // 서버 쪽 오류 결과(529)는 실패 기록으로 남기고 다시 돌다가 멈춘다. 고친 뒤 이으면 기록을 덮지 않는다.
        let flaky = fx.dir.join("flaky");
        fx.mode("error");
        let error = run(&one("flaky")).unwrap_err();
        assert!(format!("{error:#}").contains("2번 돌려도"), "{error:#}");
        let log = failed("flaky", 2);
        assert!(log.problem.contains("API Error: 529"), "{}", log.problem);
        assert_eq!(log.failure_kind, "error_result");
        assert!(!flaky.join("p1.r1.a.meta.json").exists());
        // 조건 기록 없이 출력만 남은 실패 번호(5)도 다시 쓰지 않는다.
        fs::write(flaky.join("p1.r1.a.failed-5.stream.jsonl"), "옛 출력\n").unwrap();
        fx.mode("crash");
        assert!(
            run(&RunOptions {
                attempts: 1,
                ..one("flaky")
            })
            .is_err()
        );
        assert!(failed("flaky", 6).problem.contains("응답 없음(끝남"));
        assert_eq!(
            fs::read_to_string(flaky.join("p1.r1.a.failed-5.stream.jsonl")).unwrap(),
            "옛 출력\n"
        );
        fx.mode("noturn");
        assert!(
            run(&RunOptions {
                attempts: 1,
                ..one("flaky")
            })
            .is_err()
        );
        assert!(failed("flaky", 7).problem.contains("응답 없음"));
        fx.mode("ok");
        let fixed = run(&one("flaky")).unwrap();
        assert_eq!((fixed.ran, fixed.failed_attempts), (1, 0));
        assert!(flaky.join("p1.r1.a.failed-1.stream.jsonl").exists());

        // 한도(429)는 다시 돌아도 같으므로 한 번에 멈춘다.
        fx.mode("ratelimit");
        let error = run(&one("limit")).unwrap_err();
        assert!(format!("{error:#}").contains("rate_limit"), "{error:#}");
        assert_eq!(failed("limit", 1).failure_kind, "rate_limit");
        assert!(!fx.dir.join("limit/p1.r1.a.failed-2.meta.json").exists());
        // 첫 요청이 429 를 받으면(응답 없이 합성 메시지와 오류 결과뿐) 응답 없음이 아니라 한도로 가른다 — 한 번에
        // 멈춘다. 결과 줄만 있는 401 도 격리 위반이 아니라 그 상태(그 밖 4xx)로 가른다. 문제 글에 상태와 결과 글을 적는다.
        for (m, out, kind, texts) in [
            (
                "ratelimit0",
                "limit0",
                "rate_limit",
                &[
                    "api_error_status 429",
                    "응답 0",
                    "합성 메시지 1",
                    "API Error: 429 rate limited",
                ][..],
            ),
            (
                "auth0",
                "auth0",
                "client_error",
                &["api_error_status 401", "Invalid API key"],
            ),
        ] {
            fx.mode(m);
            let error = run(&one(out)).unwrap_err();
            assert!(format!("{error:#}").contains(kind), "{m}: {error:#}");
            let log = failed(out, 1);
            assert_eq!(log.failure_kind, kind, "{m}");
            for text in texts {
                assert!(log.problem.contains(text), "{m}: {}", log.problem);
            }
            assert!(
                !fx.dir
                    .join(format!("{out}/p1.r1.a.failed-2.meta.json"))
                    .exists(),
                "{m}"
            );
        }

        // 한 일꾼이 멈추면(격리 위반) 다른 일꾼은 다시 돌 수 있는 실패(529) 뒤에도 새 시도를 띄우지 않는다.
        fx.mode("halt");
        let before = fx.calls().len();
        let error = run(&RunOptions {
            tasks: &fx.tasks,
            jobs: 2,
            ..one("halt")
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("격리 확인 실패"), "{error:#}");
        let halt = |name: &str| fx.dir.join(format!("halt/{name}")).exists();
        assert!(halt("p1.r1.a.failed-1.meta.json") && halt("p2.r1.a.failed-1.meta.json"));
        assert_eq!(
            read_log(&fx.dir.join("halt/p2.r1.a.failed-1.meta.json"))
                .unwrap()
                .failure_kind,
            "error_result"
        );
        assert!(!halt("p2.r1.a.failed-2.meta.json") && !halt("p1.r1.a.failed-2.meta.json"));
        assert_eq!(fx.calls().len() - before, 2);

        // 조건 기록 없이 남은 출력은 끊긴 실행으로 옮기고 다시 돈다. 끊긴 시도는 실패 시도로 세지 않는다.
        fx.mode("ok");
        let cut = fx.dir.join("cut");
        fs::create_dir_all(&cut).unwrap();
        fs::write(cut.join("p1.r1.a.stream.jsonl"), "{}\n").unwrap();
        let resumed = run(&one("cut")).unwrap();
        assert_eq!(
            (resumed.ran, resumed.failed_attempts, resumed.interrupted),
            (1, 0, 1)
        );
        let log = failed("cut", 1);
        assert!(log.problem.contains("끊긴 실행"));
        assert_eq!(log.failure_kind, "interrupted");

        // init 이 조건과 다르거나(도구·플러그인·메모리·도구 미루기) 없으면 한 번에 멈춘다.
        for (m, out, expected) in [
            ("badtools", "bad1", "격리 확인 실패: 도구"),
            ("plugin", "bad2", "내장이 아닌 플러그인"),
            ("noinit", "bad3", "init 줄 없이"),
            ("memory", "bad4", "memory_paths 가 있다"),
            ("toolsearch", "bad5", "ToolSearch"),
        ] {
            fx.mode(m);
            let error = run(&one(out)).unwrap_err();
            assert!(format!("{error:#}").contains(expected), "{m}: {error:#}");
            assert_eq!(failed(out, 1).failure_kind, "isolation", "{m}");
            assert!(
                !fx.dir
                    .join(format!("{out}/p1.r1.a.failed-2.meta.json"))
                    .exists(),
                "{m}"
            );
        }
        // b-mcp 의 서버가 붙지 않았으면 멈춘다.
        fx.mode("mcpfail");
        let error = run(&RunOptions {
            arms: &[Tools::BMcp],
            ..one("bad6")
        })
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("MCP 서버가 hapax(connected) 하나가 아니다"),
            "{error:#}"
        );

        // 실행이 MCP 검색 색인을 바꾸면 조건 기록을 쓰지 않고 멈춘다.
        fx.mode("touchindex");
        let error = run(&RunOptions {
            arms: &[Tools::BMcp],
            ..one("index")
        })
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("색인 파일이 바뀌었다"),
            "{error:#}"
        );
        assert!(!fx.dir.join("index/p1.r1.b-mcp.meta.json").exists());
        // 실행이 트리를 바꾸면 조건 기록을 쓰기 전에 알아챈다(기록을 먼저 쓰면 이어 갈 때 끝난 실행으로 건너뛴다).
        fx.mode("touch");
        let error = run(&one("touch")).unwrap_err();
        assert!(format!("{error:#}").contains("가 바뀌었다"), "{error:#}");
        assert!(!fx.dir.join("touch/p1.r1.a.meta.json").exists());
        assert_eq!(failed("touch", 1).failure_kind, "changed");
        fs::remove_dir_all(&fx.dir).unwrap();
    }

    /// 멈춤 신호를 받으면 도는 실행을 그룹째(가짜 claude 와 그 자식) 끝내고 새 실행·새 시도 없이 멈춘다. 끊긴 시도는
    /// 바로 실패 기록(끊김)으로 남고, 이어 가면 다시 돈다. SIGTERM 을 무시하는 자식은 [`STOP_GRACE`] 뒤 SIGKILL 로 끝낸다.
    #[cfg(target_os = "linux")]
    #[test]
    fn stop_signal_ends_the_group_and_records_the_cut() {
        let fx = fixture("sig");
        for (mode, out) in [("sleep", "sig"), ("stubborn", "stubborn")] {
            let _ = fs::remove_file(fx.dir.join("pids"));
            fx.mode(mode);
            let signal = AtomicBool::new(false);
            let out_dir = fx.dir.join(out);
            let (error, stop_took) = std::thread::scope(|scope| {
                let flag = scope.spawn(|| {
                    let deadline = Instant::now() + Duration::from_secs(20);
                    while !fx.dir.join("pids").exists() && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    std::thread::sleep(Duration::from_millis(200));
                    signal.store(true, Ordering::SeqCst);
                    Instant::now()
                });
                let error = run(&RunOptions {
                    signal: Some(&signal),
                    jobs: 1,
                    arms: &[Tools::A],
                    ..fx.options(&out_dir, &[Tools::A])
                })
                .unwrap_err();
                let raised = flag.join().unwrap();
                (error, raised.elapsed())
            });
            assert!(is_stopped(&error), "{mode}: {error:#}");
            // 끊긴 시도는 실패 시도와 따로 센다.
            assert!(
                format!("{error:#}").contains("0개 끝남, 2개 남음, 끊긴 시도 1"),
                "{error:#}"
            );
            // SIGTERM 을 무시하면 유예 뒤에 SIGKILL 로 끝낸다.
            if mode == "stubborn" {
                assert!(stop_took >= STOP_GRACE, "{stop_took:?}");
            }
            assert!(stop_took < Duration::from_secs(10), "{stop_took:?}");
            let pids: Vec<i32> = fs::read_to_string(fx.dir.join("pids"))
                .unwrap()
                .split_whitespace()
                .map(|pid| pid.parse().unwrap())
                .collect();
            assert_eq!(pids.len(), 2);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !pids.iter().all(|&pid| gone(pid)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(pids.iter().all(|&pid| gone(pid)), "{mode}: {pids:?}");
            let names: Vec<String> = fs::read_dir(&out_dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            // 신호 뒤에는 새 실행을 띄우지 않았다(과제 둘 가운데 하나만 시작했다). 끝난 실행 기록은 없다.
            let started: Vec<&String> = names
                .iter()
                .filter(|name| name.ends_with(".stream.jsonl"))
                .collect();
            assert_eq!(started.len(), 1, "{started:?}");
            assert!(started[0].contains(".failed-1."), "{started:?}");
            assert!(
                !names
                    .iter()
                    .any(|name| name.ends_with(".meta.json") && !name.contains(".failed-")),
                "{names:?}"
            );
            let cut = names
                .iter()
                .find(|name| name.ends_with(".failed-1.meta.json"))
                .unwrap();
            let log = read_log(&out_dir.join(cut)).unwrap();
            assert_eq!(log.failure_kind, "interrupted");
            assert!(log.problem.contains("멈춤 신호"), "{}", log.problem);
        }
        // 이어 가면 끊긴 실행을 다시 돈다. 끊긴 시도는 실패 시도로 세지 않는다.
        fx.mode("ok");
        let resumed = run(&fx.options(&fx.dir.join("sig"), &[Tools::A])).unwrap();
        assert_eq!((resumed.ran, resumed.failed_attempts), (2, 0));
        fs::remove_dir_all(&fx.dir).unwrap();
    }

    #[test]
    fn claude_is_pinned_to_the_real_file() {
        let sh = pin_claude("sh").unwrap();
        assert!(sh.is_absolute() && sh.is_file(), "{}", sh.display());
        assert_eq!(sh, fs::canonicalize(&sh).unwrap());
        assert!(pin_claude("hapax-no-such-command").is_err());
    }

    /// 파일럿 기록(`"tools": "b"`, 새 칸 없음)을 그대로 읽는다. 실패 원인 칸이 없으면 문구로 가른다.
    #[test]
    fn pilot_records_still_read() {
        let mut value = serde_json::to_value(log("p1.r1.b", Tools::BBash)).unwrap();
        let object = value.as_object_mut().unwrap();
        object.insert("tools".into(), "b".into());
        for key in [
            "env_set",
            "env_values",
            "jobs",
            "seed",
            "agents",
            "result_models",
            "mcp",
            "failure_kind",
        ] {
            object.remove(key);
        }
        object.insert(
            "problem".into(),
            "오류 결과(api_error_status 529): x".into(),
        );
        let old: RunLog = serde_json::from_value(value).unwrap();
        assert_eq!(old.tools, Tools::BBash);
        assert!(old.env_set.is_empty() && old.mcp.is_none());
        assert_eq!(failure_kind(&old), "error_result");
        let cut = RunLog {
            problem: "끊긴 실행(조건 기록 없음)".into(),
            ..old.clone()
        };
        assert_eq!(failure_kind(&cut), "interrupted");
        // 새 기록에는 새 이름을 쓴다.
        assert_eq!(
            serde_json::to_value(Tools::BBash).unwrap(),
            serde_json::json!("b-bash")
        );
        assert_eq!(
            serde_json::to_value(Tools::BMcp).unwrap(),
            serde_json::json!("b-mcp")
        );
    }

    /// 세 조건의 계획은 과제 × 반복 × 셋을 한 번씩 담고, 조건끼리 묶이지 않게 섞인다(같은 시드면 같은 순서).
    #[test]
    fn three_condition_plans_cover_and_interleave() {
        let qids: Vec<String> = (1..=4).map(|i| format!("p{i}")).collect();
        let arms = [Tools::A, Tools::BMcp, Tools::BMcpK10];
        let runs = plan(&qids, 3, &arms, 20_261_209);
        assert_eq!(runs.len(), 4 * 3 * 3);
        let ids: BTreeSet<String> = runs.iter().map(Planned::id).collect();
        assert_eq!(ids.len(), runs.len());
        for qid in &qids {
            for rep in 1..=3 {
                for tools in arms {
                    assert!(ids.contains(&format!("{qid}.r{rep}.{}", tools.name())));
                }
            }
        }
        // 섞였다: 어느 조건도 한 덩어리로 몰려 있지 않고, 앞 1/3 에 세 조건이 다 있다.
        for tools in arms {
            let at: Vec<usize> = runs
                .iter()
                .enumerate()
                .filter(|(_, p)| p.tools == tools)
                .map(|(i, _)| i)
                .collect();
            assert!(
                at.last().unwrap() - at.first().unwrap() >= at.len(),
                "{tools:?} {at:?}"
            );
        }
        let head: BTreeSet<Tools> = runs[..12].iter().map(|p| p.tools).collect();
        assert_eq!(head.len(), 3);
        assert_eq!(runs, plan(&qids, 3, &arms, 20_261_209));
    }

    /// 세 조건을 쌍마다 채점할 때 기준(이름순 앞)은 a·a·b-mcp 다. `--arm` 과 `--skip-arm` 이 겹치면 오류다.
    #[test]
    fn score_pairs_put_the_baseline_first() {
        use Tools::{A, BMcp, BMcpK10};
        for (arms, skip, pair) in [
            (vec![A, BMcp], vec![BMcpK10], [A, BMcp]),
            (vec![BMcpK10, A], vec![BMcp], [A, BMcpK10]),
            (vec![BMcpK10, BMcp], vec![A], [BMcp, BMcpK10]),
            (vec![], vec![], [A, BMcp]),
            (vec![BMcp, A, BMcp], vec![], [A, BMcp]),
        ] {
            assert_eq!(score_pair(&arms, &skip).unwrap(), pair, "{arms:?}");
        }
        for (arms, skip) in [
            (vec![BMcp], vec![]),
            (vec![A, BMcp, BMcpK10], vec![]),
            (vec![BMcp, BMcp], vec![]),
        ] {
            let error = score_pair(&arms, &skip).unwrap_err();
            assert!(
                format!("{error:#}").contains("서로 다른 조건 둘"),
                "{error:#}"
            );
        }
        let error = score_pair(&[BMcp, BMcpK10], &[BMcp]).unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "b-mcp 를 --arm 과 --skip-arm 에 함께 줬다 — 견줄 조건은 뺄 수 없다"
        );
        // --arm 을 생략하면 a·b-mcp 이므로 그 둘도 뺄 수 없다(글에 생략된 기본값을 적는다).
        let error = score_pair(&[], &[A]).unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "a 를 --arm 과 --skip-arm 에 함께 줬다(--arm 생략 시 a·b-mcp) — 견줄 조건은 뺄 수 없다"
        );
        // 기준은 enum 순서가 아니라 이름 글자순으로 정한다: 모든 쌍에서 결과 == 이름으로 정렬한 것.
        let all = all_tools();
        for &x in all {
            for &y in all.iter().filter(|&&y| y != x) {
                let mut by_name = [x, y];
                by_name.sort_by_key(|tools| tools.name());
                assert_eq!(score_pair(&[x, y], &[]).unwrap(), by_name, "{x:?} {y:?}");
                assert!(by_name[0].name() < by_name[1].name());
            }
        }
    }

    /// 조건 이름은 실행 id·지표 파일·조건 기록(serde)·`--arm`(clap) 어디서나 같다.
    #[test]
    fn condition_names_are_the_same_everywhere() {
        use clap::ValueEnum as _;
        let names: Vec<&str> = all_tools().iter().map(|tools| tools.name()).collect();
        assert_eq!(names, ["a", "b-bash", "b-mcp", "b-mcp-k10"]);
        for &tools in all_tools() {
            let name = tools.name();
            assert_eq!(
                serde_json::to_value(tools).unwrap(),
                serde_json::json!(name)
            );
            assert_eq!(
                serde_json::from_value::<Tools>(serde_json::json!(name)).unwrap(),
                tools
            );
            assert_eq!(tools.to_possible_value().unwrap().get_name(), name);
            assert_eq!(Tools::from_str(name, false), Ok(tools));
        }
        assert!(Tools::from_str("b-mcp-k20", false).is_err());
        // MCP 조건과 그 서버 설정.
        let mcp: Vec<(Tools, Option<String>, Option<usize>)> = all_tools()
            .iter()
            .filter(|tools| tools.uses_mcp())
            .map(|&tools| (tools, tools.mcp_config_file(), tools.mcp_max_k()))
            .collect();
        assert_eq!(
            mcp,
            [
                (Tools::BMcp, Some("mcp.json".to_owned()), None),
                (
                    Tools::BMcpK10,
                    Some("mcp.b-mcp-k10.json".to_owned()),
                    Some(10)
                )
            ]
        );
        for tools in [Tools::A, Tools::BBash] {
            assert_eq!((tools.mcp_config_file(), tools.mcp_max_k()), (None, None));
        }
    }

    /// b-mcp 의 프롬프트·플래그는 상한 조건이 생기기 전과 바이트까지 같다. b-mcp-k10 은 안내 한 줄과 `--mcp-config`
    /// 파일 이름만 다르다.
    #[test]
    fn mcp_conditions_differ_only_in_the_note_and_the_config_file() {
        let b_mcp_note = "이 폴더를 색인한 검색 도구가 있다. `mcp__hapax__search` 도구에 질의를 주면 상위 20개를 보여 준다(`k` 로 바꾼다).";
        assert_eq!(MCP_SEARCH_NOTE, b_mcp_note);
        assert_eq!(mcp_search_note(None), b_mcp_note);
        assert_eq!(
            prompt(Tools::BMcp, " 질문 "),
            format!("{INSTRUCTION}\n{b_mcp_note}\n\n질문: 질문")
        );
        let k10_note = "이 폴더를 색인한 검색 도구가 있다. `mcp__hapax__search` 도구에 질의를 주면 상위 10개를 보여 준다(`k` 로 바꾼다, 최대 10).";
        assert_eq!(mcp_search_note(Some(MCP_K10_MAX_K)), k10_note);
        assert_eq!(mcp_search_note(Tools::BMcpK10.mcp_max_k()), k10_note);
        assert_eq!(
            prompt(Tools::BMcpK10, " 질문 "),
            format!("{INSTRUCTION}\n{k10_note}\n\n질문: 질문")
        );
        // 상한이 기본 k 보다 크면 보이는 기본 개수는 기본 k 다(서버와 같은 min).
        assert!(
            mcp_search_note(Some(30)).contains("상위 20개를 보여 준다(`k` 로 바꾼다, 최대 30)")
        );
        let b_mcp_flags = "-p --restricted --settings '{\"autoMemoryEnabled\":false,\"enabledPlugins\":{\"cc-plugin-easel@builtin\":false}}' --setting-sources \"\" --effort high --strict-mcp-config --no-session-persistence --output-format stream-json --verbose --permission-mode dontAsk --tools Read,Grep,Glob --allowedTools mcp__hapax__search --mcp-config mcp.json";
        assert_eq!(flags_label(Tools::BMcp), b_mcp_flags);
        assert_eq!(
            flags_label(Tools::BMcpK10),
            b_mcp_flags.replace("--mcp-config mcp.json", "--mcp-config mcp.b-mcp-k10.json")
        );
        assert_eq!(Tools::BMcpK10.args(), Tools::BMcp.args());
        assert_eq!(
            Tools::BMcpK10.expected_tools(),
            Tools::BMcp.expected_tools()
        );
    }

    fn write_run(dir: &Path, id: &str, tools: Tools, answer: &str, tree: &str) {
        write_run_with(dir, id, tools, answer, tree, &[]);
    }

    /// [`write_run`] 에 도구 호출·결과 줄(`events`)을 첫 턴과 결과 줄 사이에 넣는다.
    fn write_run_with(
        dir: &Path,
        id: &str,
        tools: Tools,
        answer: &str,
        tree: &str,
        events: &[serde_json::Value],
    ) {
        let mut log = log(id, tools);
        log.rep = id.split(".r").nth(1).unwrap()[..1].parse().unwrap();
        log.tree = tree.to_owned();
        fs::write(
            dir.join(format!("{id}.meta.json")),
            serde_json::to_string(&log).unwrap(),
        )
        .unwrap();
        let first = if tools == Tools::A { 500 } else { 700 };
        // init 은 조건마다 도구·MCP 서버만 다르다.
        let servers = if tools.uses_mcp() {
            serde_json::json!([{"name": MCP_SERVER, "status": "connected"}])
        } else {
            serde_json::json!([])
        };
        let init = serde_json::json!({
            "type": "system", "subtype": "init", "cwd": "/t", "tools": tools.expected_tools(),
            "mcp_servers": servers, "model": "claude-x", "permissionMode": "dontAsk",
            "claude_code_version": "9.9.9", "plugins": [],
        });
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
            format!(
                "{init}\n{turn}\n{}{result}",
                events.iter().map(|e| format!("{e}\n")).collect::<String>()
            ),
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
        let b = Tools::BMcp;
        write_run(&runs, "p1.r1.a", Tools::A, "a.md", &fp);
        write_run(&runs, "p1.r1.b-mcp", b, "b.md | ./a.md", &fp);
        write_run(&runs, "p2.r1.a", Tools::A, "zz.md", &fp);
        write_run(&runs, "p2.r1.b-mcp", b, "c", &fp);
        let tasks = vec!["p1".to_owned(), "p2".to_owned()];
        let options = ScoreOptions {
            runs: &runs,
            qrels: std::slice::from_ref(&qrels),
            tree: &tree,
            tree_fingerprint: &fp,
            tasks: &tasks,
            reps: 1,
            arms: [Tools::A, b],
            allow_partial: false,
            skip_arms: &[],
            out: &out,
        };
        let summary = score(&options).unwrap();
        assert!(summary.metrics_written && summary.complete);
        assert_eq!(summary.conditions, ["a", "b-mcp"]);
        assert_eq!(
            (summary.model.as_str(), summary.actual_model.as_str()),
            ("m", "claude-x")
        );
        assert_eq!(
            (summary.paired_tasks, summary.reps_min, summary.reps_max),
            (2, 1, 1)
        );
        let read = |name: &str| fs::read_to_string(out.join(name)).unwrap();
        assert_eq!(read("reach.a.tsv"), "p1\t1\np2\t0\n");
        assert_eq!(read("reach.b-mcp.tsv"), "p1\t0\np2\t1\n");
        assert_eq!(read("any.b-mcp.tsv"), "p1\t1\np2\t1\n");
        assert_eq!(read("top2.a.tsv"), "p1\t1\np2\t0\n");
        assert_eq!(read("input_tokens.a.tsv"), "p1\t10\np2\t10\n");
        assert_eq!(read("missing.tsv"), "p2.r1.a\tmissing\tzz.md\n");
        assert_eq!(summary.arms["a"].missing_paths, 1);
        assert_eq!(summary.arms["a"].means["reach"], 0.5);
        // 첫 경로 등급의 출처: 판정 파일 번호(1), 트리에 없음.
        let sources = |summary: &ScoreSummary, arm: &str| {
            summary.arms[arm]
                .first_grade_sources
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            sources(&summary, "a"),
            [("1".to_owned(), 1), ("missing".to_owned(), 1)]
        );
        assert_eq!(sources(&summary, "b-mcp"), [("1".to_owned(), 2)]);
        assert_eq!(
            (
                summary.qrels.len(),
                summary.qrels[0].n,
                summary.qrels[0].pairs
            ),
            (1, 1, 3)
        );
        assert!(
            read("runs.tsv")
                .lines()
                .next()
                .unwrap()
                .contains("\tline_suffix\tfirst_grade_source\tinit_core\tresult_bytes\t")
        );
        // 도구·MCP 서버 칸 말고는 같은 init 이다(구성 지문은 조건마다 다르고, 그 두 칸을 뺀 지문은 같다).
        assert!(summary.init_core_shared);
        assert_ne!(
            summary.arms["a"].init_profiles.keys().collect::<Vec<_>>(),
            summary.arms["b-mcp"]
                .init_profiles
                .keys()
                .collect::<Vec<_>>()
        );
        assert_eq!(summary.arms["a"].init_core_profiles.len(), 1);
        // 첫 턴 맥락 차이(700 − 500)를 B 의 고정비로 보고, 처리 입력에서 턴마다 뺀다(사후 보조).
        assert_eq!(summary.b_fixed_overhead, Some(200.0));
        assert_eq!(read("input_tokens_net.b-mcp.tsv"), "p1\t-190\np2\t-190\n");
        // 반복이 늘어 풀 밖 답(p2 의 b.md)이 생기면 그 쌍을 적고, 옛 지표 파일과 평균을 남기지 않는다.
        write_run(&runs, "p2.r2.b-mcp", b, "b.md", &fp);
        let summary = score(&options).unwrap();
        assert!(!summary.metrics_written && !summary.complete);
        assert_eq!(summary.unjudged_pairs, 1);
        assert_eq!(
            sources(&summary, "b-mcp"),
            [("1".to_owned(), 2), ("unjudged".to_owned(), 1)]
        );
        assert!(summary.arms["a"].means.is_empty());
        assert_eq!(read("unjudged.tsv"), "p2\tb.md\n");
        assert!(
            !out.join("reach.a.tsv").exists() && !out.join("input_tokens_net.b-mcp.tsv").exists()
        );
        // 그 쌍을 판정해 더해도 계획(반복 1)과 맞지 않으면 쓰지 않는다. 중간 점검으로 허락하면 쓴다.
        let extra = dir.join("extra.qrels");
        fs::write(&extra, format!("p2 0 {} 0\n", notes::docid("b.md"))).unwrap();
        let both = [qrels.clone(), extra.clone()];
        let with_extra = ScoreOptions {
            qrels: &both,
            ..options
        };
        let summary = score(&with_extra).unwrap();
        assert!(!summary.metrics_written && !out.join("unjudged.tsv").exists());
        assert_eq!(
            summary.incomplete,
            ["p2 b-mcp: 2/1", "p2.r2.b-mcp: 계획 밖 반복"]
        );
        let summary = score(&ScoreOptions {
            allow_partial: true,
            ..with_extra
        })
        .unwrap();
        assert!(summary.metrics_written);
        assert_eq!(read("reach.b-mcp.tsv"), "p1\t0\np2\t0.5\n");
        // 더한 판정 파일(2)에서 온 등급을 따로 센다.
        assert_eq!(
            sources(&summary, "b-mcp"),
            [("1".to_owned(), 2), ("2".to_owned(), 1)]
        );
        assert_eq!(
            summary
                .qrels
                .iter()
                .map(|f| (f.n, f.pairs))
                .collect::<Vec<_>>(),
            [(1, 3), (2, 1)]
        );
        assert_eq!((summary.reps_min, summary.reps_max), (1, 2));
        // 같은 쌍이 두 판정 파일에 있으면 등급이 같아도 오류다.
        let overlap = dir.join("overlap.qrels");
        fs::write(&overlap, format!("p1 0 {} 2\n", notes::docid("a.md"))).unwrap();
        let error = score(&ScoreOptions {
            qrels: &[qrels.clone(), overlap],
            ..options
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("모두 있다"), "{error:#}");
        // 결과 줄이 없는 실행이 있으면 그 지표(출력 토큰·비용)는 두 조건 모두 쓰지 않고 평균도 내지 않는다.
        write_run(&runs, "p1.r2.a", Tools::A, "<시간 초과>", &fp);
        let summary = score(&ScoreOptions {
            allow_partial: true,
            ..with_extra
        })
        .unwrap();
        assert!(summary.skipped_metrics.contains_key("output_tokens"));
        assert!(summary.skipped_metrics.contains_key("cost_usd"));
        assert!(!summary.arms["a"].means.contains_key("cost_usd"));
        assert!(summary.arms["a"].means.contains_key("input_tokens"));
        assert!(
            !out.join("output_tokens.a.tsv").exists()
                && !out.join("output_tokens.b-mcp.tsv").exists()
        );
        assert!(out.join("input_tokens.a.tsv").exists());
        assert!(read("missing.tsv").contains("p1.r2.a\tnone\t"));
        fs::remove_file(runs.join("p1.r2.a.meta.json")).unwrap();
        // 빈 ANSWER 는 답 없음(`empty`)으로 센다.
        write_run(&runs, "p1.r2.a", Tools::A, "", &fp);
        let summary = score(&ScoreOptions {
            allow_partial: true,
            ..with_extra
        })
        .unwrap();
        assert_eq!(summary.arms["a"].empty_answers, 1);
        assert!(read("missing.tsv").contains("p1.r2.a\tempty\t"));
        assert_eq!(summary.arms["a"].first_grade_sources["none"], 1);
        fs::remove_file(runs.join("p1.r2.a.meta.json")).unwrap();
        // 다른 B 조건(b-bash)의 실행은 계획 밖이다.
        write_run(&runs, "p1.r1.b-bash", Tools::BBash, "a.md", &fp);
        let summary = score(&with_extra).unwrap();
        assert!(
            summary
                .incomplete
                .contains(&"p1.r1.b-bash: 계획 밖 조건 b-bash".to_owned()),
            "{:?}",
            summary.incomplete
        );
        fs::remove_file(runs.join("p1.r1.b-bash.meta.json")).unwrap();
        // B 의 init 이 도구·MCP 서버 말고도 다르면(여기서는 init 의 모델) 그렇다고 적는다.
        let stream = runs.join("p2.r2.b-mcp.stream.jsonl");
        let saved = fs::read_to_string(&stream).unwrap();
        fs::write(&stream, saved.replacen("\"claude-x\"", "\"claude-y\"", 1)).unwrap();
        let summary = score(&with_extra).unwrap();
        assert!(!summary.init_core_shared);
        assert_eq!(summary.arms["b-mcp"].init_core_profiles.len(), 2);
        fs::write(&stream, saved).unwrap();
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

    /// b-mcp 기록의 서버 색인 분석 fingerprint 가 이 채점기의 M-mixed 와 다르면 채점하지 않는다(두 값을 알린다).
    #[test]
    fn score_stops_when_server_analysis_differs() {
        let dir = std::env::temp_dir().join(format!("hapax-ab-analysis-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (tree, runs, out) = (dir.join("tree"), dir.join("runs"), dir.join("score"));
        fs::create_dir_all(&tree).unwrap();
        fs::create_dir_all(&runs).unwrap();
        fs::write(tree.join("a.md"), "x\n").unwrap();
        let (fp, _, _) = notes::tree_fingerprint(&tree).unwrap();
        let qrels = dir.join("all.qrels");
        fs::write(&qrels, format!("p1 0 {} 2\n", notes::docid("a.md"))).unwrap();
        write_run(&runs, "p1.r1.a", Tools::A, "a.md", &fp);
        write_run(&runs, "p1.r1.b-mcp", Tools::BMcp, "a.md", &fp);
        let meta = runs.join("p1.r1.b-mcp.meta.json");
        let with_analysis = |analysis: &str| {
            let mut log: RunLog = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
            log.mcp = Some(McpRecord {
                binary: "/o/bin/hapax".into(),
                binary_sha256: "b".into(),
                source: "/x/hapax".into(),
                arm: "m-mixed".into(),
                analysis: analysis.to_owned(),
                refresh: "never".into(),
                corpus: "ab".into(),
                docs: 1,
                index_sha256: "i".into(),
                manifest_sha256: "m".into(),
                config_sha256: "c".into(),
                max_k: None,
                cut_check: None,
            });
            fs::write(&meta, serde_json::to_string(&log).unwrap()).unwrap();
        };
        let tasks = vec!["p1".to_owned()];
        let options = ScoreOptions {
            runs: &runs,
            qrels: std::slice::from_ref(&qrels),
            tree: &tree,
            tree_fingerprint: &fp,
            tasks: &tasks,
            reps: 1,
            arms: [Tools::A, Tools::BMcp],
            allow_partial: false,
            skip_arms: &[],
            out: &out,
        };
        let mixed = hapax_core::analysis::hex(
            &hapax_core::analysis::Analyzer::new(hapax_core::analysis::Arm::MMixed)
                .unwrap()
                .fingerprint()
                .unwrap(),
        );
        let other = "0".repeat(64);
        with_analysis(&other);
        let error = format!("{:#}", score(&options).unwrap_err());
        assert!(
            error.contains("p1.r1.b-mcp") && error.contains(&other) && error.contains(&mixed),
            "{error}"
        );
        with_analysis(&mixed);
        assert!(score(&options).unwrap().metrics_written);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn plan_is_complete_and_seeded() {
        let qids = vec!["p1".to_owned(), "p2".to_owned()];
        let first = plan(&qids, 3, &[Tools::A, Tools::BMcp], 7);
        assert_eq!(first.len(), 12);
        let ids: BTreeSet<String> = first.iter().map(Planned::id).collect();
        assert_eq!(ids.len(), 12);
        assert!(ids.contains("p2.r3.b-mcp"));
        assert_eq!(first, plan(&qids, 3, &[Tools::A, Tools::BMcp], 7));
        assert_ne!(first, plan(&qids, 3, &[Tools::A, Tools::BMcp], 8));
        // b-bash 는 파일럿의 B 와 같은 자리에 섞인다(조건 순서 a < b-bash).
        let pilot = plan(&qids, 3, &[Tools::A, Tools::BBash], 7);
        assert!(pilot.iter().zip(&first).all(|(p, m)| (
            p.qid.as_str(),
            p.rep,
            p.tools == Tools::A
        ) == (
            m.qid.as_str(),
            m.rep,
            m.tools == Tools::A
        )));
    }

    #[test]
    fn only_b_hears_about_its_search_tool() {
        let a = prompt(Tools::A, " 질문 ");
        let bash = prompt(Tools::BBash, "질문");
        let mcp = prompt(Tools::BMcp, "질문");
        assert!(a.starts_with(INSTRUCTION) && a.ends_with("\n\n질문: 질문"));
        assert!(!a.contains("vault-search") && !a.contains(MCP_TOOL));
        assert!(bash.contains(SEARCH_NOTE) && bash.ends_with("\n\n질문: 질문"));
        assert!(mcp.contains(MCP_SEARCH_NOTE) && !mcp.contains("vault-search"));
        // 안내의 기본 개수는 상한 없는(`--max-k 50`) b-mcp 서버의 기본 k 다(인자 없는 서버는 10).
        assert_eq!(hapax_cli::query::DEFAULT_K, 20);
        assert!(MCP_SEARCH_NOTE.contains("상위 20개"));
        assert_eq!(
            MCP_TOOL,
            format!("mcp__{MCP_SERVER}__{}", hapax_cli::mcp::TOOL_NAME)
        );
        assert!(flags_label(Tools::BBash).contains("--allowedTools \"Bash(vault-search:*)\""));
        assert!(flags_label(Tools::A).contains(
            "--settings '{\"autoMemoryEnabled\":false,\"enabledPlugins\":{\"cc-plugin-easel@builtin\":false}}' --setting-sources \"\" --effort high --strict-mcp-config"
        ));
        assert!(!flags_label(Tools::A).contains("--safe-mode"));
        assert!(flags_label(Tools::BMcp).ends_with(
            "--tools Read,Grep,Glob --allowedTools mcp__hapax__search --mcp-config mcp.json"
        ));
    }

    /// 도구 목록은 정확히 맞아야 한다. MCP 서버는 b-mcp 에만 `hapax` 하나(connected)다.
    #[test]
    fn init_checks_are_exact() {
        let init = |tools: &[&str], servers: Value| {
            serde_json::json!({
                "cwd": "/t", "tools": tools, "mcp_servers": servers, "permissionMode": "dontAsk",
                "claude_code_version": "9.9.9", "plugins": [], "agents": ["statusline-setup"],
            })
        };
        let check = |init: &Value, tools: Tools| {
            isolation_problems(init, tools, Path::new("/t"), "9.9.9 (Claude Code)")
        };
        let hapax = serde_json::json!([{"name": "hapax", "status": "connected"}]);
        assert!(
            check(
                &init(&["Read", "Grep", "Glob"], Value::Array(vec![])),
                Tools::A
            )
            .is_empty()
        );
        for tools in [Tools::BMcp, Tools::BMcpK10] {
            assert!(
                check(
                    &init(&["Glob", "Read", MCP_TOOL, "Grep"], hapax.clone()),
                    tools
                )
                .is_empty()
            );
            // MCP 조건은 서버 없이 뜨면 안 된다.
            let mut bare = init(&[], Value::Array(vec![]));
            bare["tools"] = serde_json::to_value(tools.expected_tools()).unwrap();
            assert_eq!(check(&bare, tools).len(), 1, "{tools:?}");
        }
        for (init, tools) in [
            // 도구가 하나 모자라거나 더 있다.
            (init(&["Read", "Grep"], Value::Array(vec![])), Tools::A),
            (
                init(
                    &["Read", "Grep", "Glob", "ToolSearch"],
                    Value::Array(vec![]),
                ),
                Tools::A,
            ),
            (init(&["Read", "Grep", "Glob"], hapax.clone()), Tools::BMcp),
            (
                init(&["Read", "Grep", "Glob", MCP_TOOL, "Bash"], hapax.clone()),
                Tools::BMcp,
            ),
        ] {
            let problems = check(&init, tools);
            assert!(
                problems.len() == 1 && problems[0].starts_with("도구"),
                "{problems:?}"
            );
        }
        for (servers, tools) in [
            (hapax.clone(), Tools::A),
            (Value::Array(vec![]), Tools::BMcp),
            (
                serde_json::json!([{"name": "hapax", "status": "failed"}]),
                Tools::BMcp,
            ),
            (
                serde_json::json!([{"name": "hapax", "status": "connected"}, {"name": "x", "status": "connected"}]),
                Tools::BMcp,
            ),
            (Value::Null, Tools::A),
        ] {
            let mut init = init(&[], servers);
            init["tools"] = serde_json::to_value(tools.expected_tools()).unwrap();
            let problems = check(&init, tools);
            assert!(
                problems.len() == 1 && problems[0].starts_with("MCP 서버"),
                "{tools:?} {problems:?}"
            );
        }
        let mut memory = init(&["Read", "Grep", "Glob"], Value::Array(vec![]));
        memory["memory_paths"] = serde_json::json!({"auto": "/x"});
        assert_eq!(check(&memory, Tools::A).len(), 1);
        memory["memory_paths"] = Value::Null;
        assert!(check(&memory, Tools::A).is_empty());
        assert_eq!(agent_names(&memory), ["statusline-setup"]);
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
        // 빈 줄·꾸밈뿐인 줄은 답 없음이다.
        assert_eq!(parse_answer("ANSWER:").unwrap(), Vec::<String>::new());
        assert_eq!(parse_answer("ANSWER: ** | ").unwrap(), Vec::<String>::new());
        // 쌍점 뒤 `_` 는 떼지 않는다(경로일 수 있다).
        assert_eq!(
            parse_answer("ANSWER:_inbox/a.md").unwrap(),
            vec!["_inbox/a.md"]
        );
        let nfd_name: String = "한.md".nfd().collect();
        let files = TreeFiles::new(
            [
                "a/b.md",
                "c.md",
                "[회의] 기록.md",
                "한.md",
                "_inbox/a.md",
                "inbox/a.md",
                "d/a (1).md",
                "d/a b.md",
                "d/a%20b.md",
                "e/x y.md",
                "k:2.md",
            ]
            .map(str::to_owned)
            .to_vec(),
        );
        for (raw, expected) in [
            ("/t/tree/a/b.md", Some("a/b.md")),
            ("./c", Some("c.md")),
            ("`a/b.md`", Some("a/b.md")),
            ("**a/b.md**", Some("a/b.md")),
            ("[회의] 기록.md", Some("[회의] 기록.md")),
            ("[b](a/b.md)", Some("a/b.md")),
            (nfd_name.as_str(), Some("한.md")),
            // 원문이 트리에 있으면 꾸밈으로 보지 않는다.
            ("_inbox/a.md", Some("_inbox/a.md")),
            ("_c.md_", Some("c.md")),
            // 링크 경로 안의 괄호·홑화살괄호·퍼센트 인코딩.
            ("[a](d/a (1).md)", Some("d/a (1).md")),
            ("[a](<d/a b.md>)", Some("d/a b.md")),
            ("[x](e/x%20y.md)", Some("e/x y.md")),
            // 퍼센트가 든 이름이 실제로 있으면 그대로가 먼저다.
            ("d/a%20b.md", Some("d/a%20b.md")),
            ("e/x%20y", Some("e/x y.md")),
            ("z.md", None),
        ] {
            assert_eq!(
                resolve_answer(raw, "/t/tree", &files).as_deref(),
                expected,
                "{raw}"
            );
        }
        // 끝의 줄 범위(`:12`·`:47-53`)는 넓힌 규칙으로 못 찾을 때만 뗀다(b-mcp 검색 결과 머리를 옮겨 적은 답).
        for (raw, expected) in [
            ("a/b.md:12", Some("a/b.md")),
            ("a/b.md:47-53", Some("a/b.md")),
            ("`/t/tree/a/b.md:3-4`", Some("a/b.md")),
            ("[b](a/b.md:3)", Some("a/b.md")),
            ("c:1", Some("c.md")),
            ("a/b.md:x", None),
            ("a/b.md:1-", None),
            ("a/b.md:-2", None),
            (":12", None),
            ("z.md:3", None),
        ] {
            assert_eq!(resolve_answer(raw, "/t/tree", &files), None, "{raw}");
            assert_eq!(
                resolve_answer_without_lines(raw, "/t/tree", &files).as_deref(),
                expected,
                "{raw}"
            );
        }
        // 이름에 `:숫자` 가 든 파일이 있으면 그대로가 먼저다.
        assert_eq!(
            resolve_answer("k:2", "/t/tree", &files).as_deref(),
            Some("k:2.md")
        );
        // 트리에 NFC·NFD 이름이 함께 있으면 적힌 그대로의 파일이 맞는다.
        let nfc_name = "한.md".to_owned();
        let both = TreeFiles::new(vec![nfc_name.clone(), nfd_name.clone()]);
        assert_eq!(both.find(&nfd_name).as_deref(), Some(nfd_name.as_str()));
        assert_eq!(both.find(&nfc_name).as_deref(), Some(nfc_name.as_str()));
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

    /// 줄 범위를 떼어 찾은 답은 `lenient` 로 읽고 그 경로 수를 따로 센다.
    #[test]
    fn line_ranges_count_as_lenient() {
        let files = TreeFiles::new(vec!["a.md".to_owned(), "c.md".to_owned()]);
        let score_of = |answer: &str| {
            let result = serde_json::json!({
                "type": "result", "is_error": false, "api_error_status": null,
                "result": format!("ANSWER: {answer}"), "total_cost_usd": 0.1,
                "usage": {"input_tokens": 1, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0, "output_tokens": 1}
            });
            let transcript = parse_stream(&result.to_string());
            score_run(
                &log("p1.r1.b-mcp", Tools::BMcp),
                &transcript,
                "/t/tree",
                &files,
                &|_, _| Some(1),
            )
        };
        let plain = score_of("a.md | c.md");
        assert_eq!((plain.answer_format, plain.line_suffix), ("strict", 0));
        let one = score_of("a.md | c.md:3");
        assert_eq!((one.answer_format, one.line_suffix), ("lenient", 1));
        let lines = score_of("a.md:12-15 | c.md:3");
        assert_eq!((lines.answer_format, lines.line_suffix), ("lenient", 2));
        assert_eq!(
            lines.paths,
            [Some("a.md".to_owned()), Some("c.md".to_owned())]
        );
        assert_eq!(lines.missing, 0);
    }

    #[test]
    fn surface_question_forms() {
        let form = |q: &str| sentence_form(q);
        // 낱말 질의는 표면 의문 꼴이 아니다.
        for query in [
            "부산 여행",
            "회의록 정리 방법",
            "가요 순위",
            "인지 부하",
            "Rust lifetime",
            "지난 달 회의에서 정한 배포 일정 관련 메모",
        ] {
            assert_eq!(form(query), SentenceForm::default(), "{query}");
        }
        assert!(form("부산 여행 언제 갔지?").question_mark);
        assert!(form("부산 여행 언제 갔지？").question_mark);
        for query in [
            "회의를 어떻게 정리할까",
            "여행 경비는 얼마였나요",
            "이 설정을 왜 바꿨는지",
            "무엇이 문제였습니까.",
            "어디서 샀냐",
        ] {
            let f = form(query);
            assert!(f.ending && !f.question_mark, "{query}");
        }
        // 표면 목록은 `인가요` 를 놓친다(그래서 문장형은 규칙 `f` 로 잰다).
        assert!(!form("검색 평가 방법은 무엇인가요").ending);
        // NFD 로 적혀도 같다.
        let nfd: String = "회의를 어떻게 정리할까".nfd().collect();
        assert!(form(&nfd).ending);
        assert_eq!(query_label(false, form("왜 그랬는지?")), "qe");
        assert_eq!(query_label(true, form("무엇인가요")), "f");
        assert_eq!(query_label(false, form("부산")), "-");
        assert_eq!(query_words("  a  b\tc "), 3);
    }

    /// b-mcp 검색 호출의 입력(질의·k)을 거절·오류와 함께 꺼내고, 집계는 호출·실행·과제 단위의 문장형 비율과
    /// 낱말 수 분포를 낸다.
    #[test]
    fn mcp_search_queries_are_extracted() {
        let lines = [
            r#"{"type":"system","subtype":"init","cwd":"/t/tree","tools":["Glob","Grep","Read","mcp__hapax__search"],"mcp_servers":[{"name":"hapax","status":"connected"}],"model":"claude-x","permissionMode":"dontAsk","claude_code_version":"9.9.9","plugins":[]}"#,
            r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":10,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":5},"content":[{"type":"tool_use","id":"t1","name":"mcp__hapax__search","input":{"query":"부산 여행"}},{"type":"tool_use","id":"t2","name":"mcp__hapax__search","input":{"query":"부산 여행 언제 갔나요?","k":5}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"1. a.md"},{"type":"tool_result","tool_use_id":"t2","is_error":true,"content":"검색 실패"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m2","usage":{"input_tokens":10,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":5},"content":[{"type":"tool_use","id":"t3","name":"mcp__hapax__search","input":{"query":"검색 평가 방법은 무엇인가요"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t3","content":"1. a.md"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"api_error_status":null,"result":"ANSWER: a.md","total_cost_usd":0.1,"permission_denials":[],"usage":{"input_tokens":20,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":10}}"#,
        ];
        let transcript = parse_stream(&lines.join("\n"));
        let files = TreeFiles::new(vec!["a.md".to_owned()]);
        let score = score_run(
            &log("p1.r1.b-mcp", Tools::BMcp),
            &transcript,
            "/t/tree",
            &files,
            &|_, _| Some(1),
        );
        assert_eq!((score.search_calls, score.search_failures), (2, 1));
        assert_eq!(
            score.queries,
            [
                SearchQuery {
                    query: "부산 여행".into(),
                    k: None,
                    ok: true,
                    hits: Some(CallHits::default())
                },
                SearchQuery {
                    query: "부산 여행 언제 갔나요?".into(),
                    k: Some("5".into()),
                    ok: false,
                    hits: None
                },
                SearchQuery {
                    query: "검색 평가 방법은 무엇인가요".into(),
                    k: None,
                    ok: true,
                    hits: Some(CallHits::default())
                },
            ]
        );
        assert_eq!(score.other_bash, 0);
        // 다른 실행: p1 2회차(키워드), p2 두 번(검색 없음·`인가요`), p3(키워드 나열).
        let with = |qid: &str, rep: usize, queries: &[&str]| {
            let mut s = score.clone();
            s.qid = qid.to_owned();
            s.rep = rep;
            s.queries = queries
                .iter()
                .map(|q| SearchQuery {
                    query: (*q).to_owned(),
                    k: None,
                    ok: true,
                    hits: None,
                })
                .collect();
            s
        };
        let runs = [
            score.clone(),
            with("p1", 2, &["부산 여행"]),
            with("p2", 1, &[]),
            with("p2", 2, &["판정자는 누구인가요"]),
            with("p3", 1, &["두부 대파 육수 멸치 마늘 간장"]),
        ];
        let analyzer = crate::ab_query::QueryAnalyzer::new().unwrap();
        let analyses: HashMap<String, crate::ab_query::QueryAnalysis> = runs
            .iter()
            .flat_map(|s| &s.queries)
            .map(|q| (q.query.clone(), analyzer.analyze(&q.query).unwrap()))
            .collect();
        let refs: Vec<&RunScore> = runs.iter().collect();
        let fingerprints = analyzer.fingerprints().unwrap();
        let stats = query_stats(&refs, &analyses, &fingerprints)
            .unwrap()
            .unwrap();
        // 규칙 `f` 를 잰 두 분석기의 fingerprint 를 요약에 남긴다.
        let fingerprint = |arm| {
            hapax_core::analysis::hex(
                &hapax_core::analysis::Analyzer::new(arm)
                    .unwrap()
                    .fingerprint()
                    .unwrap(),
            )
        };
        assert_eq!(
            (stats.analysis_m.as_str(), stats.analysis_m_mixed.as_str()),
            (
                fingerprint(hapax_core::analysis::Arm::M).as_str(),
                fingerprint(hapax_core::analysis::Arm::MMixed).as_str()
            )
        );
        assert_ne!(stats.analysis_m, stats.analysis_m_mixed);
        assert_eq!((stats.calls, stats.with_k, stats.sentence), (6, 1, 2));
        assert!((stats.calls_per_run - 6.0 / 5.0).abs() < 1e-12);
        assert_eq!(stats.words_median, 3.0);
        assert_eq!(stats.words, BTreeMap::from([(2, 3), (4, 2), (6, 1)]));
        assert!((stats.sentence_ratio - 2.0 / 6.0).abs() < 1e-12);
        assert_eq!(
            stats.sentence_branches,
            BTreeMap::from([("ec_question".to_owned(), 2)])
        );
        // 실행: 질의가 있는 실행 4, 그 가운데 문장형 2. 과제: 3 가운데 2.
        assert_eq!((stats.query_runs, stats.sentence_runs), (4, 2));
        assert_eq!((stats.query_tasks, stats.sentence_tasks), (3, 2));
        assert!((stats.sentence_task_ratio - 2.0 / 3.0).abs() < 1e-12);
        // 더한 원형이 있는 질의: `갔`(문장형 아님) 하나, `인가요` 둘.
        assert_eq!(stats.added_originals, 3);
        assert_eq!((stats.question_mark, stats.ending), (1, 1));
        // 질의가 하나도 없으면 집계도 없다.
        assert!(
            query_stats(&[&runs[2]], &analyses, &fingerprints)
                .unwrap()
                .is_none()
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
            env_values: BTreeMap::new(),
            env_set: agent_env_label(),
            shell_startup: EMPTY_ZDOTDIR.into(),
            timeout_secs: 600,
            jobs: 1,
            seed: 1,
            claude_path: "/x/claude".into(),
            claude_sha256: "c".into(),
            claude_source: String::new(),
            actual_model: "claude-x".into(),
            result_models: Vec::new(),
            init_profile: "i".into(),
            plugins: Vec::new(),
            agents: Vec::new(),
            mcp: None,
            timed_out: false,
            exit: Some(0),
            wall_secs: 12.5,
            started_unix: 0,
            problem: String::new(),
            failure_kind: String::new(),
        }
    }

    #[test]
    fn transcripts_count_turns_tools_and_search_calls() {
        let transcript = parse_stream(&stream(true));
        assert_eq!(transcript.turns.len(), 3);
        assert_eq!(transcript.tool_uses.len(), 4);
        let init = transcript.init.as_ref().unwrap();
        assert!(
            isolation_problems(
                init,
                Tools::BBash,
                Path::new("/t/tree"),
                "9.9.9 (Claude Code)"
            )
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
        let b = log("p1.r1.b-bash", Tools::BBash);
        let score = score_run(&b, &transcript, "/t/tree", &files, &graded);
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
        assert!(score.queries.is_empty());
        assert_eq!(
            score.tools_used,
            BTreeMap::from([("Bash".to_owned(), 3), ("Read".to_owned(), 1)])
        );
        assert_eq!(score.cost_usd, Some(0.25));
        // 풀 밖 경로가 첫째면 도달률은 아직 모른다.
        let unjudged = |_: &str, _: &str| None;
        let score = score_run(&b, &transcript, "/t/tree", &files, &unjudged);
        assert_eq!((score.reach, score.any), (None, None));
        // 시간 초과면 결과 줄이 있어도 답이 없는 것으로 친다(사전 등록).
        let mut timed = b.clone();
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
        // 합성 메시지는 턴으로 세지 않는다.
        let synthetic = parse_stream(&format!(
            "{}\n{}",
            stream(false),
            r#"{"type":"assistant","message":{"id":"s1","model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0},"content":[{"type":"text","text":"API Error"}]}}"#
        ));
        assert_eq!((synthetic.turns.len(), synthetic.synthetic), (3, 1));
    }

    /// 시험용 hit: (절대 경로, 줄 범위, 헤딩 경로).
    type FakeHit<'a> = (&'a str, Option<[usize; 2]>, &'a [&'a str]);

    /// b-mcp 검색 결과 글: hapax-cli 의 사람용 출력(`Response::to_human`, MCP 서버가 내는 글)을 그대로 만든다.
    /// 줄 범위가 없으면 snippet 이 빈 hit 다. 둘째 hit 와, 줄 범위도 헤딩도 없는 hit 는 낡은 파일 표시가 붙는다(뒤쪽은
    /// hapax-cli 의 실제 꼴: 파일을 못 읽어 snippet 이 비면 낡은 파일이고 헤딩도 없다). hit 마다 explain 줄이 있다.
    /// `stale_index` 면 맨 위에 낡은 색인 경고 줄이 붙는다.
    fn search_output(hits: &[FakeHit<'_>], stale_index: bool) -> String {
        use hapax_cli::output::Response;
        use hapax_cli::query::{ExplainTerm, HitOut};
        let hits = hits
            .iter()
            .enumerate()
            .map(|(i, (path, lines, heading))| HitOut {
                id: format!("n{i:016x}"),
                path: (*path).to_owned(),
                heading_path: heading.iter().map(|h| (*h).to_owned()).collect(),
                byte_range: lines.map(|_| [0, 1]),
                line_range: *lines,
                score: 10.0 / (i + 1) as f64,
                snippet: if lines.is_some() {
                    "첫 줄\n  둘째 줄 12.00  /가짜/머리.md:1-2".into()
                } else {
                    String::new()
                },
                stale: i == 1 || (lines.is_none() && heading.is_empty()),
                explain: Some(vec![ExplainTerm {
                    term: "w".into(),
                    count: 1,
                    df: 1,
                    idf: 1.0,
                    tf: 1,
                    contribution: 1.0,
                }]),
            })
            .collect();
        Response {
            corpus: "ab".into(),
            snapshot: "0123456789abcdef".into(),
            arm: "m-mixed",
            k1: 0.9,
            b: 0.4,
            query: "q".into(),
            refreshed: false,
            refresh_kind: None,
            index_stale: stale_index.then_some(hapax_cli::store::StaleReport {
                added: 1,
                changed: 0,
                removed: 0,
                skipped: false,
            }),
            took_ms: 1.0,
            truncated: false,
            explain_dropped: false,
            filtered: 0,
            hits,
        }
        .to_human()
    }

    #[test]
    fn search_hit_headers_give_paths_in_order() {
        let text = search_output(
            &[
                // 헤딩 있음, 헤딩 안에 줄 범위 꼴.
                ("/t/tree/a.md", Some([3, 9]), &["H1", "절 1:2-3"]),
                // 헤딩 없음, 경로에 `: ` 와 공백, 낡은 파일 표시.
                ("/t/tree/회의 노트: 2026.md", Some([1, 2]), &[]),
                // snippet 이 빈 hit(줄 범위 없음) + 헤딩.
                ("/t/tree/빈 snippet.md", None, &["머리 1:2-3"]),
                // 줄 범위도 헤딩도 없는 낡은 hit(hapax-cli 가 실제로 내는 꼴: `점수  경로  ⚠ …`).
                ("/t/tree/낡은 파일.md", None, &[]),
                // 줄 범위 없이 `:숫자` 로 끝나는 경로(역시 낡은 hit 꼴).
                ("/t/tree/d/b.md:12", None, &[]),
            ],
            true,
        );
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with('⚠'), "{text}");
        assert_eq!(lines[1], "10.00  /t/tree/a.md:3-9  [H1 › 절 1:2-3]");
        assert!(
            lines.contains(&"5.00  /t/tree/회의 노트: 2026.md:1-2  ⚠ 색인 뒤 바뀌었거나 없는 파일"),
            "{text}"
        );
        assert!(
            lines.contains(&"2.50  /t/tree/낡은 파일.md  ⚠ 색인 뒤 바뀌었거나 없는 파일"),
            "{text}"
        );
        assert_eq!(
            search_hit_paths(&text),
            [
                "/t/tree/a.md",
                "/t/tree/회의 노트: 2026.md",
                "/t/tree/빈 snippet.md",
                "/t/tree/낡은 파일.md",
                "/t/tree/d/b.md:12"
            ]
        );
        assert!(search_hit_paths(&search_output(&[], false)).is_empty());
        assert!(search_hit_paths("결과 없음\n").is_empty());
        assert!(search_hit_paths("검색 실패: 빈 질의다").is_empty());
        assert!(search_hit_paths("x.5  /a.md:1-2\n12  /a.md:1-2\n").is_empty());
    }

    #[test]
    fn tool_result_content_bytes() {
        assert_eq!(content_bytes(&serde_json::json!("가나다")), 9);
        assert_eq!(
            content_bytes(&serde_json::json!([
                {"type": "text", "text": "ab"},
                {"type": "image", "source": {"type": "base64", "data": "AAAA"}},
                {"type": "text", "text": "c"},
            ])),
            3
        );
        assert_eq!(content_bytes(&Value::Null), 0);
        assert_eq!(content_bytes(&serde_json::json!([])), 0);
    }

    /// 도구 호출(`calls`: id·이름·입력)과 결과(`results`: id·오류·content)를 담은 stream.
    fn tool_stream(calls: &[(&str, &str, Value)], results: &[(&str, bool, Value)]) -> String {
        let uses: Vec<Value> = calls
            .iter()
            .map(|(id, name, input)| {
                serde_json::json!({"type": "tool_use", "id": id, "name": name, "input": input})
            })
            .collect();
        let tool_results: Vec<Value> = results
            .iter()
            .map(|(id, error, content)| {
                serde_json::json!({"type": "tool_result", "tool_use_id": id, "is_error": error, "content": content})
            })
            .collect();
        [
            serde_json::json!({"type": "assistant", "message": {"id": "m1", "usage": {"input_tokens": 1}, "content": uses}}),
            serde_json::json!({"type": "user", "message": {"content": tool_results}}),
            serde_json::json!({"type": "result", "is_error": false, "result": "ANSWER: a.md", "permission_denials": [], "usage": {"input_tokens": 1, "output_tokens": 1}}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
    }

    #[test]
    fn result_bytes_and_search_hit_ranks() {
        let first = search_output(
            &[
                ("/t/tree/u.md", Some([1, 1]), &[]),    // 판정 없음
                ("/t/tree/z.md", Some([1, 1]), &["H"]), // 0
                ("/t/tree/r.md", Some([2, 4]), &[]),    // 1 → 이 검색의 관련 순위 3
                ("/t/tree2/r.md", Some([1, 1]), &[]), // 뿌리 밖(판정 있는 상대 경로라도) → 트리 밖
                ("/t/tree/gone.md", Some([1, 1]), &[]), // 트리에 없는 파일(판정이 있어도) → 트리 밖
                ("/t/tree/r2.md", None, &[]),         // 2 → 이 검색의 등급 2 순위 6
            ],
            false,
        );
        let second = search_output(&[("/t/tree/r2.md", Some([5, 6]), &["H"])], false);
        let failed = "검색 실패: 빈 질의다";
        let search = |q: &str| serde_json::json!({"query": q});
        let text = tool_stream(
            &[
                ("t0", MCP_TOOL, search("")),
                (
                    "t1",
                    "Read",
                    serde_json::json!({"file_path": "/t/tree/r.md"}),
                ),
                ("t2", "Grep", serde_json::json!({"pattern": "x"})),
                ("t3", "Glob", serde_json::json!({"pattern": "*.md"})),
                ("t4", MCP_TOOL, search("첫")),
                ("t5", "Bash", serde_json::json!({"command": "ls"})),
                ("t6", MCP_TOOL, search("둘째")),
            ],
            &[
                (
                    "t0",
                    true,
                    serde_json::json!([{"type": "text", "text": failed}]),
                ),
                ("t1", false, serde_json::json!("가나다")),
                (
                    "t2",
                    false,
                    serde_json::json!([{"type": "text", "text": "ab"}, {"type": "image", "source": {}}]),
                ),
                ("t3", true, serde_json::json!("없다")),
                (
                    "t4",
                    false,
                    serde_json::json!([{"type": "text", "text": first}]),
                ),
                ("t5", false, serde_json::json!("x")),
                (
                    "t6",
                    false,
                    serde_json::json!([{"type": "text", "text": second}]),
                ),
                // tool_use 가 없는 결과: 이름을 모르므로 그 밖으로 센다.
                ("t9", false, serde_json::json!("yz")),
            ],
        );
        let transcript = parse_stream(&text);
        assert_eq!(transcript.tool_outputs["t1"].name, "Read");
        assert_eq!(transcript.tool_outputs["t9"].name, "");
        // 오류 결과는 바이트에 넣고 hit 는 뽑지 않는다.
        assert_eq!(transcript.tool_outputs["t0"].bytes, failed.len());
        assert!(transcript.tool_outputs["t0"].hits.is_empty());
        assert_eq!(transcript.tool_outputs["t4"].hits.len(), 6);
        let grades = BTreeMap::from([
            ("u.md", None),
            ("z.md", Some(0)),
            ("r.md", Some(1)),
            ("r2.md", Some(2)),
            ("gone.md", Some(2)),
        ]);
        let grade = |qid: &str, path: &str| {
            assert_eq!(qid, "p1");
            grades.get(path).copied().flatten()
        };
        let files = TreeFiles::new(
            ["u.md", "z.md", "r.md", "r2.md"]
                .map(str::to_owned)
                .to_vec(),
        );
        let b = log("p1.r1.b-mcp", Tools::BMcp);
        let s = score_run(&b, &transcript, "/t/tree", &files, &grade);
        let search_bytes = (failed.len() + first.len() + second.len()) as u64;
        assert_eq!(
            (
                s.search_result_bytes,
                s.read_result_bytes,
                s.grep_result_bytes,
                s.glob_result_bytes,
                s.other_result_bytes
            ),
            (search_bytes, 9, 2, 6, 3)
        );
        assert_eq!(s.result_bytes, search_bytes + 9 + 2 + 6 + 3);
        assert_eq!((s.search_calls, s.search_failures), (2, 1));
        // 실패한 첫 호출은 건너뛰고, 첫 성공 검색(t4)은 3위, 모든 검색에서는 둘째 검색의 1위. 트리 밖 hit 2개
        // (뿌리 밖·트리에 없는 파일)는 판정이 있어도 찾지 않으므로 판정 없음에도 든다.
        assert_eq!(
            (s.search_hits, s.search_unjudged_hits, s.search_offtree_hits),
            (7, 3, 2)
        );
        assert_eq!(
            (
                s.search_rel_rank,
                s.first_search_rel_rank,
                s.search_rel2_rank
            ),
            (Some(1), Some(3), Some(1))
        );
        // 호출마다의 집계(queries.tsv 칸): 실패한 호출은 None.
        assert_eq!(
            s.queries.iter().map(|q| q.hits).collect::<Vec<_>>(),
            [
                None,
                Some(CallHits {
                    hits: 6,
                    unjudged: 3,
                    offtree: 2,
                    rel_rank: Some(3),
                    rel2_rank: Some(6)
                }),
                Some(CallHits {
                    hits: 1,
                    unjudged: 0,
                    offtree: 0,
                    rel_rank: Some(1),
                    rel2_rank: Some(1)
                }),
            ]
        );
        // 트리 뿌리 끝의 `/` 는 같은 뿌리다.
        let slash = score_run(&b, &transcript, "/t/tree/", &files, &grade);
        assert_eq!(
            (
                slash.search_rel_rank,
                slash.search_unjudged_hits,
                slash.search_offtree_hits
            ),
            (Some(1), 3, 2)
        );
        // 관련 hit 가 없으면 None. 트리 밖 hit 는 판정 함수와 상관없이 판정 없음이다.
        let none = score_run(&b, &transcript, "/t/tree", &files, &|_, _| Some(0));
        assert_eq!(
            (
                none.search_rel_rank,
                none.first_search_rel_rank,
                none.search_rel2_rank
            ),
            (None, None, None)
        );
        assert_eq!(
            (
                none.search_hits,
                none.search_unjudged_hits,
                none.search_offtree_hits
            ),
            (7, 2, 2)
        );
        // 첫 성공 검색에는 관련 hit 가 없고 뒤 검색에만 있으면: 첫 검색 칸은 None, 모든 검색 칸은 값.
        let late = parse_stream(&tool_stream(
            &[
                ("s1", MCP_TOOL, search("첫")),
                ("s2", MCP_TOOL, search("둘째")),
            ],
            &[
                (
                    "s1",
                    false,
                    serde_json::json!([{"type": "text", "text": search_output(&[
                        ("/t/tree/z.md", Some([1, 1]), &[]),
                        ("/t/tree/u.md", Some([1, 1]), &[]),
                    ], false)}]),
                ),
                (
                    "s2",
                    false,
                    serde_json::json!([{"type": "text", "text": search_output(&[
                        ("/t/tree/z.md", Some([1, 1]), &[]),
                        ("/t/tree/r.md", Some([1, 1]), &[]),
                    ], false)}]),
                ),
            ],
        ));
        let late = score_run(&b, &late, "/t/tree", &files, &grade);
        assert_eq!(
            (
                late.first_search_rel_rank,
                late.search_rel_rank,
                late.search_rel2_rank
            ),
            (None, Some(2), None)
        );
        // 검색이 없는 실행은 빈칸이고 검색 바이트는 0 이다.
        let plain = parse_stream(&tool_stream(
            &[("t1", "Read", serde_json::json!({"file_path": "a.md"}))],
            &[("t1", false, serde_json::json!("x\n"))],
        ));
        let a = score_run(&log("p1.r1.a", Tools::A), &plain, "/t/tree", &files, &grade);
        assert_eq!(
            (
                a.result_bytes,
                a.search_result_bytes,
                a.search_hits,
                a.search_rel_rank,
                a.first_search_rel_rank
            ),
            (2, 0, 0, None, None)
        );
    }

    /// `score` 가 runs.tsv 끝에 도구 결과 크기·검색 hit 칸을 붙이고(앞 칸은 그대로), 결과 바이트 지표 파일과 평균을
    /// 낸다.
    #[test]
    fn score_writes_result_size_columns() {
        let dir = std::env::temp_dir().join(format!("hapax-ab-result-size-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (tree, runs, out) = (dir.join("tree"), dir.join("runs"), dir.join("score"));
        fs::create_dir_all(&tree).unwrap();
        fs::create_dir_all(&runs).unwrap();
        for name in ["a.md", "b.md"] {
            fs::write(tree.join(name), "x\n").unwrap();
        }
        let (fp, _, _) = notes::tree_fingerprint(&tree).unwrap();
        let qrels = dir.join("all.qrels");
        fs::write(
            &qrels,
            format!(
                "p1 0 {} 2\np1 0 {} 0\n",
                notes::docid("a.md"),
                notes::docid("b.md")
            ),
        )
        .unwrap();
        let root = tree.to_str().unwrap();
        let hits = search_output(
            &[
                (&format!("{root}/b.md"), Some([1, 1]), &[]),
                (&format!("{root}/a.md"), Some([1, 2]), &["H"]),
                (&format!("{root}/zz.md"), Some([1, 1]), &[]),
            ],
            false,
        );
        let read = |id: &str| {
            [
                serde_json::json!({"type": "assistant", "message": {"content": [
                    {"type": "tool_use", "id": id, "name": "Read", "input": {"file_path": "a.md"}}]}}),
                serde_json::json!({"type": "user", "message": {"content": [
                    {"type": "tool_result", "tool_use_id": id, "content": "x\n"}]}}),
            ]
        };
        write_run_with(&runs, "p1.r1.a", Tools::A, "a.md", &fp, &read("r1"));
        let failed = "검색 실패: 빈 질의다";
        let mut events = vec![
            serde_json::json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "s0", "name": MCP_TOOL, "input": {"query": "빈"}},
                {"type": "tool_use", "id": "s1", "name": MCP_TOOL, "input": {"query": "노트"}}]}}),
            serde_json::json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "s0", "is_error": true, "content": [{"type": "text", "text": failed}]},
                {"type": "tool_result", "tool_use_id": "s1", "content": [{"type": "text", "text": hits}]}]}}),
        ];
        events.extend(read("r2"));
        write_run_with(&runs, "p1.r1.b-mcp", Tools::BMcp, "a.md", &fp, &events);
        let tasks = vec!["p1".to_owned()];
        let options = ScoreOptions {
            runs: &runs,
            qrels: std::slice::from_ref(&qrels),
            tree: &tree,
            tree_fingerprint: &fp,
            tasks: &tasks,
            reps: 1,
            arms: [Tools::A, Tools::BMcp],
            allow_partial: false,
            skip_arms: &[],
            out: &out,
        };
        let summary = score(&options).unwrap();
        assert!(summary.metrics_written);
        let read_out = |out: &Path, name: &str| fs::read_to_string(out.join(name)).unwrap();
        let table = read_out(&out, "runs.tsv");
        let rows: Vec<Vec<&str>> = table.lines().map(|l| l.split('\t').collect()).collect();
        let old = "id\tqid\trep\ttools\ttimed_out\tresult_before_timeout\tanswered\tanswer_format\tgrades\tmissing\treach\tany\ttop2\tinput_tokens\toutput_tokens\tthinking_tokens\tfirst_context\tlast_context\tturn_input_tokens\tturns\ttool_calls\ttools_used\ttool_errors\tpermission_denials\tsearch_calls\tsearch_failures\tother_bash\twall_secs\tcost_usd\tinit_profile\tline_suffix\tfirst_grade_source\tinit_core";
        let header = table.lines().next().unwrap();
        assert_eq!(
            header.strip_prefix(old),
            Some(
                "\tresult_bytes\tsearch_result_bytes\tread_result_bytes\tgrep_result_bytes\tglob_result_bytes\tother_result_bytes\tsearch_hits\tsearch_unjudged_hits\tsearch_offtree_hits\tsearch_rel_rank\tfirst_search_rel_rank\tsearch_rel2_rank\tread_calls\tgrep_calls\tglob_calls"
            )
        );
        assert!(rows.iter().all(|row| row.len() == 48), "{table}");
        let new = |id: &str| -> Vec<&str> {
            rows.iter().find(|row| row[0] == id).unwrap()[33..45].to_vec()
        };
        // 종류별 도구 호출 수(PR #20 칸): 두 실행 모두 Read 하나.
        for id in ["p1.r1.a", "p1.r1.b-mcp"] {
            assert_eq!(
                rows.iter().find(|row| row[0] == id).unwrap()[45..],
                ["1", "0", "0"],
                "{id}"
            );
        }
        // 검색 바이트에는 실패한 호출의 오류 결과도 든다. 트리에 없는 zz.md 는 트리 밖이자 판정 없음이다.
        let search = (hits.len() + failed.len()).to_string();
        let total = (hits.len() + failed.len() + 2).to_string();
        // 순위가 없으면 `-`(줄이 탭으로 끝나지 않는다).
        assert_eq!(
            new("p1.r1.a"),
            ["2", "0", "2", "0", "0", "0", "0", "0", "0", "-", "-", "-"]
        );
        assert_eq!(
            new("p1.r1.b-mcp"),
            [
                total.as_str(),
                search.as_str(),
                "2",
                "0",
                "0",
                "0",
                "3",
                "1",
                "1",
                "2",
                "2",
                "2"
            ]
        );
        assert!(!table.lines().any(|line| line.ends_with('\t')));
        // queries.tsv: 기존 칸 뒤에 호출마다 hit 수·판정 없음·순위 둘. 실패한 호출은 `-`.
        let queries = read_out(&out, "queries.tsv");
        let lines: Vec<&str> = queries.lines().collect();
        assert!(
            lines[0].ends_with("\tadded\tquery\thits\tunjudged_hits\trel_rank\trel2_rank"),
            "{queries}"
        );
        assert!(lines[1].starts_with("p1.r1.b-mcp\tp1\t1\t1\t-\tfalse\t"));
        assert!(lines[1].ends_with("\t빈\t-\t-\t-\t-"), "{queries}");
        assert!(lines[2].ends_with("\t노트\t3\t1\t2\t2"), "{queries}");
        assert_eq!(read_out(&out, "result_bytes.a.tsv"), "p1\t2\n");
        assert_eq!(
            read_out(&out, "result_bytes.b-mcp.tsv"),
            format!("p1\t{total}\n")
        );
        assert_eq!(read_out(&out, "search_result_bytes.a.tsv"), "p1\t0\n");
        assert_eq!(
            read_out(&out, "search_result_bytes.b-mcp.tsv"),
            format!("p1\t{search}\n")
        );
        let means = |arm: &str| &summary.arms[arm].means;
        assert_eq!(means("a")["search_hits"], 0.0);
        assert_eq!(means("b-mcp")["search_hits"], 3.0);
        assert_eq!(
            means("b-mcp")["search_result_bytes"],
            (hits.len() + failed.len()) as f64
        );
        assert_eq!(means("a")["result_bytes"], 2.0);
        // 검색 호출 수(성공만): a 는 0 으로 써서 쌍대 비교가 된다. 종류별 호출 수도 두 조건 모두.
        assert_eq!(read_out(&out, "search_calls.a.tsv"), "p1\t0\n");
        assert_eq!(read_out(&out, "search_calls.b-mcp.tsv"), "p1\t1\n");
        assert_eq!(read_out(&out, "read_calls.a.tsv"), "p1\t1\n");
        assert_eq!(read_out(&out, "read_calls.b-mcp.tsv"), "p1\t1\n");
        assert_eq!(read_out(&out, "grep_calls.b-mcp.tsv"), "p1\t0\n");
        assert_eq!(means("b-mcp")["search_calls"], 1.0);
        // 반복이 하나면 반복별 파일이 없다.
        assert!(
            !out.join("reach.a.r1.tsv").exists() && !out.join("input_tokens.b-mcp.r1.tsv").exists()
        );
        // search_hits 는 지표 파일을 쓰지 않는다. b-mcp 와 견주면 검색 칸을 빼지 않는다.
        assert!(!out.join("search_hits.a.tsv").exists());
        assert!(
            !summary.skipped_metrics.contains_key("search_hits")
                && !summary.skipped_metrics.contains_key("search_result_bytes")
        );
        // b-bash 와 견주면 검색 바이트 지표는 쓰지 않는다(b-bash 의 검색 결과는 Bash 결과다).
        let (runs_bash, out_bash) = (dir.join("runs-bash"), dir.join("score-bash"));
        fs::create_dir_all(&runs_bash).unwrap();
        write_run_with(&runs_bash, "p1.r1.a", Tools::A, "a.md", &fp, &read("r1"));
        write_run(&runs_bash, "p1.r1.b-bash", Tools::BBash, "a.md", &fp);
        let summary = score(&ScoreOptions {
            runs: &runs_bash,
            arms: [Tools::A, Tools::BBash],
            out: &out_bash,
            ..options
        })
        .unwrap();
        assert!(summary.metrics_written);
        // 검색 바이트(지표 파일)와 검색 hit 평균(means 만)을 둘 다 같은 사유로 뺀다.
        for metric in ["search_result_bytes", "search_hits"] {
            assert_eq!(
                summary.skipped_metrics.get(metric).map(String::as_str),
                Some(B_MCP_ONLY_REASON),
                "{metric}"
            );
            for arm in ["a", "b-bash"] {
                assert!(
                    !summary.arms[arm].means.contains_key(metric),
                    "{arm} {metric}"
                );
            }
        }
        assert!(
            !out_bash.join("search_result_bytes.a.tsv").exists()
                && !out_bash.join("search_result_bytes.b-bash.tsv").exists()
        );
        // 검색 호출 수도 뺀다(b-bash 는 vault-search 조각이 든 Bash 호출 수라 단위가 다르다). 종류별 호출 수는 낸다.
        assert_eq!(
            summary
                .skipped_metrics
                .get("search_calls")
                .map(String::as_str),
            Some(B_BASH_CALLS_REASON)
        );
        assert!(
            !out_bash.join("search_calls.a.tsv").exists()
                && !out_bash.join("search_calls.b-bash.tsv").exists()
        );
        assert!(
            !summary.arms["a"].means.contains_key("search_calls")
                && !summary.arms["b-bash"].means.contains_key("search_calls")
        );
        assert_eq!(read_out(&out_bash, "read_calls.a.tsv"), "p1\t1\n");
        assert_eq!(read_out(&out_bash, "read_calls.b-bash.tsv"), "p1\t0\n");
        assert_eq!(read_out(&out_bash, "result_bytes.a.tsv"), "p1\t2\n");
        assert!(summary.arms["b-bash"].means.contains_key("result_bytes"));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 두 MCP 조건(b-mcp 와 b-mcp-k10)도 견준다. 둘 다 MCP 검색 칸(검색 호출·hit·순위·결과 바이트)을 재고, 첫 조건이
    /// a 가 아니어도 지표 파일·검색 사용·고정 맥락이 조건 이름대로 나온다.
    #[test]
    fn score_compares_two_mcp_conditions() {
        let dir = std::env::temp_dir().join(format!("hapax-ab-two-mcp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (tree, runs, out) = (dir.join("tree"), dir.join("runs"), dir.join("score"));
        fs::create_dir_all(&tree).unwrap();
        fs::create_dir_all(&runs).unwrap();
        let names: Vec<String> = (0..20).map(|i| format!("n{i:02}.md")).collect();
        for name in &names {
            fs::write(tree.join(name), "x\n").unwrap();
        }
        let (fp, _, _) = notes::tree_fingerprint(&tree).unwrap();
        let qrels = dir.join("all.qrels");
        // 등급 2 노트가 12위(b-mcp 의 20 개 안, b-mcp-k10 의 10 개 밖)에 있다.
        let mut judged = String::new();
        for (i, name) in names.iter().enumerate() {
            let grade = if i == 11 { 2 } else { 0 };
            judged.push_str(&format!("p1 0 {} {grade}\n", notes::docid(name)));
        }
        fs::write(&qrels, judged).unwrap();
        let root = tree.to_str().unwrap();
        let paths: Vec<String> = names.iter().map(|name| format!("{root}/{name}")).collect();
        let output = |k: usize| {
            let hits: Vec<FakeHit<'_>> = paths[..k]
                .iter()
                .map(|path| (path.as_str(), Some([1, 1]), &[][..]))
                .collect();
            search_output(&hits, false)
        };
        let (twenty, ten) = (output(20), output(10));
        let events = |text: &str, k: Option<u64>| {
            let mut input = serde_json::json!({"query": "노트"});
            if let Some(k) = k {
                input["k"] = serde_json::json!(k);
            }
            [
                serde_json::json!({"type": "assistant", "message": {"content": [
                    {"type": "tool_use", "id": "s1", "name": MCP_TOOL, "input": input}]}}),
                serde_json::json!({"type": "user", "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "s1", "content": [{"type": "text", "text": text}]}]}}),
            ]
        };
        write_run_with(
            &runs,
            "p1.r1.b-mcp",
            Tools::BMcp,
            "n11.md",
            &fp,
            &events(&twenty, None),
        );
        // 상한 조건의 에이전트는 k 20 을 주었고 서버가 10 으로 잘랐다.
        write_run_with(
            &runs,
            "p1.r1.b-mcp-k10",
            Tools::BMcpK10,
            "n00.md",
            &fp,
            &events(&ten, Some(20)),
        );
        let tasks = vec!["p1".to_owned()];
        let options = ScoreOptions {
            runs: &runs,
            qrels: std::slice::from_ref(&qrels),
            tree: &tree,
            tree_fingerprint: &fp,
            tasks: &tasks,
            reps: 1,
            arms: [Tools::BMcp, Tools::BMcpK10],
            allow_partial: false,
            skip_arms: &[],
            out: &out,
        };
        let summary = score(&options).unwrap();
        assert!(
            summary.metrics_written && summary.complete,
            "{:?}",
            summary.incomplete
        );
        assert_eq!(summary.conditions, ["b-mcp", "b-mcp-k10"]);
        assert_eq!(summary.paired_tasks, 1);
        assert!(
            summary.skipped_metrics.is_empty(),
            "{:?}",
            summary.skipped_metrics
        );
        assert!(!summary.arms.contains_key("a"));
        let read = |name: &str| fs::read_to_string(out.join(name)).unwrap();
        assert_eq!(read("reach.b-mcp.tsv"), "p1\t1\n");
        assert_eq!(read("reach.b-mcp-k10.tsv"), "p1\t0\n");
        assert_eq!(
            read("search_result_bytes.b-mcp.tsv"),
            format!("p1\t{}\n", twenty.len())
        );
        assert_eq!(
            read("search_result_bytes.b-mcp-k10.tsv"),
            format!("p1\t{}\n", ten.len())
        );
        // 검색 사용은 검색 도구가 있는 두 조건 모두에 낸다. 고정 맥락은 둘째 − 첫째(여기서는 같은 첫 맥락이라 0).
        assert_eq!(read("search_used.b-mcp.tsv"), "p1\t1\n");
        assert_eq!(read("search_used.b-mcp-k10.tsv"), "p1\t1\n");
        assert_eq!(summary.b_fixed_overhead, Some(0.0));
        assert!(out.join("input_tokens_net.b-mcp-k10.tsv").exists());
        assert!(!out.join("input_tokens_net.b-mcp.tsv").exists());
        let means = |arm: &str| &summary.arms[arm].means;
        assert_eq!(
            (
                means("b-mcp")["search_hits"],
                means("b-mcp-k10")["search_hits"]
            ),
            (20.0, 10.0)
        );
        // 실행 단위 순위: 등급 2 노트는 b-mcp 에서 12위, b-mcp-k10 에서는 잘려 없다.
        let rows: Vec<Vec<String>> = read("runs.tsv")
            .lines()
            .skip(1)
            .map(|l| l.split('\t').map(str::to_owned).collect())
            .collect();
        let row = |id: &str| rows.iter().find(|row| row[0] == id).unwrap().clone();
        assert_eq!(row("p1.r1.b-mcp")[24..25], ["1"]);
        assert_eq!(
            row("p1.r1.b-mcp")[39..45],
            ["20", "0", "0", "12", "12", "12"]
        );
        assert_eq!(
            row("p1.r1.b-mcp-k10")[39..45],
            ["10", "0", "0", "-", "-", "-"]
        );
        // 질의 집계는 두 조건 모두에 있고, 준 k 는 원문대로 남는다.
        let queries = read("queries.tsv");
        assert!(
            queries.contains("p1.r1.b-mcp\tp1\t1\t1\t-\ttrue\t"),
            "{queries}"
        );
        assert!(
            queries.contains("p1.r1.b-mcp-k10\tp1\t1\t1\t20\ttrue\t"),
            "{queries}"
        );
        assert!(
            queries
                .lines()
                .any(|l| l.starts_with("p1.r1.b-mcp-k10") && l.ends_with("\t10\t0\t-\t-"))
        );
        for arm in ["b-mcp", "b-mcp-k10"] {
            let stats = summary.arms[arm].queries.as_ref().unwrap();
            assert_eq!(stats.calls, 1, "{arm}");
        }
        assert_eq!(
            summary.arms["b-mcp-k10"].queries.as_ref().unwrap().with_k,
            1
        );
        // 뺀 것이 없으면 요약에 skipped_arm_runs 칸이 없다(기존 재채점 출력과 바이트 같다).
        assert!(summary.skipped_arm_runs.is_empty());
        assert!(!read("summary.json").contains("skipped_arm_runs"));
        let alone: BTreeMap<String, Vec<u8>> = fs::read_dir(&out)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        // 세 조건 폴더: a 의 실행(성공 하나·실패 시도 하나)이 함께 있다. --skip-arm 없이는 계획 밖이다.
        write_run(&runs, "p1.r1.a", Tools::A, "n00.md", &fp);
        fs::copy(
            runs.join("p1.r1.a.meta.json"),
            runs.join("p1.r1.a.failed-1.meta.json"),
        )
        .unwrap();
        let summary = score(&options).unwrap();
        assert!(
            summary
                .incomplete
                .contains(&"p1.r1.a: 계획 밖 조건 a".to_owned()),
            "{:?}",
            summary.incomplete
        );
        assert!(!summary.complete && !summary.metrics_written);
        assert!(summary.skipped_arm_runs.is_empty());
        // --skip-arm a: a 는 채점 전에 빠져 완결되고, 출력은 a 가 없던 폴더의 출력과 같다(요약의 뺀 수만 더).
        let skipped_out = dir.join("score-skip");
        let skip = ScoreOptions {
            skip_arms: &[Tools::A],
            out: &skipped_out,
            ..options
        };
        let summary = score(&skip).unwrap();
        assert!(
            summary.complete && summary.metrics_written,
            "{:?}",
            summary.incomplete
        );
        assert_eq!(
            summary.skipped_arm_runs,
            BTreeMap::from([("a".to_owned(), 1)])
        );
        assert!(!summary.arms.contains_key("a"));
        let with_skip: BTreeMap<String, Vec<u8>> = fs::read_dir(&skipped_out)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        assert_eq!(
            with_skip.keys().collect::<Vec<_>>(),
            alone.keys().collect::<Vec<_>>()
        );
        for (name, bytes) in &alone {
            if name != "summary.json" {
                assert_eq!(&with_skip[name], bytes, "{name}");
            }
        }
        for name in ["runs.tsv", "queries.tsv"] {
            let text = String::from_utf8_lossy(&with_skip[name]);
            assert!(!text.lines().any(|l| l.starts_with("p1.r1.a\t")), "{name}");
        }
        let skipped_json: serde_json::Value =
            serde_json::from_slice(&with_skip["summary.json"]).unwrap();
        let mut alone_json: serde_json::Value =
            serde_json::from_slice(&alone["summary.json"]).unwrap();
        alone_json["skipped_arm_runs"] = serde_json::json!({"a": 1});
        assert_eq!(skipped_json, alone_json);
        // 뺀 조건은 조건·모델·트리 대조에도 들지 않는다: a 를 다른 모델·트리로 바꿔도 같다.
        let a_meta = runs.join("p1.r1.a.meta.json");
        let mut a_log: serde_json::Value =
            serde_json::from_slice(&fs::read(&a_meta).unwrap()).unwrap();
        a_log["model"] = serde_json::json!("other-model");
        a_log["tree"] = serde_json::json!("other-tree");
        fs::write(&a_meta, serde_json::to_vec_pretty(&a_log).unwrap()).unwrap();
        assert_eq!(score(&skip).unwrap().skipped_arm_runs["a"], 1);
        assert_eq!(
            fs::read(skipped_out.join("runs.tsv")).unwrap(),
            alone["runs.tsv"]
        );
        assert!(score(&options).is_err());
        // 견줄 조건은 뺄 수 없다.
        let error = score(&ScoreOptions {
            skip_arms: &[Tools::BMcp],
            ..options
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("b-mcp"), "{error:#}");
        // 같은 조건 둘은 견주지 않는다.
        let error = score(&ScoreOptions {
            arms: [Tools::BMcp, Tools::BMcp],
            ..options
        })
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("서로 다른 두 조건"),
            "{error:#}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 결정 026 이 보고할 수: 검색·종류별 도구 호출 수 지표 파일, 준 `k` 분포·상한 초과·호출당 최대 hit, 관련 순위
    /// 구간(호출·실행 단위), 반복별 파일, 조건별 시작 시각 범위. hit 가 그 실행의 서버 상한을 넘으면 미완이다.
    #[test]
    fn score_reports_k_ranks_calls_and_reps() {
        let dir = std::env::temp_dir().join(format!("hapax-ab-extras-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (tree, runs, out) = (dir.join("tree"), dir.join("runs"), dir.join("score"));
        fs::create_dir_all(&tree).unwrap();
        fs::create_dir_all(&runs).unwrap();
        let names: Vec<String> = (0..25).map(|i| format!("n{i:02}.md")).collect();
        for name in &names {
            fs::write(tree.join(name), "x\n").unwrap();
        }
        let (fp, _, _) = notes::tree_fingerprint(&tree).unwrap();
        // p1: n02 등급 1, n12 등급 2. p2: n07 등급 2, n23 등급 1. 나머지는 0.
        let graded = |qid: &str, i: usize| match (qid, i) {
            ("p1", 2) | ("p2", 23) => 1,
            ("p1", 12) | ("p2", 7) => 2,
            _ => 0,
        };
        let mut judged = String::new();
        for qid in ["p1", "p2"] {
            for (i, name) in names.iter().enumerate() {
                judged.push_str(&format!(
                    "{qid} 0 {} {}\n",
                    notes::docid(name),
                    graded(qid, i)
                ));
            }
        }
        let qrels = dir.join("all.qrels");
        fs::write(&qrels, judged).unwrap();
        let root = tree.to_str().unwrap();
        let paths: Vec<String> = names.iter().map(|name| format!("{root}/{name}")).collect();
        let hits_text = |hits: &[usize]| {
            let hits: Vec<FakeHit<'_>> = hits
                .iter()
                .map(|&i| (paths[i].as_str(), Some([1, 1]), &[][..]))
                .collect();
            search_output(&hits, false)
        };
        // 검색 호출(준 k, 성공, hit 노트 번호)과 다른 도구 호출(이름, 오류)을 한 턴에 넣는다. 실패한 검색은 오류 결과다.
        type Call = (Option<Value>, bool, Vec<usize>);
        let events = |calls: &[Call], others: &[(&str, bool)]| -> Vec<Value> {
            let mut uses = Vec::new();
            let mut results = Vec::new();
            for (n, (k, ok, hits)) in calls.iter().enumerate() {
                let mut input = serde_json::json!({"query": "노트"});
                if let Some(k) = k {
                    input["k"] = k.clone();
                }
                let id = format!("s{n}");
                uses.push(serde_json::json!({"type": "tool_use", "id": id, "name": MCP_TOOL, "input": input}));
                let text = if *ok {
                    hits_text(hits)
                } else {
                    "검색 실패".to_owned()
                };
                results.push(
                    serde_json::json!({"type": "tool_result", "tool_use_id": id, "is_error": !ok,
                    "content": [{"type": "text", "text": text}]}),
                );
            }
            for (n, (name, error)) in others.iter().enumerate() {
                let id = format!("t{n}");
                uses.push(
                    serde_json::json!({"type": "tool_use", "id": id, "name": name, "input": {}}),
                );
                results.push(serde_json::json!({"type": "tool_result", "tool_use_id": id, "is_error": error, "content": "x"}));
            }
            vec![
                serde_json::json!({"type": "assistant", "message": {"content": uses}}),
                serde_json::json!({"type": "user", "message": {"content": results}}),
            ]
        };
        let analysis = hapax_core::analysis::hex(
            &hapax_core::analysis::Analyzer::new(hapax_core::analysis::Arm::MMixed)
                .unwrap()
                .fingerprint()
                .unwrap(),
        );
        // 실행 하나: 조건 기록의 서버 상한(b-mcp 는 칸 없음)·시작 시각·처리 입력(결과 줄 1 + 캐시 읽기)을 채운다.
        let write = |id: &str,
                     answer: &str,
                     calls: &[Call],
                     others: &[(&str, bool)],
                     started: u64,
                     input: u64| {
            let tools = if id.ends_with("k10") {
                Tools::BMcpK10
            } else {
                Tools::BMcp
            };
            write_run_with(&runs, id, tools, answer, &fp, &events(calls, others));
            let meta = runs.join(format!("{id}.meta.json"));
            let mut log: RunLog = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
            log.mcp = Some(McpRecord {
                binary: "/o/bin/hapax".into(),
                binary_sha256: "b".into(),
                source: "/x/hapax".into(),
                arm: "m-mixed".into(),
                analysis: analysis.clone(),
                refresh: "never".into(),
                corpus: "ab".into(),
                docs: 25,
                index_sha256: "i".into(),
                manifest_sha256: "m".into(),
                config_sha256: "c".into(),
                max_k: tools.mcp_max_k(),
                cut_check: None,
            });
            log.started_unix = started;
            fs::write(&meta, serde_json::to_string(&log).unwrap()).unwrap();
            let stream = runs.join(format!("{id}.stream.jsonl"));
            let text = fs::read_to_string(&stream).unwrap();
            let text = text.replace(
                "\"cache_read_input_tokens\":9",
                &format!("\"cache_read_input_tokens\":{}", input - 1),
            );
            fs::write(&stream, text).unwrap();
        };
        let k = |v: Value| Some(v);
        let all: Vec<usize> = (0..25).collect();
        // p2 의 관련 노트(n07·n23)가 24위에야 나오는 결과: 둘을 빼고 나머지 23개 뒤에 n23.
        let late: Vec<usize> = (0..25)
            .filter(|i| *i != 7 && *i != 23)
            .chain([23])
            .collect();
        // b-mcp(상한 50).
        write(
            "p1.r1.b-mcp",
            "n02.md",
            &[
                (None, true, all.clone()), // 등급 ≥ 1 은 3위, 등급 2 는 13위
                (k(serde_json::json!(30)), false, vec![]), // 실패(상한 아래)
            ],
            &[("Read", false), ("Read", true), ("Glob", false)],
            100,
            100,
        );
        write(
            "p1.r2.b-mcp",
            "n00.md",
            &[
                (k(serde_json::json!(51)), false, vec![]), // 상한 50 초과, 서버 오류
                (k(serde_json::json!(5)), true, vec![12, 0, 1, 3, 4]), // 둘 다 1위
            ],
            &[("Grep", false)],
            300,
            200,
        );
        write("p2.r1.b-mcp", "n07.md", &[], &[("Read", false)], 200, 300);
        write(
            "p2.r2.b-mcp",
            "n07.md",
            &[(k(serde_json::json!(20)), true, late.clone())], // 등급 ≥ 1 은 24위, 등급 2 없음
            &[],
            400,
            400,
        );
        // b-mcp-k10(상한 10). 에이전트는 20·15·"12" 처럼 상한보다 큰 k 도 준다.
        write(
            "p1.r1.b-mcp-k10",
            "n12.md",
            &[
                (k(serde_json::json!(20)), true, (13..23).collect()), // 관련 없음
                (k(serde_json::json!(10)), true, (10..20).collect()), // 둘 다 3위
            ],
            &[],
            150,
            500,
        );
        write(
            "p1.r2.b-mcp-k10",
            "n00.md",
            &[
                (k(serde_json::json!(15)), false, vec![]), // 상한 초과, 거절
                (None, true, (13..23).collect()),
            ],
            &[],
            350,
            600,
        );
        write(
            "p2.r1.b-mcp-k10",
            "n00.md",
            &[(k(serde_json::json!(10)), true, (0..10).collect())], // 둘 다 8위
            &[],
            250,
            700,
        );
        write(
            "p2.r2.b-mcp-k10",
            "n23.md",
            &[(k(serde_json::json!("12")), true, (10..20).collect())],
            &[],
            450,
            800,
        );
        let tasks = vec!["p1".to_owned(), "p2".to_owned()];
        let options = ScoreOptions {
            runs: &runs,
            qrels: std::slice::from_ref(&qrels),
            tree: &tree,
            tree_fingerprint: &fp,
            tasks: &tasks,
            reps: 2,
            arms: [Tools::BMcp, Tools::BMcpK10],
            allow_partial: false,
            skip_arms: &[],
            out: &out,
        };
        let summary = score(&options).unwrap();
        assert!(
            summary.complete && summary.metrics_written,
            "{:?}",
            summary.incomplete
        );
        let read = |name: &str| fs::read_to_string(out.join(name)).unwrap();
        // 검색 호출(성공만)·종류별 도구 호출(거절·오류 포함) 지표 파일.
        assert_eq!(read("search_calls.b-mcp.tsv"), "p1\t1\np2\t0.5\n");
        assert_eq!(read("search_calls.b-mcp-k10.tsv"), "p1\t1.5\np2\t1\n");
        assert_eq!(read("read_calls.b-mcp.tsv"), "p1\t1\np2\t0.5\n");
        assert_eq!(read("grep_calls.b-mcp.tsv"), "p1\t0.5\np2\t0\n");
        assert_eq!(read("glob_calls.b-mcp.tsv"), "p1\t0.5\np2\t0\n");
        assert_eq!(read("read_calls.b-mcp-k10.tsv"), "p1\t0\np2\t0\n");
        // runs.tsv 끝 세 칸. 도구 호출 = 종류별 + 성공한 검색 + 실패한 검색.
        let table = read("runs.tsv");
        assert!(
            table
                .lines()
                .next()
                .unwrap()
                .ends_with("\tsearch_rel2_rank\tread_calls\tgrep_calls\tglob_calls")
        );
        let row = |id: &str| -> Vec<String> {
            table
                .lines()
                .map(|l| l.split('\t').map(str::to_owned).collect::<Vec<_>>())
                .find(|row| row[0] == id)
                .unwrap()
        };
        assert!(table.lines().all(|l| l.split('\t').count() == 48));
        let p1 = row("p1.r1.b-mcp");
        assert_eq!(p1[45..], ["2", "0", "1"]);
        assert_eq!(
            (p1[20].as_str(), p1[24].as_str(), p1[25].as_str()),
            ("5", "1", "1")
        );
        assert_eq!(row("p1.r2.b-mcp")[45..], ["0", "1", "0"]);
        // 준 k(수 차례, 생략은 `-`)·상한 초과(b-mcp 50, k10 10)·호출당 최대 hit.
        let stats = |arm: &str| summary.arms[arm].queries.as_ref().unwrap();
        let k_values = |arm: &str| {
            stats(arm)
                .k_values
                .iter()
                .map(|(k, n)| (k.0.clone(), *n))
                .collect::<Vec<_>>()
        };
        let pairs = |list: &[(&str, usize)]| {
            list.iter()
                .map(|(k, n)| ((*k).to_owned(), *n))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            k_values("b-mcp"),
            pairs(&[("-", 1), ("5", 1), ("20", 1), ("30", 1), ("51", 1)])
        );
        assert_eq!(
            k_values("b-mcp-k10"),
            pairs(&[("-", 1), ("10", 2), ("12", 1), ("15", 1), ("20", 1)])
        );
        assert_eq!(
            (
                stats("b-mcp").k_over_cap_calls,
                stats("b-mcp").k_over_cap_failed
            ),
            (1, 1)
        );
        assert_eq!(
            (
                stats("b-mcp-k10").k_over_cap_calls,
                stats("b-mcp-k10").k_over_cap_failed
            ),
            (3, 1)
        );
        assert_eq!(
            (stats("b-mcp").max_hits, stats("b-mcp-k10").max_hits),
            (Some(25), Some(10))
        );
        // 준 k 별 거절·오류 호출 수(k_values 와 같은 열쇠·차례).
        let failed = |arm: &str| serde_json::to_string(&stats(arm).k_failed_values).unwrap();
        assert_eq!(failed("b-mcp"), r#"{"30":1,"51":1}"#);
        assert_eq!(failed("b-mcp-k10"), r#"{"15":1}"#);
        // 관련 순위 구간: 호출 단위는 성공한 호출, 실행 단위는 성공한 검색이 있는 실행이 분모다.
        let bands = |top5, top10, top20, beyond, none| RankBands {
            top5,
            top10,
            top20,
            beyond,
            none,
        };
        assert_eq!(
            stats("b-mcp").rel_ranks,
            SearchRanks {
                calls: 3,
                call_rel: bands(2, 0, 0, 1, 0),
                call_rel2: bands(1, 0, 1, 0, 1),
                runs: 3,
                run_rel: bands(2, 0, 0, 1, 0),
                run_first_rel: bands(2, 0, 0, 1, 0),
                run_rel2: bands(1, 0, 1, 0, 1),
            }
        );
        assert_eq!(
            stats("b-mcp-k10").rel_ranks,
            SearchRanks {
                calls: 5,
                call_rel: bands(1, 1, 0, 0, 3),
                call_rel2: bands(1, 1, 0, 0, 3),
                runs: 4,
                run_rel: bands(1, 1, 0, 0, 2),
                run_first_rel: bands(0, 1, 0, 0, 3),
                run_rel2: bands(1, 1, 0, 0, 2),
            }
        );
        // queries.tsv 에서 센 것과 같다(호출 단위 등급 ≥ 1 순위).
        let queries = read("queries.tsv");
        let call_ranks: Vec<&str> = queries
            .lines()
            .skip(1)
            .filter(|l| l.starts_with("p1.r1.b-mcp\t"))
            .map(|l| l.split('\t').nth(12).unwrap())
            .collect();
        assert_eq!(call_ranks, ["3", "-"]);
        // 요약 JSON: 구간 이름과 k 열쇠 차례.
        let json: Value = serde_json::from_str(&read("summary.json")).unwrap();
        let q = &json["arms"]["b-mcp"]["queries"];
        assert_eq!(
            q["rel_ranks"]["call_rel2"],
            serde_json::json!({"1-5": 1, "6-10": 0, "11-20": 1, "21-": 0, "none": 1})
        );
        assert_eq!(q["k_failed_values"], serde_json::json!({"30": 1, "51": 1}));
        // 글자 차례가 아니라 수 차례다(첫 `k_values` 는 b-mcp 의 것).
        let text = read("summary.json");
        let start = text.find("\"k_values\": {").unwrap();
        let body = &text[start..start + text[start..].find('}').unwrap()];
        let keys: Vec<&str> = body
            .lines()
            .skip(1)
            .filter_map(|l| l.trim().split('"').nth(1))
            .collect();
        assert_eq!(keys, ["-", "5", "20", "30", "51"]);
        // 조건별 시작 시각 범위(채점에 든 실행만).
        assert_eq!(
            summary.arms["b-mcp"].started,
            StartedRange {
                first_unix: 100,
                last_unix: 400,
                runs: 4
            }
        );
        assert_eq!(
            summary.arms["b-mcp-k10"].started,
            StartedRange {
                first_unix: 150,
                last_unix: 450,
                runs: 4
            }
        );
        // 반복별 파일: 과제마다 그 반복 실행 하나의 값. 과제 평균 파일은 그대로다.
        assert_eq!(read("reach.b-mcp.r1.tsv"), "p1\t1\np2\t1\n");
        assert_eq!(read("reach.b-mcp.r2.tsv"), "p1\t0\np2\t1\n");
        assert_eq!(read("reach.b-mcp-k10.r1.tsv"), "p1\t1\np2\t0\n");
        assert_eq!(read("reach.b-mcp-k10.r2.tsv"), "p1\t0\np2\t1\n");
        assert_eq!(read("reach.b-mcp.tsv"), "p1\t0.5\np2\t1\n");
        assert_eq!(read("input_tokens.b-mcp.r1.tsv"), "p1\t100\np2\t300\n");
        assert_eq!(read("input_tokens.b-mcp.r2.tsv"), "p1\t200\np2\t400\n");
        assert_eq!(read("input_tokens.b-mcp-k10.r2.tsv"), "p1\t600\np2\t800\n");
        assert_eq!(read("input_tokens.b-mcp.tsv"), "p1\t150\np2\t350\n");
        assert!(!out.join("turns.b-mcp.r1.tsv").exists());
        assert!(!out.join("reach.b-mcp.r3.tsv").exists());
        // 지난 채점의 반복별 파일은 지운다: 반복 1 로 다시 매기면(중간 점검) 반복별 파일이 하나도 없다. 남의 파일은 둔다.
        fs::write(out.join("reach.b-mcp.r9.tsv"), "옛 파일").unwrap();
        fs::write(out.join("reach.b-mcp.rx.tsv"), "남의 파일").unwrap();
        let summary = score(&ScoreOptions {
            reps: 1,
            allow_partial: true,
            ..options
        })
        .unwrap();
        assert!(summary.metrics_written && !summary.complete);
        let left: Vec<String> = fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".r") && name.ends_with(".tsv"))
            .collect();
        assert_eq!(left, ["reach.b-mcp.rx.tsv"]);
        assert!(out.join("reach.b-mcp.tsv").exists());
        for name in [
            "reach.b-mcp.r1.tsv",
            "input_tokens.b-mcp-k10.r12.tsv",
            "reach.b-mcp-k10.r2.tsv",
        ] {
            assert!(is_metric_output(name), "{name}");
        }
        for name in [
            "reach.b-mcp.r.tsv",
            "reach.b-mcp.r1a.tsv",
            "turns.b-mcp.r1.tsv",
            "reach.b-mcp-k20.r1.tsv",
            "reach.b-mcp.r1.tsv.bak",
        ] {
            assert!(!is_metric_output(name), "{name}");
        }
        for name in [
            "search_calls.a.tsv",
            "read_calls.b-mcp-k10.tsv",
            "glob_calls.b.tsv",
        ] {
            assert!(is_metric_output(name), "{name}");
        }
        // hit 가 그 실행의 상한을 넘으면(k10 에 hit 12) 미완이고 지표 파일을 쓰지 않는다. b-mcp 의 hit 25 는 상한 50
        // 아래다.
        write(
            "p2.r2.b-mcp-k10",
            "n23.md",
            &[(k(serde_json::json!("12")), true, (10..22).collect())],
            &[],
            450,
            800,
        );
        let summary = score(&options).unwrap();
        assert_eq!(
            summary.incomplete,
            ["p2.r2.b-mcp-k10: 검색 hit 12 이 상한 10 을 넘는다"]
        );
        assert!(!summary.complete && !summary.metrics_written);
        assert!(!out.join("search_calls.b-mcp.tsv").exists());
        assert!(!out.join("reach.b-mcp.r1.tsv").exists());
        assert_eq!(stats_max_hits(&summary, "b-mcp-k10"), Some(12));
        // `--allow-partial` 은 계획 미완만 면제한다. 상한 초과는 그래도 지표를 막는다.
        let partial = score(&ScoreOptions {
            allow_partial: true,
            ..options
        })
        .unwrap();
        assert_eq!(partial.incomplete, summary.incomplete);
        assert!(!partial.complete && !partial.metrics_written);
        assert!(!out.join("search_calls.b-mcp.tsv").exists());
        // 서버 기록이 없으면 상한은 50 이다(그래서 같은 hit 12 가 미완이 아니다).
        let meta = runs.join("p2.r2.b-mcp-k10.meta.json");
        let mut log: RunLog = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
        log.mcp.as_mut().unwrap().max_k = None;
        fs::write(&meta, serde_json::to_string(&log).unwrap()).unwrap();
        assert!(score(&options).unwrap().complete);
        // 수가 아닌 `k`: 글("abc")·배열([5])은 그 글 그대로 셋째 갈래(글자 차례)로 세고, null 은 주지 않은 것(`-`)이다.
        // 어느 것도 상한 초과로 세지 않는다(서버는 오류를 내지만 여기서는 성공·실패를 섞어 센다).
        write(
            "p2.r1.b-mcp",
            "n07.md",
            &[
                (k(serde_json::json!("abc")), false, vec![]),
                (k(serde_json::json!([5])), true, (0..5).collect()),
                (k(Value::Null), true, (0..5).collect()),
            ],
            &[("Read", false)],
            200,
            300,
        );
        let summary = score(&options).unwrap();
        assert!(
            summary.complete && summary.metrics_written,
            "{:?}",
            summary.incomplete
        );
        let q = summary.arms["b-mcp"].queries.as_ref().unwrap();
        assert_eq!(
            serde_json::to_string(&q.k_values).unwrap(),
            r#"{"-":2,"5":1,"20":1,"30":1,"51":1,"[5]":1,"abc":1}"#
        );
        assert_eq!(
            serde_json::to_string(&q.k_failed_values).unwrap(),
            r#"{"30":1,"51":1,"abc":1}"#
        );
        assert_eq!((q.k_over_cap_calls, q.k_over_cap_failed), (1, 1));
        let queries = read("queries.tsv");
        let k_column: Vec<&str> = queries
            .lines()
            .filter(|l| l.starts_with("p2.r1.b-mcp\t"))
            .map(|l| l.split('\t').nth(4).unwrap())
            .collect();
        assert_eq!(k_column, ["abc", "[5]", "-"]);
        // 거절·오류 난 호출이 없는 조건은 `k_failed_values` 를 쓰지 않는다(k10 의 하나뿐인 실패를 성공으로 바꾼다).
        write(
            "p1.r2.b-mcp-k10",
            "n00.md",
            &[
                (k(serde_json::json!(15)), true, (13..23).collect()),
                (None, true, (13..23).collect()),
            ],
            &[],
            350,
            600,
        );
        let summary = score(&options).unwrap();
        assert!(summary.complete, "{:?}", summary.incomplete);
        let k10 = summary.arms["b-mcp-k10"].queries.as_ref().unwrap();
        assert!(k10.k_failed_values.is_empty());
        // 상한 초과는 20·15 둘이다("12" 의 실행은 위에서 서버 기록의 상한을 지워 50 이다).
        assert_eq!((k10.k_over_cap_calls, k10.k_over_cap_failed), (2, 0));
        let json: Value = serde_json::from_str(&read("summary.json")).unwrap();
        let k10 = json["arms"]["b-mcp-k10"]["queries"].as_object().unwrap();
        assert!(!k10.contains_key("k_failed_values") && k10.contains_key("k_values"));
        assert!(json["arms"]["b-mcp"]["queries"]["k_failed_values"].is_object());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// `KArg` 차례: 생략(`-`), 수로 읽히는 글(값 차례, 같은 값이면 글자 차례), 그 밖의 글(글자 차례). 무한·NaN 은 수가
    /// 아니다.
    #[test]
    fn k_arg_orders_omitted_then_numbers_then_text() {
        let mut keys: Vec<KArg> = ["abc", "20", "inf", "-", "[5]", "1e1", "5", "10", "NaN"]
            .into_iter()
            .map(|k| KArg(k.to_owned()))
            .collect();
        keys.sort();
        let keys: Vec<&str> = keys.iter().map(|k| k.0.as_str()).collect();
        assert_eq!(
            keys,
            ["-", "5", "10", "1e1", "20", "NaN", "[5]", "abc", "inf"]
        );
        assert_eq!(
            KArg("1e1".into()).cmp(&KArg("10".into())),
            std::cmp::Ordering::Greater
        );
        assert_eq!(KArg("abc".into()).number(), None);
        assert_eq!(KArg("[5]".into()).number(), None);
    }

    fn stats_max_hits(summary: &ScoreSummary, arm: &str) -> Option<usize> {
        summary.arms[arm].queries.as_ref().unwrap().max_hits
    }
}
