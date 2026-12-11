//! `hapax mcp`: 검색 도구 하나(`search`)를 내는 stdio MCP 서버.
//!
//! 한 줄에 JSON-RPC 2.0 메시지 하나를 받고 답한다. 도구만 내는 서버에 필요한 `initialize`·`ping`·`tools/list`·
//! `tools/call` 을 구현하고, 알림(`notifications/initialized` 등)은 받기만 한다. stdout 에는 프로토콜만 쓴다.
//! 요청은 받은 순서로 하나씩 처리한다.
//!
//! 도구 결과 글은 `hapax search` 의 사람용 출력 그대로다. 말뭉치 설정은 호출마다 다시 읽고, 신선도 확인·재색인은
//! [`crate::run::search`] 를 부른다. 그래서 서버를 띄운 뒤의 설정·파일 변경도 CLI 와 같게 반영된다.

use std::any::Any;
use std::io::{BufRead, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};

use anyhow::{Result, anyhow, bail};
use hapax_core::analysis::Analyzer;
use hapax_core::search::Bm25;
use serde_json::{Value, json};

use crate::paths::Corpus;
use crate::query::{DEFAULT_K, MAX_K};
use crate::run;
use crate::store::{ArmOrigin, Refresh};
use crate::timing::Timings;

/// 도구 이름.
pub const TOOL_NAME: &str = "search";
/// 도구 설명. 본실험 사전 등록이 인용하는 글이라 README 에 그대로 싣고 시험이 대조한다.
pub const TOOL_DESCRIPTION: &str = "이 노트 폴더를 색인한 BM25 검색이다. 상위 k 개 hit 의 점수, 파일 경로, 줄 범위, 헤딩 경로, snippet 을 낸다.";
const QUERY_DESCRIPTION: &str = "검색할 말";
/// `--max-k` 를 주지 않았을 때의 hit 수 상한(결정 027). 에이전트 A/B 에서 상한 10 이 처리 입력 토큰을 줄이고 도달률은
/// 그대로였다. [`MAX_K`] 를 주면 상한이 없는 것과 같다(상한 옵션이 생기기 전의 서버).
pub const DEFAULT_MAX_K: usize = 10;
/// 도구 항목의 `_meta` `anthropic/maxResultSizeChars`. Claude Code 는 선언이 없으면 50,000자를 넘는 결과를 본문 대신
/// 파일로 돌린다. `--max-k` 를 크게 주고 `k` 도 크면 넘을 수 있다.
const MAX_RESULT_SIZE_CHARS: usize = 200_000;
/// 도구 항목의 `_meta` `anthropic/alwaysLoad`. 선언이 없으면 Claude Code 는 도구를 tool search 뒤로 미뤄, 첫 호출 전에
/// `ToolSearch` 한 턴이 든다.
const ALWAYS_LOAD: bool = true;
/// 모르는 인자 이름을 오류 글에 되돌릴 때의 글자 수 상한.
const MAX_ECHOED_NAME_CHARS: usize = 64;
/// 시험에서 이 질의는 검색 중에 panic 한다.
#[cfg(test)]
const PANIC_QUERY: &str = "panic-for-test";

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
    /// 서버를 `--arm` 없이 띄워 기본값을 쓴다(`never` 오류의 안내 문구).
    pub arm_defaulted: bool,
    pub threads: usize,
    /// 도구가 내는 hit 수 상한(1 ≤ `max_k` ≤ [`MAX_K`], `--max-k`, 기본 [`DEFAULT_MAX_K`]). [`MAX_K`] 면 상한이 없는
    /// 것과 같다([`tool`]·[`arguments`]).
    pub max_k: usize,
}

type RpcError = (i64, String);

fn error(id: Value, (code, message): RpcError) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// `k` 를 주지 않았을 때의 hit 수: min([`DEFAULT_K`], `max_k`).
fn default_k(max_k: usize) -> usize {
    DEFAULT_K.min(max_k)
}

/// `tools/list` 의 도구 항목. `k` 의 범위·기본값·설명은 상한 `max_k` 에 맞춘다(`max_k` = [`MAX_K`] 면 상한 없는 꼴).
fn tool(max_k: usize) -> Value {
    let default = default_k(max_k);
    json!({
        "name": TOOL_NAME,
        "description": TOOL_DESCRIPTION,
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": QUERY_DESCRIPTION},
                "k": {
                    "type": "integer",
                    "description": format!("받을 hit 수(1–{max_k}, 기본 {default})"),
                    "minimum": 1,
                    "maximum": max_k,
                    "default": default,
                },
            },
            "required": ["query"],
            "additionalProperties": false,
        },
        "_meta": {
            "anthropic/maxResultSizeChars": MAX_RESULT_SIZE_CHARS,
            "anthropic/alwaysLoad": ALWAYS_LOAD,
        },
    })
}

/// 도구 인자에서 (질의, k). `k` 를 주지 않으면 min([`DEFAULT_K`], `max_k`), `max_k` < k ≤ [`MAX_K`] 면 오류 없이
/// `max_k` 로 자른다. 정수가 아니거나 1–[`MAX_K`] 밖이면 상한과 상관없이 오류다. 오류 글은 상한이 없을 때와 같고,
/// 상한이 있으면 끝에 자르는 규칙을 덧붙인다(schema 의 `maximum` 은 상한인데 글은 1–[`MAX_K`] 라서).
fn arguments(arguments: Option<&Value>, max_k: usize) -> Result<(&str, usize)> {
    let Some(arguments) = arguments else {
        bail!("query 가 필요하다");
    };
    let Some(arguments) = arguments.as_object() else {
        bail!("arguments 는 객체여야 한다");
    };
    if let Some(unknown) = arguments.keys().find(|k| *k != "query" && *k != "k") {
        let mut name: String = unknown.chars().take(MAX_ECHOED_NAME_CHARS).collect();
        if name.len() < unknown.len() {
            name.push('…');
        }
        bail!("모르는 인자 {name:?} 다(query, k 만 받는다)");
    }
    let query = arguments
        .get("query")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("query 는 문자열이어야 하고 빠질 수 없다"))?;
    let k = match arguments.get("k") {
        None => default_k(max_k),
        Some(value) => value
            .as_u64()
            .and_then(|k| usize::try_from(k).ok())
            .filter(|k| (1..=MAX_K).contains(k))
            .ok_or_else(|| {
                // 자르는 범위(상한 + 1 부터 MAX_K 까지)를 그대로 적는다. 한 값이면 그 값만.
                let cut = if max_k + 1 == MAX_K {
                    format!(" — 이 서버는 k 가 {MAX_K} 이면 hit 를 {max_k}개로 자른다")
                } else if max_k < MAX_K {
                    format!(
                        " — 이 서버는 k 가 {}–{MAX_K} 이면 hit 를 {max_k}개로 자른다",
                        max_k + 1
                    )
                } else {
                    String::new()
                };
                anyhow!("k 는 1 이상 {MAX_K} 이하의 정수다(받은 값 {value}){cut}")
            })?
            .min(max_k),
    };
    Ok((query, k))
}

/// 짝 없는 surrogate escape(`\ud800`–`\udfff`)를 `\ufffd` 로 바꾼 줄. 바꿀 것이 없으면 `None`.
/// JavaScript 의 `JSON.stringify` 는 이런 escape 를 내보내는데 Rust 문자열에는 담을 수 없다.
fn replace_lone_surrogates(line: &[u8]) -> Option<Vec<u8>> {
    /// `at` 에서 시작하는 `\uXXXX` 의 값.
    fn escape(line: &[u8], at: usize) -> Option<u16> {
        let hex = line.get(at..at + 6)?.strip_prefix(br"\u")?;
        if !hex.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        u16::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()
    }
    let mut out: Option<Vec<u8>> = None;
    let mut at = 0;
    while at < line.len() {
        if line[at] != b'\\' {
            at += 1;
            continue;
        }
        at += match escape(line, at) {
            Some(0xd800..=0xdbff) if matches!(escape(line, at + 6), Some(0xdc00..=0xdfff)) => 12,
            Some(0xd800..=0xdfff) => {
                out.get_or_insert_with(|| line.to_vec())[at..at + 6].copy_from_slice(br"\ufffd");
                6
            }
            // 다른 escape 는 두 바이트를 건너뛴다. `\\` 뒤의 `u` 를 escape 로 읽지 않는다.
            _ => 2,
        };
    }
    out
}

/// JSON 한 줄. 짝 없는 surrogate escape 때문에 못 읽으면 바꿔서 한 번 더 읽는다(id 를 잃지 않게).
fn parse(line: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice(line).or_else(|e| {
        replace_lone_surrogates(line)
            .and_then(|line| serde_json::from_slice(&line).ok())
            .ok_or(e)
    })
}

fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(메시지 없음)")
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
        let message = match parse(line) {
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
            "tools/list" => Ok(json!({"tools": [tool(self.max_k)]})),
            "tools/call" => {
                let name = param("name").and_then(Value::as_str);
                if name != Some(TOOL_NAME) {
                    return Err((
                        INVALID_PARAMS,
                        format!("없는 도구다: {}", name.unwrap_or("(이름 없음)")),
                    ));
                }
                // 검색 중 panic 이 서버를 죽이지 않게 한다. 호출 사이에 남는 것은 읽기만 하는 설정·분석기뿐이다.
                let found = catch_unwind(AssertUnwindSafe(|| self.search(param("arguments"))))
                    .unwrap_or_else(|payload| {
                        Err(anyhow!("panic: {}", panic_message(payload.as_ref())))
                    });
                let (text, is_error) = match found {
                    Ok(text) => (text, false),
                    Err(e) => {
                        let reason = format!("검색 실패: {e:#}");
                        note!("hapax: {reason}");
                        (reason, true)
                    }
                };
                Ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}))
            }
            _ => Err((METHOD_NOT_FOUND, format!("모르는 메서드다: {method}"))),
        }
    }

    fn search(&self, args: Option<&Value>) -> Result<String> {
        let (query, k) = arguments(args, self.max_k)?;
        #[cfg(test)]
        assert!(query != PANIC_QUERY, "시험용 panic");
        let mut timings = Timings::new();
        let corpus = Corpus::load(&self.corpus)?;
        let options = run::Options {
            k,
            params: self.params,
            refresh: self.refresh,
            origin: ArmOrigin {
                defaulted: self.arm_defaulted,
                server: true,
            },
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

#[cfg(test)]
mod tests {
    use hapax_core::analysis::{Analyzer, Arm};

    use super::*;

    #[test]
    fn only_unpaired_surrogate_escapes_are_replaced() {
        for (input, replaced) in [
            (r"a\ud800", Some(r"a\ufffd")),
            (r"\uDFFF.", Some(r"\ufffd.")),
            (r"\ud800\ud83d\ude00", Some(r"\ufffd\ud83d\ude00")),
            (r"\ud800\u0041", Some(r"\ufffd\u0041")),
            (r"\\\ud800", Some(r"\\\ufffd")),
            (r"\ud83d\ude00", None),
            // 역슬래시를 escape 한 것이라 surrogate 가 아니다.
            (r"\\ud800", None),
            (r"\ud8", None),
            (r#"\n\"\"#, None),
        ] {
            assert_eq!(
                replace_lone_surrogates(input.as_bytes()),
                replaced.map(|r| r.as_bytes().to_vec()),
                "{input}"
            );
        }
    }

    /// 상한이 없으면(`MAX_K`) `k` 항목은 상한 옵션이 생기기 전과 같다. 상한 10 이면 범위·기본값·설명이 10 이다.
    #[test]
    fn the_k_schema_follows_the_cap() {
        let k = |max_k: usize| tool(max_k)["inputSchema"]["properties"]["k"].clone();
        assert_eq!(
            k(MAX_K),
            json!({"type": "integer", "description": "받을 hit 수(1–50, 기본 20)",
                   "minimum": 1, "maximum": 50, "default": 20})
        );
        assert_eq!(
            k(10),
            json!({"type": "integer", "description": "받을 hit 수(1–10, 기본 10)",
                   "minimum": 1, "maximum": 10, "default": 10})
        );
        // `--max-k` 를 주지 않은 서버의 상한은 10 이다(결정 027).
        assert_eq!(DEFAULT_MAX_K, 10);
        assert_eq!(k(DEFAULT_MAX_K), k(10));
        // 상한이 기본값보다 크면 기본값은 그대로다.
        assert_eq!(k(30)["default"], 20);
        assert_eq!(k(30)["description"], "받을 hit 수(1–30, 기본 20)");
        // 도구의 다른 칸은 상한과 상관없다.
        let mut capped = tool(10);
        capped["inputSchema"]["properties"]["k"] = k(MAX_K);
        assert_eq!(capped, tool(MAX_K));
    }

    /// 상한 안의 `k` 는 그대로, 상한 위(`MAX_K` 까지)는 상한으로 자르고, 범위 밖은 상한과 상관없이 오류다. 상한이
    /// 있을 때만 오류 글 끝에 자르는 규칙이 붙는다(상한 없는 서버의 글은 그대로).
    #[test]
    fn k_above_the_cap_is_cut_and_out_of_range_k_is_an_error() {
        let k = |args: Value, max_k: usize| {
            arguments(Some(&args), max_k)
                .map(|(_, k)| k)
                .map_err(|e| e.to_string())
        };
        let q = |k: Value| json!({"query": "말", "k": k});
        for max_k in [10, MAX_K] {
            assert_eq!(k(json!({"query": "말"}), max_k), Ok(DEFAULT_K.min(max_k)));
            assert_eq!(k(q(json!(1)), max_k), Ok(1));
            assert_eq!(k(q(json!(5)), max_k), Ok(5));
            assert_eq!(k(q(json!(10)), max_k), Ok(10));
            assert_eq!(k(q(json!(20)), max_k), Ok(20.min(max_k)));
            assert_eq!(k(q(json!(MAX_K)), max_k), Ok(max_k));
            let cut = if max_k == 10 {
                " — 이 서버는 k 가 11–50 이면 hit 를 10개로 자른다"
            } else {
                ""
            };
            for bad in [json!(0), json!(51), json!(-1), json!(2.5), json!("3")] {
                assert_eq!(
                    k(q(bad.clone()), max_k),
                    Err(format!("k 는 1 이상 50 이하의 정수다(받은 값 {bad}){cut}")),
                    "{max_k} {bad}"
                );
            }
        }
        assert_eq!(k(json!({"query": "말"}), 10), Ok(10));
        assert_eq!(k(q(json!(20)), 10), Ok(10));
        assert_eq!(k(q(json!(3)), 1), Ok(1));
        // 자르는 범위가 한 값(49 → 50 만)이면 그 값만, 상한 1 이면 2–50 이다.
        assert_eq!(
            k(q(json!(51)), 49),
            Err("k 는 1 이상 50 이하의 정수다(받은 값 51) — 이 서버는 k 가 50 이면 hit 를 49개로 자른다".to_owned())
        );
        assert_eq!(
            k(q(json!(0)), 1),
            Err("k 는 1 이상 50 이하의 정수다(받은 값 0) — 이 서버는 k 가 2–50 이면 hit 를 1개로 자른다".to_owned())
        );
    }

    /// 검색이 panic 해도 도구 오류로 답하고 다음 요청을 받는다.
    #[test]
    fn a_panicking_search_is_a_tool_error_and_the_server_keeps_going() {
        let analyzer = Analyzer::new(Arm::Ws).unwrap();
        let server = Server {
            corpus: "none".to_owned(),
            analysis: String::new(),
            analyzer,
            params: Bm25::new(0.9, 0.4).unwrap(),
            refresh: Refresh::Auto,
            arm_defaulted: true,
            threads: 1,
            max_k: MAX_K,
        };
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": TOOL_NAME, "arguments": {"query": PANIC_QUERY}}});
        let ping = json!({"jsonrpc": "2.0", "id": 2, "method": "ping"});
        let input = format!("{call}\n{ping}\n");
        let mut output = Vec::new();
        server.serve(input.as_bytes(), &mut output).unwrap();
        let lines: Vec<Value> = output
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_slice(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[0]["result"]["isError"], true);
        let text = lines[0]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("panic") && text.contains("시험용"), "{text}");
        assert_eq!(lines[1]["result"], json!({}));
    }
}
