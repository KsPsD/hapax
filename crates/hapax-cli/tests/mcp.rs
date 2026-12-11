//! `hapax mcp` 를 띄워 stdin 으로 JSON-RPC 를 보낸다. 말뭉치는 합성이고 설정·캐시는 임시 폴더다.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// 도구 설명 원문. 본실험 사전 등록이 인용하므로 시험에 글자 그대로 박아 둔다.
const TOOL_DESCRIPTION: &str = "이 노트 폴더를 색인한 BM25 검색이다. 상위 k 개 hit 의 점수, 파일 경로, 줄 범위, 헤딩 경로, snippet 을 낸다.";
const QUERY_DESCRIPTION: &str = "검색할 말";
/// `--max-k` 없이 띄운 서버(기본 상한 10, 결정 027)의 `k` 설명.
const K_DESCRIPTION: &str = "받을 hit 수(1–10, 기본 10)";
/// `--max-k 50`(상한 없음)의 `k` 설명. 상한 옵션이 생기기 전의 서버와 같은 글이다.
const UNCAPPED_K_DESCRIPTION: &str = "받을 hit 수(1–50, 기본 20)";
/// 상한 없는 서버를 띄우는 선택지(상한 옵션이 생기기 전의 서버와 같은 응답).
const UNCAPPED: [&str; 2] = ["--max-k", "50"];

struct Fixture {
    dir: PathBuf,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("hapax-mcp-test-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("notes");
        fs::create_dir_all(&root).unwrap();
        let fixture = Self { dir, root };
        fixture.config();
        fixture
    }

    fn config_path(&self) -> PathBuf {
        self.dir.join("config/corpora/t.json")
    }

    fn config(&self) {
        let path = self.config_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let json = json!({
            "name": "t",
            "root": self.root,
            "exclude_dirs": [],
            "exclude_if_contains": [],
        });
        fs::write(path, json.to_string()).unwrap();
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// `search`·상한 없는 서버의 기본 k(20)보다 많은 hit, 헤딩, 제어·서식 문자, 비밀 줄이 있는 말뭉치.
    fn corpus(&self) {
        for i in 0..25 {
            self.write(
                &format!("many/{i:02}.md"),
                &format!(
                    "# 모음\n\n## 항목 {i}\n\n공통낱말 검색 {}\n",
                    "덧말 ".repeat(i)
                ),
            );
        }
        self.write(
            "format.md",
            "# 서식\u{202e}\n\n서식시험 \u{1b}[31m빨강\u{200b} 줄\n",
        );
        self.write(
            "secret.md",
            "비밀시험 첫 줄\npassword: a1b2c3d4e5f6g7h8i9j0k1l2\n비밀시험 끝 줄\n",
        );
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hapax"));
        command
            .args(args)
            .env("HAPAX_CONFIG_DIR", self.dir.join("config"))
            .env("XDG_CACHE_HOME", self.dir.join("cache"))
            .env_remove("HAPAX_CACHE");
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).stdin(Stdio::null()).output().unwrap()
    }

    /// `hapax search <query> --corpus t …` 의 stdout.
    fn search(&self, query: &str, extra: &[&str]) -> String {
        let mut args = vec!["search", query, "--corpus", "t"];
        args.extend_from_slice(extra);
        let out = self.run(&args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn server(&self, extra: &[&str]) -> Server {
        self.server_with_stderr(extra, Stdio::null())
    }

    fn server_with_stderr(&self, extra: &[&str], stderr: Stdio) -> Server {
        let mut args = vec!["mcp", "--corpus", "t"];
        args.extend_from_slice(extra);
        let mut child = self
            .command(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (send, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if send.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Server {
            child,
            stdin,
            lines,
            next: 0,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next: u64,
}

impl Server {
    fn send_raw(&mut self, line: &[u8]) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(line).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    }

    fn send(&mut self, message: &Value) {
        self.send_raw(message.to_string().as_bytes());
    }

    /// stdout 의 다음 줄. 모든 줄은 JSON-RPC 2.0 메시지여야 한다.
    fn receive(&mut self) -> Value {
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(60))
            .expect("서버가 답하지 않는다");
        let value: Value = serde_json::from_str(&line).expect("stdout 에 JSON 아닌 줄");
        assert_eq!(value["jsonrpc"], "2.0", "{line}");
        value
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let response = self.receive();
        assert_eq!(response["id"], id, "{response}");
        response
    }

    fn initialize(&mut self) -> Value {
        let response = self.request(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {},
                   "clientInfo": {"name": "test", "version": "0"}}),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        response
    }

    /// `search` 도구를 불러 (글, isError)를 낸다.
    fn call(&mut self, arguments: Value) -> (String, bool) {
        let response = self.request(
            "tools/call",
            json!({"name": "search", "arguments": arguments}),
        );
        let result = &response["result"];
        let content = result["content"]
            .as_array()
            .unwrap_or_else(|| panic!("{response}"));
        assert_eq!(content.len(), 1, "{response}");
        assert_eq!(content[0]["type"], "text");
        (
            content[0]["text"].as_str().unwrap().to_owned(),
            result["isError"].as_bool().unwrap(),
        )
    }

    fn ok(&mut self, arguments: Value) -> String {
        let (text, is_error) = self.call(arguments);
        assert!(!is_error, "{text}");
        text
    }

    /// stdin 을 닫고 끝나기를 기다린다. 남은 stdout 줄이 없어야 한다.
    fn close(mut self) -> ExitStatus {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                let rest: Vec<String> = self.lines.iter().collect();
                assert!(rest.is_empty(), "{rest:?}");
                return status;
            }
            assert!(Instant::now() < deadline, "EOF 에서 끝나지 않는다");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `--max-k 50` 의 도구 목록은 상한 옵션이 생기기 전과 같다(새 기본 상한은 `a_server_without_max_k_caps_k_at_10`).
#[test]
fn handshake_lists_exactly_one_search_tool_and_ends_on_eof() {
    let f = Fixture::new();
    let mut server = f.server(&UNCAPPED);
    let init = server.initialize();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["capabilities"], json!({"tools": {}}));
    assert_eq!(init["result"]["serverInfo"]["name"], "hapax");
    // `notifications/initialized` 에는 답이 없다: 다음 줄이 바로 ping 의 답이다.
    assert_eq!(server.request("ping", json!({}))["result"], json!({}));
    let list = server.request("tools/list", json!({}));
    assert_eq!(
        list["result"],
        json!({"tools": [{
            "name": "search",
            "description": TOOL_DESCRIPTION,
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": QUERY_DESCRIPTION},
                    "k": {"type": "integer", "description": UNCAPPED_K_DESCRIPTION,
                          "minimum": 1, "maximum": 50, "default": 20},
                },
                "required": ["query"],
                "additionalProperties": false,
            },
            "_meta": {"anthropic/maxResultSizeChars": 200000, "anthropic/alwaysLoad": true},
        }]})
    );
    assert!(server.close().success());
}

/// `--max-k 10`: `k` 항목의 범위·기본값·설명이 10 이고 도구의 다른 칸은 상한 없는 서버(`--max-k 50`)와 같다.
#[test]
fn a_capped_server_lists_the_cap_in_the_k_schema() {
    let f = Fixture::new();
    let mut plain = f.server(&UNCAPPED);
    plain.initialize();
    let mut expected = plain.request("tools/list", json!({}))["result"].clone();
    assert!(plain.close().success());
    assert_eq!(
        expected["tools"][0]["inputSchema"]["properties"]["k"]["description"],
        UNCAPPED_K_DESCRIPTION
    );
    expected["tools"][0]["inputSchema"]["properties"]["k"] = json!({
        "type": "integer", "description": "받을 hit 수(1–10, 기본 10)",
        "minimum": 1, "maximum": 10, "default": 10,
    });
    let mut server = f.server(&["--max-k", "10"]);
    server.initialize();
    assert_eq!(server.request("tools/list", json!({}))["result"], expected);
    assert!(server.close().success());
}

/// `--max-k` 없이 띄운 서버의 상한은 10 이다(결정 027): 도구 목록·응답이 `--max-k 10` 과 같다. `k` 를 안 주면
/// 10개, 11–50 은 오류 없이 10개로 자르고, 범위 밖은 자르는 규칙을 덧붙인 오류다.
#[test]
fn a_server_without_max_k_caps_k_at_10() {
    let f = Fixture::new();
    f.corpus();
    let mut server = f.server(&[]);
    server.initialize();
    let list = server.request("tools/list", json!({}))["result"].clone();
    assert_eq!(
        list,
        json!({"tools": [{
            "name": "search",
            "description": TOOL_DESCRIPTION,
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": QUERY_DESCRIPTION},
                    "k": {"type": "integer", "description": K_DESCRIPTION,
                          "minimum": 1, "maximum": 10, "default": 10},
                },
                "required": ["query"],
                "additionalProperties": false,
            },
            "_meta": {"anthropic/maxResultSizeChars": 200000, "anthropic/alwaysLoad": true},
        }]})
    );
    let mut capped = f.server(&["--max-k", "10"]);
    capped.initialize();
    assert_eq!(capped.request("tools/list", json!({}))["result"], list);

    let hits = |text: &str| text.lines().filter(|l| !l.starts_with("    ")).count();
    let ten = f.search("공통낱말", &["-k", "10"]);
    assert_eq!(hits(&ten), 10);
    for arguments in [
        json!({"query": "공통낱말"}),
        json!({"query": "공통낱말", "k": 10}),
        json!({"query": "공통낱말", "k": 30}),
        json!({"query": "공통낱말", "k": 50}),
    ] {
        let text = server.ok(arguments.clone());
        assert_eq!(text, ten, "{arguments}");
        assert_eq!(text, capped.ok(arguments.clone()), "{arguments}");
    }
    assert_eq!(
        server.ok(json!({"query": "공통낱말", "k": 3})),
        f.search("공통낱말", &["-k", "3"])
    );
    for k in [json!(51), json!(0), json!("abc"), json!(1.5)] {
        let arguments = json!({"query": "공통낱말", "k": k});
        let (text, is_error) = server.call(arguments.clone());
        assert!(is_error, "{k}: {text}");
        assert!(
            text.ends_with(&format!(
                "k 는 1 이상 50 이하의 정수다(받은 값 {k}) — 이 서버는 k 가 11–50 이면 hit 를 10개로 자른다"
            )),
            "{k}: {text}"
        );
        assert_eq!(capped.call(arguments), (text, true), "{k}");
    }
    assert!(server.close().success());
    assert!(capped.close().success());
}

/// `--max-k 10`: `k` 를 안 주면 10, 10 이하는 그대로, 10 위(50 까지)는 10 으로 자른다. 범위 밖은 상한이 없을 때와
/// 같은 오류에 자르는 규칙을 덧붙인다. 결과 글은 그 hit 수의 `hapax search` 와 같다.
#[test]
fn a_capped_server_cuts_k_to_the_cap() {
    let f = Fixture::new();
    f.corpus();
    let mut server = f.server(&["--max-k", "10"]);
    server.initialize();
    let hits = |text: &str| text.lines().filter(|l| !l.starts_with("    ")).count();
    let ten = f.search("공통낱말", &["-k", "10"]);
    assert_eq!(server.ok(json!({"query": "공통낱말"})), ten);
    for (k, expected) in [(1, 1), (5, 5), (10, 10), (11, 10), (20, 10), (50, 10)] {
        let text = server.ok(json!({"query": "공통낱말", "k": k}));
        assert_eq!(hits(&text), expected, "{k}");
        assert_eq!(
            text,
            f.search("공통낱말", &["-k", &expected.to_string()]),
            "{k}"
        );
    }
    for k in [json!(0), json!(51), json!("3"), json!(2.5)] {
        let (text, is_error) = server.call(json!({"query": "공통낱말", "k": k}));
        assert!(is_error, "{k}: {text}");
        assert!(
            text.ends_with(&format!(
                "k 는 1 이상 50 이하의 정수다(받은 값 {k}) — 이 서버는 k 가 11–50 이면 hit 를 10개로 자른다"
            )),
            "{k}: {text}"
        );
    }
    assert!(server.close().success());
}

#[test]
fn protocol_version_is_echoed_when_known_and_latest_otherwise() {
    let f = Fixture::new();
    for (asked, answered) in [
        ("2025-11-25", "2025-11-25"),
        ("2025-06-18", "2025-06-18"),
        // 2025-03-26 은 JSON-RPC 배치를 받아야 하는 판이라 지원한다고 하지 않는다.
        ("2025-03-26", "2025-11-25"),
        ("1999-01-01", "2025-11-25"),
    ] {
        let mut server = f.server(&[]);
        let response = server.request("initialize", json!({"protocolVersion": asked}));
        assert_eq!(response["result"]["protocolVersion"], answered, "{asked}");
    }
}

#[test]
fn tool_text_is_the_search_stdout_byte_for_byte() {
    let f = Fixture::new();
    f.corpus();
    // 상한 없는 서버의 기본 k 는 `hapax search` 와 같은 20 이다.
    let mut server = f.server(&UNCAPPED);
    server.initialize();
    for query in ["공통낱말 검색", "서식시험", "비밀시험", "없는낱말"] {
        assert_eq!(
            server.ok(json!({"query": query})),
            f.search(query, &[]),
            "{query}"
        );
    }
    // 기본 k 는 20 이고, 고르면 그 수다(50 까지).
    let hits = |text: &str| text.lines().filter(|l| !l.starts_with("    ")).count();
    assert_eq!(hits(&server.ok(json!({"query": "공통낱말"}))), 20);
    for k in [1, 3, 50] {
        let text = server.ok(json!({"query": "공통낱말", "k": k}));
        assert_eq!(text, f.search("공통낱말", &["-k", &k.to_string()]), "{k}");
        assert_eq!(hits(&text), k.min(25));
    }
    // 서식·제어 문자는 가리고 비밀 줄은 나가지 않는다.
    let text = server.ok(json!({"query": "서식시험"}));
    assert!(text.contains("^[[31m빨강\\u{200b}"), "{text:?}");
    let text = server.ok(json!({"query": "비밀시험"}));
    assert!(!text.contains("a1b2c3d4"), "{text:?}");
    assert!(server.close().success());
}

#[test]
fn launch_options_mean_what_they_mean_for_search() {
    let f = Fixture::new();
    f.corpus();
    for options in [
        ["--arm", "m", "--k1", "1.2", "--b", "0.75"],
        ["--arm", "m-mixed", "--k1", "1.2", "--b", "0.75"],
    ] {
        // 기본 k 를 `search` 와 맞추려고 상한 없이 띄운다.
        let mut server = f.server(&[&options[..], &UNCAPPED[..]].concat());
        server.initialize();
        let text = server.ok(json!({"query": "공통낱말 검색"}));
        assert_eq!(text, f.search("공통낱말 검색", &options), "{options:?}");
        // 점수가 기본값과 달라야 선택지가 실제로 전해진 것이다.
        assert_ne!(text, f.search("공통낱말 검색", &[]), "{options:?}");
        assert!(server.close().success());
    }
    // m-mixed 서버는 m-mixed 색인을 쓴다(만든다).
    assert!(
        f.dir
            .join("cache/hapax/corpora/t/index-m-mixed.idx")
            .exists()
    );
}

/// 선택지 없이 띄운 서버는 기본 arm(m-mixed)으로 찾는다: `--arm m-mixed` 의 `search` 와 같은 글이고 m-mixed 색인을 쓴다.
/// hit 수는 서버의 기본 상한 10 이다.
#[test]
fn default_server_uses_the_default_arm() {
    let f = Fixture::new();
    f.corpus();
    let mut server = f.server(&[]);
    server.initialize();
    let text = server.ok(json!({"query": "공통낱말 검색"}));
    assert!(server.close().success());
    let cache = f.dir.join("cache/hapax/corpora/t");
    assert!(cache.join("index-m-mixed.idx").exists());
    assert!(!cache.join("index-ws.idx").exists());
    assert_eq!(
        text,
        f.search("공통낱말 검색", &["--arm", "m-mixed", "-k", "10"])
    );
}

/// never 서버는 기본값 색인이 없으면 도구 오류로 알린다. 도구에는 arm 인자가 없으니 다른 arm 색인은 서버를 그 arm 으로
/// 띄우라고 쓰고, "기본값이 바뀌었다"는 서버를 `--arm` 없이 띄웠을 때만 붙인다.
#[test]
fn never_server_points_at_restarting_with_another_arm() {
    let f = Fixture::new();
    f.corpus();
    let out = f.run(&["index", "--corpus", "t", "--arm", "ws"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for (extra, defaulted) in [(&[][..], true), (&["--arm", "m-mixed"][..], false)] {
        let mut args = vec!["--refresh", "never"];
        args.extend_from_slice(extra);
        let mut server = f.server(&args);
        server.initialize();
        let (text, is_error) = server.call(json!({"query": "공통낱말"}));
        assert!(is_error, "{text}");
        assert!(text.contains("m-mixed 색인을 쓸 수 없다"), "{text}");
        assert!(
            text.contains("있는 색인은 서버를 `--arm ws` 로 띄우면 쓸 수 있다"),
            "{text}"
        );
        assert!(
            !text.contains("`--arm ws` 로 쓸"),
            "CLI 선택지 안내: {text}"
        );
        assert_eq!(
            text.contains("기본값이 m-mixed 로 바뀌었다"),
            defaulted,
            "{extra:?}: {text}"
        );
        assert!(server.close().success());
    }
}

#[test]
fn every_call_checks_freshness() {
    let f = Fixture::new();
    f.write("a.md", "처음 있던 글\n");
    let mut auto = f.server(&[]);
    auto.initialize();
    assert_eq!(auto.ok(json!({"query": "나중낱말"})), "결과 없음\n");
    // 서버를 띄운 뒤 더한 파일: `auto` 는 다시 색인해 찾는다.
    f.write("b.md", "나중낱말 이 있는 글\n");
    assert!(auto.ok(json!({"query": "나중낱말"})).contains("b.md:1-1"));

    let mut never = f.server(&["--refresh", "never"]);
    never.initialize();
    f.write("c.md", "셋째낱말 이 있는 글\n");
    let text = never.ok(json!({"query": "셋째낱말"}));
    assert!(text.starts_with("⚠ 색인이 낡았다(추가 1"), "{text}");
    assert_eq!(text, f.search("셋째낱말", &["--refresh", "never"]));
}

#[test]
fn bad_calls_are_errors_and_the_server_keeps_going() {
    let f = Fixture::new();
    f.write("a.md", "찾을 글\n");
    let mut server = f.server(&[]);
    server.initialize();

    for (arguments, reason) in [
        (json!({}), "query"),
        (json!({"query": 3}), "query"),
        (json!({"query": ""}), "빈 질의"),
        (json!({"query": "   "}), "빈 질의"),
        (json!({"query": "!!!"}), "단어가 남지 않는다"),
        (json!({"query": "글", "k": 0}), "k 는"),
        (json!({"query": "글", "k": 51}), "k 는"),
        (json!({"query": "글", "k": "3"}), "k 는"),
        (json!({"query": "글", "k": 2.5}), "k 는"),
        (json!({"query": "글", "limit": 3}), "limit"),
        (json!("글"), "객체"),
    ] {
        let (text, is_error) = server.call(arguments.clone());
        assert!(is_error, "{arguments}: {text}");
        assert!(text.contains(reason), "{arguments}: {text}");
    }
    // 모르는 인자 이름은 64자까지만 되돌린다.
    for (name, echoed) in [
        ("가".repeat(64), format!("\"{}\"", "가".repeat(64))),
        ("가".repeat(100_000), format!("\"{}…\"", "가".repeat(64))),
    ] {
        let mut arguments = json!({"query": "글"});
        arguments[name.as_str()] = json!(1);
        let (text, is_error) = server.call(arguments);
        assert!(is_error);
        assert!(text.contains(&echoed), "{text}");
        assert!(text.len() < 400, "{}", text.len());
    }
    // 잘못된 질의는 색인을 만들지 않는다.
    assert!(!f.dir.join("cache/hapax/corpora/t/index-ws.idx").exists());

    let unknown = server.request("tools/call", json!({"name": "grep", "arguments": {}}));
    assert_eq!(unknown["error"]["code"], -32602, "{unknown}");
    let unknown = server.request("resources/list", json!({}));
    assert_eq!(unknown["error"]["code"], -32601, "{unknown}");

    for (line, code) in [
        (&b"{not json"[..], -32700),
        (&b"\xff\xfe"[..], -32700),
        (&b"[]"[..], -32600),
        (&br#"{"jsonrpc":"2.0","id":9}"#[..], -32600),
        (&br#"{"id":9,"method":"ping"}"#[..], -32600),
    ] {
        server.send_raw(line);
        let response = server.receive();
        assert_eq!(response["error"]["code"], code, "{response}");
    }

    // 답이 없는 것들: 빈 줄, 알림(모르는 것도), 클라이언트의 응답.
    server.send_raw(b"");
    server.send(
        &json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}}),
    );
    server.send(&json!({"jsonrpc": "2.0", "id": 77, "result": {}}));
    assert!(server.ok(json!({"query": "글"})).contains("a.md"));
    assert!(server.close().success());
}

#[test]
fn a_failed_search_is_a_tool_error_and_later_calls_work() {
    let f = Fixture::new();
    f.write("a.md", "찾을 글\n");
    let mut server = f.server(&[]);
    server.initialize();
    assert!(server.ok(json!({"query": "글"})).contains("a.md"));
    // 설정이 사라지면 `hapax search` 처럼 실패한다.
    fs::remove_file(f.config_path()).unwrap();
    let (text, is_error) = server.call(json!({"query": "글"}));
    assert!(is_error);
    assert!(text.contains("설정") && text.contains("t.json"), "{text}");
    f.config();
    assert!(server.ok(json!({"query": "글"})).contains("a.md"));
    assert!(server.close().success());
}

#[test]
fn a_string_id_comes_back_as_the_same_string() {
    let f = Fixture::new();
    let mut server = f.server(&[]);
    server.send(&json!({"jsonrpc": "2.0", "id": "요청-7", "method": "ping"}));
    assert_eq!(server.receive()["id"], json!("요청-7"));
    assert!(server.close().success());
}

/// JavaScript 의 `JSON.stringify` 는 짝 없는 surrogate 를 escape 로 내보낸다. id 를 잃지 않고 답해야 한다.
#[test]
fn a_lone_surrogate_escape_is_still_answered_with_its_id() {
    let f = Fixture::new();
    f.write("a.md", "찾을 글\n");
    let mut server = f.server(&[]);
    server.initialize();
    server.send_raw(br#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"search","arguments":{"query":"a\ud800"}}}"#);
    let response = server.receive();
    assert_eq!(response["id"], 6, "{response}");
    assert_eq!(response["result"]["isError"], false, "{response}");
    // 바꿔도 JSON 이 아니면 전처럼 id 없는 parse 오류다.
    server.send_raw(br#"{"id":6,"query":"\ud800""#);
    let response = server.receive();
    assert_eq!(response["error"]["code"], -32700, "{response}");
    assert_eq!(response["id"], Value::Null, "{response}");
    assert!(server.close().success());
}

/// 재색인·touch·stale 안내가 나는 호출에서도 stdout 에는 JSON-RPC 줄만 있다([`Server::receive`] 가 줄마다 보고,
/// [`Server::close`] 가 남은 줄이 없는지 본다). 안내가 실제로 났는지는 stderr 로 확인한다.
#[test]
fn notices_never_reach_stdout() {
    let f = Fixture::new();
    f.write("a.md", "공통낱말 첫째\n");
    f.write("b.md", "공통낱말 둘째\n");
    let log = f.dir.join("stderr.log");
    let mut server = f.server_with_stderr(&[], fs::File::create(&log).unwrap().into());
    server.initialize();
    server.ok(json!({"query": "공통낱말"}));

    let set_modified = |relative: &str, time: SystemTime| {
        fs::File::options()
            .write(true)
            .open(f.root.join(relative))
            .unwrap()
            .set_modified(time)
            .unwrap();
    };
    let modified = |relative: &str| {
        fs::metadata(f.root.join(relative))
            .unwrap()
            .modified()
            .unwrap()
    };
    // touch.
    set_modified("a.md", modified("a.md") + Duration::from_secs(5));
    server.ok(json!({"query": "공통낱말"}));
    // 크기·mtime 은 그대로 두고 내용만 바꾼다.
    let time = modified("b.md");
    f.write("b.md", "공통낱말 셋째\n");
    set_modified("b.md", time);
    server.ok(json!({"query": "공통낱말"}));
    assert!(server.close().success());

    let log = fs::read_to_string(log).unwrap();
    for notice in ["색인을 다시 만들었다", "내용은 그대로다", "(stale)"] {
        assert!(log.contains(notice), "{notice}: {log}");
    }
}

/// stderr 를 읽는 쪽이 닫혀도 안내·오류 기록을 버릴 뿐 답은 그대로다.
#[test]
fn a_closed_stderr_does_not_break_the_server() {
    let f = Fixture::new();
    f.write("a.md", "찾을 글\n");
    let mut server = f.server_with_stderr(&[], Stdio::piped());
    drop(server.child.stderr.take());
    server.initialize();
    // 첫 호출은 색인을 만들며 안내를 쓴다.
    assert!(server.ok(json!({"query": "글"})).contains("a.md"));
    // 실패한 호출은 이유를 stderr 에도 쓴다.
    assert!(server.call(json!({"query": ""})).1);
    assert!(server.ok(json!({"query": "글"})).contains("a.md"));
    assert!(server.close().success());
}

#[test]
fn a_bad_launch_fails_before_serving() {
    let f = Fixture::new();
    for (args, code) in [
        (&["mcp"][..], 2),
        (&["mcp", "--corpus", "none"][..], 1),
        (&["mcp", "--corpus", "t", "--b", "2"][..], 1),
        (&["mcp", "--corpus", "t", "--max-k", "0"][..], 2),
        (&["mcp", "--corpus", "t", "--max-k", "51"][..], 2),
        (&["mcp", "--corpus", "t", "--max-k", "x"][..], 2),
    ] {
        let out = f.run(args);
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(!out.stderr.is_empty(), "{args:?}");
    }
}

#[test]
fn the_readmes_quote_the_tool_description() {
    for readme in [
        include_str!("../README.md"),
        include_str!("../../../README.md"),
    ] {
        assert!(readme.contains(TOOL_DESCRIPTION));
    }
    let readme = include_str!("../README.md");
    assert!(readme.contains(QUERY_DESCRIPTION) && readme.contains(K_DESCRIPTION));
    assert!(readme.contains(UNCAPPED_K_DESCRIPTION) && readme.contains("`--max-k 50`"));
    assert!(readme.contains("`anthropic/maxResultSizeChars`: `200000`"));
    assert!(readme.contains("`anthropic/alwaysLoad`: `true`"));
    assert!(
        readme.contains("`--max-k <N>`") && readme.contains("받을 hit 수(1–N, 기본 min(20, N))")
    );
}
