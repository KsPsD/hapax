//! `hapax mcp`: 검색 도구 하나(`search`)를 내는 stdio MCP 서버.
//!
//! 한 줄에 JSON-RPC 2.0 메시지 하나를 받고 답한다. 도구만 내는 서버에 필요한 `initialize`·`ping`·`tools/list`·
//! `tools/call` 을 구현하고, 알림(`notifications/initialized` 등)은 받기만 한다. stdout 에는 프로토콜만 쓴다.
//! 요청은 받은 순서로 하나씩 처리한다.
//!
//! 도구 결과 글은 `hapax search` 의 사람용 출력 그대로다. 말뭉치 설정은 호출마다 다시 읽고, 신선도 확인·재색인은
//! [`crate::run::search`] 를 부른다. 그래서 서버를 띄운 뒤의 설정·파일 변경도 CLI 와 같게 반영된다.

use std::io::{BufRead, Write};

use anyhow::{Result, anyhow, bail};
use hapax_core::analysis::Analyzer;
use hapax_core::search::Bm25;
use serde_json::{Value, json};

use crate::paths::Corpus;
use crate::query::{DEFAULT_K, MAX_K};
use crate::run;
use crate::store::Refresh;
use crate::timing::Timings;

/// 도구 이름.
pub const TOOL_NAME: &str = "search";
/// 도구 설명. 본실험 사전 등록이 인용하는 글이라 README 에 그대로 싣고 시험이 대조한다.
pub const TOOL_DESCRIPTION: &str = "이 노트 폴더를 색인한 BM25 검색이다. 상위 k 개 hit 의 점수, 파일 경로, 줄 범위, 헤딩 경로, snippet 을 낸다.";
const QUERY_DESCRIPTION: &str = "검색할 말";

/// 지원하는 프로토콜 판(새것부터). 2025-03-26 은 JSON-RPC 배치를 받아야 하는 판이라 넣지 않는다.
const PROTOCOL_VERSIONS: [&str; 2] = ["2025-11-25", "2025-06-18"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// 서버를 띄울 때 정하는 것. 뜻은 `hapax search` 의 같은 선택지와 같다.
pub struct Server {
    pub corpus: String,
    pub analyzer: Analyzer,
    /// `analyzer` 의 fingerprint(16진수).
    pub analysis: String,
    pub params: Bm25,
    pub refresh: Refresh,
    pub threads: usize,
}

type RpcError = (i64, String);

fn error(id: Value, (code, message): RpcError) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn tool() -> Value {
    json!({
        "name": TOOL_NAME,
        "description": TOOL_DESCRIPTION,
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": QUERY_DESCRIPTION},
                "k": {
                    "type": "integer",
                    "description": format!("받을 hit 수(1–{MAX_K}, 기본 {DEFAULT_K})"),
                    "minimum": 1,
                    "maximum": MAX_K,
                    "default": DEFAULT_K,
                },
            },
            "required": ["query"],
            "additionalProperties": false,
        },
    })
}

/// 도구 인자에서 (질의, k).
fn arguments(arguments: Option<&Value>) -> Result<(&str, usize)> {
    let Some(arguments) = arguments else {
        bail!("query 가 필요하다");
    };
    let Some(arguments) = arguments.as_object() else {
        bail!("arguments 는 객체여야 한다");
    };
    if let Some(unknown) = arguments.keys().find(|k| *k != "query" && *k != "k") {
        bail!("모르는 인자 {unknown:?} 다(query, k 만 받는다)");
    }
    let query = arguments
        .get("query")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("query 는 문자열이어야 하고 빠질 수 없다"))?;
    let k = match arguments.get("k") {
        None => DEFAULT_K,
        Some(value) => value
            .as_u64()
            .and_then(|k| usize::try_from(k).ok())
            .filter(|k| (1..=MAX_K).contains(k))
            .ok_or_else(|| anyhow!("k 는 1 이상 {MAX_K} 이하의 정수다(받은 값 {value})"))?,
    };
    Ok((query, k))
}

impl Server {
    /// `input` 이 끝날 때까지 답한다.
    pub fn serve(&self, mut input: impl BufRead, mut output: impl Write) -> Result<()> {
        let mut line = Vec::new();
        loop {
            line.clear();
            if input.read_until(b'\n', &mut line)? == 0 {
                return Ok(());
            }
            if line.trim_ascii().is_empty() {
                continue;
            }
            if let Some(response) = self.handle(&line) {
                let mut text = serde_json::to_string(&response)?;
                text.push('\n');
                output.write_all(text.as_bytes())?;
                output.flush()?;
            }
        }
    }

    /// 메시지 하나의 답. 알림과 클라이언트의 응답에는 답이 없다.
    fn handle(&self, line: &[u8]) -> Option<Value> {
        let message: Value = match serde_json::from_slice(line) {
            Ok(message) => message,
            Err(e) => {
                return Some(error(
                    Value::Null,
                    (PARSE_ERROR, format!("JSON 이 아니다: {e}")),
                ));
            }
        };
        let id = message.get("id").cloned();
        let invalid = || {
            Some(error(
                id.clone().unwrap_or(Value::Null),
                (INVALID_REQUEST, "JSON-RPC 2.0 요청이 아니다".to_owned()),
            ))
        };
        if message.get("jsonrpc") != Some(&json!("2.0")) {
            return invalid();
        }
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            // 서버는 요청을 보내지 않으므로 응답은 버린다.
            if message.get("result").is_some() || message.get("error").is_some() {
                return None;
            }
            return invalid();
        };
        let id = id?;
        Some(match self.request(method, message.get("params")) {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(e) => error(id, e),
        })
    }

    fn request(&self, method: &str, params: Option<&Value>) -> Result<Value, RpcError> {
        let param = |key: &str| params.and_then(|p| p.get(key));
        match method {
            "initialize" => {
                let asked = param("protocolVersion").and_then(Value::as_str);
                let version = PROTOCOL_VERSIONS
                    .into_iter()
                    .find(|v| Some(*v) == asked)
                    .unwrap_or(PROTOCOL_VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "hapax", "version": env!("CARGO_PKG_VERSION")},
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": [tool()]})),
            "tools/call" => {
                let name = param("name").and_then(Value::as_str);
                if name != Some(TOOL_NAME) {
                    return Err((
                        INVALID_PARAMS,
                        format!("없는 도구다: {}", name.unwrap_or("(이름 없음)")),
                    ));
                }
                let (text, is_error) = match self.search(param("arguments")) {
                    Ok(text) => (text, false),
                    Err(e) => {
                        let reason = format!("검색 실패: {e:#}");
                        eprintln!("hapax: {reason}");
                        (reason, true)
                    }
                };
                Ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}))
            }
            _ => Err((METHOD_NOT_FOUND, format!("모르는 메서드다: {method}"))),
        }
    }

    fn search(&self, args: Option<&Value>) -> Result<String> {
        let (query, k) = arguments(args)?;
        let mut timings = Timings::new();
        let corpus = Corpus::load(&self.corpus)?;
        let options = run::Options {
            k,
            params: self.params,
            refresh: self.refresh,
            threads: self.threads,
            explain: false,
        };
        let outcome = run::search(
            &corpus,
            &self.analyzer,
            &self.analysis,
            query,
            options,
            &mut timings,
        )?;
        Ok(outcome.response.to_human())
    }
}
