//! MCP 조건(b-mcp, 결정 021. b-mcp-k10, 결정 025)의 검색 서버 준비: `hapax mcp` 를 실행 전용 설정·캐시로 띄우는
//! `--mcp-config` 를 만든다. 조건마다 [`prepare`] 를 한 번씩 부른다. 서버 실행 파일·설정·캐시·색인은 출력 폴더 하나에서
//! 함께 쓰고, `--mcp-config` 파일([`Tools::mcp_config_file`])과 서버 인자의 `--max-k`([`Tools::mcp_max_k`])만 조건마다
//! 다르다. 상한 없는 b-mcp 도 `--max-k 50` 을 명시한다(`hapax mcp` 의 기본 상한이 10 이라서, 결정 027).
//!
//! - 서버 실행 파일은 출력 폴더 `bin/hapax` 로 복사해 쓴다(실험 중에 원본을 다시 빌드해도 바뀌지 않게). 이미 있으면
//!   원본과 같은 바이트여야 한다 — 다르면 이어 가지 않는다(`--hapax <출력 폴더>/bin/hapax` 로 같은 것을 준다).
//! - 설정 폴더 `hapax/config`(`HAPAX_CONFIG_DIR`)에 말뭉치 [`CORPUS`] 하나(root = 내보낸 트리), 캐시 폴더 `hapax/cache`
//!   (`HAPAX_CACHE`). 사용자 설정·캐시(`~/.config/hapax`·`~/.cache/hapax`)는 읽지도 쓰지도 않는다 — `hapax` 는 이 두
//!   변수를 XDG·홈보다 먼저 본다(`hapax_cli::paths`).
//! - 색인은 실행 전에 한 번 만든다(`hapax index`, 최신 색인이 이미 있으면 그대로). 서버는 `--refresh never` 로 띄워
//!   실험 중에 색인을 고치지 않는다. 바이너리·색인·manifest·설정 파일의 sha256 을 실행마다 조건 기록을 쓰기 전과 실험
//!   끝에 다시 재어 대조한다([`McpSetup::changed_files`]).
//! - 팔은 CLI 기본값(m-mixed)을 명시한다. 서버 환경은 `claude` 의 환경(허용 목록)에 위 두 변수를 더한 것이다.

use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{fs, thread};

use anyhow::{Context, Result, bail, ensure};
use hapax_cli::arm::CliArm;
use hapax_cli::query::MAX_K;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::ab::{CutCheck, MCP_SERVER, McpRecord, Tools, short_sha};

/// 서버가 쓰는 말뭉치 이름(실행 전용 설정 폴더 안).
pub const CORPUS: &str = "ab";
/// 서버의 `--refresh` 값.
pub const REFRESH: &str = "never";
/// 사전 확인 한 번의 제한 시간(분석기 사전 적재 포함).
const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(120);

/// 준비한 MCP 조건 서버.
#[derive(Debug, Clone)]
pub struct McpSetup {
    /// 이 서버를 쓰는 조건(b-mcp·b-mcp-k10).
    pub tools: Tools,
    /// `--mcp-config` 로 넘기는 파일(절대 경로).
    pub config_file: PathBuf,
    pub binary: PathBuf,
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub corpus_config: PathBuf,
    corpus_config_sha256: String,
    pub index: PathBuf,
    pub manifest: PathBuf,
    pub arm: CliArm,
    /// 조건 기록의 `search` 칸.
    pub condition: String,
    pub record: McpRecord,
}

pub(crate) fn sha256_file(path: &Path) -> Result<String> {
    let mut file =
        fs::File::open(path).with_context(|| format!("{} 를 열지 못했다", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 파일을 이 바이트로 쓴다. 이미 있으면 같은 바이트여야 한다(이어 가는 실행이 다른 설정을 쓰지 않게).
fn write_fixed(path: &Path, bytes: &[u8], what: &str) -> Result<()> {
    if path.exists() {
        let existing = fs::read(path)?;
        ensure!(
            existing == bytes,
            "{} 가 이미 있는데 지금 만들 {what} 와 다르다 — 다른 --out 을 써라",
            path.display()
        );
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let partial = path.with_extension("partial");
    fs::write(&partial, bytes)?;
    fs::rename(&partial, path)?;
    Ok(())
}

/// `hapax` 하위 명령을 실행 전용 설정·캐시로 띄울 명령.
fn hapax_command(
    binary: &Path,
    config_dir: &Path,
    cache_dir: &Path,
    env_pass: &[(String, String)],
) -> Command {
    let mut command = Command::new(binary);
    command
        .env_clear()
        .envs(env_pass.iter().map(|(k, v)| (k, v)))
        .env("HAPAX_CONFIG_DIR", config_dir)
        .env("HAPAX_CACHE", cache_dir)
        .stdin(Stdio::null());
    command
}

fn run_json(mut command: Command, what: &str) -> Result<Value> {
    let output = command
        .output()
        .with_context(|| format!("{what} 를 띄우지 못했다"))?;
    ensure!(
        output.status.success(),
        "{what} 가 실패했다({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let text = String::from_utf8(output.stdout).context("출력이 UTF-8 이 아니다")?;
    let line = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .with_context(|| format!("{what} 의 출력이 비었다"))?;
    serde_json::from_str(line).with_context(|| format!("{what} 의 출력이 JSON 이 아니다: {line}"))
}

/// `hapax status --json` 에서 이 팔의 (색인 있음, 최신, 문제).
fn arm_status(setup: &Layout, env_pass: &[(String, String)]) -> Result<(bool, bool, String)> {
    let mut command = hapax_command(&setup.binary, &setup.config_dir, &setup.cache_dir, env_pass);
    command.args(["status", "--corpus", CORPUS, "--json"]);
    let status = run_json(command, "hapax status")?;
    let arm = status["arms"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|arm| arm["arm"] == setup.arm.name())
        .with_context(|| format!("hapax status 에 팔 {} 가 없다", setup.arm.name()))?;
    Ok((
        arm["index"] == true,
        arm["fresh"] == true,
        if arm["problem"].is_null() && arm["stale"].is_null() {
            String::new()
        } else {
            format!("{} {}", arm["problem"], arm["stale"])
        },
    ))
}

/// `hapax` 의 `mcp` 하위 명령 인자. `--mcp-config` 와 사전 확인이 같은 것을 쓴다. `--max-k` 는 늘 명시한다: 상한이
/// 없으면(b-mcp, None) `MAX_K`(50)라 상한 옵션이 생기기 전의 서버와 같은 응답이다. 빼면 `hapax mcp` 의 기본 상한
/// (`hapax_cli::mcp::DEFAULT_MAX_K`, 10)이 걸린다.
fn server_args(arm: CliArm, max_k: Option<usize>) -> Vec<String> {
    let mut args: Vec<String> = [
        "mcp",
        "--corpus",
        CORPUS,
        "--arm",
        arm.name(),
        "--refresh",
        REFRESH,
    ]
    .map(str::to_owned)
    .to_vec();
    args.extend(["--max-k".to_owned(), max_k.unwrap_or(MAX_K).to_string()]);
    args
}

/// 실행 전용 폴더 배치.
struct Layout {
    binary: PathBuf,
    config_dir: PathBuf,
    cache_dir: PathBuf,
    arm: CliArm,
}

/// MCP 조건 `tools` 의 서버를 준비한다. `out`·`tree` 는 있는 폴더, `source` 는 `hapax` 실행 파일이다. 같은 출력
/// 폴더에서 다른 MCP 조건으로 다시 부르면 실행 파일·색인은 그대로 쓰고 `--mcp-config` 만 그 조건 것을 더 쓴다.
pub fn prepare(
    out: &Path,
    tree: &Path,
    source: &Path,
    arm: CliArm,
    tools: Tools,
    env_pass: &[(String, String)],
) -> Result<McpSetup> {
    let config_name = tools
        .mcp_config_file()
        .with_context(|| format!("{} 는 MCP 조건이 아니다", tools.name()))?;
    let max_k = tools.mcp_max_k();
    let out = fs::canonicalize(out).with_context(|| format!("{} 가 없다", out.display()))?;
    let tree = fs::canonicalize(tree).with_context(|| format!("{} 가 없다", tree.display()))?;
    let source = fs::canonicalize(source).with_context(|| {
        format!(
            "hapax 실행 파일 {} 가 없다 — `cargo build --release -p hapax-cli` 뒤 --hapax 로 준다",
            source.display()
        )
    })?;
    let tree_text = tree.to_str().context("트리 경로가 UTF-8 이 아니다")?;

    // 서버 실행 파일: 출력 폴더로 복사한다.
    let bin_dir = out.join("bin");
    fs::create_dir_all(&bin_dir)?;
    let binary = bin_dir.join("hapax");
    let source_sha = sha256_file(&source)?;
    if binary.exists() {
        // 복사본이 원본 그 자체면(`--hapax <출력 폴더>/bin/hapax`) 이미 같다.
        if fs::canonicalize(&binary)? != source {
            ensure!(
                sha256_file(&binary)? == source_sha,
                "{} 가 {} 와 다르다(다시 빌드했나?) — 이 폴더를 이어 가려면 --hapax {} 를 준다",
                binary.display(),
                source.display(),
                binary.display()
            );
        }
    } else {
        // 복사본은 실행마다 [`McpSetup::changed_files`] 가 원본 sha256 과 대조한다.
        let partial = bin_dir.join("hapax.partial");
        fs::copy(&source, &partial)
            .with_context(|| format!("{} 를 복사하지 못했다", source.display()))?;
        fs::rename(&partial, &binary)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))?;
    }

    // 실행 전용 설정·캐시.
    let config_dir = out.join("hapax").join("config");
    let cache_dir = out.join("hapax").join("cache");
    fs::create_dir_all(&cache_dir)?;
    let corpus_config = config_dir.join("corpora").join(format!("{CORPUS}.json"));
    let config_text =
        serde_json::to_string_pretty(&json!({"name": CORPUS, "root": tree_text}))? + "\n";
    write_fixed(&corpus_config, config_text.as_bytes(), "말뭉치 설정")?;

    let layout = Layout {
        binary: binary.clone(),
        config_dir: config_dir.clone(),
        cache_dir: cache_dir.clone(),
        arm,
    };
    let (index_ok, fresh, problem) = arm_status(&layout, env_pass)?;
    if !index_ok {
        let mut command = hapax_command(&binary, &config_dir, &cache_dir, env_pass);
        command.args(["index", "--corpus", CORPUS, "--arm", arm.name(), "--json"]);
        let report = run_json(command, "hapax index")?;
        eprintln!(
            "MCP 검색 색인을 만들었다({} 준비, MCP 조건이 함께 쓴다): 문서 {} · 팔 {}",
            tools.name(),
            report["docs"],
            arm.name()
        );
        let (index_ok, fresh, problem) = arm_status(&layout, env_pass)?;
        ensure!(
            index_ok && fresh,
            "만든 MCP 검색 색인이 최신이 아니다({}): {problem}",
            tools.name()
        );
    } else if !fresh {
        bail!(
            "{} 의 MCP 검색 색인이 트리와 맞지 않는다({}: {problem}) — 트리가 바뀌었으면 다른 --out 을 써라",
            cache_dir.display(),
            tools.name()
        );
    }

    let corpus_dir = cache_dir.join("corpora").join(CORPUS);
    let index = corpus_dir.join(format!("index-{}.idx", arm.name()));
    let manifest = corpus_dir.join(format!("manifest-{}.json", arm.name()));
    let manifest_json: Value = serde_json::from_slice(&fs::read(&manifest)?)
        .with_context(|| format!("{} 를 읽지 못했다", manifest.display()))?;
    ensure!(
        manifest_json["root"].as_str() == Some(tree_text),
        "{} 의 root {} 가 트리 {tree_text} 와 다르다",
        manifest.display(),
        manifest_json["root"]
    );
    ensure!(
        manifest_json["arm"].as_str() == Some(arm.name()),
        "{} 의 팔 {} 가 {} 와 다르다",
        manifest.display(),
        manifest_json["arm"],
        arm.name()
    );
    let analysis = manifest_json["analysis_fingerprint"]
        .as_str()
        .context("manifest 에 analysis_fingerprint 가 없다")?
        .to_owned();
    let docs = manifest_json["docs"].as_u64().unwrap_or(0);

    let config_file = out.join(&config_name);
    let path_text = |path: &Path| -> Result<String> {
        Ok(path
            .to_str()
            .with_context(|| format!("{} 가 UTF-8 이 아니다", path.display()))?
            .to_owned())
    };
    let server = json!({
        "mcpServers": {
            MCP_SERVER: {
                "type": "stdio",
                "command": path_text(&binary)?,
                "args": server_args(arm, max_k),
                "env": {
                    "HAPAX_CONFIG_DIR": path_text(&config_dir)?,
                    "HAPAX_CACHE": path_text(&cache_dir)?,
                },
                "alwaysLoad": true,
            }
        }
    });
    write_fixed(
        &config_file,
        (serde_json::to_string_pretty(&server)? + "\n").as_bytes(),
        "--mcp-config",
    )?;

    let record = McpRecord {
        binary: path_text(&binary)?,
        binary_sha256: source_sha,
        source: path_text(&source)?,
        arm: arm.name().to_owned(),
        analysis,
        refresh: REFRESH.to_owned(),
        corpus: CORPUS.to_owned(),
        docs,
        index_sha256: sha256_file(&index)?,
        manifest_sha256: sha256_file(&manifest)?,
        config_sha256: sha256_file(&config_file)?,
        max_k,
        cut_check: None,
    };
    let head = |sha: &str| sha.get(..16).unwrap_or(sha).to_owned();
    let mut condition = format!(
        "hapax:{} arm:{} analysis:{} refresh:{REFRESH} index:{} manifest:{} config:{} corpus:{}",
        head(&record.binary_sha256),
        record.arm,
        head(&record.analysis),
        head(&record.index_sha256),
        head(&record.manifest_sha256),
        head(&record.config_sha256),
        short_sha(config_text.as_bytes()),
    );
    // 상한이 없는 b-mcp 의 조건 글은 상한 옵션이 생기기 전과 같다.
    if let Some(max_k) = max_k {
        let _ = write!(condition, " max-k:{max_k}");
    }
    Ok(McpSetup {
        tools,
        config_file,
        binary,
        config_dir,
        cache_dir,
        corpus_config_sha256: sha256_file(&corpus_config)?,
        corpus_config,
        index,
        manifest,
        arm,
        condition,
        record,
    })
}

impl McpSetup {
    /// 준비 때 잰 파일(바이너리·색인·manifest·`--mcp-config`·말뭉치 설정) 가운데 바뀐 것. 없으면 None.
    pub fn changed_files(&self) -> Result<Option<String>> {
        let mut changed = Vec::new();
        for (path, expected) in [
            (&self.binary, &self.record.binary_sha256),
            (&self.index, &self.record.index_sha256),
            (&self.manifest, &self.record.manifest_sha256),
            (&self.config_file, &self.record.config_sha256),
            (&self.corpus_config, &self.corpus_config_sha256),
        ] {
            let now = sha256_file(path).unwrap_or_else(|_| "없음".to_owned());
            if &now != expected {
                changed.push(path.display().to_string());
            }
        }
        Ok((!changed.is_empty()).then(|| changed.join(", ")))
    }

    /// 서버를 `--mcp-config` 와 같은 명령·환경으로 한 번 띄워 MCP 로 묻는다: 도구 목록이 `search` 하나이고, 그 `k`
    /// 의 `maximum` 이 이 조건의 상한(없으면 `hapax_cli::query::MAX_K`)이며, `query` 로 부른 검색이 오류 없이 hit 글을
    /// 낸다. 실험 앞뒤로 부른다.
    ///
    /// 상한이 있으면 자르기도 본다. `k` 를 `MAX_K` 로 준 검색이 hit 를 1개 이상·상한 이하로 내야 한다. 같은 실행 파일·
    /// 색인을 상한 없이(`--max-k 50`, b-mcp 와 같은 인자) 한 번 더 띄워 그 서버의 `k` `maximum` 이 `MAX_K` 인지 보고
    /// (아니면 멈춘다 — 인자가 빠지면 서버 기본 상한이 걸려 자르기를 시험하지 못한다), 같은 검색의 hit 를 센다. 상한
    /// 서버의 hit 는 min(그 수, 상한)이어야 한다. 상한 없는
    /// hit 가 상한을 넘지 않으면 자르기는 시험되지 않으므로 stderr 에 "자르기를 시험하지 못했다"고 알린다(멈추지 않는다). 본 수는 [`CutCheck`] 로 돌려준다
    /// (상한 없는 조건은 None). 조건 기록 [`McpRecord::cut_check`] 에 넣는 것은 부르는 쪽이 한다.
    pub fn preflight(
        &self,
        env_pass: &[(String, String)],
        query: &str,
    ) -> Result<Option<CutCheck>> {
        let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "hapax-bench", "version": env!("CARGO_PKG_VERSION")},
        }});
        let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        let search_k = |id: u64, k: usize| {
            json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
                "name": hapax_cli::mcp::TOOL_NAME,
                "arguments": {"query": query, "k": k},
            }})
        };
        let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
        let mut requests = vec![
            initialize.clone(),
            initialized.clone(),
            list.clone(),
            search_k(3, 3),
        ];
        if self.record.max_k.is_some() {
            requests.push(search_k(4, MAX_K));
        }
        let responses = self.ask(self.record.max_k, env_pass, &requests)?;
        let by_id = |id: u64| responses.iter().find(|r| r["id"] == id);
        let listed = by_id(2)
            .and_then(|r| r["result"]["tools"].as_array())
            .context("tools/list 응답이 없다")?;
        let tools: Vec<&str> = listed
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        ensure!(
            tools == [hapax_cli::mcp::TOOL_NAME],
            "hapax mcp 도구 {tools:?} 가 search 하나가 아니다"
        );
        let maximum = &listed[0]["inputSchema"]["properties"]["k"]["maximum"];
        let expected = self.record.max_k.unwrap_or(MAX_K);
        ensure!(
            maximum.as_u64() == Some(expected as u64),
            "{} 의 hapax mcp 가 낸 k 상한(maximum) {maximum} 가 {expected} 가 아니다",
            self.tools.name()
        );
        let call = &by_id(3).context("tools/call 응답이 없다")?["result"];
        let text = call["content"][0]["text"].as_str().unwrap_or("");
        ensure!(
            call["isError"] == false && !text.trim().is_empty(),
            "hapax mcp 검색이 실패했다: {text}"
        );
        let Some(max_k) = self.record.max_k else {
            return Ok(None);
        };
        let name = self.tools.name();
        let capped_hits = full_search_hits(&responses, "상한")?;
        ensure!(
            capped_hits >= 1,
            "{name} 의 hapax mcp 가 질의 {query:?} k {MAX_K} 에 hit 를 하나도 내지 않았다 — 자르기를 볼 수 없다"
        );
        ensure!(
            capped_hits <= max_k,
            "{name} 의 hapax mcp 가 k {MAX_K} 에 hit {capped_hits} 개를 냈다(상한 {max_k})"
        );
        // 같은 실행 파일·색인을 상한 없이(`--max-k 50`) 띄워 같은 검색이 상한을 넘는지 본다(넘어야 자르기를 시험한
        // 것이다). 인자 없이 띄우면 서버 기본 상한(10)이 걸려 k10 의 자르기를 시험하지 못하므로, 그 서버가 낸 상한이
        // `MAX_K` 인지부터 본다.
        let uncapped = self.ask(
            None,
            env_pass,
            &[initialize, initialized, list, search_k(4, MAX_K)],
        )?;
        let uncapped_maximum = &uncapped
            .iter()
            .find(|r| r["id"] == 2)
            .context("상한 없는 서버의 tools/list 응답이 없다")?["result"]["tools"][0]["inputSchema"]
            ["properties"]["k"]["maximum"];
        ensure!(
            uncapped_maximum.as_u64() == Some(MAX_K as u64),
            "{name} 의 상한 없는(--max-k {MAX_K}) hapax mcp 가 낸 k 상한(maximum) {uncapped_maximum} 가 {MAX_K} 가 아니다"
        );
        let uncapped_hits = full_search_hits(&uncapped, "상한 없는")?;
        // 상한 서버는 상한 없는 hit 를 상한까지 잘라야 한다(넘지 않으면 그대로). `tested` 는 기록·알림에만 쓴다.
        let expected = uncapped_hits.min(max_k);
        ensure!(
            capped_hits == expected,
            "{name} 의 hapax mcp 가 k {MAX_K} 에 hit {capped_hits} 개를 냈다 — 상한 없이는 {uncapped_hits} 개라 {expected} 개여야 한다(상한 {max_k})"
        );
        let tested = uncapped_hits > max_k;
        if !tested {
            eprintln!(
                "참고: {name} 의 자르기를 시험하지 못했다 — 상한 없는 서버도 질의 {query:?} k {MAX_K} 에 hit {uncapped_hits} 개(상한 {max_k} 이하)를 낸다(상한 서버 {capped_hits} 개)"
            );
        }
        Ok(Some(CutCheck {
            query: query.to_owned(),
            uncapped_hits,
            capped_hits,
            tested,
        }))
    }

    /// 이 조건의 실행 파일·설정·캐시로 `hapax mcp` 를 띄워(상한 `max_k`) `requests` 를 한 줄씩 보내고 stdin 을 닫은
    /// 뒤 받은 답들. 서버가 실패하거나 [`PREFLIGHT_TIMEOUT`] 안에 끝나지 않으면 오류다.
    fn ask(
        &self,
        max_k: Option<usize>,
        env_pass: &[(String, String)],
        requests: &[Value],
    ) -> Result<Vec<Value>> {
        let mut command = hapax_command(&self.binary, &self.config_dir, &self.cache_dir, env_pass);
        command
            .args(server_args(self.arm, max_k))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().context("hapax mcp 를 띄우지 못했다")?;
        {
            let mut stdin = child.stdin.take().context("stdin 이 없다")?;
            for request in requests {
                writeln!(stdin, "{request}")?;
            }
            // 닫으면 서버가 남은 요청을 답하고 끝난다.
        }
        let stdout = child.stdout.take().context("stdout 이 없다")?;
        let mut stderr = child.stderr.take().context("stderr 가 없다")?;
        let reader = thread::spawn(move || -> Vec<String> {
            BufReader::new(stdout)
                .lines()
                .map_while(std::result::Result::ok)
                .collect()
        });
        let err_reader = thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        });
        let deadline = Instant::now() + PREFLIGHT_TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                bail!(
                    "hapax mcp 가 {}초 안에 끝나지 않았다",
                    PREFLIGHT_TIMEOUT.as_secs()
                );
            }
            thread::sleep(Duration::from_millis(50));
        };
        let lines = reader.join().unwrap_or_default();
        let stderr_text = err_reader.join().unwrap_or_default();
        ensure!(
            status.success(),
            "hapax mcp 가 실패했다({status}): {}",
            stderr_text.trim()
        );
        lines
            .iter()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line))
            .collect::<Result<_, _>>()
            .context("hapax mcp 응답이 JSON 이 아니다")
    }
}

/// 사전 확인의 `k` = `MAX_K` 검색(id 4) 답에서 hit 수. 거절·오류면 오류다(상한은 자르기만 해야 한다).
fn full_search_hits(responses: &[Value], which: &str) -> Result<usize> {
    let call = &responses
        .iter()
        .find(|r| r["id"] == 4)
        .with_context(|| format!("{which} 서버의 k {MAX_K} tools/call 응답이 없다"))?["result"];
    let text = call["content"][0]["text"].as_str().unwrap_or("");
    ensure!(
        call["isError"] == false,
        "{which} 서버의 hapax mcp 가 k {MAX_K} 검색을 거절했다(상한은 자르기만 해야 한다): {text}"
    );
    Ok(crate::ab::search_hit_paths(text).len())
}

/// 시험용 가짜 서버: 요청을 읽지 않고 [`McpSetup::preflight`] 가 묻는 요청들의 답을 고정으로 낸다. `k` 상한
/// (`maximum`)은 실제 `hapax mcp` 처럼 `--max-k` 값이고, 없으면 기본 상한(`hapax_cli::mcp::DEFAULT_MAX_K`)이다. 실행 파일 옆에
/// `fixed-max-k` 가 있으면 `--max-k` 와 상관없이 그 값이다(옵션을 따르지 않는 서버 흉내). `k` = `MAX_K` 검색(id 4)의
/// 답은 hit 머리 줄 n 개이고, n 은 실행 파일 옆 `hits`(상한 `MAX_K` 일 때)·`hits-capped`(그보다 작을 때) 파일에서
/// 읽는다. 묻지 않은 id 의 답은 사전 확인이 보지 않는다.
#[cfg(test)]
const FAKE_SERVER: &str = r#"#!/bin/sh
cat > /dev/null
d=$(dirname "$0")
m=@DEFAULT@
while [ "$#" -gt 0 ]; do
  if [ "$1" = --max-k ]; then m=$2; fi
  shift
done
if [ -f "$d/fixed-max-k" ]; then m=$(cat "$d/fixed-max-k"); fi
if [ "$m" -lt @MAX@ ]; then n=$(cat "$d/hits-capped"); else n=$(cat "$d/hits"); fi
text=""; i=0
while [ "$i" -lt "$n" ]; do text="${text}0.90  /t/n$i.md:1-2\\n"; i=$((i + 1)); done
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{}}'
printf '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"search","inputSchema":{"properties":{"k":{"maximum":%s}}}}]}}\n' "$m"
printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"1. a.md"}],"isError":false}}'
printf '{"jsonrpc":"2.0","id":4,"result":{"content":[{"type":"text","text":"%s"}],"isError":false}}\n' "$text"
"#;

/// 시험용: 가짜 서버가 `k` = `MAX_K` 검색에 낼 hit 수(상한 `MAX_K` 로 띄울 때 `uncapped`, 그보다 작은 상한일 때
/// `capped`).
#[cfg(test)]
pub(crate) fn set_fake_hits(dir: &Path, uncapped: usize, capped: usize) {
    fs::write(dir.join("hits"), uncapped.to_string()).unwrap();
    fs::write(dir.join("hits-capped"), capped.to_string()).unwrap();
}

#[cfg(test)]
impl McpSetup {
    /// 시험용: `dir` 에 MCP 조건 `tools` 의 가짜 서버와 색인·설정 파일(내용 없음)을 만든 준비물. 색인은
    /// `dir/index.idx`, `--mcp-config` 는 `dir/<`[`Tools::mcp_config_file`]`>` 다.
    pub(crate) fn fake(dir: &Path, tools: Tools) -> Self {
        fs::create_dir_all(dir).unwrap();
        let binary = dir.join("hapax");
        let max_k = tools.mcp_max_k();
        crate::testutil::write_executable(
            &binary,
            &FAKE_SERVER
                .replace("@DEFAULT@", &hapax_cli::mcp::DEFAULT_MAX_K.to_string())
                .replace("@MAX@", &MAX_K.to_string()),
        );
        let file = |name: &str| {
            let path = dir.join(name);
            fs::write(&path, name).unwrap();
            path
        };
        let index = file("index.idx");
        let manifest = file("manifest.json");
        let corpus_config = file("ab.json");
        let config_file = file(&tools.mcp_config_file().expect("MCP 조건"));
        // 사전 확인의 k 50 검색 hit: 상한 없이 20, 상한 서버는 그것을 자른 수.
        set_fake_hits(dir, 20, max_k.map_or(20, |max_k| max_k.min(20)));
        // 상한 조건은 `ab-run` 처럼 사전 확인에서 본 자르기를 기록에 싣는다(위 가짜 hit 그대로, 질의는 `ab-run` 의 것).
        let cut_check = max_k.map(|max_k| CutCheck {
            query: "노트".to_owned(),
            uncapped_hits: 20,
            capped_hits: max_k.min(20),
            tested: 20 > max_k,
        });
        let sha = |path: &Path| sha256_file(path).unwrap();
        let record = McpRecord {
            binary: binary.to_string_lossy().into_owned(),
            binary_sha256: sha(&binary),
            source: binary.to_string_lossy().into_owned(),
            arm: "m-mixed".into(),
            analysis: "f".repeat(64),
            refresh: REFRESH.into(),
            corpus: CORPUS.into(),
            docs: 1,
            index_sha256: sha(&index),
            manifest_sha256: sha(&manifest),
            config_sha256: sha(&config_file),
            max_k,
            cut_check,
        };
        Self {
            tools,
            config_file,
            corpus_config_sha256: sha(&corpus_config),
            corpus_config,
            binary,
            config_dir: dir.join("config"),
            cache_dir: dir.join("cache"),
            index,
            manifest,
            arm: CliArm::MMixed,
            condition: format!("m1 {}", tools.name()),
            record,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 시험용: `--max-k` 와 그 값을 빼고 `real` 을 부르는 실행 파일(서버 인자에서 `--max-k` 를 빠뜨린 실행기 흉내).
    #[cfg(unix)]
    fn write_max_k_dropping(path: &Path, real: &Path) {
        crate::testutil::write_executable(
            path,
            &format!(
                "#!/bin/sh\nskip=\nfor a do\n  shift\n  if [ -n \"$skip\" ]; then skip=; continue; fi\n  if [ \"$a\" = --max-k ]; then skip=1; continue; fi\n  set -- \"$@\" \"$a\"\ndone\nexec '{}' \"$@\"\n",
                real.display()
            ),
        );
    }

    /// 서버 인자는 `--max-k` 를 늘 적는다: 상한 없는 b-mcp 는 50(상한 옵션이 생기기 전의 서버), 상한 조건은 그 값.
    /// 앞 일곱은 두 조건이 같다.
    #[test]
    fn server_args_always_name_the_cap() {
        let head = [
            "mcp",
            "--corpus",
            CORPUS,
            "--arm",
            "m-mixed",
            "--refresh",
            "never",
        ];
        assert_eq!(
            server_args(CliArm::MMixed, Tools::BMcp.mcp_max_k()),
            [&head[..], &["--max-k", "50"][..]].concat()
        );
        assert_eq!(
            server_args(CliArm::MMixed, Tools::BMcpK10.mcp_max_k()),
            [&head[..], &["--max-k", "10"][..]].concat()
        );
    }

    /// 시험이 쓸 `hapax` 실행 파일: 이 시험 실행 파일 위 폴더들 가운데 가까운 것의 `hapax`(작업 공간 시험이 hapax-cli 를
    /// 빌드한다). 시험 실행 파일은 `target/<profile>/deps/` 나 `target/<profile>/build/<패키지>/<해시>/out/` 에 있다.
    /// 없으면 None(그 시험은 건너뛴다).
    pub(crate) fn built_hapax() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        exe.ancestors()
            .skip(1)
            .take(5)
            .map(|dir| dir.join("hapax"))
            .find(|hapax| hapax.is_file())
    }

    /// 실제 `hapax` 로 준비 → 사전 확인 → 다시 준비(이어 가기)를 해 본다. 사용자 설정·캐시는 건드리지 않는다
    /// (설정·캐시 폴더가 모두 출력 폴더 안이다).
    #[test]
    fn prepares_a_frozen_server_in_the_output_folder() {
        let Some(hapax) = built_hapax() else {
            eprintln!("target 에 hapax 가 없어 건너뛴다(cargo test --workspace 로 돌린다)");
            return;
        };
        let dir = std::env::temp_dir().join(format!("hapax-ab-mcp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let tree = dir.join("tree");
        let out = dir.join("out");
        fs::create_dir_all(tree.join("d")).unwrap();
        fs::create_dir_all(&out).unwrap();
        fs::write(tree.join("a.md"), "# 회의록\n\n노트 정리 방법을 적었다.\n").unwrap();
        fs::write(tree.join("d/b.md"), "# 여행\n\n부산 여행 노트.\n").unwrap();
        // "노트" 가 든 문서가 상한(10)보다 많아야 k10 의 자르기를 실제로 시험한다.
        for i in 0..11 {
            fs::write(
                tree.join(format!("d/m{i:02}.md")),
                format!("# 메모 {i}\n\n짧은 노트 {i}.\n"),
            )
            .unwrap();
        }
        let env: Vec<(String, String)> = std::env::vars()
            .filter(|(name, _)| name == "PATH" || name == "HOME")
            .collect();

        let setup = prepare(&out, &tree, &hapax, CliArm::MMixed, Tools::BMcp, &env).unwrap();
        assert_eq!(
            setup.config_file,
            fs::canonicalize(&out).unwrap().join("mcp.json")
        );
        assert_eq!(setup.record.max_k, None);
        assert!(!setup.condition.contains("max-k"), "{}", setup.condition);
        // 상한 없는 b-mcp 기록에는 `max_k` 칸이 없다(상한 옵션이 생기기 전의 기록과 같은 꼴).
        assert!(
            serde_json::to_value(&setup.record)
                .unwrap()
                .get("max_k")
                .is_none()
        );
        assert_eq!(setup.record.arm, "m-mixed");
        assert_eq!(setup.record.docs, 13);
        assert_eq!(setup.record.refresh, "never");
        assert!(setup.index.starts_with(fs::canonicalize(&out).unwrap()));
        let config: Value = serde_json::from_slice(&fs::read(&setup.config_file).unwrap()).unwrap();
        let server = &config["mcpServers"][MCP_SERVER];
        assert_eq!(server["alwaysLoad"], true);
        // 상한 옵션이 생기기 전의 b-mcp 인자에 `--max-k 50` 만 더했다(서버 기본 상한이 10 이라서).
        assert_eq!(
            server["args"],
            json!([
                "mcp",
                "--corpus",
                CORPUS,
                "--arm",
                "m-mixed",
                "--refresh",
                "never",
                "--max-k",
                "50"
            ])
        );
        assert_eq!(
            server["env"]["HAPAX_CACHE"],
            setup.cache_dir.to_str().unwrap()
        );
        assert_eq!(setup.preflight(&env, "노트").unwrap(), None);
        assert_eq!(setup.changed_files().unwrap(), None);

        // 이어 가기: 같은 조건이 나오고 색인을 다시 만들지 않는다.
        let again = prepare(&out, &tree, &hapax, CliArm::MMixed, Tools::BMcp, &env).unwrap();
        assert_eq!(again.condition, setup.condition);

        // 같은 폴더의 b-mcp-k10: 실행 파일·색인은 같고 `--mcp-config` 파일과 `--max-k` 값만 다르다.
        let b_mcp_config = fs::read(&setup.config_file).unwrap();
        let k10 = prepare(&out, &tree, &hapax, CliArm::MMixed, Tools::BMcpK10, &env).unwrap();
        assert_eq!(
            k10.config_file,
            fs::canonicalize(&out).unwrap().join("mcp.b-mcp-k10.json")
        );
        assert_eq!(fs::read(&setup.config_file).unwrap(), b_mcp_config);
        let k10_config: Value =
            serde_json::from_slice(&fs::read(&k10.config_file).unwrap()).unwrap();
        let mut expected = config.clone();
        expected["mcpServers"][MCP_SERVER]["args"] = json!([
            "mcp",
            "--corpus",
            CORPUS,
            "--arm",
            "m-mixed",
            "--refresh",
            "never",
            "--max-k",
            "10"
        ]);
        assert_eq!(k10_config, expected);
        assert_eq!(k10.record.max_k, Some(10));
        assert_eq!(
            (k10.record.index_sha256.as_str(), k10.index.as_path()),
            (setup.record.index_sha256.as_str(), setup.index.as_path())
        );
        assert_ne!(k10.record.config_sha256, setup.record.config_sha256);
        assert!(k10.condition.ends_with(" max-k:10"), "{}", k10.condition);
        // 실제 서버: 상한 없이 13개, 상한 서버는 10개로 자른다.
        assert_eq!(
            k10.preflight(&env, "노트").unwrap(),
            Some(CutCheck {
                query: "노트".to_owned(),
                uncapped_hits: 13,
                capped_hits: 10,
                tested: true
            })
        );
        assert_eq!(k10.changed_files().unwrap(), None);

        // 서버 인자에서 `--max-k` 를 빠뜨리면 실제 서버는 기본 상한 10 을 낸다. 그러면 b-mcp 사전 확인이 멈추고,
        // k10 도 "상한 없는" 서버가 상한 10 을 내서 멈춘다(그대로 두면 10 개를 내서 자르기를 시험하지 못한다).
        #[cfg(unix)]
        {
            let dropping = dir.join("drop-max-k");
            write_max_k_dropping(&dropping, &setup.binary);
            let error = McpSetup {
                binary: dropping.clone(),
                ..setup.clone()
            }
            .preflight(&env, "노트")
            .unwrap_err();
            assert!(
                format!("{error:#}")
                    .contains("b-mcp 의 hapax mcp 가 낸 k 상한(maximum) 10 가 50 가 아니다"),
                "{error:#}"
            );
            let error = McpSetup {
                binary: dropping,
                ..k10.clone()
            }
            .preflight(&env, "노트")
            .unwrap_err();
            assert!(
                format!("{error:#}").contains(
                    "b-mcp-k10 의 상한 없는(--max-k 50) hapax mcp 가 낸 k 상한(maximum) 10 가 50 가 아니다"
                ),
                "{error:#}"
            );
        }

        // 색인이 바뀌면 드러난다.
        let mut bytes = fs::read(&setup.manifest).unwrap();
        bytes.push(b'\n');
        fs::write(&setup.manifest, bytes).unwrap();
        assert!(
            setup
                .changed_files()
                .unwrap()
                .unwrap()
                .contains("manifest-m-mixed.json")
        );

        fs::remove_dir_all(&dir).unwrap();
    }

    /// 사전 확인은 서버가 낸 `k` 상한(`maximum`)을 조건의 상한과 대조한다. 상한을 모르는 서버(50)는 b-mcp-k10 에서,
    /// `--max-k 50` 을 받지 못한 서버(기본 상한 10)는 b-mcp 에서, 그리고 k10 의 "상한 없는" 서버로 쓰일 때 멈춘다.
    /// 상한 서버의 k 50 검색은 hit 가 1개 이상·상한 이하여야 하고, 같은 서버를 상한 없이 띄운 hit 가 상한을 넘으면
    /// 정확히 상한이어야 한다. 넘지 않으면 멈추지 않고 시험하지 못했다고 남긴다.
    #[cfg(unix)]
    #[test]
    fn preflight_checks_the_k_cap_the_server_lists() {
        let dir = std::env::temp_dir().join(format!("hapax-ab-mcp-cap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let env = vec![("PATH".to_owned(), std::env::var("PATH").unwrap())];
        let b_mcp = McpSetup::fake(&dir.join("b-mcp"), Tools::BMcp);
        assert_eq!(b_mcp.preflight(&env, "노트").unwrap(), None);
        let k10_dir = dir.join("b-mcp-k10");
        let k10 = McpSetup::fake(&k10_dir, Tools::BMcpK10);
        let check = |uncapped: usize, capped: usize, query: &str| {
            set_fake_hits(&k10_dir, uncapped, capped);
            k10.preflight(&env, query).map_err(|e| format!("{e:#}"))
        };
        let cut = |uncapped, capped, tested| {
            Ok(Some(CutCheck {
                query: "노트".to_owned(),
                uncapped_hits: uncapped,
                capped_hits: capped,
                tested,
            }))
        };
        // 자른다: 상한 없이 20(또는 11), 상한 서버 10.
        assert_eq!(check(20, 10, "노트"), cut(20, 10, true));
        assert_eq!(check(11, 10, "노트"), cut(11, 10, true));
        // 시험하지 못했다: 상한 없이도 상한 이하(멈추지 않는다).
        assert_eq!(check(3, 3, "노트"), cut(3, 3, false));
        assert_eq!(check(10, 10, "노트"), cut(10, 10, false));
        // 자르지 않는 서버(상한 10 인데 11개), 덜 내는 서버, hit 없는 서버는 멈춘다.
        let error = check(20, 11, "노트").unwrap_err();
        assert!(
            error.contains("b-mcp-k10 의 hapax mcp 가 k 50 에 hit 11 개를 냈다(상한 10)"),
            "{error}"
        );
        let error = check(20, 9, "노트").unwrap_err();
        assert!(
            error.contains("hit 9 개를 냈다 — 상한 없이는 20 개라 10 개여야 한다(상한 10)"),
            "{error}"
        );
        // 상한 아래에서도 상한 서버는 상한 없는 서버와 같은 수를 내야 한다.
        let error = check(8, 3, "노트").unwrap_err();
        assert!(
            error.contains("hit 3 개를 냈다 — 상한 없이는 8 개라 8 개여야 한다(상한 10)"),
            "{error}"
        );
        let error = check(0, 0, "노트").unwrap_err();
        assert!(error.contains("hit 를 하나도 내지 않았다"), "{error}");
        // 조건 기록에 넣으면 상한 조건만 칸이 생긴다.
        let record = McpRecord {
            cut_check: check(20, 10, "노트").unwrap(),
            ..k10.record.clone()
        };
        let value = serde_json::to_value(&record).unwrap();
        assert_eq!(
            value["cut_check"],
            json!({"query": "노트", "uncapped_hits": 20, "capped_hits": 10, "tested": true})
        );
        assert!(
            serde_json::to_value(&b_mcp.record)
                .unwrap()
                .get("cut_check")
                .is_none()
        );
        let back: McpRecord = serde_json::from_value(value).unwrap();
        assert_eq!(back, record);
        // `--max-k` 를 따르지 않고 늘 50 을 내는 서버(상한 옵션 전의 서버 흉내)는 b-mcp-k10 에서 멈춘다.
        let old_dir = dir.join("old");
        let old = McpSetup::fake(&old_dir, Tools::BMcpK10);
        fs::write(old_dir.join("fixed-max-k"), "50").unwrap();
        let error = old.preflight(&env, "노트").unwrap_err();
        assert!(
            format!("{error:#}")
                .contains("b-mcp-k10 의 hapax mcp 가 낸 k 상한(maximum) 50 가 10 가 아니다"),
            "{error:#}"
        );
        // 가짜 서버도 실제 서버처럼 `--max-k` 가 없으면 기본 상한 10 이다. 실행기가 b-mcp 의 `--max-k 50` 을
        // 빠뜨리면 b-mcp 사전 확인이 멈춘다.
        let dropping = dir.join("drop-max-k");
        write_max_k_dropping(&dropping, &b_mcp.binary);
        let error = McpSetup {
            binary: dropping,
            ..b_mcp.clone()
        }
        .preflight(&env, "노트")
        .unwrap_err();
        assert!(
            format!("{error:#}")
                .contains("b-mcp 의 hapax mcp 가 낸 k 상한(maximum) 10 가 50 가 아니다"),
            "{error:#}"
        );
        // k10 은 상한 서버(기본 10)는 통과하지만, 자르기를 견줄 "상한 없는" 서버도 상한 10 을 내므로 멈춘다(넘기면
        // 10 대 10 이라 자르기를 시험하지 못한 채 지나간다).
        set_fake_hits(&k10_dir, 20, 10);
        let dropping = dir.join("drop-max-k-k10");
        write_max_k_dropping(&dropping, &k10.binary);
        let error = McpSetup {
            binary: dropping,
            ..k10.clone()
        }
        .preflight(&env, "노트")
        .unwrap_err();
        assert!(
            format!("{error:#}").contains(
                "b-mcp-k10 의 상한 없는(--max-k 50) hapax mcp 가 낸 k 상한(maximum) 10 가 50 가 아니다"
            ),
            "{error:#}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 출력 폴더의 서버 복사본과 다른 바이너리로는 이어 가지 않는다(서버를 띄우기 전에 멈춘다).
    #[test]
    fn a_different_server_binary_does_not_resume() {
        let dir = std::env::temp_dir().join(format!("hapax-ab-mcp-bin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tree")).unwrap();
        fs::create_dir_all(dir.join("out/bin")).unwrap();
        fs::write(dir.join("out/bin/hapax"), "옛 서버").unwrap();
        fs::write(dir.join("new-hapax"), "새 서버").unwrap();
        let error = prepare(
            &dir.join("out"),
            &dir.join("tree"),
            &dir.join("new-hapax"),
            CliArm::MMixed,
            Tools::BMcp,
            &[],
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("--hapax"), "{error:#}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
